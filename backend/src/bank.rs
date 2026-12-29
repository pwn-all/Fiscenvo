//! Bank accounts, statement import (CSV, MT940, CAMT.053) and reconciliation.
//!
//! Statement lines are encrypted with the company key; the account, booking date, status and a salted
//! duplicate hash stay in plaintext for queries. Matching a line to invoices records the payments on
//! the invoices, and matching it to expenses links them: those documents post to the ledger
//! themselves. Only lines categorised straight to an account post from here (`postings`).
//! Automation (rules, unambiguous invoice matches) runs whenever a member opens the app.
mod reconciliation;
pub(crate) mod statement;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::Date;
use uuid::Uuid;

use crate::access::Area;
use crate::agent::ChatAction;
use crate::ai::{self, Part};
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, CATEGORIES, ExpenseData, TREATMENTS};
use crate::invoices::{self, PaymentIn};
use crate::ledger::{self, PostLine, Posting, acct};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, crypto};
pub use statement::{CsvMapping, Line};

const MAX_STATEMENT: usize = 6 * 1024 * 1024;
const AED: &str = "AED";

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct AccountData {
    name: String,
    /// "card" for a credit card account (a liability: its ledger code is 2020–2049), "clearing" for a payment
    /// provider's balance (B062: what it collected and has not paid out yet, a code like a bank account's), "cash" for a
    /// cash float (B080: petty cash, 1001–1009, its lines entered by hand); empty for a bank account.
    #[serde(skip_serializing_if = "String::is_empty")]
    kind: String,
    /// Who keeps a cash float (B080).
    #[serde(skip_serializing_if = "Option::is_none")]
    custodian: Option<String>,
    /// A clearing account's provider (`CLEARING_PROVIDERS`): its receipts and refunds dated from the account's opening
    /// date are booked here instead of 1010 (`Clearing`).
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    /// How a clearing account's provider fees are taxed (`FEE_VAT`): `reverse_charge` (a provider abroad that holds
    /// the company's TRN charges no VAT and the company accounts for it, Decree-Law Art. 48) or `standard` (5% charged,
    /// recovered only with the provider's tax invoice, `fee_tax_invoice`; Art. 55(1)).
    #[serde(skip_serializing_if = "Option::is_none")]
    fee_vat: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    fee_tax_invoice: bool,
    bank: Option<String>,
    iban: Option<String>,
    /// The bank's BIC, for the payment files of supplier payments (`supplier_payments.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    bic: Option<String>,
    currency: String,
    /// Ledger account of this bank account (1010–1099; a credit card 2020–2049).
    ledger_code: String,
    opening_balance: Decimal,
    opening_date: Option<String>,
    /// AED per unit of the account currency (postings are in AED).
    exchange_rate: Option<Decimal>,
    /// The rate its opening balance is carried at once `exchange_rate` changed: the one it had (the opening journal
    /// keeps it; a revaluation restates from it, B063).
    #[serde(skip_serializing_if = "Option::is_none")]
    opening_rate: Option<Decimal>,
    /// Secret salt of the duplicate-detection hashes (kept inside the encrypted record).
    salt: String,
    /// Only reuse a mapping when the bank's columns, including their order, are unchanged.
    csv: Option<CsvMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    csv_header: Option<Vec<u8>>,
    /// Out of use: hidden from pickers, imports and matching; its lines, postings and history stay. The
    /// way out for an account that cannot be deleted (`lines_kept`).
    archived: bool,
}

fn archived() -> AppError {
    AppError::conflict("account_archived", "This bank account is archived; unarchive it first")
}

/// Who a clearing account holds money for: Stripe, a payment or card-terminal plugin (`plugin:<install id>`), or card
/// payments taken at the till without a terminal plugin (`pos`).
fn clearing_provider_ok(p: &str) -> bool {
    p == "stripe" || p == "pos" || p.strip_prefix("plugin:").is_some_and(|i| i.parse::<Uuid>().is_ok())
}

const FEE_VAT: [&str; 2] = ["reverse_charge", "standard"];

impl AccountData {
    fn card(&self) -> bool {
        self.kind == "card"
    }

    fn clearing(&self) -> bool {
        self.kind == "clearing"
    }

    fn cash(&self) -> bool {
        self.kind == "cash"
    }

    fn rate(&self) -> Decimal {
        if self.currency == AED { Decimal::ONE } else { self.exchange_rate.unwrap_or(Decimal::ONE) }
    }

    /// Whether a line of `day` is from before the opening day: the opening balance holds it (docs/BANK.md "Accounts"), so
    /// it is neither counted nor reconciled.
    fn opened_after(&self, day: Date) -> bool {
        self.opening_date.as_deref().and_then(v::parse_date).is_some_and(|opened| day < opened)
    }

    /// The rate it was opened with, which a later change of its rate leaves alone.
    fn first_rate(&self) -> Decimal {
        self.opening_rate.unwrap_or_else(|| self.rate())
    }

    /// Its opening balance in AED.
    fn opening_aed(&self) -> Decimal {
        round2(self.opening_balance * self.first_rate())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub(crate) struct TxData {
    /// Signed, in the account currency: money in is positive.
    amount: Decimal,
    description: String,
    reference: Option<String>,
    counterparty: Option<String>,
    balance: Option<Decimal>,
    links: Vec<Link>,
    /// One statement movement combining multiple transactions. The user must allocate it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    aggregate: bool,
    /// Created from this receipt. Reset removes its payment but the invoice keeps its number.
    #[serde(skip_serializing_if = "Option::is_none")]
    created_invoice: Option<Uuid>,
    /// The purchase this line created (its undo asks whether it goes too: `created_document`), or its corrected copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    created_expense: Option<Uuid>,
    /// Ledger account the line is categorised to.
    account: Option<String>,
    ignored: bool,
    /// "rule" or "auto" when automation reconciled it.
    by: Option<String>,
    rule_id: Option<Uuid>,
    note: Option<String>,
    /// The marketplace payout this line is (categorised to 1160 Marketplace clearing, docs/MARKETPLACES.md).
    #[serde(skip_serializing_if = "Option::is_none")]
    payout: Option<Uuid>,
    /// Other statement line of a matched transfer. Older categorisations have no explicit pair.
    #[serde(skip_serializing_if = "Option::is_none")]
    transfer_peer: Option<Uuid>,
    /// Unpaired lines saved with explicit pairing never enter the historical estimate.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    fixed_transfer: bool,
    /// AED per unit of a foreign-currency account when the line was categorised: its posting keeps it
    /// when the account's rate is changed later.
    #[serde(skip_serializing_if = "Option::is_none")]
    rate: Option<Decimal>,
    /// Of a transfer to (or from) an own account in another currency, AED per unit of that currency when it was entered:
    /// what counts there until that account's own line is.
    #[serde(skip_serializing_if = "Option::is_none")]
    to_rate: Option<Decimal>,
    /// The VAT treatment of income categorised to an income account (`INCOME_TREATMENTS`); `None`: exempt because nobody
    /// chose (`Income::unchosen`).
    #[serde(skip_serializing_if = "Option::is_none")]
    vat: Option<String>,
    /// The accounts a line is split across (B077: a loan's principal and interest, a settlement's receipts and fees),
    /// each with its amount in the line's currency (positive, adding up to the line) and VAT treatment; `account` is
    /// then `None`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    splits: Vec<Split>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep_split_signs: bool,
    /// What a match posted to an account because the documents it names do not add up to the line (B077: bank charges
    /// a customer's bank took, a discount): signed as it moves this bank account, in the line's currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    difference: Option<Split>,
    /// Entered by hand (B080): a cash float's movement, or a bank account's without a statement.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    manual: bool,
    /// The bank facility whose money this line moves (`facilities.rs`: a loan's drawdown or instalment, a margin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    facility: Option<crate::facilities::Ref>,
    /// Why zero-rated income booked on or after the e-invoicing go-live has no e-invoice (B065): `consumer` or an
    /// exclusion of `mandate::EXCLUSIONS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    einvoice_reason: Option<String>,
    /// Tracking dimension values of a line categorised to one income or expense account (B115); a split line's are on
    /// its `splits`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    dims: crate::dimensions::Dims,
    /// The day the bank booked a notified line reconciled on its notified day (`take_over`), which it kept: the line
    /// moves to it once undone (`to_booked_day`).
    #[serde(skip_serializing_if = "Option::is_none")]
    booked_on: Option<String>,
    /// The feed whose statement confirmed a notified line, which is in no import since (`take_over`, `last_line_dates`).
    #[serde(skip_serializing_if = "Option::is_none")]
    feed: Option<String>,
    /// The bank's ids of this line beside its key, the latest last: an OFX line recognised as this one (imported from a
    /// file without ids), and the corrections applied to it. Each counts once, and stands for it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    corrected: Vec<String>,
}

/// One account of a split line, or a match's difference (`TxData::splits`, `TxData::difference`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Split {
    pub account: String,
    pub amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vat: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Tracking dimension values of an income or expense account's share (B115).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
}

/// How income booked straight from a bank line is reported (docs/TAX-FILING.md "Income outside invoices"): out of scope
/// (no box; the default: interest a bank pays on a deposit or account and dividends are no consideration for a supply,
/// FTA public clarification VATP010), exempt (box 5: interest on loans the company gives, Executive Regulation Art. 42)
/// or zero-rated (box 4). A standard-rated supply needs a tax invoice (Decree-Law Art. 65): issue one and match the line
/// to it.
pub const INCOME_TREATMENTS: [&str; 3] = ["out_of_scope", "exempt", "zero"];

/// Whether `code` is an income account of the chart (standard, kept for a role, or the company's own).
fn is_income(code: &str, custom: &[ledger::CustomAccount]) -> bool {
    ledger::chart_of(custom).iter().any(|a| a.code == code && a.kind == ledger::AccountType::Income)
}

/// Whether `code` holds input VAT, recovered (1300) or suspended (the company's code of 1310): purchases alone move it, or
/// a line would claim VAT no return shows.
fn holds_input_vat(code: &str, custom: &[ledger::CustomAccount]) -> bool {
    code == acct::VAT_INPUT || ledger::role_code(custom, acct::VAT_SUSPENDED).as_deref() == Some(code)
}

/// Income booked straight from a bank line, in AED as its posting (money in positive), with its VAT treatment. A line
/// split across several income accounts (B077) gives one for each, numbered by `part` (1 for the first).
#[derive(Clone, Debug)]
pub struct Income {
    pub id: Uuid,
    pub known_on: Date,
    pub part: u32,
    pub date: Date,
    /// Signed amount of just this part in the bank account currency (FAF Appendix 5).
    pub amount: Decimal,
    pub currency: String,
    pub aed: Decimal,
    pub treatment: String,
    pub counterparty: String,
    pub reference: String,
    pub description: String,
    /// Zero-rated income booked on or after the e-invoicing go-live without an e-invoice: why (B065).
    pub einvoice_reason: Option<String>,
    /// Nobody chose the treatment: booked as exempt by the default of its day.
    pub unchosen: bool,
}

/// Round each share at the posting rate. Prefer the usual last share for the residual,
/// unless that would turn a credit into a debit or vice versa.
fn parts_aed(parts: &[Decimal], rate: Decimal, total: Decimal) -> Vec<Decimal> {
    let mut out: Vec<_> = parts.iter().map(|p| round2(*p * rate)).collect();
    let Some(last) = out.len().checked_sub(1) else { return out };
    let mut residual = total - out.iter().sum::<Decimal>();
    let same_sign = |i: usize, x: Decimal| x.is_zero() || x.is_sign_negative() == parts[i].is_sign_negative();
    if same_sign(last, out[last] + residual) {
        out[last] += residual;
    } else {
        // Several shares can each round up to one fils. Absorb as much as possible in the
        // largest one, then the next, without crossing zero.
        let mut order: Vec<_> = (0..parts.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(parts[i].abs()));
        for i in order {
            if same_sign(i, out[i] + residual) {
                out[i] += residual;
                break;
            }
            residual += out[i];
            out[i] = Decimal::ZERO;
        }
    }
    out
}

impl TxData {
    /// The day the bank booked the line, which stands on `date`.
    fn booked(&self, date: Date) -> Date {
        self.booked_on.as_deref().and_then(v::parse_date).unwrap_or(date)
    }

    /// Earlier splits retain the rounding already used in closed books, returns and audit files.
    fn shares_aed(&self, parts: &[Decimal], rate: Decimal, total: Decimal) -> Vec<Decimal> {
        if self.keep_split_signs {
            return parts_aed(parts, rate, total);
        }
        let mut shares: Vec<_> = parts.iter().map(|p| round2(*p * rate)).collect();
        if let Some(last) = shares.len().checked_sub(1) {
            shares[last] = total - shares[..last].iter().sum::<Decimal>();
        }
        shares
    }
}

/// Whether a VAT return reports the line: income booked from it that is not out of scope (`income`).
fn reported(d: &TxData, custom: &[ledger::CustomAccount]) -> bool {
    d.parts().iter().any(|(code, _, vat)| *vat != Some("out_of_scope") && is_income(code, custom))
}

/// Every line categorised to an income account (`Income`), for the VAT return, the FTA Audit File and the
/// partial exemption percentage.
pub async fn income(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Income>> {
    let custom = ledger::settings(st, ctx).await?.accounts;
    let accounts: HashMap<Uuid, AccountData> = load_accounts(st, ctx).await?.into_iter().collect();
    let txs = load_txs(st, ctx, None, Some("categorised")).await?;
    let mut out = Vec::new();
    for t in &txs {
        let Some(a) = accounts.get(&t.account_id) else { continue };
        let parts = t.data.parts();
        let total = round2(t.data.amount.abs() * t.rate(a));
        let aed = t.data.shares_aed(&parts.iter().map(|p| p.1).collect::<Vec<_>>(), t.rate(a), total);
        let mut n = 0;
        for ((code, amount, vat), aed) in parts.iter().zip(aed) {
            if !is_income(code, &custom) {
                continue;
            }
            n += 1;
            out.push(Income {
                id: t.id,
                known_on: t.updated_at.to_offset(time::macros::offset!(+4)).date(),
                part: n,
                date: t.date,
                aed: if t.data.amount < Decimal::ZERO { -aed } else { aed },
                amount: if t.data.amount < Decimal::ZERO { -*amount } else { *amount },
                currency: a.currency.clone(),
                treatment: vat.unwrap_or("exempt").to_string(),
                unchosen: vat.is_none(),
                counterparty: t.data.counterparty.clone().unwrap_or_default(),
                reference: t.data.reference.clone().unwrap_or_default(),
                description: t.data.description.clone(),
                einvoice_reason: t.data.einvoice_reason.clone(),
            });
        }
    }
    Ok(out)
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct Link {
    /// "invoice", "expense" or "claim" (an approved expense claim this line reimburses); "payroll_run" (a run's
    /// WPS transfer) or "payroll_return" (an employee's salary returned or paid again, `employee_id`); "payment" (a
    /// receipt already recorded on invoice `id`, or a refund on a credit note, `payment_id`: B064); "cheque" (a
    /// cheque of the register the bank paid, `cheques.rs`: B085).
    kind: String,
    id: Uuid,
    /// The payment recorded on the invoice or bill by this match; of a `payment` link, and of a bill's with `moved`, the
    /// recorded one it reconciles.
    payment_id: Option<Uuid>,
    amount: Decimal,
    label: String,
    /// This match set the paid date of an imported bill or of a bill in a payment batch (undone with the match).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    settled: bool,
    /// A bill of this supplier payment batch (`supplier_payments.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch: Option<Uuid>,
    /// The bill's payment fields before the match set them (`paid_at`, `payment_method`, `paid_account`),
    /// restored by an undo; `None` for an imported bill, which had none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<expenses::Paid>,
    /// The employee of a `payroll_return`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    employee_id: Option<Uuid>,
    /// A `payment` link's receipt, or a payment typed on a bill, as it was before the match moved it to this line's
    /// account and date, restored by an undo; `None` when the match deposited money in hand
    /// (`invoices::Payment::deposit`) or recorded the bill's payment itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved: Option<Moved>,
    /// That payment stays where it was (`stays`): this line, booked on another day, stands for it as it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    kept: bool,
    /// The AED per unit of the document's currency the payment this match records is worth (B063): the account's rate
    /// in its own foreign currency, or what the line brought in AED over the amount for a document in another currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rate: Option<Decimal>,
}

/// Where a recorded payment was before a bank line reconciled it.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct Moved {
    date: String,
    account: Option<String>,
    /// How it was paid, when the move into a cash float made it cash.
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<String>,
}

impl TxData {
    /// A statement line of `amount` and `text`, for tests.
    #[cfg(test)]
    pub(crate) fn of(amount: Decimal, text: &str) -> Self {
        Self { amount, description: text.into(), ..Default::default() }
    }

    fn status(&self) -> &'static str {
        if !self.links.is_empty() {
            "matched"
        } else if self.account.is_some() || !self.splits.is_empty() {
            "categorised"
        } else if self.ignored {
            "ignored"
        } else {
            "unmatched"
        }
    }

    /// What a categorised line posts against its bank account: each account with its amount in the line's currency
    /// (positive) and VAT treatment.
    fn parts(&self) -> Vec<(&str, Decimal, Option<&str>)> {
        match &self.account {
            Some(a) if self.splits.is_empty() => vec![(a.as_str(), self.amount.abs(), self.vat.as_deref())],
            _ => self.splits.iter().map(|s| (s.account.as_str(), s.amount, s.vat.as_deref())).collect(),
        }
    }

    /// Everything the bank tells us about the line, for matching.
    fn text(&self) -> String {
        [Some(self.description.as_str()), self.counterparty.as_deref(), self.reference.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Clone)]
struct Tx {
    id: Uuid,
    account_id: Uuid,
    import_id: Option<Uuid>,
    date: Date,
    data: TxData,
    /// From a bank's notification, before its statement brought the line (`feed_import`).
    provisional: bool,
    /// The version read: a write succeeds only if nobody wrote the line since.
    updated_at: time::OffsetDateTime,
}

impl Tx {
    /// AED per unit for the line's posting: the rate it was categorised at, else the account's.
    fn rate(&self, a: &AccountData) -> Decimal {
        self.data.rate.unwrap_or_else(|| a.rate())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub(crate) struct RuleData {
    /// Case-insensitive text the bank line must contain (empty: the `conditions` decide).
    contains: String,
    /// "in", "out" or "any".
    direction: String,
    /// More tests of the line (B079), all of them with `contains` or (`any`) one of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    conditions: Vec<Condition>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    any: bool,
    /// The bank accounts whose lines it applies to; empty: every one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    account_ids: Vec<Uuid>,
    /// Tried highest first; equal ones the more specific first (`specificity`), then the older.
    priority: i32,
    /// Categorise to this ledger account (with `vat` for an income account)…
    account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vat: Option<String>,
    /// …with these tracking dimension values (B115; a split names its own)…
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    dims: crate::dimensions::Dims,
    /// …or split the line across accounts (B079)…
    #[serde(skip_serializing_if = "Vec::is_empty")]
    splits: Vec<RuleSplit>,
    /// …or create an expense (money out only), the supplier's record (`supplier_id`) or a name.
    supplier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supplier_id: Option<Uuid>,
    category: Option<String>,
    treatment: Option<String>,
    /// Apply without asking.
    auto: bool,
    /// Saved with the VAT treatment of its income chosen (or left out: out of scope). Older rules booked it as exempt by
    /// default: what they still book so counts as not chosen.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    vat_chosen: bool,
}

/// What a rule tests (B079): text fields, or the amount without its sign.
const CONDITION_FIELDS: [&str; 5] = ["text", "description", "reference", "counterparty", "amount"];
const TEXT_OPS: [&str; 4] = ["contains", "equals", "starts_with", "ends_with"];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Condition {
    /// `CONDITION_FIELDS`: "text" is the description, counterparty and reference together.
    field: String,
    /// `TEXT_OPS` for text; "equals" or "between" for the amount.
    op: String,
    value: String,
    /// The upper bound of "between".
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
}

impl Condition {
    fn holds(&self, d: &TxData) -> bool {
        if self.field == "amount" {
            let (a, num) = (d.amount.abs(), |s: &str| s.parse::<Decimal>().ok());
            return match (self.op.as_str(), num(&self.value), self.to.as_deref().and_then(num)) {
                ("equals", Some(x), _) => a == x,
                ("between", Some(x), Some(y)) => x <= a && a <= y,
                _ => false,
            };
        }
        let hay = match self.field.as_str() {
            "description" => d.description.clone(),
            "reference" => d.reference.clone().unwrap_or_default(),
            "counterparty" => d.counterparty.clone().unwrap_or_default(),
            _ => d.text(),
        }
        .to_uppercase();
        let (hay, v) = (hay.trim(), self.value.trim().to_uppercase());
        match self.op.as_str() {
            "contains" => hay.contains(&v),
            "equals" => hay == v,
            "starts_with" => hay.starts_with(&v),
            "ends_with" => hay.ends_with(&v),
            _ => false,
        }
    }
}

/// One account of a rule's split (B079): a share of the line, a fixed amount, or (neither) what is left.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct RuleSplit {
    account: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    percent: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    amount: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vat: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    dims: crate::dimensions::Dims,
}

impl RuleData {
    pub(crate) fn matches(&self, d: &TxData, account: Uuid) -> bool {
        let direction_ok = match self.direction.as_str() {
            "in" => d.amount > Decimal::ZERO,
            "out" => d.amount < Decimal::ZERO,
            _ => true,
        };
        if !direction_ok || !(self.account_ids.is_empty() || self.account_ids.contains(&account)) {
            return false;
        }
        let text = (!self.contains.is_empty()).then(|| d.text().to_uppercase().contains(&self.contains.to_uppercase()));
        let tests: Vec<bool> = text.into_iter().chain(self.conditions.iter().map(|c| c.holds(d))).collect();
        !tests.is_empty() && if self.any { tests.iter().any(|x| *x) } else { tests.iter().all(|x| *x) }
    }

    /// How narrow it is: a rule with more tests wins over a broader one of the same priority.
    fn specificity(&self) -> usize {
        self.conditions.len()
            + usize::from(!self.contains.is_empty())
            + usize::from(!self.account_ids.is_empty())
            + usize::from(self.direction != "any")
    }

    fn makes_expense(&self) -> bool {
        self.account.is_none() && self.splits.is_empty()
    }

    /// Why it cannot book a line of `amount` it fits: a purchase is money out, and its splits must come to the line.
    fn unfit(&self, amount: Decimal) -> Option<&'static str> {
        if self.makes_expense() {
            return (amount >= Decimal::ZERO).then_some("expense_rules_are_money_out");
        }
        self.parts(amount).is_none().then_some("allocations_must_equal_amount")
    }

    /// The accounts it posts a line of `amount` to (B079): fixed amounts and shares (rounded) as they are, the rest to
    /// the split that names neither, or to the last when all are shares (they add up to 100). `None` for an expense
    /// rule, or when fixed amounts leave nothing for the rest.
    pub(crate) fn parts(&self, amount: Decimal) -> Option<Vec<Split>> {
        // Checked: a statement line may carry any amount.
        let total = amount.abs();
        if total.is_zero() {
            return None;
        }
        let vat = |v: &Option<String>| v.clone().filter(|v| self.vat_chosen || v != "exempt");
        if self.splits.is_empty() {
            let mut whole = one(self.account.as_deref()?, vat(&self.vat));
            (whole[0].amount, whole[0].dims) = (total, self.dims.clone());
            return Some(whole);
        }
        let mut out = Vec::with_capacity(self.splits.len());
        let mut rest = None;
        for (i, x) in self.splits.iter().enumerate() {
            let share = match (x.amount, x.percent) {
                (Some(a), _) => a,
                (None, Some(p)) => round2(total.checked_mul(p)? / Decimal::ONE_HUNDRED),
                (None, None) => {
                    rest = Some(i);
                    Decimal::ZERO
                }
            };
            out.push(Split {
                account: x.account.clone(),
                amount: share,
                vat: vat(&x.vat),
                dims: x.dims.clone(),
                ..Default::default()
            });
        }
        let rest = rest.unwrap_or(out.len() - 1);
        let others = out
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != rest)
            .try_fold(Decimal::ZERO, |s, (_, x)| s.checked_add(x.amount))?;
        out[rest].amount = total.checked_sub(others)?;
        out.iter().all(|x| x.amount > Decimal::ZERO).then_some(out)
    }
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

async fn load_accounts(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, AccountData)>> {
    let rows = sqlx::query("SELECT id, data FROM bank_accounts WHERE company_id = $1 ORDER BY created_at")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok((id, open_doc(&ctx.dek, "bank_accounts", id, r.get::<Vec<u8>, _>("data").as_slice())?))
        })
        .collect()
}

/// Bank and card accounts in AED with statement lines up to `to` that no signed reconciliation covers
/// (`reconciliation.rs`): their names.
pub(crate) async fn not_signed_off(st: &AppState, ctx: &CompanyCtx, to: Date) -> AppResult<Vec<String>> {
    let open: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT t.account_id FROM bank_transactions t WHERE t.company_id = $1 AND t.date <= $2 \
         AND t.voided_at IS NULL AND NOT EXISTS (SELECT 1 FROM bank_reconciliations r WHERE r.company_id = $1 \
         AND r.account_id = t.account_id AND r.status = 'locked' AND r.statement_date >= t.date)",
    )
    .bind(ctx.id)
    .bind(to)
    .fetch_all(&st.db)
    .await?;
    let reconciled =
        |a: &AccountData| !a.archived && a.currency == AED && matches!(a.kind.as_str(), "" | "bank" | "card");
    let accounts = load_accounts(st, ctx).await?.into_iter();
    Ok(accounts.filter(|(id, a)| open.contains(id) && reconciled(a)).map(|(_, a)| a.name).collect())
}

/// Archived accounts holding lines not reconciled dated on or before `to`: `(id, name, lines)`. They still block
/// closing (docs/LEDGER.md "Closing a period"), and only bringing the account back lets them be settled.
pub(crate) async fn archived_unmatched(
    st: &AppState,
    ctx: &CompanyCtx,
    to: Date,
) -> AppResult<Vec<(Uuid, String, usize)>> {
    let lines: HashMap<Uuid, i64> = sqlx::query_as(
        "SELECT account_id, count(*) FROM bank_transactions WHERE company_id = $1 AND status = 'unmatched' \
         AND date <= $2 AND voided_at IS NULL GROUP BY account_id",
    )
    .bind(ctx.id)
    .bind(to)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .collect();
    let accounts = load_accounts(st, ctx).await?;
    Ok(accounts
        .into_iter()
        .filter(|(_, a)| a.archived)
        .filter_map(|(id, a)| lines.get(&id).map(|n| (id, a.name, *n as usize)))
        .collect())
}

async fn load_account(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<AccountData> {
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM bank_accounts WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    open_doc(&ctx.dek, "bank_accounts", id, &data)
}

/// Hold the account through each settings change and line insertion. In particular, a currency
/// edit must see the first import, and saving its mapping must preserve all other settings.
async fn lock_account(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<AccountData> {
    let data: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM bank_accounts WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(db)
            .await?
            .ok_or_else(AppError::not_found)?;
    open_doc(&ctx.dek, "bank_accounts", id, &data)
}

async fn save_account(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid, a: &AccountData) -> AppResult<()> {
    sqlx::query("UPDATE bank_accounts SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "bank_accounts", id, a))
        .execute(db)
        .await?;
    Ok(())
}

fn check_destination(a: &AccountData, currency: &str) -> AppResult<()> {
    if a.archived {
        return Err(archived());
    }
    if a.currency != currency {
        return Err(AppError::conflict("account_changed", "The account currency changed. Check the amounts again."));
    }
    Ok(())
}

fn decode_tx(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Tx> {
    let id: Uuid = r.get("id");
    Ok(Tx {
        id,
        account_id: r.get("account_id"),
        import_id: r.get("import_id"),
        date: r.get("date"),
        data: open_doc(&ctx.dek, "bank_transactions", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        provisional: r.get("provisional"),
        updated_at: r.get("updated_at"),
    })
}

async fn load_txs(st: &AppState, ctx: &CompanyCtx, account: Option<Uuid>, status: Option<&str>) -> AppResult<Vec<Tx>> {
    load_txs_in(&st.db, ctx, account, status).await
}

/// `load_txs` as the caller's connection (or open transaction) sees them.
async fn load_txs_in(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    account: Option<Uuid>,
    status: Option<&str>,
) -> AppResult<Vec<Tx>> {
    let rows = sqlx::query(
        "SELECT id, account_id, import_id, date, data, provisional, updated_at FROM bank_transactions WHERE company_id = $1 \
         AND ($2::uuid IS NULL OR account_id = $2) AND ($3::text IS NULL OR status = $3) AND voided_at IS NULL \
         ORDER BY date DESC, created_at DESC",
    )
    .bind(ctx.id)
    .bind(account)
    .bind(status)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| decode_tx(ctx, r)).collect()
}

async fn load_tx(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Tx> {
    let r = sqlx::query(
        "SELECT id, account_id, import_id, date, data, provisional, updated_at FROM bank_transactions WHERE id = $1 \
         AND company_id = $2 AND voided_at IS NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_tx(ctx, &r)
}

/// What a bank line says, for answering a bank's question about it (contracts.rs, justification).
pub struct LineFacts {
    pub date: Date,
    /// Signed, in `currency`: money in is positive.
    pub amount: Decimal,
    pub currency: String,
    pub reference: Option<String>,
    pub description: String,
    pub counterparty: Option<String>,
    /// Invoices the line was matched to, with the payment each match recorded.
    pub invoices: Vec<(Uuid, Option<Uuid>)>,
}

pub async fn line_facts(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<LineFacts> {
    let t = load_tx(st, ctx, id).await?;
    let account = load_account(st, ctx, t.account_id).await?;
    Ok(LineFacts {
        date: t.date,
        amount: t.data.amount,
        currency: account.currency,
        reference: t.data.reference,
        description: t.data.description,
        counterparty: t.data.counterparty,
        invoices: t.data.links.iter().filter(|l| l.kind == "invoice").map(|l| (l.id, l.payment_id)).collect(),
    })
}

/// Writes the line if it is still in the status (`from`) and version it was read in (a line undone and matched
/// again meanwhile has the same status but a newer version): whoever reconciled it in the meantime (another tab,
/// automation, the assistant) wins and this gets a 409.
async fn save_line(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, t: &mut Tx, from: &str) -> AppResult<()> {
    reconciliation::ensure_open_in(db, ctx, t.account_id, t.date).await?;
    write_line(db, ctx, t, from).await
}

/// `save_line` of a line whose signed-off statement stays as it was signed (`counterpart_stays`).
async fn write_line(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, t: &mut Tx, from: &str) -> AppResult<()> {
    crate::revisions::track(db, ctx, "bank_transactions", t.id, &t.data).await?;
    let written: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "UPDATE bank_transactions SET data = $3, status = $4, date = $7, updated_at = clock_timestamp() \
         WHERE id = $1 AND company_id = $2 AND status = $5 AND updated_at = $6 RETURNING updated_at",
    )
    .bind(t.id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "bank_transactions", t.id, &t.data))
    .bind(t.data.status())
    .bind(from)
    .bind(t.updated_at)
    .bind(t.date)
    .fetch_optional(db)
    .await?;
    t.updated_at = written.ok_or_else(|| {
        AppError::conflict("already_reconciled", "This line was just reconciled elsewhere; reload it")
    })?;
    Ok(())
}

/// Moves a line that is no longer reconciled to the day the bank booked it (`TxData::booked_on`), in the transaction
/// that saves it; it stays, still knowing that day, while either day is in a closed period.
async fn to_booked_day(db: &mut sqlx::PgConnection, st: &AppState, ctx: &CompanyCtx, t: &mut Tx) -> AppResult<()> {
    let Some(on) = t.data.booked_on.as_deref().and_then(v::parse_date) else { return Ok(()) };
    let open = async {
        crate::filings::ensure_books_open(&st.db, ctx.id, [t.date, on]).await?;
        reconciliation::ensure_open_in(db, ctx, t.account_id, t.date.min(on)).await
    }
    .await;
    match open {
        Err(AppError::Api { code: "period_locked" | "reconciliation_locked", .. }) => return Ok(()),
        open => open?,
    }
    (t.date, t.data.booked_on) = (on, None);
    Ok(())
}

async fn load_rules(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, RuleData)>> {
    let rows = sqlx::query("SELECT id, data FROM bank_rules WHERE company_id = $1 ORDER BY created_at")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok((id, open_doc(&ctx.dek, "bank_rules", id, r.get::<Vec<u8>, _>("data").as_slice())?))
        })
        .collect()
}

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "bank_accounts.data",
        aad: "bank_accounts",
        select: "SELECT id, data FROM bank_accounts WHERE company_id = $1",
        update: "UPDATE bank_accounts SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "bank_imports.data",
        aad: "bank_imports",
        select: "SELECT id, data FROM bank_imports WHERE company_id = $1",
        update: "UPDATE bank_imports SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "bank_transactions.data",
        aad: "bank_transactions",
        select: "SELECT id, data FROM bank_transactions WHERE company_id = $1",
        update: "UPDATE bank_transactions SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "bank_rules.data",
        aad: "bank_rules",
        select: "SELECT id, data FROM bank_rules WHERE company_id = $1",
        update: "UPDATE bank_rules SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "bank_reconciliations.data",
        aad: "bank_reconciliations",
        select: "SELECT id, data FROM bank_reconciliations WHERE company_id = $1",
        update: "UPDATE bank_reconciliations SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Ledger accounts
// ---------------------------------------------------------------------------

/// A ledger code of the bank module: a bank account (asset, 1010–1099), a cash float (asset, 1001–1009, B080) or a
/// credit card (liability, 2020–2049: what the card company is owed).
pub(crate) fn bank_code_ok(code: &str) -> bool {
    code.len() == 4
        && code.bytes().all(|b| b.is_ascii_digit())
        && (("1001".."1100").contains(&code) || ("2020".."2050").contains(&code))
}

/// A code of the bank module that is no account of the company's own: an own account made on a code of the range
/// (before cash floats took 1001-1009, say) stays an ordinary ledger account, which lines and rules may book to. The
/// module never gives a bank account a code an own account has, nor the chart an own account a bank account's.
pub(crate) fn module_code(code: &str, custom: &[ledger::CustomAccount]) -> bool {
    bank_code_ok(code) && !custom.iter().any(|a| a.code == code)
}

/// A cash float's code (B080): its money is cash, never a bank's.
pub(crate) fn cash_code(code: &str) -> bool {
    code.len() == 4 && ("1001".."1010").contains(&code)
}

/// 1000 cash or a cash float: money paid into or out of it is cash, whatever the payment says it was made by.
pub(crate) fn cash_account(code: &str) -> bool {
    code == acct::CASH || cash_code(code)
}

/// A code belongs to its account for the life of its records (Cabinet Decision 74/2023, Arts. 2–3).
/// A zero balance is not an unused code. Include journals still awaiting a decision as well.
async fn used_bank_codes(st: &AppState, ctx: &CompanyCtx, allocating: bool) -> AppResult<HashSet<String>> {
    let src = Box::pin(ledger::sources(st, ctx)).await?;
    let mut used = HashSet::new();
    for basis in [ledger::Basis::Accrual, ledger::Basis::Cash] {
        for p in ledger::derive(&src, basis) {
            for l in p.lines {
                if bank_code_ok(&l.account) {
                    used.insert(l.account);
                }
            }
        }
    }
    // Payments entered without an account already belong to the built-in Bank account. The
    // first bank can name it, unless its code was explicitly assigned or used in a journal.
    if allocating && used.contains(acct::BANK) && !code_in_use(st, ctx, acct::BANK).await? {
        used.remove(acct::BANK);
    }
    for j in ledger::all_journals(&st.db, ctx).await? {
        used.extend(j.data.lines.into_iter().map(|l| l.account).filter(|c| bank_code_ok(c)));
    }
    Ok(used)
}

/// Skip archived accounts, custom ledger codes and history left by accounts deleted in older versions.
fn next_code(
    kind: &str,
    accounts: &[(Uuid, AccountData)],
    custom: &[ledger::CustomAccount],
    used: &HashSet<String>,
) -> Option<String> {
    let range = match kind {
        "card" => 2020..2050,
        "cash" => 1001..1010,
        // 1010 is where payments without an account go (`acct::BANK`): a provider's balance never shares it.
        "clearing" => 1011..1100,
        _ => 1010..1100,
    };
    range.map(|n| n.to_string()).find(|c| {
        !used.contains(c) && !accounts.iter().any(|(_, a)| a.ledger_code == *c) && !custom.iter().any(|x| x.code == *c)
    })
}

/// Payment providers' clearing accounts made before clearing accounts started at 1011, on 1010 where payments recorded
/// without an account post too: their balance, and the provider comparison, mix bank receipts in. A data check of the
/// close checklist names them (`closing::checks`); a new clearing account (1011 on) and archiving the old one ends it.
pub(crate) async fn clearing_on_bank_code(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<String>> {
    Ok(load_accounts(st, ctx)
        .await?
        .into_iter()
        .filter(|(_, a)| a.clearing() && !a.archived && a.ledger_code == acct::BANK)
        .map(|(_, a)| a.name)
        .collect())
}

/// The ledger codes of the accounts money can be received into (`invoices::deposit_accounts`): bank and clearing
/// accounts, not credit cards or archived ones.
pub(crate) async fn deposit_codes(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(String, String)>> {
    Ok(load_accounts(st, ctx)
        .await?
        .into_iter()
        .filter(|(_, a)| !a.card() && !a.archived)
        .map(|(_, a)| (a.ledger_code, a.name))
        .collect())
}

/// A foreign-currency account of the bank module (a bank, card or clearing account) for a revaluation run (B063).
pub(crate) struct FxAccount {
    pub code: String,
    pub currency: String,
    /// Its balance at the end of a day: the opening balance from the opening date plus its lines since, each in its
    /// currency and in AED as posted. Legacy runs used the account rate even for matched documents.
    since: Option<Date>,
    opening: (Decimal, Decimal),
    lines: Vec<FxMovement>,
}

struct FxMovement {
    day: Date,
    /// It counts before this day only: from then on the bank line it was matched to, or the transfer's own line, does.
    until: Option<Date>,
    amount: Decimal,
    at_account_rate: Decimal,
    posted: Decimal,
    legacy_posted: Decimal,
    /// Direct movements reach the bank before statement matching.
    direct: Option<Direct>,
}

#[derive(Clone, Copy)]
enum Direct {
    Receipt,
    Bill,
    /// A cheque of the register marked cleared by hand.
    Cheque,
    /// Money the books have on the account from elsewhere: moved there by the line of another own account, its own line
    /// still to come, or a payment of a document in another currency, a purchase paid at once, a payment recorded
    /// without an account.
    Moved,
}

impl FxAccount {
    #[cfg(test)]
    pub fn of(code: &str, currency: &str, opening: (Decimal, Decimal), lines: Vec<(Date, Decimal, Decimal)>) -> Self {
        let lines = lines
            .into_iter()
            .map(|(day, amount, posted)| FxMovement {
                day,
                until: None,
                amount,
                at_account_rate: posted,
                posted,
                legacy_posted: posted,
                direct: None,
            })
            .collect();
        Self { code: code.into(), currency: currency.into(), since: None, opening, lines }
    }

    pub fn at(&self, day: Date, rules: Option<&crate::fx::RunData>) -> (Decimal, Decimal) {
        let complete_bank = rules.is_none_or(|r| r.complete_bank);
        let posted_bank = rules.is_none_or(|r| r.posted_bank);
        if self.since.is_some_and(|s| s > day) {
            return (Decimal::ZERO, Decimal::ZERO);
        }
        let moved = self.lines.iter().filter(|m| {
            (match m.direct {
                None => true,
                Some(Direct::Receipt) => complete_bank,
                Some(Direct::Bill) => rules.is_none_or(|r| r.bill_bank),
                Some(Direct::Cheque) => rules.is_none_or(|r| r.cheques),
                Some(Direct::Moved) => rules.is_none_or(|r| r.moved),
            }) && m.day <= day
                && m.until.is_none_or(|until| day < until)
                && self.since.is_none_or(|s| m.day >= s)
        });
        moved.fold(self.opening, |(fcy, aed), m| {
            (
                fcy + m.amount,
                aed + if complete_bank {
                    m.posted
                } else if posted_bank {
                    m.legacy_posted
                } else {
                    m.at_account_rate
                },
            )
        })
    }

    /// What a revaluation run adds to it in AED (`ledger::revaluation_postings`).
    fn restated(&self, run: &crate::fx::Run) -> Decimal {
        let Some(rate) = run.data.rates.get(&self.currency) else { return Decimal::ZERO };
        let (fcy, aed) = self.at(run.date, Some(&run.data));
        round2(fcy * rate) - aed
    }

    /// In its currency.
    pub fn balance(&self, day: Date) -> Decimal {
        self.at(day, None).0
    }

    /// Of `balance(day)`, what a line after `day` tells (`FxMovement::until`), and what one of its `lines` still to
    /// reconcile most likely is, as for an account in AED (`told_later`).
    fn told_later(&self, lines: &[&Tx], day: Date) -> Decimal {
        let since = |m: &&FxMovement| m.day <= day && self.since.is_none_or(|s| m.day >= s);
        let (later, mut open): (Vec<_>, Vec<_>) =
            self.lines.iter().filter(since).partition(|m| m.until.is_some_and(|until| day < until));
        let mut told: Decimal = later.iter().map(|m| m.amount).sum();
        open.retain(|m| m.direct.is_some());
        for t in lines.iter().filter(|t| !t.data.manual && t.data.status() == "unmatched") {
            let near =
                |m: &FxMovement| round2(m.amount) == t.data.amount && (1..=10).contains(&(t.date - m.day).whole_days());
            if let Some(i) = (0..open.len()).filter(|i| near(open[*i])).max_by_key(|i| open[*i].day) {
                told += open.swap_remove(i).amount;
            }
        }
        told
    }

    /// What moved on it by `day` beside its opening balance, in AED as posted.
    fn moved(&self, day: Date) -> Decimal {
        if self.since.is_some_and(|s| s > day) { Decimal::ZERO } else { self.at(day, None).1 - self.opening.1 }
    }
}

/// A matched document posts its own bank leg. Sum those legs and the separate bank difference,
/// which alone uses the account rate. An interrupted match can still have no payment id.
fn matched_aed(t: &Tx, a: &AccountData, amounts: &ledger::BankAmounts, legacy: bool) -> Option<Decimal> {
    let documents: Decimal = t
        .data
        .links
        .iter()
        .map(|l| match l.kind.as_str() {
            "expense" if legacy && l.payment_id.is_none() && amounts.legacy_credits.contains_key(&l.id) => {
                amounts.legacy_credits.get(&l.id).copied()
            }
            "payment" | "invoice" | "expense" => amounts.payments.get(&(l.id, l.payment_id)).copied(),
            "cheque" => amounts.cheques.get(&t.id).copied(),
            _ => None,
        })
        .sum::<Option<Decimal>>()?;
    Some(documents + t.data.difference.as_ref().map_or(Decimal::ZERO, |d| round2(d.amount * t.rate(a))))
}

pub(crate) async fn fx_accounts(
    st: &AppState,
    ctx: &CompanyCtx,
    src: Option<&ledger::Sources>,
) -> AppResult<Vec<FxAccount>> {
    fx_accounts_of(st, ctx, load_accounts(st, ctx).await?, src).await
}

/// `409 period_locked` when opening or editing an account (`old`: none, `new`) would move a revaluation in closed books or
/// a filed period: a run restates what the account holds, its opening balance and day included, each time the books are
/// read.
async fn ensure_runs_kept(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    old: Option<&AccountData>,
    new: &AccountData,
) -> AppResult<()> {
    if old.into_iter().chain([new]).all(|a| a.currency == AED) {
        return Ok(());
    }
    let runs = crate::fx::runs(st, ctx).await?;
    if runs.is_empty() {
        return Ok(());
    }
    let src = Box::pin(ledger::sources(st, ctx)).await?;
    let mut effects = Vec::new();
    for a in [old, Some(new)] {
        let held = fx_accounts_of(st, ctx, a.map(|a| (id, a.clone())).into_iter().collect(), Some(&src)).await?;
        effects.push(runs.iter().map(|r| held.first().map_or(Decimal::ZERO, |f| f.restated(r))).collect::<Vec<_>>());
    }
    let moved = runs.iter().enumerate().filter(|(i, _)| effects[0][*i] != effects[1][*i]);
    let days: Vec<Date> = moved.flat_map(|(_, r)| [Some(r.date), r.date.next_day()]).flatten().collect();
    crate::filings::ensure_books_open(&st.db, ctx.id, days).await
}

/// A line moving money to or from another own account whose own line is not entered yet, or sending it some days before
/// that line (the books hold it there from the sender's day, `build_postings`), signed as it moves that account:
/// in the line's currency and in AED as posted.
struct Transfer {
    day: Date,
    currency: String,
    amount: Decimal,
    aed: Decimal,
    to_rate: Option<Decimal>,
    /// The day that account's own line is dated, later than the sender's.
    until: Option<Date>,
}

/// Those transfers, each with the ledger code of the account still without its line, or without it until a later day.
async fn one_sided_transfers(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(String, Transfer)>> {
    let accounts: HashMap<Uuid, AccountData> = load_accounts(st, ctx).await?.into_iter().collect();
    Ok(one_sided(&accounts, &load_txs(st, ctx, None, Some("categorised")).await?))
}

fn one_sided(accounts: &HashMap<Uuid, AccountData>, txs: &[Tx]) -> Vec<(String, Transfer)> {
    let pairs = transfer_pairs(accounts, txs);
    let codes: HashSet<&str> = accounts.values().map(|a| a.ledger_code.as_str()).collect();
    txs.iter()
        .filter_map(|t| {
            let until = pairs.get(&t.id).map(|own| own.date);
            if until.is_some_and(|day| t.data.amount > Decimal::ZERO || day <= t.date) {
                return None;
            }
            let code = t.data.account.as_deref().filter(|c| codes.contains(c))?;
            let from = accounts.get(&t.account_id)?;
            let transfer = Transfer {
                day: t.date,
                currency: from.currency.clone(),
                amount: -t.data.amount,
                aed: -round2(t.data.amount * t.rate(from)),
                to_rate: t.data.to_rate,
                until,
            };
            Some((code.to_string(), transfer))
        })
        .collect()
}

async fn fx_accounts_of(
    st: &AppState,
    ctx: &CompanyCtx,
    accounts: Vec<(Uuid, AccountData)>,
    src: Option<&ledger::Sources>,
) -> AppResult<Vec<FxAccount>> {
    let mut out = Vec::new();
    let mut amounts = None;
    let mut transfers: Option<Vec<(String, Transfer)>> = None;
    for (id, a) in accounts.into_iter().filter(|(_, a)| a.currency != AED) {
        if let Some(s) = src {
            amounts.get_or_insert_with(|| s.bank_amounts());
            if transfers.is_none() {
                transfers = Some(one_sided_transfers(st, ctx).await?);
            }
        }
        let values = amounts.as_ref();
        let mut matched: HashMap<Uuid, Date> = HashMap::new();
        let mut kept: HashSet<Uuid> = HashSet::new();
        let mut lines: Vec<_> = load_txs(st, ctx, Some(id), None)
            .await?
            .into_iter()
            .filter(|t| matches!(t.data.status(), "matched" | "categorised"))
            .map(|t| {
                // A link without a payment id paid an imported bill before bills had payments (its payment has the
                // bill's id, `ExpenseData::upgrade`), or its match was interrupted (its payment names the line).
                matched.insert(t.id, t.date);
                matched.extend(t.data.links.iter().map(|l| (l.payment_id.unwrap_or(l.id), t.date)));
                kept.extend(t.data.links.iter().filter(|l| l.kept).filter_map(|l| l.payment_id));
                let at_account_rate = round2(t.data.amount * t.rate(&a));
                let posted = |legacy| {
                    values
                        .filter(|_| !t.data.links.is_empty())
                        .and_then(|v| matched_aed(&t, &a, v, legacy))
                        .unwrap_or(at_account_rate)
                };
                FxMovement {
                    day: t.date,
                    until: None,
                    amount: t.data.amount,
                    at_account_rate,
                    posted: posted(false),
                    legacy_posted: posted(true),
                    direct: None,
                }
            })
            .collect();
        // A matched receipt or bill payment contributes through its bank line exactly once.
        if let Some(v) = values {
            let direct = |direct, (day, until), amount, posted| FxMovement {
                day,
                until,
                amount,
                posted,
                direct: Some(direct),
                at_account_rate: Decimal::ZERO,
                legacy_posted: Decimal::ZERO,
            };
            for (kind, amounts) in [
                (Direct::Receipt, &v.receipts),
                (Direct::Bill, &v.bill_payments),
                (Direct::Cheque, &v.by_hand),
                (Direct::Moved, &v.moved),
            ] {
                let Some(payments) = amounts.get(&a.ledger_code) else { continue };
                for &(pid, by, ref currency, day, amount, posted) in payments {
                    // A purchase paid at once keeps its own day in the books when a later line is matched to it, so it
                    // counts up to that line, as does a payment that `stays`. The match dates every other payment.
                    let line = matched.get(&pid).or_else(|| matched.get(&by?)).copied();
                    let own_day = matches!(kind, Direct::Moved) || kept.contains(&pid);
                    if line.is_some_and(|line| !own_day || line <= day) {
                        continue;
                    }
                    let day = (day, line);
                    lines.push(if currency == &a.currency {
                        direct(kind, day, amount, posted)
                    } else {
                        // shortcut: at the rate the account was opened with, as the payment keeps none in its currency;
                        // keep one on the payment when accounts with a changed rate take documents in others.
                        direct(Direct::Moved, day, posted / a.first_rate(), posted)
                    });
                }
            }
            for (_, t) in transfers.iter().flatten().filter(|(code, _)| *code == a.ledger_code) {
                let native = (t.currency == a.currency).then_some(t.amount);
                let amount = native.unwrap_or_else(|| t.aed / t.to_rate.unwrap_or_else(|| a.first_rate()));
                lines.push(direct(Direct::Moved, (t.day, t.until), amount, t.aed));
            }
        }
        let opening = (a.opening_balance, a.opening_aed());
        out.push(FxAccount {
            since: a.opening_date.as_deref().and_then(v::parse_date),
            opening,
            lines,
            code: a.ledger_code,
            currency: a.currency,
        });
    }
    Ok(out)
}

/// The company's payment-provider clearing accounts (B062): `(provider, switch date, ledger code)`.
pub struct Clearing(Vec<(String, Date, String)>);

impl Clearing {
    #[cfg(test)]
    pub fn of(accounts: &[(&str, &str, &str)]) -> Self {
        Self(
            accounts
                .iter()
                .map(|(p, since, code)| (p.to_string(), v::parse_date(since).unwrap(), code.to_string()))
                .collect(),
        )
    }

    pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        Ok(Self(
            load_accounts(st, ctx)
                .await?
                .into_iter()
                .filter(|(_, a)| a.clearing() && !a.archived)
                .filter_map(|(_, a)| {
                    Some((a.provider?, a.opening_date.as_deref().and_then(v::parse_date)?, a.ledger_code))
                })
                .collect(),
        ))
    }

    /// The clearing account a receipt or refund of `provider` on `date` is booked to: the provider's, from its switch
    /// date (its opening date); `None` before it, or without one (1010, as before).
    pub fn code(&self, provider: &str, date: &str) -> Option<String> {
        let day = v::parse_date(date)?;
        self.0.iter().find(|(p, since, _)| p == provider && day >= *since).map(|(.., code)| code.clone())
    }
}

/// Whether a payment of an invoice, credit note or bill was recorded into ledger account `code` (or deposited there).
async fn code_in_use(st: &AppState, ctx: &CompanyCtx, code: &str) -> AppResult<bool> {
    let ours = |c: &Option<String>| c.as_deref() == Some(code);
    let invoices = invoices::load_all(st, ctx).await?.into_iter().any(|s| {
        s.doc.payments.iter().any(|p| ours(&p.account) || p.deposit.as_ref().is_some_and(|d| d.account == code))
            || s.doc.online_refunds.iter().any(|r| ours(&r.account))
    });
    Ok(invoices
        || expenses::load_range(st, ctx, None, None).await?.iter().any(|e| {
            ours(&e.data.paid_account)
                || e.data
                    .paid()
                    .iter()
                    .any(|p| ours(&p.account) || p.cleared.as_ref().is_some_and(|d| d.account == code))
        }))
}

/// The clearing account of `provider` (B062): its id, currency and switch date.
pub(crate) async fn clearing_account(
    st: &AppState,
    ctx: &CompanyCtx,
    provider: &str,
) -> AppResult<Option<(Uuid, String, Date)>> {
    Ok(load_accounts(st, ctx).await?.into_iter().find_map(|(id, a)| {
        let since = a.opening_date.as_deref().and_then(v::parse_date)?;
        (a.clearing() && !a.archived && a.provider.as_deref() == Some(provider)).then_some((id, a.currency, since))
    }))
}

/// Stripe's disputes on the clearing account's statement. A chargeback takes a card payment back: the receipt it
/// reverses (a Stripe payment on an invoice under the dispute's payment intent, in the account's currency) is owed
/// again, so the line records a negative payment on that invoice on its day (Dr 1100 / Cr clearing), and a dispute
/// won pays it again (`match_chargeback`). Without such a receipt (a charge before the switch date, another currency)
/// the money goes to 7900 as before. Neither is a sales credit note: the supply and its VAT stand. A generic Stripe
/// adjustment stays for human review.
pub(crate) async fn book_disputes(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<usize> {
    let a = load_account(st, ctx, id).await?;
    let mut n = 0;
    let mut lines = load_txs(st, ctx, Some(id), Some("unmatched")).await?;
    // Oldest first, a day's chargebacks before its disputes won: each recovery pays back what an earlier one took.
    lines.sort_by_key(|t| (t.date, t.data.amount));
    for mut t in lines {
        if !dispute_line(&t.data) {
            continue;
        }
        let done = match match_chargeback(st, ctx, &mut t, &a).await {
            Ok(true) => Ok(()),
            Ok(false) => {
                categorise_tx(st, ctx, &mut t, one(acct::OTHER_EXPENSES, None), None, None, None, None, false).await
            }
            Err(e) => Err(e),
        };
        match done {
            Ok(()) => n += 1,
            Err(e) => tracing::warn!("bank: Stripe dispute line {} left for review: {e:?}", t.id),
        }
    }
    Ok(n)
}

/// A line of Stripe's disputes (a chargeback or a dispute won, `payments::balance_lines`): it moves a charge's receipt
/// (`match_chargeback`), it is never that receipt.
fn dispute_line(d: &TxData) -> bool {
    d.description == "Stripe dispute" && d.counterparty.as_deref() == Some("Stripe")
}

/// A dispute line `t` of a clearing account against the invoice whose Stripe receipt it takes back (money out) or pays
/// again (money in, a dispute won): recorded as the line's own payment on the invoice (`invoice` link, undone with
/// the line), never more than the charge paid nor, won back, more than chargebacks took. `false`: no such receipt.
async fn match_chargeback(st: &AppState, ctx: &CompanyCtx, t: &mut Tx, a: &AccountData) -> AppResult<bool> {
    let Some(intent) = t.data.reference.clone().filter(|r| r.starts_with("pi_")) else { return Ok(false) };
    let receipt = |p: &invoices::Payment| {
        p.provider.as_deref() == Some("stripe")
            && p.reference.as_deref() == Some(intent.as_str())
            && p.amount > Decimal::ZERO
    };
    let Some(found) = invoices::load_all(st, ctx).await?.into_iter().find(|s| {
        s.issued() && s.kind == "invoice" && s.doc.input.currency == a.currency && s.doc.payments.iter().any(receipt)
    }) else {
        return Ok(false);
    };
    reconcilable(st, ctx, t).await?;
    let lease = lock_line(st, t.id).await?;
    let done = async {
        let mut tx = ctx.begin(&st.db).await?;
        let mut s = invoices::load_in(&mut tx, ctx, found.id).await?;
        let (paid, holds) = charge_holds(&s.doc.payments, &intent);
        let amount = t.data.amount;
        if holds + amount < Decimal::ZERO || holds + amount > paid || amount > s.doc.totals().due {
            return Err(AppError::field("links", "amount_exceeds_due"));
        }
        crate::filings::ensure_books_open(&st.db, ctx.id, [t.date]).await?;
        let method = s.doc.payments.iter().find(|p| receipt(p)).map(|p| p.method.clone()).unwrap_or_default();
        let pid = Uuid::now_v7();
        s.doc.payments.push(invoices::Payment {
            id: pid,
            date: t.date.to_string(),
            amount,
            method,
            reference: Some(payment_reference(t)),
            account: Some(a.ledger_code.clone()),
            rate: (a.currency != AED).then(|| a.rate()),
            // A chargeback after full payment keeps the settlement as it was posted (as a returned cheque does).
            reverse_settlement: amount < Decimal::ZERO,
            ..Default::default()
        });
        if !s.doc.bad_debts().consistent {
            return Err(AppError::field("date", "before_write_off"));
        }
        // An overpayment refunded from it is money given back: the invoice's totals do not see it, so a chargeback
        // into it would show the invoice paid while the customer owes; left for review.
        crate::payments::ensure_refunds_covered(&s)?;
        invoices::save_in(&mut tx, ctx, &mut [&mut s]).await?;
        let label = s.number.clone().unwrap_or_default();
        t.data.links = vec![Link {
            kind: "invoice".into(),
            id: s.id,
            payment_id: Some(pid),
            amount: amount.abs(),
            label,
            rate: (a.currency != AED).then(|| a.rate()),
            ..Default::default()
        }];
        save_line(&mut tx, ctx, t, "unmatched").await?;
        let details = json!({ "transaction_id": t.id, "links": 1, "by": "dispute" });
        ctx.audit_tx(&mut tx, "bank.matched", details).await?;
        if amount > Decimal::ZERO {
            invoices::queue_payments(st, &mut tx, ctx, &s, &[pid], false).await?;
        }
        tx.commit().await?;
        invoices::touch_portals(st, ctx, &[&mut s]).await;
        Ok(true)
    }
    .await;
    lease.release().await;
    done
}

/// `payments` without `removed`, a Stripe dispute's line (`match_chargeback`): what its charge holds stays between nothing
/// and its receipt, so a chargeback is not undone under the dispute won after it (the invoice would be paid twice).
pub(crate) fn dispute_order(payments: &[invoices::Payment], removed: &invoices::Payment) -> AppResult<()> {
    let intent = removed.reference.as_deref().and_then(|r| r.split_once(" · ")).map(|(i, _)| i);
    if let Some(intent) = intent.filter(|i| i.starts_with("pi_")) {
        let (paid, holds) = charge_holds(payments, intent);
        if holds < Decimal::ZERO || holds > paid {
            return Err(AppError::conflict(
                "dispute_order",
                "A later line of this card payment's dispute depends on this one: reset that line first",
            ));
        }
    }
    Ok(())
}

/// What a Stripe charge (payment intent `intent`) holds on an invoice's `payments`: `(paid, holds)`, its receipt, and
/// that less chargebacks plus disputes won (each a payment a line of this intent recorded, `payment_reference`).
fn charge_holds(payments: &[invoices::Payment], intent: &str) -> (Decimal, Decimal) {
    let receipt = |p: &invoices::Payment| {
        p.provider.as_deref() == Some("stripe") && p.reference.as_deref() == Some(intent) && p.amount > Decimal::ZERO
    };
    let dispute =
        |p: &invoices::Payment| p.reference.as_deref().is_some_and(|r| r.starts_with(&format!("{intent} · ")));
    let paid = payments.iter().filter(|p| receipt(p)).map(|p| p.amount).sum();
    (paid, payments.iter().filter(|p| receipt(p) || dispute(p)).map(|p| p.amount).sum())
}

/// Books the provider fees on a clearing account's statement (including refunds, not
/// reconciled yet) as purchases from `supplier` paid from the account (B062): bank charges, taxed as the account says
/// (`fee_vat`): reverse charge for a provider abroad that holds the company's TRN (boxes 3 and 10), else 5% recovered
/// only with the provider's tax invoice. `supplier` is its name and country. Returns how many it booked.
pub(crate) async fn book_fees(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    batch: Option<Uuid>,
    (supplier, country): (&str, &str),
) -> AppResult<usize> {
    let a = load_account(st, ctx, id).await?;
    let treatment = a.fee_vat.clone().unwrap_or_else(|| "standard".into());
    let mut n = 0;
    for mut t in load_txs(st, ctx, Some(id), Some("unmatched")).await? {
        let fee = match batch {
            Some(import) => t.import_id == Some(import) && t.data.description == "Provider fee",
            None => t.data.counterparty.as_deref() == Some("Stripe") && t.data.description.starts_with("Stripe fee "),
        };
        if t.data.amount.is_zero() || !fee {
            continue;
        }
        let mut draft = expense_draft(&t, &a, supplier, "bank_charges", &treatment);
        if t.data.amount > Decimal::ZERO {
            draft.credit_note = true;
            (draft.net_amount, draft.vat_amount) = split_vat(t.data.amount, &treatment, &a.currency);
        }
        if treatment == "standard" && !a.fee_tax_invoice {
            draft.recoverable_percent = Decimal::ZERO; // Decree-Law Art. 55(1)(a): no tax invoice, no recovery
        }
        draft.supplier_country = country.into();
        match expense_for_line(st, ctx, &mut t, draft, Some("rule"), false).await {
            Ok((_, created)) => n += usize::from(created),
            Err(e) => tracing::warn!("bank: fee line {} of a clearing account not booked: {e:?}", t.id),
        }
    }
    Ok(n)
}

/// The cash floats purchases can be paid from (B080): `(ledger code, name)`, not archived.
pub(crate) async fn cash_floats(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(String, String)>> {
    Ok(load_accounts(st, ctx)
        .await?
        .into_iter()
        .filter(|(_, a)| a.cash() && !a.archived)
        .map(|(_, a)| (a.ledger_code, a.name))
        .collect())
}

/// Each bank-module account's ledger code, by its id (`facilities.rs`).
pub(crate) async fn account_codes(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, String>> {
    Ok(load_accounts(st, ctx).await?.into_iter().map(|(id, a)| (id, a.ledger_code)).collect())
}

/// Ledger codes and names of the company's bank accounts (they extend the chart, `ledger::Chart::load`).
pub(crate) async fn ledger_codes(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(String, String)>> {
    Ok(load_accounts(st, ctx).await?.into_iter().map(|(_, a)| (a.ledger_code, a.name)).collect())
}

/// Accounts a line can be categorised to: the standard chart plus the company's own accounts (the
/// generic bank account replaced by the real ones).
fn ledger_accounts(accounts: &[(Uuid, AccountData)], custom: &[ledger::CustomAccount]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> =
        ledger::chart_of(custom).into_iter().filter(|a| a.code != acct::BANK).map(|a| (a.code, a.name)).collect();
    out.extend(accounts.iter().map(|(_, a)| (a.ledger_code.clone(), a.name.clone())));
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// Accounts API
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct AccountIn {
    name: String,
    /// "card", "clearing" or "bank" (default); fixed once the account exists.
    kind: Option<String>,
    /// A clearing account's provider (`clearing_provider_ok`), fixed once it exists, and its fees' VAT.
    provider: Option<String>,
    fee_vat: Option<String>,
    fee_tax_invoice: bool,
    bank: Option<String>,
    iban: Option<String>,
    bic: Option<String>,
    currency: Option<String>,
    opening_balance: Decimal,
    opening_date: Option<String>,
    exchange_rate: Option<Decimal>,
    /// A cash float's keeper.
    custodian: Option<String>,
}

fn apply_account(a: &mut AccountData, mut req: AccountIn) -> AppResult<()> {
    let mut e = Errors::default();
    if a.clearing() {
        // The provider stays what it was made for: its receipts already booked here are its.
        match (&a.provider, req.provider) {
            (Some(p), Some(q)) if *p != q => e.add("provider", "locked"),
            (None, Some(q)) if clearing_provider_ok(&q) => {
                // One spelling per plugin install, as payments name their provider (`payments::canonical_provider`).
                let install = q.strip_prefix("plugin:").and_then(|i| i.parse::<Uuid>().ok());
                a.provider = Some(install.map_or(q, |i| format!("plugin:{i}")));
            }
            (None, Some(_)) => e.add("provider", "invalid"),
            (None, None) => e.add("provider", "required"),
            _ => {}
        }
        let default = if a.provider.as_deref() == Some("stripe") { "reverse_charge" } else { "standard" };
        a.fee_vat = Some(req.fee_vat.unwrap_or_else(|| default.into()));
        if !a.fee_vat.as_deref().is_some_and(|v| FEE_VAT.contains(&v)) {
            e.add("fee_vat", "invalid");
        }
        a.fee_tax_invoice = req.fee_tax_invoice && a.fee_vat.as_deref() == Some("standard");
        // Receipts are booked here from its opening date (the switch date): earlier ones stay where they are.
        if req.opening_date.is_none() {
            e.add("opening_date", "required");
        }
    }
    a.name = req.name;
    a.custodian = req.custodian.map(|c| c.trim().to_string()).filter(|c| !c.is_empty() && a.cash());
    e.opt_text("custodian", &a.custodian, 100);
    if a.cash() {
        // A float's money is what its entries moved (`ledger_balances`): an opening balance goes in the opening journal.
        (req.opening_balance, req.iban, req.bic) = (Decimal::ZERO, None, None);
    }
    a.bank = req.bank;
    a.iban = req.iban.map(|i| v::compact_upper(&i)).filter(|i| !i.is_empty());
    a.bic = req.bic.map(|b| v::compact_upper(&b)).filter(|b| !b.is_empty());
    a.currency = req.currency.map(|c| c.to_ascii_uppercase()).unwrap_or_else(|| AED.into());
    a.opening_balance = req.opening_balance;
    a.opening_date = req.opening_date;
    a.exchange_rate = if a.currency == AED { None } else { req.exchange_rate };
    e.text("name", &a.name, 1, 100);
    e.opt_text("bank", &a.bank, 100);
    e.opt("iban", &a.iban, v::is_iban, "invalid_iban");
    e.opt("bic", &a.bic, crate::suppliers::is_bic, "invalid");
    // shortcut: floats in dirhams; one in another currency would need its ledger balance revalued (`fx_accounts`).
    if !v::is_currency(&a.currency) || (a.cash() && a.currency != AED) {
        e.add("currency", "invalid");
    }
    match a.exchange_rate {
        None if a.currency != AED => e.add("exchange_rate", "required"),
        Some(r) => e.decimal("exchange_rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
        None => {}
    }
    e.decimal(
        "opening_balance",
        a.opening_balance,
        Decimal::from(-1_000_000_000_000i64),
        Decimal::from(1_000_000_000_000i64),
        2,
    );
    if a.opening_date.as_deref().is_some_and(|d| v::parse_date(d).is_none()) {
        e.add("opening_date", "invalid_date");
    }
    e.finish()
}

/// The statement's closing balance. Lines arrive newest first, but one day's lines in no set order (a file may
/// list them either way): a day's closing balance is what its balances end on beyond what its lines start from
/// (balance less amount), counted as multisets so a balance the day returns to counts. A day that ends where it
/// began closes on the day before's, when it starts from it; otherwise (another statement, lines without a
/// balance between) the balance is unknown.
fn statement_balance(lines: &[&Tx]) -> Option<Decimal> {
    let with: Vec<&&Tx> = lines.iter().filter(|t| t.data.balance.is_some()).collect();
    let mut close = None;
    for day in with.chunk_by(|a, b| a.date == b.date).rev() {
        let mut starts: Vec<Decimal> = day.iter().filter_map(|t| t.data.balance.map(|b| b - t.data.amount)).collect();
        let ends = day.iter().filter_map(|t| t.data.balance).find(|b| match starts.iter().position(|s| s == b) {
            Some(i) => {
                starts.swap_remove(i);
                false
            }
            None => true,
        });
        // Nothing beyond: the day's starts are its balances, so the day before's close must be one of them.
        close = ends.or_else(|| close.filter(|c| day.iter().any(|t| t.data.balance == Some(*c))));
    }
    close
}

fn account_json(id: Uuid, a: &AccountData, lines: &[&Tx], books: Option<Decimal>) -> Value {
    let today = crate::filings::today();
    let statement = statement_balance(lines);
    let unmatched = lines.iter().filter(|t| t.data.status() == "unmatched").count();
    let kind = if a.kind.is_empty() { "bank" } else { a.kind.as_str() };
    json!({
        "id": id, "name": a.name, "kind": kind, "provider": a.provider, "fee_vat": a.fee_vat,
        "fee_tax_invoice": a.fee_tax_invoice, "bank": a.bank, "iban": a.iban,
        "bic": a.bic, "currency": a.currency, "ledger_code": a.ledger_code, "custodian": a.custodian,
        "opening_balance": a.opening_balance, "opening_date": a.opening_date, "exchange_rate": a.exchange_rate,
        "balance": books.unwrap_or_else(|| balance(a, lines, today)), "statement_balance": statement,
        "last_date": last_date(lines, today),
        "counts": { "unmatched": unmatched, "total": lines.len() },
        "has_mapping": a.csv.is_some(), "archived": a.archived,
    })
}

/// The day of the newest line up to `to` (lines come newest first).
fn last_date(lines: &[&Tx], to: Date) -> Option<String> {
    lines.iter().find(|t| t.date <= to).map(|t| t.date.to_string())
}

/// What cash floats hold at the end of `day`: everything paid from them, salaries and advances to employees too, whoever
/// asks. A count against less would post a shortage nobody has; a bank account's statement shows its salary payments the
/// same way (docs/SECURITY-MODEL.md "Payroll totals in the books").
async fn float_balances(
    st: &AppState,
    ctx: &CompanyCtx,
    codes: &[String],
    day: Date,
) -> AppResult<HashMap<String, Decimal>> {
    ledger_balances(st, &CompanyCtx { payroll_totals: true, ..ctx.clone() }, codes, day).await
}

/// The ledger balance (debit less credit, AED) of each of `codes` at the end of `day`, on the company's basis: what a
/// cash float holds (B080: purchases paid from it post to its code without a line), and what a reconciliation ties to
/// (B078).
// shortcut: derives the whole ledger; keep running totals per code if the bank page of a large company gets slow.
pub(crate) async fn ledger_balances(
    st: &AppState,
    ctx: &CompanyCtx,
    codes: &[String],
    day: Date,
) -> AppResult<HashMap<String, Decimal>> {
    if codes.is_empty() {
        return Ok(HashMap::new());
    }
    let basis = ledger::settings(st, ctx).await?.basis;
    Ok(code_balances(&ledger::postings(st, ctx, basis).await?, codes, day))
}

fn code_balances(postings: &[Posting], codes: &[String], day: Date) -> HashMap<String, Decimal> {
    let mut out: HashMap<String, Decimal> = codes.iter().map(|c| (c.clone(), Decimal::ZERO)).collect();
    for l in postings.iter().filter(|p| p.date <= day).flat_map(|p| &p.lines) {
        if let Some(b) = out.get_mut(&l.account) {
            *b += l.debit - l.credit;
        }
    }
    out
}

/// What the books moved on an account up to `to` on top of its opening balance, in AED: from its opening day on, without
/// the journals that brought the opening balance itself. An account opened with nothing holds all the books have on it. Of
/// one in another currency, not what only restates its dirhams: revaluation runs and journals of exchange differences that
/// take no money from, or give none to, another cash, bank or card account. With an unrealised difference (7310) another
/// `foreign` account beside it is restated too: money sent between two of them has a realised one (7300) or none.
fn moved_in_books(postings: &[Posting], a: &AccountData, foreign: &[FxAccount], to: Date) -> Decimal {
    let since = a.opening_date.as_deref().and_then(v::parse_date).filter(|_| !a.opening_balance.is_zero());
    let restates = |p: &Posting, x: Decimal| {
        let fx = |l: &PostLine| [acct::FX_DIFFERENCES, acct::FX_UNREALISED].contains(&l.account.as_str());
        let unrealised = p.lines.iter().any(|l| l.account == acct::FX_UNREALISED);
        let other_side = |l: &PostLine| {
            l.account != a.ledger_code
                && (bank_code_ok(&l.account) || ledger::in_hand(&l.account))
                && (l.debit - l.credit) * x < Decimal::ZERO
                && !(unrealised && foreign.iter().any(|f| f.code == l.account))
        };
        a.currency != AED
            && (p.source == "fx_revaluation"
                || p.source == "journal" && p.lines.iter().any(fx) && !p.lines.iter().any(other_side))
    };
    let entries: Vec<(&Posting, Decimal)> = postings
        .iter()
        .filter(|p| p.date <= to)
        .map(|p| (p, p.lines.iter().filter(|l| l.account == a.ledger_code).map(|l| l.debit - l.credit).sum()))
        .filter(|&(p, x): &(_, Decimal)| !x.is_zero() && !restates(p, x))
        .collect();
    let opened = openers(a, &entries, since);
    let moved = entries.iter().zip(opened).filter(|((p, _), opened)| !opened && since.is_none_or(|s| p.date >= s));
    moved.map(|((_, x), _)| x).sum()
}

/// Which of `entries` (each with its amount on the account's code, in AED) brought the account's opening balance into the
/// books: the journals called the opening balances, with their reversals, whatever their amount (a cheque the bank had not
/// paid yet makes the ledger's differ from the bank's); without any, the first journal that `opens` it.
fn openers(a: &AccountData, entries: &[(&Posting, Decimal)], since: Option<Date>) -> Vec<bool> {
    let called = |p: &Posting| {
        let undone = p.memo.strip_prefix("Reversal: ").map(|memo| Posting { memo: memo.into(), ..p.clone() });
        undone.as_ref().unwrap_or(p).opening_by_name()
    };
    let named: Vec<bool> =
        entries.iter().map(|(p, x)| !a.opening_balance.is_zero() && !x.is_zero() && called(p)).collect();
    if named.contains(&true) {
        return named;
    }
    let first = entries.iter().position(|(p, x)| opens(a, p, *x, since));
    (0..entries.len()).map(|i| Some(i) == first).collect()
}

/// Whether `p`, a journal not called so, is the one that brought the account's opening balance into the books (`x` on its
/// code, the same amount; in another currency within 1%, at another rate): dated the opening day, when it stands for the
/// balance the day began with, or before it. In the week after (the bank's closing balance of 31 December is entered in
/// books that begin on 1 January) one that opens several accounts of the balance sheet against equity: the bank alone
/// against equity is money the owner put in.
fn opens(a: &AccountData, p: &Posting, x: Decimal, since: Option<Date>) -> bool {
    let opening = a.opening_aed();
    let same = x == opening || a.currency != AED && (x - opening).abs() * Decimal::ONE_HUNDRED <= opening.abs();
    let sheet = || {
        use ledger::AccountType::{Asset, Equity, Liability};
        let kinds: Vec<_> = p.lines.iter().map(|l| (ledger::kind_by_code(&l.account), &l.account)).collect();
        let opened: HashSet<_> = kinds.iter().filter(|(k, _)| matches!(k, Asset | Liability)).map(|x| x.1).collect();
        opened.len() > 1
            && kinds.iter().any(|(k, _)| *k == Equity)
            && kinds.iter().all(|(k, _)| matches!(k, Asset | Liability | Equity))
    };
    p.source == "journal"
        && !x.is_zero()
        && same
        && since.is_none_or(|s| p.date <= s || (p.date - s).whole_days() <= 7 && sheet())
}

/// Compare only the same account, currency and Dubai day. An absent observation
/// is a review item at close, never a zero balance or today's value carried back.
pub(crate) async fn stripe_comparison(st: &AppState, ctx: &CompanyCtx, day: Option<Date>) -> AppResult<Option<Value>> {
    let Some((id, currency, since)) = clearing_account(st, ctx, "stripe").await? else { return Ok(None) };
    if day.is_some_and(|d| d < since) {
        return Ok(None);
    }
    let settings = crate::payments::load_settings(st, ctx).await?;
    let found = settings.balances.iter().rev().find_map(|(d, (a, c, value))| {
        let date = v::parse_date(d)?;
        (*a == id && c == &currency && date >= since && day.is_none_or(|end| end == date)).then_some((date, *value))
    });
    let Some((date, provider)) = found else {
        return Ok(Some(json!({"account_id":id,"currency":currency,"date":day.map(|d|d.to_string()),"ok":false})));
    };
    let a = load_account(st, ctx, id).await?;
    let book = if currency == AED {
        ledger_balances(st, ctx, std::slice::from_ref(&a.ledger_code), date).await?[&a.ledger_code]
    } else {
        fx_accounts(st, ctx, None)
            .await?
            .iter()
            .find(|f| f.code == a.ledger_code)
            .ok_or_else(AppError::not_found)?
            .balance(date)
    };
    Ok(Some(
        json!({"account_id":id,"date":date.to_string(),"currency":currency,"provider":provider,"book":book,"difference":provider-book,"ok":provider==book}),
    ))
}

/// Which of `entries` on the account's code (each with its amount there, in AED) one of its `lines` tells though they are
/// older: a transfer that had left the other account (`PostLine::bank_line`), a payment its match left on its day
/// (`Link::kept`) and a purchase paid when it was bought, by lines after `day`; and what a line still to reconcile most
/// likely is, the same amount up to ten days before it.
fn told_later(a: &AccountData, lines: &[&Tx], entries: &[(&Posting, Decimal)], day: Date) -> Vec<bool> {
    let mut told = vec![false; entries.len()];
    let mut of: HashMap<Uuid, Vec<usize>> = HashMap::new(); // by the document, and by the line that clears a transfer
    for (i, (p, _)) in entries.iter().enumerate() {
        of.entry(p.source_id.unwrap_or_default()).or_default().push(i);
        for line in p.lines.iter().filter(|l| l.account == a.ledger_code).filter_map(|l| l.bank_line) {
            of.entry(line).or_default().push(i);
        }
    }
    let on = |id: Uuid| of.get(&id).into_iter().flatten().copied();
    let imported = || lines.iter().filter(|t| !t.data.manual);
    for t in imported().filter(|t| t.date > day) {
        on(t.id).for_each(|i| told[i] = true);
        let sign = if t.data.amount < Decimal::ZERO { -Decimal::ONE } else { Decimal::ONE };
        for l in &t.data.links {
            if let Some(m) = l.moved.as_ref().filter(|_| l.kept) {
                let aed = sign * l.rate.map_or(l.amount, |r| round2(l.amount * r));
                let same = |i: &usize| {
                    let (p, x) = entries[*i];
                    !told[*i] && x == aed && p.date.to_string() == m.date
                };
                if let Some(i) = on(l.id).find(same) {
                    told[i] = true;
                }
            } else if l.kind == "expense" && !l.settled {
                on(l.id).for_each(|i| told[i] = true);
            }
        }
    }
    // What an entry by hand booked is on the account's own line already: its document's, on its day.
    let own = |t: &&Tx| t.data.links.iter().map(|l| (l.id, t.date)).chain([(t.id, t.date)]).collect::<Vec<_>>();
    let by_hand: HashSet<(Uuid, Date)> = lines.iter().filter(|t| t.data.manual).flat_map(own).collect();
    for t in imported().filter(|t| t.data.status() == "unmatched") {
        let near = |i: &usize| {
            let (p, x) = entries[*i];
            let days = (t.date - p.date).whole_days();
            !told[*i]
                && p.source != "journal"
                && p.source_id.is_none_or(|id| !by_hand.contains(&(id, p.date)))
                && x == round2(t.data.amount * t.rate(a))
                && (1..=10).contains(&days)
        };
        if let Some(i) = (0..entries.len()).filter(near).max_by_key(|i| entries[*i].0.date) {
            told[i] = true;
        }
    }
    told
}

/// The day up to which what the account holds is read from the books (`balances_of`): `today` while nothing was imported,
/// else the day before its first imported line, when that comes after the opening day and the statement does not say that
/// it began with the opening balance. An entry by hand is no statement: it is in the books beside whatever else was
/// recorded on the account.
fn in_books_until(a: &AccountData, lines: &[&Tx], today: Date) -> Option<Date> {
    if a.cash() {
        return None;
    }
    let since = a.opening_date.as_deref().and_then(v::parse_date);
    let mut imported = lines.iter().filter(|t| !t.data.manual && since.is_none_or(|s| t.date >= s)).map(|t| t.date);
    let Some(first) = imported.next().map(|d| imported.fold(d, Date::min)) else { return Some(today) };
    let before = first.previous_day().filter(|d| since.is_none_or(|s| *d >= s))?;
    (began_with(lines, first) != Some(a.opening_balance)).then_some(before)
}

/// What the statement held before its lines of `first`, by their running balances: the one balance a line of the day
/// starts from (balance less amount) that no other line of the day ends on.
fn began_with(lines: &[&Tx], first: Date) -> Option<Decimal> {
    let day: Vec<(Decimal, Decimal)> = (lines.iter())
        .filter(|t| t.date == first && !t.data.manual)
        .map(|t| Some((t.data.balance? - t.data.amount, t.data.balance?)))
        .collect::<Option<_>>()?;
    let mut ends: Vec<Decimal> = day.iter().map(|x| x.1).collect();
    let mut starts = Vec::new();
    for (start, _) in &day {
        match ends.iter().position(|e| e == start) {
            Some(i) => drop(ends.swap_remove(i)),
            None => starts.push(*start),
        }
    }
    if starts.is_empty() {
        // A day that ends where it began (a debit and its reversal) began as the next one did.
        let next = lines.iter().filter(|t| t.date > first && !t.data.manual).map(|t| t.date).min()?;
        return began_with(lines, next);
    }
    <[Decimal; 1]>::try_from(starts).ok().map(|[start]| start)
}

/// Whether the running balances of a statement that began with `start` agree with the amounts of its `lines` to the last.
fn adds_up(lines: &[&Tx], start: Decimal) -> bool {
    let last = lines.iter().filter(|t| t.data.balance.is_some()).map(|t| t.date).max();
    let sum = |last: Date| lines.iter().filter(|t| t.date <= last).map(|t| t.data.amount).sum::<Decimal>();
    last.is_some_and(|last| statement_balance(lines) == Some(start + sum(last)))
}

async fn accounts_overview(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let seen = v::versions(&st.db, "bank_accounts", ctx.id).await?;
    let accounts = load_accounts(st, ctx).await?;
    let custom = ledger::settings(st, ctx).await?.accounts;
    let txs = load_txs(st, ctx, None, None).await?;
    // The books are read only when an account's balance is not its statement's alone.
    let mut books: HashMap<Uuid, Decimal> = HashMap::new();
    let today = crate::filings::today();
    let read = |(id, a): &(Uuid, AccountData)| {
        let lines: Vec<&Tx> = txs.iter().filter(|t| t.account_id == *id).collect();
        a.cash() || in_books_until(a, &lines, today).is_some()
    };
    if accounts.iter().any(read) {
        let held = Box::pin(balances_of(st, ctx, true)).await?;
        for row in held["accounts"].as_array().into_iter().flatten() {
            let id = row["id"].as_str().and_then(|x| x.parse::<Uuid>().ok());
            books.extend(id.zip(row["balance"].as_str().and_then(|x| x.parse::<Decimal>().ok())));
        }
    }
    let comparison = if accounts.iter().any(|(_, a)| a.provider.as_deref() == Some("stripe")) {
        stripe_comparison(st, ctx, None).await?
    } else {
        None
    };
    let list: Vec<Value> = accounts
        .iter()
        .map(|(id, a)| {
            let lines = txs.iter().filter(|t| t.account_id == *id).collect::<Vec<_>>();
            let mut row = account_json(*id, a, &lines, books.get(id).copied());
            row["updated_at"] = json!(seen.get(id));
            if let Some(c) = comparison.as_ref().filter(|c| c["account_id"] == json!(id)) {
                row["comparison"] = c.clone();
            }
            row
        })
        .collect();
    Ok(json!({
        "accounts": list,
        "ledger_accounts": ledger_accounts(&accounts, &custom).into_iter().map(|(code, name)| json!({ "code": code, "name": name })).collect::<Vec<_>>(),
    }))
}

/// Account `id` as `accounts_overview` lists it.
async fn account_row(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let mut all = accounts_overview(st, ctx).await?;
    let mut rows = all["accounts"].as_array_mut().into_iter().flatten();
    rows.find(|a| a["id"] == json!(id)).map(Value::take).ok_or_else(AppError::not_found)
}

/// What each account in use holds and the totals in AED, for the dashboard and the Bank page (docs/BANK.md "Balances and
/// totals"). Money in another currency is worth today's rate (IAS 21.23(a)), the account's own rate when none was
/// published. `books`, the ledger balance of the account's code, is for members who read the whole ledger: without
/// payroll totals the salaries paid would be missing from it. An account without a statement shows such a member what their
/// own books hold, like the other figures of the dashboard, whose notice says that payroll is left out.
async fn balances(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(balances_of(&st, &ctx, false).await?))
}

/// The rate of `a`'s currency when none is published: of the company's oldest account of it in use, so that listing the
/// archived ones changes no figure; without one, its own.
fn own_rate(accounts: &[(Uuid, AccountData)], a: &AccountData) -> Decimal {
    accounts.iter().map(|x| &x.1).find(|x| x.currency == a.currency && !x.archived).unwrap_or(a).rate()
}

/// `balances`, with the `archived` accounts too for the list of accounts.
async fn balances_of(st: &AppState, ctx: &CompanyCtx, archived: bool) -> AppResult<Value> {
    let today = crate::filings::today();
    let mut accounts = load_accounts(st, ctx).await?;
    // Payments recorded without an account post to 1010: an account's own, also of an archived one, or nobody's.
    let owned = accounts.iter().any(|(_, a)| a.ledger_code == acct::BANK);
    accounts.retain(|(_, a)| archived || !a.archived);
    let txs = load_txs(st, ctx, None, None).await?;
    let reads = ctx.reaches(Area::Accounting, false);
    let whole = reads && !crate::payroll::hidden(st, ctx).await?;
    let unassigned = whole && !owned;
    let codes: Vec<String> = accounts
        .iter()
        .filter(|(_, a)| whole || a.cash())
        .map(|(_, a)| a.ledger_code.clone())
        .chain(unassigned.then(|| acct::BANK.into()))
        .collect();
    // Only the floats when the member's books are not whole. Salaries paid count for everyone, as in `float_balances`.
    let basis = ledger::settings(st, ctx).await?.basis;
    let full = CompanyCtx { payroll_totals: true, ..ctx.clone() };
    let src = if codes.is_empty() { None } else { Some(ledger::sources(st, &full).await?) };
    let postings = src.as_ref().map_or_else(Vec::new, |s| ledger::derive(s, basis));
    let books = code_balances(&postings, &codes, today);
    // What no statement of the account tells is what the books moved: the member's own books.
    let until: HashMap<&str, Date> = (accounts.iter().filter(|_| reads))
        .filter_map(|(id, a)| {
            let lines: Vec<&Tx> = txs.iter().filter(|t| t.account_id == *id).collect();
            Some((a.ledger_code.as_str(), in_books_until(a, &lines, today)?))
        })
        .collect();
    let own = if whole || until.is_empty() { None } else { Some(ledger::sources(st, ctx).await?) };
    let own_postings = own.as_ref().map(|s| ledger::derive(s, basis));
    let entries = own_postings.as_ref().unwrap_or(&postings);
    let moved: HashSet<&str> = (entries.iter())
        .flat_map(|p| p.lines.iter().map(move |l| (l.account.as_str(), p.date)))
        .filter(|(code, day)| until.get(code).is_some_and(|until| day <= until))
        .map(|(code, _)| code)
        .collect();
    let foreign = match own.as_ref().or(src.as_ref()) {
        Some(s) if accounts.iter().any(|(_, a)| a.currency != AED && moved.contains(a.ledger_code.as_str())) => {
            fx_accounts(st, ctx, Some(s)).await?
        }
        _ => Vec::new(),
    };
    // One rate per currency: today's, else the company's own.
    let mut rates: HashMap<&str, Decimal> = HashMap::new();
    let mut totals: BTreeMap<&str, Decimal> =
        ["bank", "cash", "clearing", "card"].into_iter().map(|k| (k, round2(Decimal::ZERO))).collect();
    let mut in_books = totals.clone();
    let mut rows = Vec::with_capacity(accounts.len());
    for (id, a) in &accounts {
        if a.currency != AED && !rates.contains_key(a.currency.as_str()) {
            let rate = crate::fx::settlement_rate(st, ctx, &a.currency, today).await;
            rates.insert(&a.currency, rate.unwrap_or_else(|| own_rate(&accounts, a)));
        }
        let lines: Vec<&Tx> = txs.iter().filter(|t| t.account_id == *id).collect();
        let booked = books.get(&a.ledger_code).copied();
        // Before any statement: what the books moved since the account was opened, once something is booked on it; in
        // another currency what was paid in it, as a revaluation counts it, and the rest of the books in dirhams.
        let native = foreign.iter().find(|f| f.code == a.ledger_code);
        let rate = rates.get(a.currency.as_str()).copied().unwrap_or(Decimal::ONE);
        let read = until.get(a.ledger_code.as_str()).copied().filter(|_| moved.contains(a.ledger_code.as_str()));
        let read = read.filter(|_| a.currency == AED || native.is_some());
        let unseen = read == Some(today);
        let held = match (booked, read) {
            (Some(b), _) if a.cash() => b,
            (_, Some(day)) => {
                let by_books = moved_in_books(entries, a, &foreign, day);
                let told = || {
                    let since = a.opening_date.as_deref().and_then(v::parse_date);
                    let on = |p: &&Posting| p.date <= day && since.is_none_or(|s| p.date >= s);
                    let own = |p: &Posting| {
                        p.lines
                            .iter()
                            .filter(|l| l.account == a.ledger_code)
                            .map(|l| l.debit - l.credit)
                            .sum::<Decimal>()
                    };
                    let on_it: Vec<_> =
                        entries.iter().filter(on).map(|p| (p, own(p))).filter(|e| !e.1.is_zero()).collect();
                    let told = told_later(a, &lines, &on_it, day);
                    on_it.iter().zip(told).filter(|x| x.1).map(|x| x.0.1).sum::<Decimal>()
                };
                // What else the books have on it (a journal, salaries) is in dirhams only: worth today's rate.
                let before = native.map_or_else(
                    || balance(a, &[], day) + by_books - told(),
                    |f| f.balance(day) - f.told_later(&lines, day) + (by_books - f.moved(day)) / rate,
                );
                // From its first line on the statement tells, which knows best what the bank held then.
                let since: Vec<&Tx> = lines.iter().filter(|t| t.date > day && t.date <= today).copied().collect();
                let first = since.iter().filter(|t| !t.data.manual).map(|t| t.date).min();
                let bank = first.and_then(|first| began_with(&since, first));
                bank.filter(|start| !by_books.is_zero() || adds_up(&since, *start)).unwrap_or(before)
                    + since.iter().map(|t| t.data.amount).sum::<Decimal>()
            }
            // Nothing in the books before the statement: what the bank held then it says itself.
            _ => {
                let day = in_books_until(a, &lines, today).filter(|day| *day < today);
                let since: Vec<&Tx> =
                    lines.iter().filter(|t| t.date <= today && day.is_some_and(|day| t.date > day)).copied().collect();
                let start = day.and_then(Date::next_day).and_then(|first| began_with(&since, first));
                match start.filter(|start| adds_up(&since, *start)) {
                    Some(start) => start + since.iter().map(|t| t.data.amount).sum::<Decimal>(),
                    None => balance(a, &lines, today),
                }
            }
        };
        let aed = round2(held * rate);
        let kind = if a.kind.is_empty() { "bank" } else { a.kind.as_str() };
        *totals.entry(kind).or_default() += aed;
        *in_books.entry(kind).or_default() += booked.unwrap_or_default();
        rows.push(json!({
            "id": id, "name": a.name, "kind": kind, "bank": a.bank, "iban": a.iban, "currency": a.currency,
            "balance": round2(held), "balance_aed": aed, "books": booked.filter(|_| whole),
            "from_books": a.cash() || unseen, "last_date": last_date(&lines, today),
            "unmatched": lines.iter().filter(|t| t.data.status() == "unmatched").count(),
        }));
    }
    let unassigned = books.get(acct::BANK).copied().filter(|b| unassigned && !b.is_zero());
    *in_books.entry("bank").or_default() += unassigned.unwrap_or_default();
    Ok(json!({
        "as_of": today.to_string(), "accounts": rows, "totals": totals,
        "books": whole.then_some(in_books), "unassigned": unassigned,
    }))
}

/// A payment plugin's reported settlements as statement rows of its clearing account: each charge, its fee, and one
/// payout per batch (its reference, else its day). A settlement dated today or later leaves out its fee and payout:
/// its batch may still grow, and a payout imported short would stay beside the full one (an import's duplicate key
/// includes the amount).
fn payout_rows<'a>(
    payments: impl Iterator<Item = &'a invoices::Payment>,
    today: Date,
) -> Vec<(String, String, String, Decimal)> {
    let (mut rows, mut payouts) = (Vec::new(), std::collections::BTreeMap::<(String, String), Decimal>::new());
    for p in payments {
        let Some(settlement) = &p.payout else { continue };
        let reference = p.reference.clone().unwrap_or_default();
        rows.push((p.date.clone(), "Provider charge".into(), reference.clone(), p.amount));
        if v::parse_date(&settlement.date).is_none_or(|d| d >= today) {
            continue;
        }
        if p.amount > settlement.net {
            rows.push((settlement.date.clone(), "Provider fee".into(), reference, settlement.net - p.amount));
        }
        let batch = settlement.reference.clone().unwrap_or_else(|| settlement.date.clone());
        *payouts.entry((settlement.date.clone(), batch)).or_default() -= settlement.net;
    }
    rows.extend(payouts.into_iter().map(|((date, batch), amount)| (date, "Provider payout".into(), batch, amount)));
    rows
}

#[derive(Deserialize)]
struct AccountsQuery {
    payouts: Option<Uuid>,
}

async fn list_accounts(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AccountsQuery>,
) -> AppResult<Response> {
    if let Some(id) = q.payouts {
        ctx.require(Role::Accountant)?;
        ctx.need(Area::Sales, false)?;
        let a = load_account(&st, &ctx, id).await?;
        let Some(provider) = a.provider.as_deref().filter(|_| a.clearing()) else {
            return Err(AppError::field("payouts", "invalid"));
        };
        let mut rows: Vec<(String, String, String, Decimal)> = if provider == "stripe" {
            let lines = load_txs(&st, &ctx, Some(id), None).await?.into_iter();
            lines
                .map(|t| (t.date.to_string(), t.data.description, t.data.reference.unwrap_or_default(), t.data.amount))
                .collect()
        } else {
            let docs = invoices::load_all(&st, &ctx).await?;
            let paid = docs
                .iter()
                .filter(|s| s.issued() && s.doc.input.currency == a.currency)
                .flat_map(|s| &s.doc.payments)
                .filter(|p| p.provider.as_deref() == Some(provider) && p.account.as_deref() == Some(&a.ledger_code));
            payout_rows(paid, invoices::today())
        };
        rows.sort();
        let csv = crate::io::csv(
            &["Date", "Description", "Reference", "Amount"],
            rows.into_iter().map(|(d, label, r, x)| vec![json!(d), json!(label), json!(r), json!(x)]),
        );
        return Ok(crate::io::download("text/csv; charset=utf-8", format!("payouts-{}.csv", a.ledger_code), csv));
    }
    Ok(Json(accounts_overview(&st, &ctx).await?).into_response())
}

async fn create_account(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<AccountIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let kind = match req.kind.as_deref() {
        None | Some("bank") => "",
        Some("card") => "card",
        Some("cash") => "cash",
        // Where a provider's receipts are booked is a company policy, as the payment settings are.
        Some("clearing") => {
            ctx.require(Role::Admin)?;
            "clearing"
        }
        Some(_) => return Err(AppError::field("kind", "invalid")),
    };
    let mut a =
        AccountData { kind: kind.into(), salt: crypto::hex(&crypto::random_bytes::<16>()), ..Default::default() };
    apply_account(&mut a, req)?;
    let mut tx = ctx.begin(&st.db).await?;
    ledger::lock_chart(&mut tx, &ctx).await?;
    let custom = ledger::settings(&st, &ctx).await?.accounts;
    let all = load_accounts(&st, &ctx).await?;
    // One clearing account per provider: its receipts must have one place to go.
    if a.provider.is_some() && all.iter().any(|(_, o)| o.clearing() && o.provider == a.provider) {
        return Err(AppError::field("provider", "taken"));
    }
    let used = used_bank_codes(&st, &ctx, true).await?;
    a.ledger_code = next_code(&a.kind, &all, &custom, &used).ok_or_else(|| {
        AppError::conflict("too_many_accounts", "At most 90 bank accounts, 9 cash floats and 30 credit cards")
    })?;
    debug_assert!(bank_code_ok(&a.ledger_code));
    let id = Uuid::now_v7();
    ensure_runs_kept(&st, &ctx, id, None, &a).await?;
    sqlx::query("INSERT INTO bank_accounts (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "bank_accounts", id, &a))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "bank.account_created", json!({ "account_id": id })).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(account_row(&st, &ctx, id).await?)).into_response())
}

async fn update_account(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<AccountIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "bank_accounts", ctx.id, id, seen).await?;
    let mut a = lock_account(&mut tx, &ctx, id).await?;
    let old = a.clone();
    let (currency, rate) = (a.currency.clone(), a.rate());
    if req.kind.as_deref().is_some_and(|k| k != if a.kind.is_empty() { "bank" } else { a.kind.as_str() }) {
        return Err(AppError::field("kind", "locked")); // its ledger code is of the other range
    }
    if a.clearing() {
        ctx.require(Role::Admin)?;
    }
    apply_account(&mut a, req)?;
    let mut lines = load_txs(&st, &ctx, Some(id), None).await?;
    if a.currency != currency && !lines.is_empty() {
        return Err(AppError::field("currency", "locked"));
    }

    if a.rate() != rate {
        // A new rate is for lines categorised from now on: the posted ones keep theirs (those categorised before
        // lines kept it get the rate they were posted at until now), and a revaluation carries the lines matched
        // and the opening balance at the rate they were posted at too (B063).
        a.opening_rate = if a.currency == currency { a.opening_rate.or(Some(rate)) } else { None };
        let posted = |t: &&mut Tx| matches!(t.data.status(), "categorised" | "matched") && t.data.rate.is_none();
        for t in lines.iter_mut().filter(posted) {
            let from = t.data.status();
            t.data.rate = Some(rate);
            save_line(&mut tx, &ctx, t, from).await?;
        }
    }
    // Another opening day: the opening balance holds what came before it, and the lines from it on are to reconcile.
    let held = |t: &Tx| (old.opened_after(t.date), a.opened_after(t.date));
    for t in lines.iter_mut().filter(|t| held(t) == (true, false) && t.data.status() == "ignored") {
        t.data.ignored = false;
        save_line(&mut tx, &ctx, t, "ignored").await?;
    }
    for t in lines.iter_mut().filter(|t| held(t) == (false, true) && t.data.status() == "unmatched") {
        t.data.ignored = true;
        save_line(&mut tx, &ctx, t, "unmatched").await?;
    }
    // The posted lines keep the rate they had, saved above.
    let posted = AccountData {
        exchange_rate: if a.currency == currency { old.exchange_rate } else { a.exchange_rate },
        ..a.clone()
    };
    ensure_runs_kept(&st, &ctx, id, Some(&old), &posted).await?;
    save_account(&mut tx, &ctx, id, &a).await?;
    ctx.audit_tx(&mut tx, "bank.account_updated", json!({ "account_id": id })).await?;
    tx.commit().await?;
    Ok(Json(account_row(&st, &ctx, id).await?))
}

async fn delete_account(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    // Wait for postings and exclude writes until the history check and deletion commit.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    ledger::lock_chart(&mut tx, &ctx).await?;
    let code = load_account(&st, &ctx, id).await?.ledger_code;
    // Payments recorded into it (a deposit account, a provider's clearing account) keep posting to its code: the code
    // must never go to another account.
    if code_in_use(&st, &ctx, &code).await? {
        return Err(AppError::conflict("lines_kept", "Payments are recorded into this account; archive it instead"));
    }
    // Sign-off holds the exclusive company lock. Keep the supporting records even after reopening
    // (Cabinet Decision 74/2023, Arts. 2–3).
    let history: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM bank_reconciliations WHERE company_id = $1 AND account_id = $2)",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if history {
        return Err(AppError::conflict("lines_kept", "This account has reconciliation statements; archive it instead"));
    }
    // Checked on locked lines: a match or categorisation meanwhile waits, then finds its line gone (409).
    sqlx::query("SELECT 1 FROM bank_transactions WHERE account_id = $1 FOR UPDATE").bind(id).execute(&mut *tx).await?;
    let reconciled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM bank_transactions WHERE account_id = $1 AND status IN ('matched', 'categorised')",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if reconciled > 0 {
        return Err(AppError::conflict("reconciled", "Undo the reconciled lines of this account first"));
    }
    let batches: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM payment_batches WHERE account_id = $1 AND status <> 'cancelled')",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if batches {
        return Err(AppError::conflict(
            "payment_batches",
            "Supplier payment batches pay from this account; cancel them first",
        ));
    }
    // Cheque books and the cheques of the register keep naming it (B085, B088).
    let cheques: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM cheque_books WHERE account_id = $1 AND company_id = $2)")
            .bind(id)
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    if cheques {
        return Err(AppError::conflict("lines_kept", "Cheque books of this account are kept; archive it instead"));
    }
    // Record retention: lines with an amendment history (voided ones included) are kept, so their account is.
    let kept: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM bank_transactions t WHERE t.account_id = $1 AND (t.voided_at IS NOT NULL \
         OR EXISTS (SELECT 1 FROM revisions r WHERE r.company_id = $2 AND r.kind = 'bank_transactions' AND r.record_id = t.id)))",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    if kept {
        return Err(AppError::conflict(
            "lines_kept",
            "This account has lines kept for record retention; archive it instead",
        ));
    }
    if used_bank_codes(&st, &ctx, false).await?.contains(&code) {
        return Err(AppError::conflict("lines_kept", "Ledger entries use this account. Archive it instead."));
    }
    sqlx::query("DELETE FROM bank_accounts WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "bank.account_deleted", json!({ "account_id": id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ArchiveIn {
    archived: bool,
}

/// Archives an account, or brings it back (owner or admin).
async fn archive_account(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ArchiveIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut a = lock_account(&mut tx, &ctx, id).await?;
    a.archived = req.archived;
    save_account(&mut tx, &ctx, id, &a).await?;
    let action = if req.archived { "bank.account_archived" } else { "bank.account_unarchived" };
    ctx.audit_tx(&mut tx, action, json!({ "account_id": id })).await?;
    tx.commit().await?;
    Ok(Json(account_row(&st, &ctx, id).await?))
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ImportIn {
    content: String,
    expected_currency: Option<String>,
    format: Option<String>,
    mapping: Option<CsvMapping>,
    filename: Option<String>,
}

/// What a line says: its key without the occurrence number.
fn line_base(l: &Line) -> String {
    let (description, reference) = l.batch_identity.as_ref().map_or((&l.description, &l.reference), |(d, r)| (d, r));
    format!(
        "{}|{}|{}|{}",
        l.date,
        l.amount.normalize(),
        description.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase(),
        reference.as_deref().unwrap_or("")
    )
}

fn content_key(salt: &str, base: &str, n: usize) -> Vec<u8> {
    crypto::sha256(format!("{salt}|{base}|{n}").as_bytes()).to_vec()
}

/// Stable per-line keys: identical lines in one file are told apart by their occurrence number, so a
/// statement that overlaps an earlier one only adds the new lines.
fn dedupe_keys(salt: &str, lines: &[Line]) -> Vec<Vec<u8>> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    lines
        .iter()
        .map(|l| {
            let base = line_base(l);
            let n = seen.entry(base.clone()).or_default();
            *n += 1;
            content_key(salt, &base, *n)
        })
        .collect()
}

fn csv_header(headers: &[String]) -> Vec<u8> {
    crypto::sha256(&serde_json::to_vec(headers).expect("CSV headers serialise")).to_vec()
}

#[derive(Default)]
struct Prepared {
    parsed: statement::Parsed,
    keys: Vec<Vec<u8>>,
    duplicate: Vec<bool>,
    warnings: Vec<&'static str>,
    /// The keys each line of the file may be stored under, by the bank's id (OFX).
    ids: HashMap<String, Vec<Vec<u8>>>,
    /// Lines of the account the file has under the bank's id, which they did not know (OFX): `name_lines`.
    named: Vec<(Uuid, String)>,
    /// What a file mixes (several accounts, or currencies): nothing of it is imported.
    mixed: Option<String>,
}

/// `422 content: mixed_statement` with the accounts the file mixes.
fn mixed_statement(names: &str) -> Response {
    let body = json!({
        "error": "validation_failed", "fields": { "content": "mixed_statement" }, "mixed": names,
        "message": format!("The file holds several accounts or currencies ({names}): import a statement of each one"),
    });
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

/// The key of a line with the bank's id.
fn ofx_key(salt: &str, id: &str) -> Vec<u8> {
    crypto::sha256(format!("{salt}|ofx|{id}").as_bytes()).to_vec()
}

/// A line of the account as a statement's correction finds it.
struct Known {
    key: Vec<u8>,
    voided: bool,
    t: Tx,
}

/// The account's lines a file can name, those a correction deleted included (not those voided by hand or with their
/// import, which freed their key).
async fn known_lines(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, account: Uuid) -> AppResult<Vec<Known>> {
    let rows = sqlx::query(
        "SELECT id, account_id, import_id, date, data, provisional, updated_at, dedupe, voided_at IS NOT NULL AS voided \
         FROM bank_transactions WHERE company_id = $1 AND account_id = $2 \
         AND (voided_at IS NULL OR dedupe <> uuid_send(id))",
    )
    .bind(ctx.id)
    .bind(account)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| Ok(Known { key: r.get("dedupe"), voided: r.get("voided"), t: decode_tx(ctx, r)? })).collect()
}

/// The line the bank calls `id`: stored under it, corrected by it, or under one of `keys` (a line of the same file).
fn known_line(known: &[Known], salt: &str, id: &str, keys: &[Vec<u8>]) -> Option<usize> {
    let own = ofx_key(salt, id);
    known.iter().position(|k| k.key == own || keys.contains(&k.key) || k.t.data.corrected.iter().any(|c| c == id))
}

/// `409` unless the bank may still correct the line: what it was reconciled with stands on its amount.
fn ensure_correctable(t: &Tx) -> AppResult<()> {
    if matches!(t.data.status(), "unmatched" | "ignored") {
        return Ok(());
    }
    let text: String = t.data.description.chars().take(80).collect();
    Err(AppError::conflict(
        "correction_reconciled",
        // The line last: the web shows it with its own words (`errorText`).
        format!(
            "The file corrects a line that is reconciled; undo it, then import the file again: {} {} {text}",
            t.date, t.data.amount
        ),
    ))
}

fn correction_unknown(id: &str) -> AppError {
    let id: String = id.chars().take(80).collect();
    AppError::conflict(
        "correction_unknown",
        format!("The file corrects a line this account does not have; import the statement that has it first: {id}"),
    )
}

async fn prepare(st: &AppState, ctx: &CompanyCtx, id: Uuid, a: &AccountData, req: &ImportIn) -> AppResult<Prepared> {
    check_destination(a, req.expected_currency.as_deref().unwrap_or(&a.currency))?;
    if req.content.len() > MAX_STATEMENT {
        return Err(AppError::field("content", "too_large"));
    }
    let format = match req.format.as_deref() {
        Some(f @ ("csv" | "mt940" | "camt053" | "ofx" | "qif")) => f,
        _ => statement::detect(&req.content),
    };
    let kept = || a.csv.clone().filter(|_| format == "csv").map(|m| statement::remembered(&req.content, m));
    let mapping = req.mapping.clone().or_else(kept);
    let mut result = statement::parse(&req.content, format, mapping);
    // A remembered mapping that no longer fits (a different layout) falls back to detection.
    if format == "csv"
        && req.mapping.is_none()
        && a.csv.is_some()
        && result
            .as_ref()
            .ok()
            .is_none_or(|p| p.lines.is_empty() || a.csv_header.as_ref() != Some(&csv_header(&p.headers)))
    {
        result = statement::parse(&req.content, format, None);
    }
    let mut parsed = match result {
        Ok(p) => p,
        Err(e) => match e.strip_prefix("mixed_statement: ") {
            Some(names) => return Ok(Prepared { mixed: Some(names.to_string()), ..Default::default() }),
            None if e == "not_a_statement" => return Err(AppError::field("content", "not_a_statement")),
            None => return Err(AppError::field("content", "unreadable")),
        },
    };
    let mut keys = dedupe_keys(&a.salt, &parsed.lines);
    // An OFX line without a reference shows its id as one, which the bank's CSV of the same movement does not have.
    let plain: Vec<Line> = parsed
        .lines
        .iter()
        .map(|l| Line { reference: l.reference.clone().filter(|r| l.fitid.as_ref() != Some(r)), ..l.clone() })
        .collect();
    let plain_keys = dedupe_keys(&a.salt, &plain);
    let mut existing: HashSet<Vec<u8>> =
        sqlx::query_scalar::<_, Vec<u8>>("SELECT dedupe FROM bank_transactions WHERE account_id = $1")
            .bind(id)
            .fetch_all(&st.db)
            .await?
            .into_iter()
            .collect();
    let known = if format == "ofx" { known_lines(&st.db, ctx, id).await? } else { Vec::new() };
    existing.extend(known.iter().flat_map(|k| &k.t.data.corrected).map(|id| ofx_key(&a.salt, id)));
    let by_key: HashMap<&[u8], &Known> = known.iter().map(|k| (k.key.as_slice(), k)).collect();
    let mut seen = HashSet::new();
    let mut ids: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
    let (mut named, mut taken) = (Vec::new(), HashSet::new());
    let mut duplicate = Vec::with_capacity(keys.len());
    for (((key, line), plain), plain_key) in keys.iter_mut().zip(&parsed.lines).zip(&plain).zip(plain_keys) {
        let content = [key.clone(), plain_key];
        let Some(id) = &line.fitid else {
            let known = line.corrects.is_none() && content.iter().any(|k| existing.contains(k));
            duplicate.push(!seen.insert(key.clone()) || known);
            continue;
        };
        *key = ofx_key(&a.salt, id);
        let fresh = seen.insert(key.clone()) && !existing.contains(key);
        // A line imported without the bank's id takes this one; one that has its own is another movement, however alike. Of
        // several alike this file may have a later one only: the first without an id is it.
        let alike = [line, plain].into_iter().flat_map(|l| {
            let base = line_base(l);
            let key = move |n| content_key(&a.salt, &base, n);
            (1..).map(key).take_while(|k| by_key.contains_key(k.as_slice()))
        });
        let same = content
            .iter()
            .cloned()
            .chain(alike)
            .take_while(|_| fresh && line.corrects.is_none())
            .filter_map(|k| by_key.get(k.as_slice()).copied())
            .find(|k| !k.voided && k.t.data.corrected.is_empty() && !taken.contains(&k.t.id));
        if let Some(k) = same {
            taken.insert(k.t.id);
            named.push((k.t.id, id.clone()));
        }
        ids.entry(id.clone()).or_default().extend(same.map(|k| k.key.clone()).into_iter().chain([key.clone()]));
        duplicate.push(!fresh || same.is_some());
    }
    for (line, duplicate) in parsed.lines.iter_mut().zip(&mut duplicate).filter(|(_, d)| !**d) {
        let Some((target, delete)) = line.corrects.clone() else { continue };
        let keys = ids.get(&target).map_or(&[][..], Vec::as_slice);
        match known_line(&known, &a.salt, &target, keys).map(|i| &known[i]) {
            // Deleted before: nothing more to delete, and what replaces it stands on its own.
            Some(k) if k.voided && delete => *duplicate = true,
            Some(k) if k.voided => line.corrects = None,
            Some(k) => ensure_correctable(&k.t)?,
            None if ids.contains_key(&target) => {} // a line of this file
            None if delete => *duplicate = true,
            None => return Err(correction_unknown(&target)),
        }
    }
    let mut warnings = Vec::new();
    let stated = parsed.account.as_deref().map(v::compact_upper);
    if let (Some(iban), Some(stated)) = (&a.iban, &stated) {
        if !stated.contains(iban.as_str()) && !iban.ends_with(stated.as_str()) {
            warnings.push("other_account");
        }
    }
    if parsed.currency.as_deref().is_some_and(|c| !c.eq_ignore_ascii_case(&a.currency)) {
        if parsed.format == "camt053" {
            return Err(AppError::field("content", "other_currency"));
        }
        warnings.push("other_currency");
    }
    if parsed.lines.iter().zip(&duplicate).any(|(l, d)| !d && a.opened_after(l.date)) {
        warnings.push("before_opening");
    }
    Ok(Prepared { parsed, keys, duplicate, warnings, ids, named, mixed: None })
}

fn line_json(l: &Line) -> Value {
    json!({ "date": l.date.to_string(), "amount": l.amount, "description": l.description, "reference": l.reference,
            "counterparty": l.counterparty, "balance": l.balance, "aggregate": l.batch_identity.is_some(),
            "correction": l.corrects.as_ref().map(|(_, delete)| if *delete { "delete" } else { "replace" }) })
}

async fn preview(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ImportIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let a = load_account(&st, &ctx, id).await?;
    let p = prepare(&st, &ctx, id, &a, &req).await?;
    if let Some(names) = &p.mixed {
        return Ok(mixed_statement(names));
    }
    let lines: Vec<Value> = p
        .parsed
        .lines
        .iter()
        .zip(&p.duplicate)
        .map(|(l, d)| {
            let mut j = line_json(l);
            j["duplicate"] = json!(d);
            j
        })
        .collect();
    let duplicates = p.duplicate.iter().filter(|d| **d).count();
    let corrections = p.corrections().len();
    Ok(Json(json!({
        "format": p.parsed.format, "mapping": p.parsed.mapping, "headers": p.parsed.headers, "sample": p.parsed.sample,
        "errors": p.parsed.errors.iter().map(|(row, what)| json!({ "row": row, "problem": what })).collect::<Vec<_>>(),
        "warnings": p.warnings, "lines": lines, "new": lines.len() - duplicates - corrections,
        "duplicates": duplicates, "corrections": corrections, "identified": p.named.len(),
    }))
    .into_response())
}

async fn import(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ImportIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let a = load_account(&st, &ctx, id).await?;
    let p = prepare(&st, &ctx, id, &a, &req).await?;
    if let Some(names) = &p.mixed {
        return Ok(mixed_statement(names));
    }
    if p.parsed.lines.is_empty() {
        return Err(AppError::field("content", "no_lines"));
    }
    name_lines(&st, &ctx, &p.named).await?;
    let new = p.parsed.lines.iter().zip(&p.keys).zip(&p.duplicate).filter(|(_, d)| !**d).map(|(lk, _)| lk);
    let fresh: Vec<(&Line, &Vec<u8>)> = new.filter(|(l, _)| l.corrects.is_none()).collect();
    let corrections = p.corrections();
    let duplicates = p.keys.len() - fresh.len() - corrections.len();
    if fresh.is_empty() && corrections.is_empty() {
        let out = json!({ "import_id": null, "imported": 0, "corrected": 0, "duplicates": duplicates,
                          "identified": p.named.len(), "errors": p.parsed.errors.len() });
        return Ok(Json(out).into_response());
    }
    let batch = json!({
        "filename": req.filename.as_deref().map(|f| f.chars().take(200).collect::<String>()),
        "format": p.parsed.format, "lines": fresh.len(), "duplicates": duplicates,
        "from": fresh.iter().map(|(l, _)| l.date).min().map(|d| d.to_string()),
        "to": fresh.iter().map(|(l, _)| l.date).max().map(|d| d.to_string()),
    });
    let target = (id, a.currency.as_str(), Some(&p.parsed));
    let import_id = insert_lines(&st, &ctx, target, &fresh, &[], &corrections, false, &batch).await?;
    if import_id.is_some() {
        let data = json!({ "object": "bank_import", "id": import_id, "account_id": id, "count": fresh.len() });
        crate::webhooks::emit(&st, ctx.id, "bank.lines_imported", data).await;
    }
    // The payout CSV convention is explicit. Never infer fees from a net bank credit.
    // A foreign provider's residence cannot be inferred from a CSV.
    if a.clearing()
        && a.provider.as_deref() != Some("stripe")
        && a.fee_vat.as_deref() == Some("standard")
        && ctx.need(Area::Purchases, true).is_ok()
        && import_id.is_some()
    {
        book_fees(&st, &ctx, id, import_id, (&a.name, "AE")).await?;
    }
    let automation = automate(&st, &ctx).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "import_id": import_id, "imported": fresh.len(), "corrected": corrections.len(), "duplicates": duplicates,
            "identified": p.named.len(), "errors": p.parsed.errors.len(), "automation": automation,
        })),
    )
        .into_response())
}

/// Keeps the bank's id on lines imported without one, so that a later correction finds them (`known_line`). Neither the
/// version nor anything a sign-off or a match stands on changes, so reconciled lines take it too.
async fn name_lines(st: &AppState, ctx: &CompanyCtx, named: &[(Uuid, String)]) -> AppResult<()> {
    if named.is_empty() {
        return Ok(());
    }
    let mut tx = ctx.begin(&st.db).await?;
    for (line, id) in named {
        let sealed: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM bank_transactions WHERE id = $1 AND company_id = $2 FOR UPDATE")
                .bind(line)
                .bind(ctx.id)
                .fetch_one(&mut *tx)
                .await?;
        let mut data: TxData = open_doc(&ctx.dek, "bank_transactions", *line, sealed.as_slice())?;
        if data.corrected.is_empty() {
            data.corrected.push(id.clone());
            sqlx::query("UPDATE bank_transactions SET data = $3 WHERE id = $1 AND company_id = $2")
                .bind(line)
                .bind(ctx.id)
                .bind(seal_doc(&ctx.dek, "bank_transactions", *line, &data))
                .execute(&mut *tx)
                .await?;
        } else if !data.corrected.contains(id) {
            // Another file gave it another id meanwhile: this one's movement is a line of its own.
            return Err(AppError::conflict("busy", "Another statement is being imported; import this file again"));
        }
    }
    tx.commit().await?;
    Ok(())
}

/// A correction of a statement and the keys the line it names may have in the same file.
type Correction<'a> = (&'a Line, &'a [Vec<u8>]);

impl Prepared {
    /// The corrections to apply, in the order of the file.
    fn corrections(&self) -> Vec<Correction<'_>> {
        let new = self.parsed.lines.iter().zip(&self.duplicate).filter(|(_, d)| !**d).map(|(l, _)| l);
        new.filter_map(|l| {
            let (target, _) = l.corrects.as_ref()?;
            Some((l, self.ids.get(target).map_or(&[][..], Vec::as_slice)))
        })
        .collect()
    }
}

/// Applies the bank's corrections to the lines they name, in the transaction of their import: the line takes the new
/// amount, date and text, or leaves the account (voided, kept with its history). Its earlier version stays in its history.
async fn correct_lines(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    account: Uuid,
    salt: &str,
    corrections: &[Correction<'_>],
) -> AppResult<()> {
    if corrections.is_empty() {
        return Ok(());
    }
    let mut known = known_lines(&mut *tx, ctx, account).await?;
    for (line, keys) in corrections {
        let (Some((target, delete)), Some(own)) = (&line.corrects, &line.fitid) else { continue };
        let k = known_line(&known, salt, target, keys).ok_or_else(|| correction_unknown(target))?;
        let k = &mut known[k];
        if k.t.data.corrected.contains(own) || (k.voided && *delete) {
            continue; // imported meanwhile
        }
        if k.voided {
            return Err(correction_unknown(target));
        }
        ensure_correctable(&k.t)?;
        reconciliation::ensure_open_in(&mut *tx, ctx, account, k.t.date.min(line.date)).await?;
        let from = k.t.data.status();
        k.t.data.corrected.push(own.clone());
        if !delete {
            k.t.date = line.date;
            k.t.data = line_data(line, std::mem::take(&mut k.t.data));
        }
        save_line(&mut *tx, ctx, &mut k.t, from).await?;
        if *delete {
            sqlx::query("UPDATE bank_transactions SET voided_at = now() WHERE id = $1 AND company_id = $2")
                .bind(k.t.id)
                .bind(ctx.id)
                .execute(&mut *tx)
                .await?;
            k.voided = true;
        }
    }
    Ok(())
}

/// What the bank says of a line, over `kept`.
fn line_data(l: &Line, kept: TxData) -> TxData {
    TxData {
        amount: round2(l.amount),
        aggregate: l.batch_identity.is_some(),
        description: l.description.chars().take(1000).collect(),
        reference: l.reference.as_ref().map(|r| r.chars().take(200).collect()),
        counterparty: l.counterparty.as_ref().map(|c| c.chars().take(200).collect()),
        balance: l.balance,
        ..kept
    }
}

/// Stores new statement lines as one import batch (undoable as a whole; none without new lines), then applies the
/// statement's `corrections`. Lines whose dedupe key is already on the account are skipped by the unique index.
/// `refkeys` (per line, may be shorter) and `provisional` are a bank feed's (`feed_import`).
#[allow(clippy::too_many_arguments)]
async fn insert_lines(
    st: &AppState,
    ctx: &CompanyCtx,
    (id, currency, parsed): (Uuid, &str, Option<&statement::Parsed>),
    fresh: &[(&Line, &Vec<u8>)],
    refkeys: &[Option<Vec<u8>>],
    corrections: &[Correction<'_>],
    provisional: bool,
    batch: &Value,
) -> AppResult<Option<Uuid>> {
    let import_id = (!fresh.is_empty()).then(Uuid::now_v7);
    let mut tx = ctx.begin(&st.db).await?;
    let mut a = lock_account(&mut tx, ctx, id).await?;
    check_destination(&a, currency)?;
    if let Some(csv) = parsed.filter(|p| p.format == "csv" && p.mapping.is_some()) {
        let header = Some(csv_header(&csv.headers));
        if a.csv_header != header || a.csv != csv.mapping {
            a.csv_header = header;
            a.csv.clone_from(&csv.mapping);
            save_account(&mut tx, ctx, id, &a).await?;
        }
    }
    if let Some(first) = fresh.iter().map(|(line, _)| line.date).min() {
        reconciliation::ensure_open_in(&mut tx, ctx, id, first).await?;
    }
    if let Some(import_id) = import_id {
        sqlx::query("INSERT INTO bank_imports (id, company_id, account_id, data) VALUES ($1, $2, $3, $4)")
            .bind(import_id)
            .bind(ctx.id)
            .bind(id)
            .bind(seal_doc(&ctx.dek, "bank_imports", import_id, batch))
            .execute(&mut *tx)
            .await?;
    }
    // A statement line under the id of a notification another line took by reference (`feed_import`): that guess is
    // undone with the line added, and the notification is recorded on its own line.
    let moved: HashSet<Vec<u8>> = match provisional {
        true => HashSet::new(),
        false => sqlx::query_scalar(
            "WITH taken AS (SELECT id, alt FROM bank_transactions WHERE account_id = $1 AND alt = ANY($2) \
             AND alt <> dedupe FOR UPDATE) \
             UPDATE bank_transactions t SET alt = NULL FROM taken WHERE t.id = taken.id RETURNING taken.alt",
        )
        .bind(id)
        .bind(fresh.iter().map(|(_, k)| k.to_vec()).collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect(),
    };
    for (i, (l, key)) in fresh.iter().enumerate() {
        let tid = Uuid::now_v7();
        let data = line_data(l, TxData { ignored: a.opened_after(l.date), ..Default::default() });
        sqlx::query(
            "INSERT INTO bank_transactions (id, company_id, account_id, import_id, date, dedupe, data, refkey, provisional, \
             alt, status) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) ON CONFLICT (account_id, dedupe) DO NOTHING",
        )
        .bind(tid)
        .bind(ctx.id)
        .bind(id)
        .bind(import_id)
        .bind(l.date)
        .bind(key.as_slice())
        .bind(seal_doc(&ctx.dek, "bank_transactions", tid, &data))
        .bind(refkeys.get(i).cloned().flatten())
        .bind(provisional)
        .bind(moved.contains(key.as_slice()).then_some(key.as_slice()))
        .bind(data.status())
        .execute(&mut *tx)
        .await?;
    }
    correct_lines(&mut tx, ctx, id, &a.salt, corrections).await?;
    let mut details = json!({ "account_id": id, "import_id": import_id, "lines": fresh.len() });
    if !corrections.is_empty() {
        details["corrected"] = json!(corrections.len());
    }
    if let Some(source @ ("feed" | "notification")) = batch["format"].as_str() {
        details["source"] = json!(source);
    }
    ctx.audit_tx(&mut tx, "bank.imported", details).await?;
    tx.commit().await?;
    Ok(import_id)
}

/// One line from a bank feed: the feed's own line id, its currency and the line itself.
pub(crate) struct FeedLine {
    pub id: String,
    pub currency: String,
    pub line: Line,
    /// The bank's own reference of the posting, the same in its statement and its notification.
    pub bank_reference: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct FeedIssue {
    pub line: Uuid,
    pub code: String,
    pub booking_date: String,
}

/// Lines from a bank feed: deduplicated on the feed's own line id (stable across syncs), then stored
/// exactly like an imported file. Lines in another currency than the account are skipped. Returns
/// (imported, duplicates, skipped, issues). Rules and matching run afterwards through `automate`.
///
/// `notified`: the lines come from the bank's notifications, ahead of its statement; they are kept as
/// provisional. A notified line and its statement line are one posting, paired one to one by the bank's
/// reference and the amount (`refkey`), whichever comes first: the second is not added (`pair`). Paired by reference
/// only, it is a guess the statement settles: its ids are the bank's postings, so a statement line under the id of a
/// notification another line took is a posting of its own, and takes that notification (`insert_lines`).
pub(crate) async fn feed_import(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    source: &str,
    lines: &[FeedLine],
    notified: bool,
) -> AppResult<(usize, usize, usize, Vec<FeedIssue>)> {
    let a = load_account(st, ctx, id).await?;
    if a.archived {
        return Err(archived()); // the feed sync skips it first, keeping its checkpoint
    }
    let mut same: Vec<&FeedLine> = lines.iter().filter(|l| l.currency.eq_ignore_ascii_case(&a.currency)).collect();
    if notified {
        // Not taken: a line inside a signed-off reconciliation (its statement's sync meets it), and one on or before
        // the newest imported line without the bank's reference (a file, a sync from before notifications): that
        // statement may hold the posting already, and nothing could pair the two.
        let mut db = st.db.acquire().await?;
        let until = reconciliation::locked_until(&mut db, ctx, id).await?;
        let no_ref: Option<Date> = sqlx::query_scalar(
            "SELECT max(date) FROM bank_transactions WHERE account_id = $1 AND import_id IS NOT NULL \
             AND refkey IS NULL AND voided_at IS NULL",
        )
        .bind(id)
        .fetch_one(&mut *db)
        .await?;
        same.retain(|l| until.max(no_ref).is_none_or(|u| l.line.date > u));
    }
    let key = |s: &str| feed_key(&a.salt, source, s);
    let keys: Vec<Vec<u8>> = same.iter().map(|l| key(&l.id)).collect();
    let refkeys: Vec<Option<Vec<u8>>> =
        same.iter().map(|l| l.bank_reference.as_ref().map(|r| key(&format!("ref|{r}|{:.2}", l.line.amount)))).collect();
    let rows = sqlx::query_as::<_, (Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>, bool)>(
        "SELECT dedupe, alt, refkey, provisional AND voided_at IS NULL FROM bank_transactions WHERE account_id = $1",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    // Lines from the other source still waiting for their partner, per pairing key: only those are tried.
    let mut partners: HashMap<Vec<u8>, usize> = HashMap::new();
    for (_, alt, refkey, waiting) in &rows {
        if let Some(r) = refkey.as_ref().filter(|_| alt.is_none() && *waiting != notified) {
            *partners.entry(r.clone()).or_default() += 1;
        }
    }
    // Lines of the other source still waiting for their partner, by their own key: a line under the same id is that
    // posting (the bank gave both the same id). A statement line pairs with a notified one, and a notification arriving
    // after its statement line is recorded on it, so no other notification with its reference and amount takes it.
    let waiting: HashSet<Vec<u8>> = rows
        .iter()
        .filter(|(_, alt, refkey, provisional)| match notified {
            true => !provisional && alt.is_none() && refkey.is_some(),
            false => *provisional,
        })
        .map(|r| r.0.clone())
        .collect();
    // Notifications other lines took by reference under another id (their `alt`): a statement line under that id is
    // another posting, whose notification it was.
    let aliases: HashSet<Vec<u8>> = match notified {
        true => HashSet::new(),
        false => rows.iter().filter_map(|(d, alt, ..)| alt.clone().filter(|a| a != d)).collect(),
    };
    // A paired line's other key is taken too (`alt`): a notification repeated after its statement adds nothing. A
    // statement's ids are the bank's postings: a statement line is a duplicate only of a line under its own id, never of a
    // notification another line took by reference (`insert_lines` moves that one to it).
    let existing: HashSet<Vec<u8>> =
        rows.into_iter().flat_map(|(d, alt, ..)| std::iter::once(d).chain(alt.filter(|_| notified))).collect();
    let mut seen = HashSet::new();
    let mut fresh: Vec<(&Line, &Vec<u8>)> = Vec::new();
    let mut fresh_refs = Vec::new();
    let mut issues = Vec::new();
    // Lines under a waiting line's own id first: another line with its reference and amount must not take it.
    let mut order: Vec<usize> = (0..same.len()).collect();
    order.sort_by_key(|&i| !waiting.contains(&keys[i]));
    for i in order {
        let (l, k, r) = (same[i], &keys[i], &refkeys[i]);
        let own = waiting.contains(k);
        if (existing.contains(k) && !own) || !seen.insert(k.clone()) {
            continue;
        }
        // A statement line whose notification (same id) another line took by reference was notified: it takes no other.
        let partner = r.as_ref().and_then(|r| partners.get_mut(r)).filter(|n| **n > 0 && !aliases.contains(k));
        if (own || partner.is_some())
            && pair(st, ctx, (id, source), &l.line, (k, r.as_deref()), notified, &mut issues).await?
        {
            if let Some(n) = partner {
                *n -= 1;
            }
            continue;
        }
        if own {
            continue; // its partner changed meanwhile: the next sync tries again
        }
        fresh.push((&l.line, k));
        fresh_refs.push(r.clone());
    }
    let pending = issues.iter().filter(|i| i.code != "date_kept").count();
    let duplicates = same.len() - fresh.len() - pending;
    if !fresh.is_empty() {
        let format = if notified { "notification" } else { "feed" };
        let batch = json!({
            "filename": null, "format": format, "source": source, "lines": fresh.len(), "duplicates": duplicates,
            "from": fresh.iter().map(|(l, _)| l.date).min().map(|d| d.to_string()),
            "to": fresh.iter().map(|(l, _)| l.date).max().map(|d| d.to_string()),
        });
        let import_id =
            insert_lines(st, ctx, (id, &a.currency, None), &fresh, &fresh_refs, &[], notified, &batch).await?;
        let data = json!({ "object": "bank_import", "id": import_id, "account_id": id, "count": fresh.len() });
        crate::webhooks::emit(st, ctx.id, "bank.lines_imported", data).await;
    }
    Ok((fresh.len(), duplicates, lines.len() - same.len() + pending, issues))
}

/// Pairs a feed line with the account's line from the other source that has the same bank reference and
/// amount (`refkey`) and no partner yet, first one under its own key (the bank gave both the same id); returns whether
/// it did, so the line is not added. A statement line takes over a notified line: the line keeps its id and takes the final amount, date and key
/// while unmatched, and its text and balance while not reconciled (a reconciled
/// line's postings keep what they showed); it leaves its notification batch. A notified line arriving after its
/// statement line is only recorded on it. Either way the notification's key stays on the line (`alt`, the line's own
/// key when both had the same id): paired, it pairs with nothing else. The row is locked, and a statement line takes
/// over a notified one under the line's lease, so a match or reset of it never meets a version it did not write (409,
/// and the next sync pairs it).
async fn pair(
    st: &AppState,
    ctx: &CompanyCtx,
    (account, source): (Uuid, &str),
    line: &Line,
    (key, refkey): (&[u8], Option<&[u8]>),
    notified: bool,
    issues: &mut Vec<FeedIssue>,
) -> AppResult<bool> {
    let mut tx = ctx.begin(&st.db).await?;
    if notified {
        let n = sqlx::query(
            "UPDATE bank_transactions SET alt = $3 WHERE id = (SELECT id FROM bank_transactions \
             WHERE account_id = $1 AND (refkey = $2 OR dedupe = $3) AND NOT provisional AND alt IS NULL \
             AND voided_at IS NULL ORDER BY dedupe = $3 DESC, date, created_at LIMIT 1 FOR UPDATE)",
        )
        .bind(account)
        .bind(refkey)
        .bind(key)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        return Ok(n == 1);
    }
    let row: Option<(Uuid, Date, Vec<u8>)> = sqlx::query_as(
        "SELECT id, date, data FROM bank_transactions WHERE account_id = $1 AND (refkey = $2 OR dedupe = $3) AND provisional \
         AND voided_at IS NULL AND id <> ALL($4) ORDER BY dedupe = $3 DESC, date, created_at LIMIT 1 FOR UPDATE",
    )
    .bind(account)
    .bind(refkey)
    .bind(key)
    .bind(issues.iter().map(|i|i.line).collect::<Vec<_>>())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, day, sealed)) = row else { return Ok(false) };
    let lease = lock_line(st, id).await?;
    let done = take_over(st, &mut tx, ctx, (id, account, day), &sealed, line, (key, source)).await;
    let done = match done {
        Ok(kept) => tx.commit().await.map(|_| kept.then_some("date_kept")).map_err(AppError::from),
        Err(AppError::Api {
            code: code @ ("feed_line_changed" | "period_locked" | "reconciliation_locked"), ..
        }) => tx.rollback().await.map(|_| Some(code)).map_err(AppError::from),
        Err(e) => Err(e),
    };
    lease.release().await;
    if let Some(code) = done? {
        issues.push(FeedIssue { line: id, code: code.into(), booking_date: line.date.to_string() });
    }
    Ok(true)
}

/// `pair`'s statement line taking over notified line `id` (its sealed data as locked in `tx`).
async fn take_over(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    (id, account, day): (Uuid, Uuid, Date),
    sealed: &[u8],
    line: &Line,
    (key, source): (&[u8], &str),
) -> AppResult<bool> {
    let mut data: TxData = open_doc(&ctx.dek, "bank_transactions", id, sealed)?;
    // A later booking for the same money confirms the existing reconciliation without moving it (until undone:
    // `to_booked_day`).
    let kept = data.status() != "unmatched" && day != line.date && data.amount == round2(line.amount);
    if !kept && (day != line.date || data.amount != round2(line.amount)) {
        crate::filings::ensure_books_open(&st.db, ctx.id, [day, line.date]).await?;
        reconciliation::ensure_open_in(tx, ctx, account, day.min(line.date)).await?;
        if data.status() != "unmatched" {
            return Err(AppError::conflict(
                "feed_line_changed",
                "The statement changed a notified amount or date. Reset the line and sync again.",
            ));
        }
        data.amount = round2(line.amount);
        data.balance = None;
    }
    if data.status() == "unmatched" {
        data.description = line.description.chars().take(1000).collect();
        if let Some(r) = &line.reference {
            data.reference = Some(r.chars().take(200).collect());
        }
        if let Some(c) = &line.counterparty {
            data.counterparty = Some(c.chars().take(200).collect());
        }
        data.balance = line.balance.or(data.balance);
    }
    data.booked_on = kept.then(|| line.date.to_string());
    data.feed = Some(source.into());
    // Out of its notification batch: undoing that batch (to drop a notified line the statement never brought) must
    // not take the statement's line with it, which the next sync would not bring back past its overlap.
    sqlx::query(
        "UPDATE bank_transactions SET dedupe = $2, alt = dedupe, provisional = false, import_id = NULL, \
         data = $3, date=$4, updated_at = clock_timestamp() WHERE id = $1",
    )
    .bind(id)
    .bind(key)
    .bind(seal_doc(&ctx.dek, "bank_transactions", id, &data))
    .bind(if kept { day } else { line.date })
    .execute(&mut *tx)
    .await?;
    Ok(kept)
}

/// The app's balance of a bank account (opening balance plus every line since the opening date) and
/// its currency, for comparing with the bank's own figure.
pub(crate) async fn book_balance(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<(Decimal, String)> {
    let a = load_account(st, ctx, id).await?;
    let txs = load_txs(st, ctx, Some(id), None).await?;
    let (lines, today) = (txs.iter().collect::<Vec<_>>(), crate::filings::today());
    if in_books_until(&a, &lines, today).is_some_and(|day| day < today) {
        let row = account_row(st, ctx, id).await?;
        if let Some(held) = row["balance"].as_str().and_then(|x| x.parse().ok()) {
            return Ok((held, a.currency));
        }
    }
    Ok((balance(&a, &lines, today), a.currency))
}

/// A feed line's key on its account: the same line of the same account at the bank always has it.
fn feed_key(salt: &str, source: &str, id: &str) -> Vec<u8> {
    crypto::sha256(format!("{salt}|feed|{source}|{id}").as_bytes()).to_vec()
}

/// The date of the newest statement line on a bank account up to today, if any, and of the newest one that came from
/// elsewhere than feed `source` (a statement file, another feed): where a live feed takes over. A notified line does not
/// count (its statement still has to bring it, and the postings the bank did not notify), nor does one entered by hand or
/// dated ahead: the statement brings those days whole.
/// The day is the bank's: a line reconciled as notified keeps its own when the statement books it on another.
// shortcut: a line of a feed that did not keep its source counts as this one's until the feed's keys say otherwise.
pub(crate) async fn last_line_dates(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    source: &str,
) -> AppResult<(Option<Date>, Option<Date>)> {
    let rows = sqlx::query("SELECT id, data FROM bank_imports WHERE company_id = $1 AND account_id = $2")
        .bind(ctx.id)
        .bind(id)
        .fetch_all(&st.db)
        .await?;
    let mut elsewhere = HashSet::new();
    for r in &rows {
        let import: Uuid = r.get("id");
        let batch: Value = open_doc(&ctx.dek, "bank_imports", import, r.get::<Vec<u8>, _>("data").as_slice())?;
        let fed = matches!(batch["format"].as_str(), Some("feed" | "notification"));
        if !fed || batch["source"].as_str().is_some_and(|s| s != source) {
            elsewhere.insert(import);
        }
    }
    let today = crate::filings::today();
    let mut txs = load_txs(st, ctx, Some(id), None).await?;
    txs.retain(|t| !t.provisional && !t.data.manual && t.data.booked(t.date) <= today);
    let other = |t: &&Tx| match &t.data.feed {
        Some(feed) => feed != source,
        None => t.import_id.is_some_and(|i| elsewhere.contains(&i)),
    };
    let booked = |t: &Tx| t.data.booked(t.date);
    let other = txs.iter().filter(other).map(booked).max();
    Ok((txs.iter().map(booked).max(), other))
}

/// Whether one of the feed's `lines` is a line the account already has on `day`: the feed that brought it, read again
/// after its bank was connected anew.
pub(crate) async fn fed_on(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    source: &str,
    lines: &[FeedLine],
    day: Date,
) -> AppResult<bool> {
    let a = load_account(st, ctx, id).await?;
    let keys: Vec<Vec<u8>> = lines.iter().map(|l| feed_key(&a.salt, source, &l.id)).collect();
    let rows: Vec<(Uuid, Date, Vec<u8>)> = sqlx::query_as(
        "SELECT id, date, data FROM bank_transactions WHERE account_id = $1 AND company_id = $2 AND dedupe = ANY($3) \
         AND NOT provisional AND voided_at IS NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(keys)
    .fetch_all(&st.db)
    .await?;
    for (id, date, data) in rows {
        if open_doc::<TxData>(&ctx.dek, "bank_transactions", id, &data)?.booked(date) == day {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A line categorised to `account` (a tax payable account: `tax_account`), its amount in AED, signed (money in
/// positive); `422 bank_tx_id: invalid` for any other line.
pub(crate) async fn tax_line(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    account: &str,
) -> AppResult<Decimal> {
    let row = sqlx::query(
        "SELECT t.id, t.account_id, t.import_id, t.date, t.data, t.provisional, t.updated_at, a.data AS account_data \
         FROM bank_transactions t JOIN bank_accounts a ON a.id=t.account_id AND a.company_id=t.company_id \
         WHERE t.id=$1 AND t.company_id=$2 AND t.voided_at IS NULL AND t.status='categorised' FOR UPDATE OF t",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::field("bank_tx_id", "invalid"))?;
    let t = decode_tx(ctx, &row)?;
    if t.data.status() != "categorised" || !t.data.splits.is_empty() || t.data.account.as_deref() != Some(account) {
        return Err(AppError::field("bank_tx_id", "invalid"));
    }
    let a = open_doc(&ctx.dek, "bank_accounts", t.account_id, row.get::<Vec<u8>, _>("account_data").as_slice())?;
    Ok(round2(t.data.amount * t.rate(&a)))
}

/// The matched lines that paid purchase `id` (read before the transaction that moves them: `move_expense_link`).
pub(crate) struct Paying(Vec<Tx>);

pub(crate) async fn lines_paying(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Paying> {
    let all = load_txs(st, ctx, None, Some("matched")).await?;
    Ok(Paying(all.into_iter().filter(|t| t.data.links.iter().any(|l| l.kind == "expense" && l.id == id)).collect()))
}

/// Points the matches of `lines` from purchase `from` to its corrected copy `to`, in the caller's transaction (B100:
/// reverse and re-enter a reconciled purchase). A line changed since it was read answers `409 already_reconciled`.
pub(crate) async fn move_expense_link(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    lines: Paying,
    from: Uuid,
    to: Uuid,
    label: &str,
) -> AppResult<()> {
    for mut t in lines.0 {
        for l in t.data.links.iter_mut().filter(|l| l.kind == "expense" && l.id == from) {
            (l.id, l.label) = (to, label.to_string());
        }
        t.data.created_expense = t.data.created_expense.map(|id| if id == from { to } else { id });
        save_line(&mut *tx, ctx, &mut t, "matched").await?;
    }
    Ok(())
}

/// Expenses a matched bank line paid.
pub(crate) async fn linked_expenses(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashSet<Uuid>> {
    Ok(load_txs(st, ctx, None, Some("matched"))
        .await?
        .into_iter()
        .flat_map(|t| t.data.links.into_iter().filter(|l| l.kind == "expense").map(|l| l.id))
        .collect())
}

/// A claimed line blocks cancellation, but only a completed match can settle a batch.
/// The same bill may already have payments from before the batch was made.
pub(crate) async fn batch_links(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    batch: Uuid,
) -> AppResult<HashMap<Uuid, Option<Decimal>>> {
    let mut links = HashMap::new();
    for t in load_txs_in(&mut *db, ctx, None, Some("matched")).await? {
        for l in t.data.links.into_iter().filter(|l| l.kind == "expense" && l.batch == Some(batch)) {
            links.insert(l.id, (l.amount, l.payment_id, t.id));
        }
    }
    let ids: Vec<_> = links.keys().copied().collect();
    let mut result = HashMap::from_iter(ids.iter().map(|id| (*id, None)));
    for e in expenses::load_ids_in(db, ctx, &ids).await? {
        let (amount, pid, line) = links[&e.id];
        if e.data.paid().iter().any(|p| Some(p.id) == pid && p.by == Some(line) && p.amount == amount.abs()) {
            result.insert(e.id, Some(amount));
        } else if pid.is_none() && legacy_settled(&e, line) {
            // Matched before bills had payments (the public release): the line settled the bill whole, as the batch
            // asked (its credit notes negative).
            let whole = e.payable_amount();
            result.insert(e.id, Some(if e.data.credit_note { -whole } else { whole }));
        }
    }
    Ok(result)
}

/// The payments bank lines `lines` recorded on the bills of a payment batch, each with its batch.
pub(crate) async fn batch_payments(st: &AppState, ctx: &CompanyCtx, lines: &[Uuid]) -> AppResult<HashMap<Uuid, Uuid>> {
    let rows = sqlx::query(
        "SELECT id, account_id, import_id, date, data, provisional, updated_at FROM bank_transactions \
         WHERE company_id = $1 AND id = ANY($2)",
    )
    .bind(ctx.id)
    .bind(lines)
    .fetch_all(&st.db)
    .await?;
    let mut out = HashMap::new();
    for r in &rows {
        out.extend(decode_tx(ctx, r)?.data.links.iter().filter_map(|l| l.payment_id.zip(l.batch)));
    }
    Ok(out)
}

/// A bill a batch line settled before its link kept the payment's id: paid by that line (an imported bill's payment
/// under the bill's own id), or still paid the old way, by its paid date (`ExpenseData::upgrade`).
fn legacy_settled(e: &expenses::StoredExpense, line: Uuid) -> bool {
    e.data.paid().iter().any(|p| p.by == Some(line) || (p.by.is_none() && p.id == e.id))
        || (e.data.paid().is_empty() && !e.is_bill() && e.data.paid_at.is_some())
}

/// A bank account supplier payments are made from (not a credit card, not archived).
pub(crate) struct Payer {
    pub name: String,
    pub iban: Option<String>,
    pub bic: Option<String>,
    pub currency: String,
    pub rate: Decimal,
    /// Its ledger code (cheques drawn on it are paid from there).
    pub code: String,
    pub bank: Option<String>,
}

pub(crate) async fn payer(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Payer> {
    as_payer(load_account(st, ctx, id).await.map_err(|_| AppError::field("account_id", "invalid"))?)
}

pub(crate) async fn payer_locked(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Payer> {
    as_payer(lock_account(db, ctx, id).await?)
}

fn as_payer(a: AccountData) -> AppResult<Payer> {
    if a.card() || a.clearing() || a.cash() || a.archived {
        return Err(AppError::field("account_id", "invalid"));
    }
    Ok(Payer {
        rate: a.rate(),
        name: a.name,
        iban: a.iban,
        bic: a.bic,
        currency: a.currency,
        code: a.ledger_code,
        bank: a.bank,
    })
}

/// An account's ledger code: where money paid into it is recorded.
pub(crate) async fn ledger_code(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    Ok(load_account(st, ctx, id).await?.ledger_code)
}

/// An app bank account's bank and BIC (`virtual_accounts::payee` prints them with a virtual account's IBAN); none once
/// the account is gone.
pub(crate) async fn bank_details(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
) -> AppResult<(Option<String>, Option<String>)> {
    match load_account(st, ctx, id).await {
        Ok(a) => Ok((a.bank, a.bic)),
        Err(AppError::Api { code: "not_found", .. }) => Ok((None, None)),
        Err(e) => Err(e),
    }
}

/// The company's bank accounts (id, name, currency), for mapping feed accounts (a cash float has no bank).
pub(crate) async fn account_names(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, String, String)>> {
    Ok(load_accounts(st, ctx)
        .await?
        .into_iter()
        .filter(|(_, a)| !a.archived && !a.cash())
        .map(|(id, a)| (id, a.name, a.currency))
        .collect())
}

fn balance(a: &AccountData, lines: &[&Tx], to: Date) -> Decimal {
    let since = a.opening_date.as_deref().and_then(v::parse_date);
    if since.is_some_and(|s| s > to) {
        return Decimal::ZERO;
    }
    let counted = lines.iter().filter(|t| t.date <= to && since.is_none_or(|s| t.date >= s));
    a.opening_balance + counted.map(|t| t.data.amount).sum::<Decimal>()
}

#[derive(Deserialize)]
struct AccountQuery {
    offset: Option<usize>,
    q: Option<String>,
    line: Option<Uuid>,
    account_id: Option<Uuid>,
    status: Option<String>,
    limit: Option<usize>,
}

async fn list_imports(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AccountQuery>,
) -> AppResult<Json<Value>> {
    let rows = sqlx::query(
        "SELECT i.id, i.account_id, i.data, i.created_at, \
                (SELECT count(*) FROM bank_transactions t WHERE t.import_id = i.id AND t.status IN ('matched', 'categorised')) AS reconciled \
         FROM bank_imports i WHERE i.company_id = $1 AND ($2::uuid IS NULL OR i.account_id = $2) ORDER BY i.created_at DESC LIMIT 100",
    )
    .bind(ctx.id)
    .bind(q.account_id)
    .fetch_all(&st.db)
    .await?;
    let list: AppResult<Vec<Value>> = rows
        .iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let mut data: Value = open_doc(&ctx.dek, "bank_imports", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            data.as_object_mut().expect("object").remove("source"); // the bank's own id of the account
            data["id"] = json!(id);
            data["account_id"] = json!(r.get::<Uuid, _>("account_id"));
            data["created_at"] = json!(crate::rfc3339(r.get("created_at")));
            data["reconciled"] = json!(r.get::<i64, _>("reconciled"));
            Ok(data)
        })
        .collect();
    Ok(Json(json!(list?)))
}

async fn undo_import(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    // Checked on locked lines: a match or categorisation meanwhile waits, then finds its line gone or
    // voided (its version moves on) and gets a 409.
    sqlx::query("SELECT 1 FROM bank_transactions WHERE import_id = $1 AND company_id = $2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    let reconciled: Option<i64> = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM bank_transactions t WHERE t.import_id = i.id AND t.status IN ('matched', 'categorised')) \
         FROM bank_imports i WHERE i.id = $1 AND i.company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    match reconciled {
        None => return Err(AppError::not_found()),
        Some(n) if n > 0 => {
            return Err(AppError::conflict("reconciled", "Undo the reconciled lines of this import first"));
        }
        _ => {}
    }
    // Its lines are the statement a signed-off reconciliation shows (B078).
    let first: Option<(Uuid, Date)> = sqlx::query_as(
        "SELECT account_id, min(date) FROM bank_transactions WHERE import_id = $1 AND company_id = $2 GROUP BY account_id",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((account, date)) = first {
        reconciliation::ensure_open_in(&mut tx, &ctx, account, date).await?;
    }
    // Lines with an amendment history were reconciled, categorised or ignored at some point: record
    // retention keeps them, voided (out of lists, balances and matching), with that history. Their
    // duplicate key is freed, so importing the statement again brings them back as new lines. The other
    // lines never changed and go with the import.
    let kept: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE bank_transactions t SET import_id = NULL, voided_at = now(), dedupe = uuid_send(t.id), \
         alt = NULL, refkey = NULL, provisional = false, updated_at = clock_timestamp() \
         WHERE t.import_id = $1 AND t.company_id = $2 AND EXISTS (SELECT 1 FROM revisions r \
         WHERE r.company_id = $2 AND r.kind = 'bank_transactions' AND r.record_id = t.id) RETURNING t.id",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM bank_imports WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "bank.import_undone", json!({ "import_id": id, "kept": kept })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Transactions
// ---------------------------------------------------------------------------

fn tx_json(t: &Tx) -> Value {
    json!({
        "id": t.id, "account_id": t.account_id, "import_id": t.import_id, "date": t.date.to_string(),
        "amount": t.data.amount, "description": t.data.description, "reference": t.data.reference, "aggregate": t.data.aggregate,
        "counterparty": t.data.counterparty, "balance": t.data.balance, "status": t.data.status(),
        "transfer_peer": t.data.transfer_peer,
        "links": t.data.links, "account": t.data.account, "by": t.data.by, "note": t.data.note, "vat": t.data.vat,
        "splits": t.data.splits, "difference": t.data.difference, "manual": t.data.manual, "facility": t.data.facility,
        "einvoice_reason": t.data.einvoice_reason, "dims": t.data.dims, "provisional": t.provisional,
        "booked_on": t.data.booked_on,
    })
}

async fn list_transactions(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AccountQuery>,
) -> AppResult<Json<Value>> {
    let status = q.status.filter(|s| ["unmatched", "matched", "categorised", "ignored"].contains(&s.as_str()));
    let archived: Vec<Uuid> = if q.account_id.is_none() && q.line.is_none() {
        load_accounts(&st, &ctx).await?.into_iter().filter(|(_, a)| a.archived).map(|(id, _)| id).collect()
    } else {
        Vec::new()
    };
    let limit = q.limit.unwrap_or(1000).min(5000);
    let offset = q.offset.unwrap_or_default();
    let query = q.q.unwrap_or_default().trim().to_lowercase();
    // Search needs plaintext. Otherwise fetch just the sealed rows on the requested page.
    // Count and page share a snapshot, even for an offset past the last transaction.
    let paging = query.is_empty();
    let rows = sqlx::query(
        "WITH hits AS (
           SELECT id, date, created_at FROM bank_transactions
           WHERE company_id=$1 AND voided_at IS NULL AND ($2::uuid IS NULL OR account_id=$2)
           AND ($3::text IS NULL OR status=$3) AND ($4::uuid IS NULL OR id=$4) AND account_id <> ALL($5)
         ), page AS (
           SELECT id FROM hits ORDER BY date DESC,created_at DESC,id DESC LIMIT $6 OFFSET $7
         )
         SELECT totals.n,t.id,t.account_id,t.import_id,t.date,t.data,t.provisional,t.updated_at
         FROM (SELECT count(*) AS n FROM hits) totals LEFT JOIN page ON true
         LEFT JOIN bank_transactions t ON t.id=page.id AND t.company_id=$1
         ORDER BY t.date DESC,t.created_at DESC,t.id DESC",
    )
    .bind(ctx.id)
    .bind(q.account_id)
    .bind(status)
    .bind(q.line)
    .bind(archived)
    .bind(paging.then_some(limit as i64))
    .bind(if paging { i64::try_from(offset).unwrap_or(i64::MAX) } else { 0 })
    .fetch_all(&st.db)
    .await?;
    let mut total = if paging { rows.first().map_or(0, |r| r.get::<i64, _>("n") as usize) } else { 0 };
    let mut items = Vec::new();
    for row in &rows {
        if row.get::<Option<Uuid>, _>("id").is_none() {
            break;
        }
        let t = decode_tx(&ctx, row)?;
        let d = &t.data;
        if !query.is_empty()
            && !format!(
                "{} {} {} {}",
                d.description,
                d.counterparty.as_deref().unwrap_or(""),
                d.reference.as_deref().unwrap_or(""),
                d.amount
            )
            .to_lowercase()
            .contains(&query)
        {
            continue;
        }
        if paging || (total >= offset && items.len() < limit) {
            items.push(tx_json(&t));
        }
        if !paging {
            total += 1;
        }
    }
    Ok(Json(json!({"total":total,"items":items})))
}

// --- Suggestions ------------------------------------------------------------

/// Words that say nothing about who a company is.
const STOP: [&str; 14] = [
    "LLC",
    "FZE",
    "FZCO",
    "FZLLC",
    "TRADING",
    "GENERAL",
    "COMPANY",
    "GROUP",
    "SERVICES",
    "INTERNATIONAL",
    "SOLE",
    "ESTABLISHMENT",
    "PAYMENT",
    "TRANSFER",
];

pub(crate) fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_uppercase).collect()
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .map(str::to_uppercase)
        .filter(|w| w.chars().count() >= 4 && !STOP.contains(&w.as_str()))
        .collect()
}

struct InvoiceCandidate {
    id: Uuid,
    number: String,
    customer: String,
    due: Decimal,
    currency: String,
    /// AED per unit of its currency.
    rate: Decimal,
    issued: Date,
    customer_id: Option<Uuid>,
}

struct ExpenseCandidate {
    id: Uuid,
    supplier: String,
    number: Option<String>,
    gross: Decimal,
    currency: String,
    /// AED per unit of its currency.
    rate: Decimal,
    date: Date,
    /// A bill, which a line pays (anything else is linked as it was paid).
    bill: bool,
}

/// Open documents a line can be matched to.
#[derive(Default)]
struct Book {
    /// Keep virtual-account owners even when their last open invoice has just been paid.
    virtual_accounts: HashMap<Uuid, Vec<crate::virtual_accounts::Identifier>>,
    invoices: Vec<InvoiceCandidate>,
    expenses: Vec<ExpenseCandidate>,
    /// Approved expense claims to reimburse: claimant as `supplier`, claim number, AED total.
    claims: Vec<ExpenseCandidate>,
    /// Supplier credit notes with money still to come back: a receipt of the supplier settles them.
    credit_notes: Vec<ExpenseCandidate>,
    /// Money a bank facility expects to move (`facilities::expected`): a loan's drawdown and instalments, margins.
    facilities: Vec<crate::facilities::Expected>,
    /// Marketplace payouts no line matched yet (AED; negative when the seller pays the marketplace).
    payouts: Vec<crate::marketplaces::PayoutRef>,
    /// Supplier payment batches the bank may have paid (one debit for the batch).
    batches: Vec<crate::supplier_payments::Candidate>,
    /// Receipts recorded on invoices (refunds on credit notes) that no line reconciled yet (B064).
    receipts: Vec<Receipt>,
    /// Unmatched lines of the company's own accounts, the other leg of a transfer between them (B062: a payment
    /// provider's payout): `(line, account ledger code, account name, AED signed, date)`.
    legs: Vec<(Uuid, String, String, Decimal, Date)>,
    /// Cheques of the register waiting for the bank (B085).
    cheques: Vec<crate::cheques::Open>,
}

/// A payment recorded on a document that a bank line may be: money in on an invoice or a supplier's credit note, money
/// out on a bill or a credit note.
#[derive(Clone)]
struct Receipt {
    doc: Uuid,
    /// Recorded on a purchase.
    bought: bool,
    customer_id: Option<Uuid>,
    cutover: Option<Date>,
    payment: Uuid,
    number: String,
    customer: String,
    /// Positive in, negative out, in `currency`.
    amount: Decimal,
    currency: String,
    date: Date,
    /// Its ledger account now; `in_hand`: cash or undeposited funds, waiting for a deposit.
    account: String,
    in_hand: bool,
    reference: Option<String>,
}

impl Receipt {
    /// The document's number, or whose it is.
    fn label(&self) -> String {
        if self.number.is_empty() { self.customer.clone() } else { self.number.clone() }
    }

    /// It in its document's currency and, when that is another, what it was worth in AED: a line in dirhams shows that. Money
    /// still in hand is deposited in its own currency.
    fn also_in_aed(self, rate: Decimal) -> impl Iterator<Item = Receipt> {
        let aed = (self.currency != AED && !self.in_hand).then(|| Receipt {
            currency: AED.into(),
            amount: round2(self.amount * rate),
            ..self.clone()
        });
        std::iter::once(self).chain(aed)
    }

    fn available(&self, date: Date, currency: &str) -> bool {
        self.currency == currency && self.cutover.is_none_or(|cut| self.date > cut && date > cut)
    }
}

/// The bank line of each matched marketplace payout: payout id → (line id, booking date).
pub async fn payout_lines(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, (Uuid, Date)>> {
    Ok(load_txs(st, ctx, None, Some("categorised"))
        .await?
        .into_iter()
        .filter_map(|t| t.data.payout.map(|p| (p, (t.id, t.date))))
        .collect())
}

async fn load_book(st: &AppState, ctx: &CompanyCtx) -> AppResult<Book> {
    let customers = invoices::customer_map(st, ctx).await?;
    let all = invoices::load_all(st, ctx).await?;
    let virtual_accounts = crate::virtual_accounts::identifiers(st, ctx).await?;
    let invoices = all
        .iter()
        .filter(|s| s.issued() && s.kind == "invoice")
        .filter_map(|s| {
            let due = s.doc.totals().due;
            (due > Decimal::ZERO).then(|| InvoiceCandidate {
                id: s.id,
                number: s.number.clone().unwrap_or_default(),
                customer: s.customer_name(&customers).to_string(),
                due,
                currency: s.doc.input.currency.clone(),
                rate: s.doc.fx(),
                issued: v::parse_date(&s.doc.input.issue_date).unwrap_or(Date::MIN),
                customer_id: s.doc.input.customer_id,
            })
        })
        .collect();
    let linked: HashSet<Uuid> = load_txs(st, ctx, None, Some("matched"))
        .await?
        .into_iter()
        .flat_map(|t| t.data.links.into_iter().filter(|l| l.kind == "expense").map(|l| l.id))
        .collect();
    let batched = crate::supplier_payments::live_items(st, ctx).await?;
    let candidate = |e: &expenses::StoredExpense| ExpenseCandidate {
        id: e.id,
        supplier: e.data.supplier_name.clone(),
        number: e.data.document_number.clone(),
        gross: if e.is_bill() { e.open_balance() } else { to_supplier(&e.data) },
        currency: e.data.currency.clone(),
        rate: e.data.fx(),
        date: v::parse_date(&e.data.date).unwrap_or(Date::MIN),
        bill: e.is_bill(),
    };
    let all_expenses = expenses::load_range(st, ctx, None, None).await?;
    let expenses = all_expenses
        .iter()
        // An employee paid an expense claim's receipts: the claim is what the bank pays back. A marketplace
        // kept its fees from the payout: the payout is what reaches the bank. A bill in a payment batch that
        // waits for its approval is not paid yet. A purchase paid from a cash float never left a bank (B080).
        // A bill is suggested while something is left to pay (lines may pay it in parts), for what is left; a bill a
        // batch's credit notes cover is settled when the batch is sent, never by a line of its own.
        .filter(|e| {
            (if e.is_bill() { e.open_balance() > Decimal::ZERO } else { !linked.contains(&e.id) })
                && !e.data.credit_note
                && !matches!(e.data.payment_method.as_deref(), Some("employee" | "marketplace"))
                && !e.data.paid_account.as_deref().is_some_and(cash_code)
                && batched.get(&e.id).is_none_or(|i| i.status != "pending" && !i.covered)
        })
        .map(candidate)
        .collect();
    // Money back on a supplier credit note: one still open and in no payment batch (a batch sets it off).
    let credit_notes = all_expenses
        .iter()
        .filter(|e| e.data.credit_note && e.is_bill() && e.booked() && e.open_balance() > Decimal::ZERO)
        .filter(|e| !batched.contains_key(&e.id))
        .map(candidate)
        .collect();
    let claims = crate::claims::open_for_bank(st, ctx)
        .await?
        .into_iter()
        .map(|(id, supplier, number, gross, date)| ExpenseCandidate {
            id,
            supplier,
            number: Some(number),
            gross,
            currency: AED.into(),
            rate: Decimal::ONE,
            date,
            bill: false,
        })
        .collect();
    let matched = payout_lines(st, ctx).await?;
    let payouts =
        crate::marketplaces::payouts(st, ctx).await?.into_iter().filter(|p| !matched.contains_key(&p.id)).collect();
    let batches = crate::supplier_payments::payable_batches(st, ctx).await?;
    let reconciled = reconciled_payments(st, ctx).await?;
    let receipts = all
        .iter()
        .filter(|s| s.issued() && ["invoice", "credit_note"].contains(&s.kind.as_str()))
        .flat_map(|s| {
            let sign = if s.kind == "invoice" { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
            let customer = s.customer_name(&customers).to_string();
            s.doc
                .payments
                .iter()
                .filter(|p| bank_receipt(p) && p.deposit.is_none())
                .filter(|p| !reconciled.contains(s.id, p))
                .filter_map(move |p| {
                    let account = ledger::payment_account(p).to_string();
                    let receipt = Receipt {
                        doc: s.id,
                        bought: false,
                        customer_id: s.doc.input.customer_id,
                        cutover: s.imported,
                        payment: p.id,
                        number: s.number.clone().unwrap_or_default(),
                        customer: customer.clone(),
                        amount: sign * p.amount,
                        currency: s.doc.input.currency.clone(),
                        date: v::parse_date(&p.date)?,
                        in_hand: ledger::in_hand(&account),
                        account,
                        reference: p.reference.clone(),
                    };
                    Some(receipt.also_in_aed(p.rate.unwrap_or(s.doc.fx())))
                })
                .flatten()
        })
        .chain(all_expenses.iter().filter(|e| e.is_bill() && e.booked()).flat_map(|e| {
            let sign = if e.data.credit_note { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
            e.data
                .paid()
                .iter()
                .filter(|p| typed_on_bank(p))
                .filter_map(move |p| {
                    let receipt = Receipt {
                        doc: e.id,
                        bought: true,
                        customer_id: None,
                        cutover: e.imported,
                        payment: p.id,
                        number: e.data.document_number.clone().unwrap_or_default(),
                        customer: e.data.supplier_name.clone(),
                        amount: sign * p.amount,
                        currency: e.data.currency.clone(),
                        date: v::parse_date(&p.date)?,
                        in_hand: false,
                        account: p.ledger_account()?.to_string(),
                        reference: p.reference.clone(),
                    };
                    Some(receipt.also_in_aed(p.rate.unwrap_or(e.data.fx())))
                })
                .flatten()
        }))
        .collect();
    let accounts: HashMap<Uuid, AccountData> = load_accounts(st, ctx).await?.into_iter().collect();
    let legs = load_txs(st, ctx, None, Some("unmatched"))
        .await?
        .into_iter()
        .filter_map(|t| {
            let a = accounts.get(&t.account_id).filter(|a| !a.archived)?;
            Some((t.id, a.ledger_code.clone(), a.name.clone(), round2(t.data.amount * a.rate()), t.date))
        })
        .collect();
    let facilities = crate::facilities::expected(st, ctx).await?;
    let cheques = crate::cheques::open_for_bank(st, ctx).await?;
    let mut book = Book {
        virtual_accounts,
        invoices,
        expenses,
        claims,
        credit_notes,
        facilities,
        payouts,
        batches,
        receipts,
        legs,
        cheques,
    };
    // Only documents of the areas this member sees (`access.rs`): the bank area alone shows neither.
    if !ctx.reaches(Area::Sales, false) {
        book.virtual_accounts.clear();
        book.invoices.clear();
        book.payouts.clear(); // marketplace settlements are sales
        book.receipts.retain(|r| r.bought);
        book.cheques.retain(|c| !c.incoming);
    }
    if !ctx.reaches(Area::Purchases, false) {
        book.expenses.clear();
        book.claims.clear();
        book.credit_notes.clear();
        book.batches.clear();
        book.receipts.retain(|r| !r.bought);
        book.cheques.retain(|c| c.incoming);
    }
    Ok(book)
}

/// What the supplier is paid, in the expense's currency: self-assessed VAT is owed to the FTA instead.
pub(crate) fn to_supplier(d: &ExpenseData) -> Decimal {
    d.parts().iter().map(|p| p.net_amount + if p.treatment == "standard" { p.vat_amount } else { Decimal::ZERO }).sum()
}

/// Whether the ledger books the expense's payment on the bank (`ledger::expense_postings`): not while it
/// waits for approval, was rejected or reversed, nor when it was paid in cash.
fn books_on_bank(e: &expenses::StoredExpense) -> bool {
    e.booked()
        && ledger::expense_postings(e, ledger::Basis::Cash)
            .iter()
            .flat_map(|p| &p.lines)
            .any(|l| bank_code_ok(&l.account))
}

#[derive(Serialize, Clone, Debug)]
struct Candidate {
    kind: &'static str,
    id: Uuid,
    label: String,
    detail: String,
    /// Amount to allocate (open invoice balance, or expense total).
    amount: Decimal,
    score: u32,
    confidence: &'static str,
    reasons: Vec<&'static str>,
    /// A `payroll_return`'s employee.
    #[serde(skip_serializing_if = "Option::is_none")]
    employee_id: Option<Uuid>,
    /// A `payment` candidate's recorded payment (on document `id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    payment_id: Option<Uuid>,
    /// Several recorded payments the line is together (a deposit of cheques, a provider's day of card payments): the
    /// links to send.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    links: Vec<Value>,
    /// A `facility` candidate's movement (`facilities::PARTS`).
    #[serde(skip_serializing_if = "Option::is_none")]
    part: Option<&'static str>,
    /// A loan `instalment`'s principal outstanding as the app shows it: what a final settlement's principal leaves of
    /// it is booked against interest.
    #[serde(skip_serializing_if = "Option::is_none")]
    outstanding: Option<Decimal>,
    /// A variable-rate loan's instalment: matched only with the interest of the bank's statement (`facilities::plan`),
    /// so never accepted by itself (`clear_winner`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    interest_required: bool,
    /// A document in another currency than the account's: `amount` is in this one, and the link names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    currency: Option<String>,
}

/// Ranks open documents for one line (`id`, on the account with ledger code `code`): amount, document number and name
/// in the bank text, dates.
fn suggest(
    d: &TxData,
    (id, date): (Uuid, Date),
    (account, currency, code): (Uuid, &str, &str),
    book: &Book,
) -> Vec<Candidate> {
    if d.aggregate {
        return Vec::new();
    }
    let text = d.text();
    let text_words = words(&text);
    // Compare whole alphanumeric runs, allowing internal formatting (INV-00004, spaced IBANs).
    let tokens: Vec<_> =
        text.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).map(str::to_uppercase).collect();
    let contains_id = |id: &str| {
        tokens.iter().enumerate().any(|(i, _)| {
            let mut rest = id;
            for token in &tokens[i..] {
                let Some(tail) = rest.strip_prefix(token.as_str()) else {
                    return false;
                };
                if tail.is_empty() {
                    return true;
                }
                rest = tail;
            }
            false
        })
    };
    let has_name = |name: &str| words(name).iter().any(|w| text_words.contains(w));
    let has_number = |n: &str| {
        let n = norm(n);
        n.len() >= 3 && contains_id(&n)
    };
    // Resolve the destination before scoring amounts. A named invoice or receipt for a
    // different customer must never win over the virtual account, even for an exact amount.
    let names = |(id, on): &crate::virtual_accounts::Identifier| on.is_none_or(|a| a == account) && contains_id(id);
    let mut owners = book.virtual_accounts.iter().filter(|(_, ids)| ids.iter().any(names)).map(|(id, _)| *id);
    let owner = if d.amount > Decimal::ZERO { owners.next() } else { None };
    let belongs = |customer| owner.is_none() || customer == owner;
    if owner.is_some()
        && (owners.next().is_some()
            || book.invoices.iter().any(|i| !belongs(i.customer_id) && has_number(&i.number))
            || book.receipts.iter().any(|r| {
                !belongs(r.customer_id) && (has_number(&r.number) || r.reference.as_deref().is_some_and(has_number))
            }))
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    if d.amount > Decimal::ZERO {
        // Money back from a supplier on its credit note.
        for e in book.credit_notes.iter().filter(|e| e.currency == currency) {
            let (mut score, mut reasons) = (0i32, vec!["credit_note"]);
            if d.amount == e.gross {
                score += 50;
                reasons.push("amount");
            }
            if has_name(&e.supplier) {
                score += 25;
                reasons.push("name");
            }
            if e.number.as_deref().is_some_and(has_number) {
                score += 20;
                reasons.push("number");
            }
            if score >= 50 && reasons.contains(&"amount") {
                out.push(candidate("expense", e.id, e.supplier.clone(), e.date.to_string(), e.gross, score, reasons));
            }
        }
        for inv in book.invoices.iter().filter(|i| i.currency == currency && belongs(i.customer_id)) {
            let (mut score, mut reasons) = (0i32, Vec::new());
            if d.amount == inv.due {
                score += 50;
                reasons.push("amount");
            } else if d.amount < inv.due {
                score += 10;
                reasons.push("partial");
            }
            if has_number(&inv.number) {
                score += 40;
                reasons.push("number");
            }
            if has_name(&inv.customer) {
                score += 20;
                reasons.push("name");
            }
            // Paid into the customer's own virtual account: the bank line names it (docs/VIRTUAL-ACCOUNTS.md).
            if owner.is_some() {
                score += 40;
                reasons.push("virtual_account");
            }
            if date < inv.issued {
                score -= 10;
            }
            if score >= 30 {
                out.push(candidate(
                    "invoice",
                    inv.id,
                    inv.number.clone(),
                    inv.customer.clone(),
                    inv.due,
                    score,
                    reasons,
                ));
            }
        }
    } else {
        let paid = -d.amount;
        let docs = book.expenses.iter().map(|e| ("expense", e)).chain(book.claims.iter().map(|c| ("claim", c)));
        for (kind, e) in docs.filter(|(_, e)| e.currency == currency) {
            let (mut score, mut reasons) = (0i32, Vec::new());
            if paid == e.gross {
                score += 50;
                reasons.push("amount");
            } else if (paid - e.gross).abs() * Decimal::ONE_HUNDRED <= e.gross {
                score += 30;
                reasons.push("amount_close");
            }
            let days = (date - e.date).whole_days().abs();
            if days <= 5 {
                score += 20 - 2 * days as i32;
                reasons.push("date");
            } else if days > 45 {
                score -= 15;
            }
            if has_name(&e.supplier) {
                score += 25;
                reasons.push("name");
            }
            if e.number.as_deref().is_some_and(has_number) {
                score += 20;
                reasons.push("number");
            }
            if score >= 40 && reasons.iter().any(|r| r.starts_with("amount")) {
                let label = match (kind, &e.number) {
                    ("claim", Some(n)) => format!("{n} · {}", e.supplier),
                    _ => e.supplier.clone(),
                };
                out.push(candidate(kind, e.id, label, e.date.to_string(), e.gross, score, reasons));
            }
        }
        // A supplier payment batch the bank booked as one debit: its exact total, near its date.
        for b in book.batches.iter().filter(|b| b.currency == currency && b.total == paid) {
            let (mut score, mut reasons) = (60i32, vec!["amount"]);
            let days = (date - b.date).whole_days().abs();
            if days <= 5 {
                score += 20 - 2 * days as i32;
                reasons.push("date");
            } else if days > 30 {
                score -= 15;
            }
            if has_number(&b.number) {
                score += 20;
                reasons.push("number");
            }
            out.push(candidate("batch", b.id, b.number.clone(), b.date.to_string(), b.total, score, reasons));
        }
    }
    // An open document in another currency, paid in dirhams at the bank's own rate: named in the text and worth the line
    // within 5% at its rate. Never accepted without a person, who sees both amounts.
    if currency == AED {
        let (incoming, paid) = (d.amount > Decimal::ZERO, d.amount.abs());
        let sales = (book.invoices.iter().filter(|_| incoming))
            .map(|i| ("invoice", i.id, i.number.as_str(), i.customer.as_str(), i.due, &i.currency, i.rate));
        let bills = (book.expenses.iter().filter(|e| !incoming && e.bill)).map(|e| {
            (
                "expense",
                e.id,
                e.number.as_deref().unwrap_or_default(),
                e.supplier.as_str(),
                e.gross,
                &e.currency,
                e.rate,
            )
        });
        for (kind, id, number, party, open, of, rate) in sales.chain(bills).filter(|x| x.5 != AED) {
            let (worth, by_number, by_name) = (round2(open * rate), has_number(number), has_name(party));
            if !(by_number || by_name) || (worth - paid).abs() * Decimal::from(20) > worth {
                continue;
            }
            let reasons = [Some("amount_close"), by_number.then_some("number"), by_name.then_some("name")];
            let label = if number.is_empty() { party } else { number };
            let score = 45 + if by_number { 20 } else { 0 } + if by_name { 10 } else { 0 };
            let reasons = reasons.into_iter().flatten().collect();
            let mut c = candidate(kind, id, label.into(), party.into(), open, score, reasons);
            c.currency = Some(of.clone());
            out.push(c);
        }
    }
    // Payments already recorded (B064): a cheque or transfer typed on its invoice, a provider's charge on its clearing
    // account. Alone for the exact amount; together, those of the line's day on its own account (a provider's batch) or
    // all in hand of the 30 days before it (a deposit of the cheques received), when they add up to the line.
    let receipts: Vec<&Receipt> = book
        .receipts
        .iter()
        .filter(|r| r.available(date, currency) && !dispute_line(d) && belongs(r.customer_id))
        .collect();
    for r in receipts.iter().filter(|r| r.amount == d.amount) {
        let (mut score, mut reasons) = (50i32, vec!["amount"]);
        let days = (date - r.date).whole_days().abs();
        if days <= 5 {
            score += 20 - 2 * days as i32;
            reasons.push("date");
        } else if days > 45 {
            score -= 15;
        }
        if r.reference.as_deref().is_some_and(has_number) || has_number(&r.number) {
            score += 30;
            reasons.push("number");
        }
        if has_name(&r.customer) {
            score += 20;
            reasons.push("name");
        }
        if r.account == code {
            score += 10;
        }
        if score >= 50 {
            let mut c = candidate("payment", r.doc, r.label(), r.customer.clone(), r.amount.abs(), score, reasons);
            c.payment_id = Some(r.payment);
            out.push(c);
        }
    }
    let same_day = |bought: bool| {
        let own = receipts.iter().filter(move |r| r.bought == bought && r.date == date);
        own.filter(|r| r.account == code || r.in_hand).collect()
    };
    let sets: [Vec<&&Receipt>; 3] = [
        same_day(false),
        receipts.iter().filter(|r| r.in_hand && r.date <= date && (date - r.date).whole_days() <= 30).collect(),
        same_day(true),
    ];
    for (set, score) in sets.iter().zip([80, 60, 80]) {
        if set.len() < 2 || set.iter().map(|r| r.amount).sum::<Decimal>() != d.amount {
            continue;
        }
        let label = set.iter().map(|r| r.label()).collect::<Vec<_>>().join(", ");
        let mut c =
            candidate("payment", set[0].doc, label, format!("{}", set.len()), d.amount.abs(), score, vec!["amount"]);
        c.links = set.iter().map(|r| json!({ "kind": "payment", "id": r.doc, "payment_id": r.payment })).collect();
        if out.iter().all(|o| o.links != c.links) {
            out.push(c);
        }
    }
    // A cheque of the register the bank paid (B085): its exact amount, the right way, never before its date (Decree-Law
    // 50/2022 Art. 648); its number in the bank's text decides (a deposit slip or a cheque debit carries it).
    for c in book.cheques.iter().filter(|c| c.currency == currency && c.incoming == (d.amount > Decimal::ZERO)) {
        if (!c.incoming && c.account_id != Some(account))
            || c.amount != d.amount.abs()
            || date < c.cheque_date.max(c.held_from)
        {
            continue;
        }
        let (mut score, mut reasons) = (50i32, vec!["amount"]);
        if has_number(&c.number) {
            score += 40;
            reasons.push("number");
        }
        if has_name(&c.party) {
            score += 20;
            reasons.push("name");
        }
        if (date - c.cheque_date).whole_days() <= 7 {
            score += 10;
            reasons.push("date");
        }
        let detail = format!("{} · {}", c.party, c.cheque_date);
        out.push(candidate("cheque", c.id, format!("Cheque {}", c.number), detail, c.amount, score, reasons));
    }
    // The other leg of a transfer between own accounts (a payment provider's payout leaving its clearing account):
    // the same AED the other way within 5 days, as the ledger pairs them (`build_postings`).
    let aed = d.amount; // shortcut: legs compare in the line's own currency, exact for AED accounts (payouts).
    for (leg, leg_code, name, amount, day) in book.legs.iter().filter(|l| l.0 != id && l.1 != code) {
        let days = (date - *day).whole_days().abs();
        if *amount == -aed && days <= 5 && currency == AED {
            let mut c = candidate(
                "transfer",
                *leg,
                name.clone(),
                day.to_string(),
                aed.abs(),
                60 + 20 - 2 * days as i32,
                vec!["amount", "date"],
            );
            c.detail = format!("{leg_code} · {day}");
            out.push(c);
        }
    }
    // Money a bank facility expects (a loan's drawdown or instalment, a margin): its exact amount on its account.
    for f in book.facilities.iter().filter(|f| f.amount == d.amount && f.currency == currency) {
        if f.code.as_deref().is_some_and(|c| c != code) {
            continue;
        }
        let (mut score, mut reasons) = (50i32, vec!["amount"]);
        let days = (date - f.date).whole_days().abs();
        if days <= 5 {
            score += 20 - 2 * days as i32;
            reasons.push("date");
        } else if days > 31 {
            score -= 15;
        }
        if f.words.iter().any(|w| has_name(w) || has_number(w)) {
            score += 20;
            reasons.push("name");
        }
        // A variable rate's instalment is the schedule's estimate: at most medium, and it waits for the interest.
        if f.variable {
            score = score.min(79);
        }
        if score >= 50 {
            let mut c =
                candidate("facility", f.id, f.label.clone(), f.date.to_string(), d.amount.abs(), score, reasons);
            (c.part, c.outstanding, c.interest_required) = (Some(f.part), f.outstanding, f.variable);
            out.push(c);
        }
    }
    // A marketplace payout: the exact amount, near its date, the marketplace or settlement named in the text.
    if currency == AED {
        for p in book.payouts.iter().filter(|p| p.amount == d.amount) {
            let (mut score, mut reasons) = (50i32, vec!["amount"]);
            let days = (date - p.date).whole_days().abs();
            if days <= 7 {
                score += 20 - 2 * days as i32;
                reasons.push("date");
            } else if days > 30 {
                score -= 15;
            }
            if has_name(p.marketplace) {
                score += 25;
                reasons.push("name");
            }
            if p.reference.as_deref().is_some_and(has_number) {
                score += 20;
                reasons.push("number");
            }
            if score >= 50 {
                out.push(candidate(
                    "payout",
                    p.id,
                    p.label.clone(),
                    p.date.to_string(),
                    p.amount.abs(),
                    score,
                    reasons,
                ));
            }
        }
    }
    if owner.is_some() {
        out.retain(|c| matches!(c.kind, "invoice" | "payment"));
    }
    // Automation needs every referenced document, including a lower-ranked partial payment.
    // Only truncate when displaying the suggestions.
    out.sort_by_key(|c| std::cmp::Reverse(c.score));
    out
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BrowseQuery {
    q: Option<String>,
    kind: Option<String>,
}

/// Every open document a line could be matched to (B077 "Find and match"), not only the likely ones: invoices, recorded
/// receipts and supplier credit notes for money in; bills and other purchases, expense claims, payment batches and
/// refunds recorded on credit notes for money out; a bank facility's expected movements either way. Filtered by `q`
/// (number, name or amount) and `kind`; the line's exact amount first, then the nearest dates; at most 50.
fn browse(d: &TxData, date: Date, currency: &str, book: &Book, q: &str, kind: Option<&str>) -> Vec<Candidate> {
    let incoming = d.amount > Decimal::ZERO;
    let mut out: Vec<(Date, Candidate)> = Vec::new();
    let mut add = |day: Date, c: Candidate| out.push((day, c));
    // One in another currency is matched alone, for an amount in its own (`match_locked`).
    let other = |of: &String| (of != currency).then(|| of.clone());
    if incoming {
        for i in &book.invoices {
            let c = candidate("invoice", i.id, i.number.clone(), i.customer.clone(), i.due, 0, vec![]);
            add(i.issued, Candidate { currency: other(&i.currency), ..c });
        }
        for e in book.credit_notes.iter().filter(|e| e.currency == currency) {
            let c = candidate("expense", e.id, e.supplier.clone(), e.date.to_string(), e.gross, 0, vec!["credit_note"]);
            add(e.date, c);
        }
    } else {
        for e in book.expenses.iter().filter(|e| e.currency == currency || e.bill) {
            let label = match &e.number {
                Some(n) => format!("{} · {n}", e.supplier),
                None => e.supplier.clone(),
            };
            let c = candidate("expense", e.id, label, e.date.to_string(), e.gross, 0, vec![]);
            add(e.date, Candidate { currency: other(&e.currency), ..c });
        }
        for c in book.claims.iter().filter(|c| c.currency == currency) {
            let label = format!("{} · {}", c.number.as_deref().unwrap_or_default(), c.supplier);
            add(c.date, candidate("claim", c.id, label, c.date.to_string(), c.gross, 0, vec![]));
        }
        for b in book.batches.iter().filter(|b| b.currency == currency) {
            add(b.date, candidate("batch", b.id, b.number.clone(), b.date.to_string(), b.total, 0, vec![]));
        }
    }
    let receipts = book.receipts.iter().filter(|_| !dispute_line(d));
    for r in receipts.filter(|r| r.available(date, currency) && (r.amount > Decimal::ZERO) == incoming) {
        let mut c = candidate("payment", r.doc, r.label(), r.customer.clone(), r.amount.abs(), 0, vec![]);
        c.payment_id = Some(r.payment);
        add(r.date, c);
    }
    for f in book.facilities.iter().filter(|f| f.currency == currency && (f.amount > Decimal::ZERO) == incoming) {
        let mut c = candidate("facility", f.id, f.label.clone(), f.date.to_string(), f.amount.abs(), 0, vec![]);
        (c.part, c.outstanding, c.interest_required) = (Some(f.part), f.outstanding, f.variable);
        add(f.date, c);
    }
    let q = q.trim().to_uppercase();
    let flat = norm(&q);
    out.retain(|(_, c)| {
        kind.is_none_or(|k| k == c.kind)
            && (q.is_empty()
                || c.label.to_uppercase().contains(&q)
                || c.detail.to_uppercase().contains(&q)
                || (!flat.is_empty() && norm(&c.label).contains(&flat))
                || c.amount.to_string().contains(&q))
    });
    let paid = d.amount.abs();
    let exact = |c: &Candidate| c.amount == paid && c.currency.is_none();
    out.sort_by_key(|(day, c)| (!exact(c), (date - *day).whole_days().abs()));
    out.into_iter()
        .take(50)
        .map(|(_, mut c)| {
            if exact(&c) {
                c.reasons.push("amount");
            }
            c
        })
        .collect()
}

async fn candidates(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<BrowseQuery>,
) -> AppResult<Json<Value>> {
    let t = load_tx(&st, &ctx, id).await?;
    let a = load_account(&st, &ctx, t.account_id).await?;
    let mut book = load_book(&st, &ctx).await?;
    book.batches.retain(|b| b.account_id == t.account_id); // a batch pays from its own account only
    if a.card() {
        (book.invoices, book.payouts) = (Vec::new(), Vec::new()); // `card_money_in`
    }
    let text = q.q.unwrap_or_default().chars().take(100).collect::<String>();
    Ok(Json(json!(browse(&t.data, t.date, &a.currency, &book, &text, q.kind.as_deref()))))
}

fn candidate(
    kind: &'static str,
    id: Uuid,
    label: String,
    detail: String,
    amount: Decimal,
    score: i32,
    reasons: Vec<&'static str>,
) -> Candidate {
    let score = score.clamp(0, 100) as u32;
    let confidence = if score >= 80 {
        "high"
    } else if score >= 55 {
        "medium"
    } else {
        "low"
    };
    Candidate {
        kind,
        id,
        label,
        detail,
        amount,
        score,
        confidence,
        reasons,
        employee_id: None,
        payment_id: None,
        links: Vec::new(),
        part: None,
        outstanding: None,
        interest_required: false,
        currency: None,
    }
}

impl Candidate {
    /// What accepting it sends (`match_tx`).
    fn links_in(&self) -> Vec<LinkIn> {
        let one = LinkIn {
            kind: self.kind.into(),
            id: self.id,
            amount: self.currency.as_ref().map(|_| self.amount),
            employee_id: self.employee_id,
            payment_id: self.payment_id,
            part: self.part.map(str::to_string),
            interest: None,
            payoff: false,
            book_gap: None,
        };
        let set = self.links.iter().filter_map(|l| {
            Some(LinkIn {
                payment_id: l["payment_id"].as_str()?.parse().ok(),
                id: l["id"].as_str()?.parse().ok()?,
                ..one.clone()
            })
        });
        if self.links.is_empty() { vec![one] } else { set.collect() }
    }
}

/// A suggestion safe to accept without a person: a high-confidence top pick well ahead of the rest. One that needs the
/// bank's interest is never it, and stands in no other's way.
fn clear_winner(cands: &[Candidate]) -> Option<&Candidate> {
    let mut open = cands.iter().filter(|c| !c.interest_required);
    let top = open.next().filter(|c| c.confidence == "high" && !c.reasons.contains(&"amount_close"))?;
    if cands.iter().filter(|c| c.reasons.contains(&"number")).nth(1).is_some() {
        return None;
    }
    open.next().is_none_or(|second| second.score + 20 <= top.score).then_some(top)
}

/// Stricter, for automation: an invoice paid in full (or a recorded payment of exactly the line) with its number or
/// reference in the bank text, and no other such number in the text.
fn auto_pick(cands: &[Candidate]) -> Option<&Candidate> {
    // Its number in the bank text, or its exact amount paid into its customer's virtual account.
    let named = |c: &&Candidate| {
        c.reasons.contains(&"number") || (c.reasons.contains(&"virtual_account") && c.reasons.contains(&"amount"))
    };
    let top = cands
        .first()
        .filter(|c| ["invoice", "payment", "cheque"].contains(&c.kind) && c.reasons.contains(&"amount") && named(c))?;
    (cands.iter().filter(named).count() == 1).then_some(top)
}

async fn suggestions(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let t = load_tx(&st, &ctx, id).await?;
    let a = load_account(&st, &ctx, t.account_id).await?;
    let mut book = load_book(&st, &ctx).await?;
    book.batches.retain(|b| b.account_id == t.account_id); // a batch pays from its own account only
    if a.card() {
        (book.invoices, book.payouts) = (Vec::new(), Vec::new()); // `card_money_in`
    }
    let mut out = suggest(&t.data, (t.id, t.date), (t.account_id, &a.currency, &a.ledger_code), &book);
    out.extend(payroll_candidates(&st, &ctx, &t, &a).await?);
    out.sort_by_key(|c| std::cmp::Reverse(c.score));
    out.truncate(5);
    // A spread is for a member to review. Never feed these candidates to bulk acceptance.
    if !t.data.aggregate && t.data.status() == "unmatched" {
        let accounts = load_accounts(&st, &ctx).await?.into_iter().collect::<HashMap<_, _>>();
        let lines = load_txs(&st, &ctx, None, Some("categorised")).await?;
        let paired = transfer_pairs(&accounts, &lines);
        for o in &lines {
            let Some(other) = accounts.get(&o.account_id) else { continue };
            if o.data.account.as_deref() != Some(&a.ledger_code)
                || other.archived
                || o.data.transfer_peer.is_some()
                || paired.contains_key(&o.id)
                || (o.date - t.date).whole_days().abs() > 5
                || o.data.amount.is_sign_negative() == t.data.amount.is_sign_negative()
            {
                continue;
            }
            if other.currency == a.currency {
                let fee = -(t.data.amount + o.data.amount);
                if fee > Decimal::ZERO {
                    let detail = format!(
                        "{} · {} · {} {} · 7100 {} {fee:.2}",
                        other.ledger_code, o.date, other.currency, o.data.amount, a.currency
                    );
                    out.push(candidate(
                        "transfer",
                        o.id,
                        other.name.clone(),
                        detail,
                        t.data.amount.abs(),
                        55,
                        vec!["bank_fee"],
                    ));
                }
                continue;
            }
            let gain = round2(t.data.amount * a.rate()) + round2(o.data.amount * o.rate(other));
            let detail = format!(
                "{} · {} · {} {} · FX AED {gain:+.2}",
                other.ledger_code, o.date, other.currency, o.data.amount
            );
            out.push(candidate("transfer", o.id, other.name.clone(), detail, t.data.amount.abs(), 55, vec!["date"]));
        }
    }
    Ok(Json(json!(out)))
}

// --- Reconcile --------------------------------------------------------------

#[derive(Deserialize, Clone)]
struct LinkIn {
    kind: String,
    id: Uuid,
    /// In the line's currency; for an invoice in another currency, in the invoice's (B063).
    amount: Option<Decimal>,
    /// A `payroll_return`'s employee.
    #[serde(default)]
    employee_id: Option<Uuid>,
    /// A `payment` link's recorded receipt (or refund) on document `id`.
    #[serde(default)]
    payment_id: Option<Uuid>,
    /// A `facility` link's movement (`facilities::PARTS`).
    #[serde(default)]
    part: Option<String>,
    /// A loan `instalment`'s interest, as the bank's statement shows it: needed unless the line is exactly the
    /// instalment the schedule asks next.
    #[serde(default)]
    interest: Option<Decimal>,
    /// A loan `instalment` that is the bank's final settlement: it repays the loan whatever the app's principal.
    #[serde(default)]
    payoff: bool,
    /// A `payoff` that leaves more than AED 1.00 of the app's principal while an instalment is still due: the gap the
    /// user confirmed is the bank's own figure, booked against interest when it is the gap to the fils
    /// (`principal_left` otherwise).
    #[serde(default)]
    book_gap: Option<Decimal>,
}

#[derive(Deserialize)]
struct MatchIn {
    links: Vec<LinkIn>,
    /// What the documents leave of the line, posted to an account (B077): `amount` is what the member saw, unsigned.
    #[serde(default)]
    difference: Option<DifferenceIn>,
}

#[derive(Deserialize, Clone)]
struct DifferenceIn {
    account: String,
    amount: Decimal,
}

fn require_open(t: &Tx) -> AppResult<()> {
    if t.data.status() != "unmatched" {
        return Err(AppError::conflict("already_reconciled", "Undo the current reconciliation of this line first"));
    }
    Ok(())
}

/// Match and reset of one line run one at a time: a reset during a match would undo documents the
/// match is still writing, and the match's rollback could then undo those of the next match.
/// Reconciling (or undoing it) posts on the line's date, so not in closed books, and not on an archived account. A filed
/// VAT return stops only what it reads (`reported`; the documents a match writes check theirs). Ignoring a line posts
/// nothing and is not checked.
async fn reconcilable(st: &AppState, ctx: &CompanyCtx, t: &Tx) -> AppResult<()> {
    crate::filings::ensure_books_open(&st.db, ctx.id, [t.date]).await?;
    let a = load_account(st, ctx, t.account_id).await?;
    if a.archived {
        return Err(archived());
    }
    // The opening balance holds it already: one imported before such lines came in as ignored.
    if t.data.status() == "unmatched" && t.data.links.is_empty() && !a.cash() && a.opened_after(t.date) {
        return Err(AppError::field("date", "before_opening"));
    }
    reconciliation::ensure_open(st, ctx, t.account_id, t.date).await
}

/// Reconciling writes the documents it links, each in its own area (`access.rs`): payments on invoices and
/// marketplace payouts are sales, expenses and expense claims purchases; the bank area alone changes neither.
fn need_areas<'a>(ctx: &CompanyCtx, kinds: impl IntoIterator<Item = &'a str>) -> AppResult<()> {
    for kind in kinds {
        match kind {
            "invoice" | "payout" | "payment" => ctx.need(Area::Sales, true)?,
            "expense" | "claim" | "batch" => ctx.need(Area::Purchases, true)?,
            // A run's total is what payroll totals in the books show; one employee's salary is payroll's own.
            // Either pays (or unpays) salaries as `paid` does: critical for API tokens.
            "payroll_run" | "payroll_return" => {
                crate::integrations::require_full_scope(&ctx.auth)?;
                if kind == "payroll_return" {
                    ctx.require(Role::Admin)?;
                    ctx.need(Area::Payroll, true)?
                } else if !ctx.payroll_totals {
                    return Err(crate::access::restricted());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

async fn lock_line(st: &AppState, id: Uuid) -> AppResult<crate::Lease> {
    crate::try_lock(&st.db, &format!("bank-line:{id}"))
        .await?
        .ok_or_else(|| AppError::conflict("already_reconciled", "This line is being reconciled right now; reload it"))
}

/// Matches and edits of the same purchase must not both proceed.
pub(crate) async fn try_claim(st: &AppState, id: Uuid) -> AppResult<Option<crate::Lease>> {
    crate::try_lock(&st.db, &format!("bank-doc:{id}")).await
}

/// Holds document (or recorded payment) `id` for one match: another line matched to it at once gets a 409.
pub(crate) async fn claim(st: &AppState, id: Uuid) -> AppResult<crate::Lease> {
    try_claim(st, id)
        .await?
        .ok_or_else(|| AppError::conflict("already_reconciled", "This document is being matched right now; reload it"))
}

/// Payments on invoices and credit notes that a bank line already stands for: recorded by a match, or reconciled by a
/// `payment` link.
#[derive(Default)]
pub(crate) struct ReconciledPayments {
    ids: HashSet<Uuid>,
    // A match saves its plan before it records a new receipt and fills in its payment id.
    pending: Vec<(Uuid, Uuid)>,
}

impl ReconciledPayments {
    pub(crate) fn contains(&self, invoice: Uuid, p: &invoices::Payment) -> bool {
        self.ids.contains(&p.id) || self.pending.iter().any(|&(doc, line)| doc == invoice && recorded_by(p, line))
    }
}

pub(crate) async fn reconciled_payments(st: &AppState, ctx: &CompanyCtx) -> AppResult<ReconciledPayments> {
    let mut matched = ReconciledPayments::default();
    for t in load_txs(st, ctx, None, Some("matched")).await? {
        for l in t.data.links {
            match (l.kind.as_str(), l.payment_id) {
                ("invoice" | "payment", Some(pid)) => {
                    matched.ids.insert(pid);
                }
                ("invoice", None) => matched.pending.push((l.id, t.id)),
                _ => {}
            }
        }
    }
    Ok(matched)
}

// Applied credit and loyalty points move no money. Marketplaces and cheques reconcile through their own links.
fn bank_receipt(p: &invoices::Payment) -> bool {
    p.applied_with.is_none() && p.cheque.is_none() && !matches!(p.method.as_str(), "loyalty" | "marketplace")
}

/// A `payment` link (B064): a receipt already recorded on invoice `l.id` (money in) or a refund on a credit note (money
/// out, from a payment provider's clearing account), in the line's currency, that no other line reconciled. Money in
/// hand (cash, undeposited funds) is deposited by the line; a payment on a bank account moves to the line's account and
/// date (both dates must be open). Once is all: a second line gets `409 already_reconciled`.
async fn receipt_link(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &Tx,
    a: &AccountData,
    l: &LinkIn,
    reconciled: &ReconciledPayments,
) -> AppResult<Link> {
    let invalid = || AppError::field("links", "invalid");
    let pid = l.payment_id.ok_or_else(invalid)?;
    if dispute_line(&t.data) {
        return Err(AppError::field("links", "payment_not_matchable"));
    }
    let mut doc = match invoices::load(st, ctx, l.id).await {
        Err(AppError::Api { code: "not_found", .. }) => return Err(invalid()),
        other => other?,
    };
    let kind = if t.data.amount > Decimal::ZERO { "invoice" } else { "credit_note" };
    if !doc.issued() || doc.kind != kind {
        return Err(AppError::field("links", "payment_not_matchable"));
    }
    let p = doc.doc.payments.iter().find(|p| p.id == pid).cloned().ok_or_else(invalid)?;
    let in_hand = ledger::in_hand(ledger::payment_account(&p));
    // Received in dirhams for a document in another currency: the line is what the payment was worth.
    let rate = (doc.doc.input.currency != a.currency).then(|| p.rate.unwrap_or_else(|| doc.doc.fx()));
    if rate.is_some() && (a.currency != AED || in_hand) {
        return Err(AppError::field("links", "payment_not_matchable"));
    }
    // Opening settlements stay in the opening journal. A later receipt must remain in the ledger.
    if doc.imported.is_some_and(|cut| t.date <= cut || v::parse_date(&p.date).is_none_or(|d| d <= cut)) {
        return Err(AppError::field("links", "before_cutover"));
    }
    if !bank_receipt(&p) {
        return Err(AppError::field("links", "payment_not_matchable"));
    }
    if p.deposit.is_some() || reconciled.contains(doc.id, &p) {
        return Err(AppError::conflict("already_reconciled", "This payment is already reconciled with a bank line"));
    }
    if l.amount.is_some_and(|x| round2(x) != p.amount) {
        return Err(AppError::field("links", "allocations_must_equal_amount"));
    }
    if in_hand && kind == "credit_note" {
        return Err(AppError::field("links", "payment_not_matchable")); // a refund paid in cash never was on a bank
    }
    let cash = a.cash() && crate::aml::money_method(&p.method) != "cash";
    let method = cash.then(|| p.method.clone());
    let moved = (!in_hand).then(|| Moved { date: p.date.clone(), account: p.account.clone(), method });
    let kept = !in_hand
        && !cash
        && stays(st, ctx, t, a, (&p.date, Some(ledger::payment_account(&p)), p.voucher.is_some())).await?;
    if moved.is_some() && !kept {
        // Its entries leave the day they were recorded on.
        crate::filings::ensure_books_open(&st.db, ctx.id, v::parse_date(&p.date)).await?;
        let to = (Some(a.ledger_code.clone()), t.date.to_string(), cash.then(|| CASH_MEANS.into()));
        move_receipt(st, ctx, &mut doc, pid, to).await?;
        if v::parse_date(&p.date) != Some(t.date) {
            // As if it were entered on the line's day (it is among the payments already).
            invoices::check_receipt_date(st, ctx, &doc, t.date, Decimal::ZERO).await?;
        }
        // The customer is identified as for the same money entered on the line's day.
        if let Some(p) = doc.doc.payments.iter().find(|p| p.id == pid) {
            crate::aml::before_save(st, ctx, &invoices::payment_movement(&doc.doc, p)).await?;
        }
    }
    Ok(Link {
        kind: "payment".into(),
        id: doc.id,
        payment_id: Some(pid),
        amount: p.amount,
        label: doc.number.clone().unwrap_or_default(),
        moved,
        kept,
        rate,
        ..Default::default()
    })
}

/// Whether a payment recorded by hand (its day, its ledger account, a voucher printed for it) stays as it is when line `t`
/// is reconciled with it: recorded on the line's own account and on a day that is in closed books, in a signed-off
/// statement of the account or on its voucher. The line, booked by the bank on another day, stands for it there. Any
/// other moves to the line's day and account.
async fn stays(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &Tx,
    a: &AccountData,
    (date, account, voucher): (&str, Option<&str>, bool),
) -> AppResult<bool> {
    let day = v::parse_date(date).filter(|d| *d != t.date && account == Some(a.ledger_code.as_str()));
    let Some(day) = day else { return Ok(false) };
    let mut db = st.db.acquire().await?;
    let signed = reconciliation::locked_until(&mut db, ctx, t.account_id).await?;
    let closed = crate::filings::books_closed_until(&mut *db, ctx.id).await?;
    Ok(voucher || signed.max(closed).is_some_and(|until| day <= until))
}

/// A bill's payment typed on it as money of a bank account, which no line or batch recorded or reconciled.
fn typed_on_bank(p: &expenses::BillPayment) -> bool {
    p.by.is_none()
        && p.cheque.is_none()
        && p.applied_with.is_none()
        && p.method != "cash"
        && p.ledger_account().is_some_and(|c| bank_code_ok(c) && !cash_code(c))
}

/// The payment `pid` typed on bill `e` (money back on a supplier credit note) that line `t` is, as `receipt_link` for a
/// receipt of a sale: it moves to the line's account and day unless it `stays`.
async fn bill_payment_link(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &Tx,
    a: &AccountData,
    (e, pid): (&expenses::StoredExpense, Uuid),
    l: &LinkIn,
) -> AppResult<Link> {
    expenses::ensure_payable(e)?;
    let p = e.data.paid().iter().find(|p| p.id == pid).ok_or_else(|| AppError::field("links", "invalid"))?;
    if p.by.is_some() {
        return Err(AppError::conflict("already_reconciled", "This payment is already reconciled with a bank line"));
    }
    let incoming = t.data.amount > Decimal::ZERO;
    // Paid in dirhams for a bill in another currency: the line is what the payment was worth.
    let rate = (e.data.currency != a.currency).then(|| p.rate.unwrap_or_else(|| e.data.fx()));
    if a.cash() || !typed_on_bank(p) || e.data.credit_note != incoming || (rate.is_some() && a.currency != AED) {
        return Err(AppError::field("links", "payment_not_matchable"));
    }
    if e.imported.is_some_and(|cut| t.date <= cut || v::parse_date(&p.date).is_none_or(|d| d <= cut)) {
        return Err(AppError::field("links", "before_cutover"));
    }
    if l.amount.is_some_and(|x| round2(x) != p.amount) {
        return Err(AppError::field("links", "allocations_must_equal_amount"));
    }
    Ok(Link {
        kind: "expense".into(),
        id: e.id,
        payment_id: Some(pid),
        amount: p.amount,
        label: format!("{} · {}", e.data.supplier_name, e.data.date),
        settled: true,
        kept: stays(st, ctx, t, a, (&p.date, p.ledger_account(), p.voucher.is_some())).await?,
        moved: Some(Moved { date: p.date.clone(), account: p.account.clone(), method: None }),
        rate,
        ..Default::default()
    })
}

impl Link {
    /// What it takes of a line, in the line's currency.
    fn of_line(&self) -> Decimal {
        self.rate.filter(|_| self.moved.is_some()).map_or(self.amount, |r| round2(self.amount * r))
    }
}

/// A `payment` link names a payment recorded on a sale's document or on a purchase: the purchase's is of kind `expense`.
async fn name_purchases(st: &AppState, ctx: &CompanyCtx, mut links: Vec<LinkIn>) -> AppResult<Vec<LinkIn>> {
    let ids: Vec<Uuid> = links.iter().filter(|l| l.kind == "payment").map(|l| l.id).collect();
    if ids.is_empty() {
        return Ok(links);
    }
    let bills: HashSet<Uuid> = expenses::load_ids(st, ctx, &ids).await?.into_iter().map(|e| e.id).collect();
    for l in links.iter_mut().filter(|l| l.kind == "payment" && bills.contains(&l.id)) {
        l.kind = "expense".into();
    }
    Ok(links)
}

/// UNTDID 4461: in cash.
const CASH_MEANS: &str = "10";

/// Puts payment `pid` of `doc` on another account and day, paid another way when one is given, where the bad debts of the
/// invoice allow it: a receipt recovers only what was written off before it, and a recovery in a closed or filed period
/// stays as it is.
async fn move_receipt(
    st: &AppState,
    ctx: &CompanyCtx,
    doc: &mut invoices::Stored,
    pid: Uuid,
    (account, date, method): (Option<String>, String, Option<String>),
) -> AppResult<()> {
    let before = doc.doc.bad_debts().events;
    if let Some(p) = doc.doc.payments.iter_mut().find(|p| p.id == pid) {
        (p.account, p.date) = (account, date);
        if let Some(method) = method {
            p.method = method;
        }
    }
    let after = doc.doc.bad_debts();
    if !after.consistent {
        return Err(AppError::field("date", "before_write_off"));
    }
    let left = before.iter().filter(|e| !after.events.contains(e));
    let came = after.events.iter().filter(|e| !before.contains(e));
    let changed: Vec<Date> = left.chain(came).map(|e| e.date).collect();
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, changed).await
}

/// Matches a line to the documents it settles, each kind in its own way. Whole or not at all: whatever the kind, the
/// line and everything it settles (payments, a pay run, a batch, a cheque) are written in one transaction, which holds
/// the company row (`CompanyCtx::begin`'s shared lock): a key rotation, a filed return or closed books comes before
/// or after it, and a server that stops in the middle leaves nothing behind.
async fn apply_match(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    a: &AccountData,
    links: Vec<LinkIn>,
    difference: Option<DifferenceIn>,
    by: Option<&str>,
) -> AppResult<()> {
    ctx.require(Role::Accountant)?;
    let links = name_purchases(st, ctx, links).await?;
    need_areas(ctx, links.iter().map(|l| l.kind.as_str()))?;
    reconcilable(st, ctx, t).await?;
    // These post the whole line themselves: nothing is left for a difference.
    let whole = |k: &str| matches!(k, "facility" | "payout" | "transfer") || k.starts_with("payroll");
    if difference.is_some() && links.iter().any(|l| whole(&l.kind)) {
        return Err(AppError::field("difference", "invalid"));
    }
    if links.iter().any(|l| l.kind == "facility") {
        return match links.as_slice() {
            [l] => match_facility(st, ctx, t, a, l, by).await,
            _ => Err(AppError::field("links", "facility_only")),
        };
    }
    // A card payment can be an own-account transfer, never a customer's receipt.
    if a.card() && t.data.amount > Decimal::ZERO && !links.iter().any(|l| l.kind == "transfer") {
        return Err(AppError::field("links", "card_money_in"));
    }
    if links.iter().any(|l| l.kind == "payout") {
        return match links.as_slice() {
            [l] => match_payout(st, ctx, t, a, l.id).await,
            _ => Err(AppError::field("links", "payout_only")),
        };
    }
    if links.iter().any(|l| l.kind.starts_with("payroll")) {
        return match links.as_slice() {
            [l] => match_payroll(st, ctx, t, a, l, by).await,
            _ => Err(AppError::field("links", "payroll_only")),
        };
    }
    if links.iter().any(|l| l.kind == "transfer") {
        return match links.as_slice() {
            [l] => match_transfer(st, ctx, t, a, l.id).await,
            _ => Err(AppError::field("links", "transfer_only")),
        };
    }
    if links.iter().any(|l| l.kind == "cheque") {
        return match links.as_slice() {
            [l] => match_cheque(st, ctx, t, a, l.id, by).await,
            _ => Err(AppError::field("links", "cheque_only")),
        };
    }
    let lease = lock_line(st, t.id).await?;
    match_documents(st, ctx, t, a, MatchIn { links, difference }, by, lease).await
}

async fn match_documents(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    a: &AccountData,
    plan: MatchIn,
    by: Option<&str>,
    lease: crate::Lease,
) -> AppResult<()> {
    let mut claimed = Vec::new();
    let before = t.data.clone();
    let done = Box::pin(match_locked(st, ctx, t, a, plan, by, &mut claimed)).await;
    // Released here on every path: a refused match must not leave the next one waiting for dropped leases.
    for doc in claimed {
        doc.release().await;
    }
    lease.release().await;
    match done {
        Ok(touched) => touched.finish(st, ctx).await,
        Err(e) => {
            t.data = before;
            return Err(e);
        }
    }
    Ok(())
}

async fn match_locked(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    a: &AccountData,
    MatchIn { links, difference }: MatchIn,
    by: Option<&str>,
    claimed: &mut Vec<crate::Lease>,
) -> AppResult<crate::cheques::Touched> {
    require_open(t)?;
    // Where a difference may go: any account of the chart but VAT, the control accounts whose documents would not show
    // it, income (consideration no return would show: B077 "no VAT effect") and bank-module accounts (money of another
    // account is a transfer).
    let custom = ledger::settings(st, ctx).await?.accounts;
    let chart = ledger_accounts(&load_accounts(st, ctx).await?, &custom);
    let difference_ok = |code: &str| {
        chart.iter().any(|(c, _)| c == code)
            && ![acct::RECEIVABLES, acct::PAYABLES, acct::VAT_OUTPUT, acct::MARKETPLACE].contains(&code)
            && !holds_input_vat(code, &custom)
            && !is_income(code, &custom)
            && !module_code(code, &custom)
    };
    let difference_of = |d: Decimal| -> AppResult<Option<Split>> {
        match &difference {
            None if d.is_zero() => Ok(None),
            None => Err(AppError::field("links", "allocations_must_equal_amount")),
            Some(x) if d.is_zero() || round2(x.amount) != d.abs() => Err(AppError::field("difference", "amount")),
            Some(x) if !difference_ok(&x.account) => Err(AppError::field("difference", "account")),
            Some(x) => Ok(Some(Split { account: x.account.clone(), amount: d, ..Default::default() })),
        }
    };
    let mut diff = None;
    if links.is_empty() || links.len() > 20 {
        return Err(AppError::field("links", "invalid"));
    }
    // A supplier payment batch stands for its bills, each for what the batch pays it.
    let (mut expanded, mut from_batch) = (Vec::with_capacity(links.len()), HashMap::new());
    for l in links {
        if l.kind != "batch" {
            expanded.push(l);
        } else if t.data.amount >= Decimal::ZERO {
            return Err(AppError::field("links", "money_in_matches_invoices"));
        } else {
            let bills = crate::supplier_payments::batch_bills(st, ctx, l.id, t.account_id).await?;
            from_batch.extend(bills.iter().map(|(id, _)| (*id, l.id)));
            expanded.extend(bills.into_iter().map(|(id, amount)| LinkIn {
                kind: "expense".into(),
                id,
                amount: Some(amount),
                employee_id: None,
                payment_id: None,
                part: None,
                interest: None,
                payoff: false,
                book_gap: None,
            }));
        }
    }
    let links = expanded;
    // A batch its credit notes cover entirely has nothing a bank line pays (settled when it is sent).
    if links.is_empty() {
        return Err(AppError::field("links", "batch_not_payable"));
    }
    // Each document once: a bill listed twice would be counted twice but paid once (a recorded receipt by its own id).
    if links.iter().map(|l| l.payment_id.unwrap_or(l.id)).collect::<HashSet<_>>().len() != links.len() {
        return Err(AppError::field("links", "duplicate"));
    }
    let incoming = t.data.amount > Decimal::ZERO;
    let mut out = Vec::new();
    // The payments of the invoice links, checked on the version read here and written with the line.
    let mut payments = Vec::new();
    // `claimed`: held until this line is saved with its links: another line matched to the same bill or
    // claim at once gets a 409 instead of passing the `already_linked` check too. A bill once, however many of its
    // payments the line is.
    let mut taken = HashSet::new();
    if incoming || links.iter().all(|l| l.kind == "payment") {
        // Validate every allocation before recording anything. Money out reconciles refunds recorded on credit notes.
        let mut remaining = t.data.amount.abs();
        // Claim the whole set before reading it. A match may finish while we wait for an earlier payment.
        let reconciled = if links.iter().any(|l| l.kind == "payment") {
            for l in links.iter().filter(|l| l.kind == "payment") {
                let pid = l.payment_id.ok_or_else(|| AppError::field("links", "invalid"))?;
                claimed.push(claim(st, pid).await?);
            }
            reconciled_payments(st, ctx).await?
        } else {
            ReconciledPayments::default()
        };
        let batched = if links.iter().any(|l| l.kind == "expense") {
            crate::supplier_payments::live_items(st, ctx).await?
        } else {
            Default::default()
        };
        for l in &links {
            if l.kind == "payment" {
                let link = receipt_link(st, ctx, t, a, l, &reconciled).await?;
                remaining -= link.of_line();
                out.push(link);
                continue;
            }
            if l.kind == "expense" && incoming {
                // Money back on a supplier credit note: recorded on it as a bill's payment is.
                if taken.insert(l.id) {
                    claimed.push(claim(st, l.id).await?);
                }
                let e = expenses::load_one(st, ctx, l.id).await?;
                if let Some(pid) = l.payment_id {
                    let link = bill_payment_link(st, ctx, t, a, (&e, pid), l).await?;
                    remaining -= link.of_line();
                    out.push(link);
                    continue;
                }
                let open = e.open_balance();
                let amount = round2(l.amount.unwrap_or(remaining.min(open)));
                if !(e.data.credit_note && e.is_bill() && e.booked())
                    || e.data.currency != a.currency
                    || amount <= Decimal::ZERO
                    || amount > open
                {
                    return Err(AppError::field("links", "bill_amount_mismatch"));
                }
                if batched.contains_key(&e.id) {
                    return Err(AppError::field("links", "in_payment_batch")); // the batch sets it off
                }
                remaining -= amount;
                out.push(Link {
                    kind: "expense".into(),
                    id: e.id,
                    amount,
                    label: format!("{} · {}", e.data.supplier_name, e.data.date),
                    settled: true,
                    rate: (a.currency != AED).then(|| a.rate()),
                    ..Default::default()
                });
                continue;
            }
            if l.kind != "invoice" {
                return Err(AppError::field("links", "money_in_matches_invoices"));
            }
            let inv = invoices::load(st, ctx, l.id).await?;
            if !inv.issued() || inv.kind != "invoice" {
                return Err(AppError::field("links", "invoice_not_payable"));
            }
            // An invoice in another currency than the account's (B063) is matched alone, for an amount in its own
            // currency: what the line brought in AED makes the payment's rate.
            let foreign = inv.doc.input.currency != a.currency;
            if foreign && (links.len() > 1 || l.amount.is_none()) {
                return Err(AppError::field("links", "amount_required"));
            }
            let earlier = inv.doc.payments.iter().find(|p| recorded_by(p, t.id));
            // As a payment entered by hand: what it asks for on the line's day, or brings back of a bad debt.
            let due =
                inv.doc.due_by(t.date) + inv.doc.bad_debts().unrecovered + earlier.map_or(Decimal::ZERO, |p| p.amount);
            let amount = round2(l.amount.unwrap_or(remaining.min(due)));
            if amount <= Decimal::ZERO || amount > due {
                return Err(AppError::field("links", "amount_exceeds_due"));
            }
            remaining = if foreign { Decimal::ZERO } else { remaining - amount };
            // The payment an interrupted match of this line left is reused, never recorded a second time; one with
            // another amount is replaced in the same write.
            let reused = earlier.filter(|p| p.amount == amount).map(|p| p.id);
            let old = earlier.map(|p| p.id);
            // AED per unit of the invoice's currency: the line's AED (at the account's rate) over the amount; in the
            // account's own foreign currency, the account's rate (B063).
            let rate = if foreign {
                Some(round2(t.data.amount * a.rate()) / amount)
            } else {
                (a.currency != AED).then(|| a.rate())
            };
            let (id, label) = (inv.id, inv.number.clone().unwrap_or_default());
            let payment_id = match reused {
                Some(id) => Some(id),
                None => {
                    let payment = PaymentIn {
                        date: t.date.to_string(),
                        amount,
                        method: if a.cash() { CASH_MEANS } else { "30" }.into(), // into a float: cash
                        reference: Some(payment_reference(t)),
                        account: Some(a.ledger_code.clone()),
                        rate,
                        reconciled: true,
                        ..Default::default()
                    };
                    payments.push(Box::pin(invoices::check_payment(st, ctx, inv, payment, old)).await?);
                    payments.last().map(|p| p.id)
                }
            };
            out.push(Link { kind: "invoice".into(), id, payment_id, amount, label, rate, ..Default::default() });
        }
        // What the documents leave of the line, as it moves the bank: less came in than they settle, or more went out.
        diff = difference_of(if incoming { remaining } else { -remaining })?;
    } else {
        for l in links.iter().filter(|l| taken.insert(l.id)) {
            claimed.push(claim(st, l.id).await?);
        }
        let linked: HashSet<Uuid> = load_txs(st, ctx, None, Some("matched"))
            .await?
            .into_iter()
            .flat_map(|x| x.data.links.into_iter().map(|l| l.id))
            .collect();
        let (paid, mut settling, mut ordinary) = (-t.data.amount, Decimal::ZERO, Decimal::ZERO);
        let claims = links.iter().any(|l| l.kind == "claim");
        if claims {
            if difference.is_some() {
                return Err(AppError::field("difference", "invalid"));
            }
            // Reimbursing approved expense claims: the line pays exactly what they owe, in AED.
            let mut owed = Decimal::ZERO;
            for l in &links {
                if l.kind != "claim" {
                    return Err(AppError::field("links", "claims_only"));
                }
                if linked.contains(&l.id) {
                    return Err(AppError::field("links", "already_linked"));
                }
                let (label, amount) = crate::claims::payable(st, ctx, l.id).await?;
                owed += amount;
                out.push(Link { kind: "claim".into(), id: l.id, amount, label, ..Default::default() });
            }
            if round2(paid * a.rate()) != owed {
                return Err(AppError::field("links", "allocations_must_equal_amount"));
            }
        }
        let batched = crate::supplier_payments::live_items(st, ctx).await?;
        for l in links.iter().filter(|l| l.kind != "claim") {
            if l.kind != "expense" {
                return Err(AppError::field("links", "money_out_matches_expenses"));
            }
            let e = expenses::load_one(st, ctx, l.id).await?;
            if let Some(pid) = l.payment_id {
                let link = bill_payment_link(st, ctx, t, a, (&e, pid), l).await?;
                settling += link.of_line();
                out.push(link);
                continue;
            }
            // A bill may be paid in parts, by as many lines as it takes; anything else by one line.
            if linked.contains(&l.id) && !(e.is_bill() && e.open_balance() > Decimal::ZERO) {
                return Err(AppError::field("links", "already_linked"));
            }
            // Paid from a cash float (B080): its money never was on another account.
            if e.data.paid_account.as_deref().is_some_and(|c| cash_code(c) && c != a.ledger_code) {
                return Err(AppError::field("links", "paid_from_cash"));
            }
            // A bill of a supplier payment batch is paid by this line from the batch's account, as the batch
            // pays it; one waiting for its approval is not paid yet, and one its credit notes cover is settled when the
            // batch is sent (no line pays it).
            let batch = match batched.get(&e.id).filter(|i| i.status != "paid" || e.open_balance().is_zero()) {
                Some(i) if i.status == "pending" => return Err(AppError::field("links", "in_payment_batch")),
                Some(i) if i.covered => return Err(AppError::field("links", "batch_not_payable")),
                Some(i) if i.account_id != t.account_id => return Err(AppError::field("links", "wrong_account")),
                // The bank paid what the batch froze: a bill edited since (amount, supplier, approval) is not it.
                Some(i) if !i.item.pays(&e, &i.currency) => return Err(AppError::field("links", "bill_changed")),
                i => i,
            };
            // Read under the bills' leases: a batch cancelled since this match began pays nothing.
            if from_batch.get(&e.id).is_some_and(|b| batch.is_none_or(|i| i.batch_id != *b)) {
                return Err(AppError::field("links", "batch_not_payable"));
            }
            // A bill brought over at a cut-over was open then: no earlier line paid it (its payment would not post).
            if e.imported.is_some_and(|c| t.date <= c) {
                return Err(AppError::field("links", "before_cutover"));
            }
            // A bill in another currency than the account's is matched alone, for an amount in its own currency: what the
            // line took in AED makes the payment's rate, as for an invoice (B063).
            let foreign = e.is_bill() && batch.is_none() && e.data.currency != a.currency;
            if foreign && (links.len() > 1 || l.amount.is_none()) {
                return Err(AppError::field("links", "amount_required"));
            }
            // A bill (an imported one too) is paid by the payments recorded on it: this line records one, of what it
            // allocates to the bill (a part payment leaves the rest open), from this bank account on its date. A batch
            // pays each bill what it froze; a supplier credit note of a batch is set against its bills, negative.
            let settle = e.is_bill();
            let mut amount = Decimal::ZERO;
            if settle {
                expenses::ensure_payable(&e)?;
                let open = e.open_balance();
                // Unsaid, a bill matched alone takes what the line paid (a part payment when less); bills matched
                // together take what is left of each, and the line must pay their total (checked below).
                amount = match batch {
                    Some(i) => i.item.amount,
                    None => round2(l.amount.unwrap_or(if links.len() == 1 { paid } else { open })),
                };
                let fits = match batch {
                    Some(_) => round2(l.amount.unwrap_or(paid)) == amount,
                    None => amount > Decimal::ZERO && amount <= open,
                };
                if (e.data.credit_note && batch.is_none()) || (e.data.currency != a.currency && !foreign) || !fits {
                    return Err(AppError::field("links", "bill_amount_mismatch"));
                }
                settling += if foreign { paid } else { amount };
            } else {
                if !books_on_bank(&e) {
                    return Err(AppError::field("links", "allocations_must_equal_amount"));
                }
                // On an AED account a foreign card purchase is reconciled to the signed
                // amount actually credited to the bank, net of any self-assessed VAT.
                if a.currency == AED {
                    ordinary += e.data.totals().total_aed;
                } else if e.data.currency == a.currency {
                    let gross = round2(to_supplier(&e.data));
                    ordinary += if e.data.credit_note { -gross } else { gross };
                } else {
                    return Err(AppError::field("links", "allocations_must_equal_amount"));
                }
            }
            // An expense entered on its own posts its payment to 1010 Bank: the match moves it to this line's
            // account (a card's liability, another bank account), undone with the match.
            let moved = !settle
                && e.data.paid_account.as_deref().filter(|c| bank_code_ok(c)).unwrap_or(acct::BANK) != a.ledger_code;
            // A float pays in cash (MD 256/2026 Art. 4(1)), as when the purchase names it (`expenses::paid_from_float`).
            let cash = !settle && a.cash() && e.data.payment_method.as_deref() != Some("cash");
            // A bill planned to be paid later was paid by this line: its payment moves to the line's date.
            let early = !settle && e.data.paid_at.as_deref().and_then(v::parse_date) > Some(t.date);
            let moved = moved || early || cash;
            if moved {
                // Only the entries and the input tax the move changes (`record_links`) must be in open periods.
                let mut after = e.clone();
                after.data.paid_account = Some(a.ledger_code.clone());
                if cash {
                    after.data.payment_method = Some("cash".into());
                }
                if early {
                    after.data.paid_at = Some(t.date.to_string());
                }
                expenses::ensure_payments_open(st, ctx, &e, &after).await?;
            }
            out.push(Link {
                kind: "expense".into(),
                id: e.id,
                payment_id: None,
                amount: if settle { amount } else { e.data.totals().total_aed },
                label: format!("{} · {}", e.data.supplier_name, e.data.date),
                settled: settle,
                batch: batch.map(|i| i.batch_id),
                before: (!settle && moved).then(|| expenses::Paid::of(&e.data)),
                employee_id: None,
                rate: foreign.then(|| round2(paid * a.rate()) / amount),
                ..Default::default()
            });
        }
        // A withdrawal must be explained in full even if every expense was paid immediately.
        // Claims were checked together in AED above.
        if !claims {
            diff = difference_of(settling + ordinary - paid)?;
        }
    }
    if let Some(d) = &diff
        && d.amount > Decimal::ZERO
        && !incoming
        && ledger::role_code(&custom, acct::MARGIN_DEPOSITS).as_deref() == Some(&d.account)
    {
        let [bill] = out.as_slice() else {
            return Err(AppError::field("links", "facility_only"));
        };
        if !bill.settled || a.currency != AED {
            return Err(AppError::field("links", "facility_part"));
        }
        let (facility, lease) = crate::facilities::settlement(st, ctx, bill.id, t.date, d.amount).await?;
        claimed.push(lease);
        t.data.facility = Some(facility);
    }
    t.data.links = out;
    // The difference keeps the rate of its day, as a categorised line does.
    t.data.rate = diff.as_ref().filter(|_| a.currency != AED).map(|_| a.rate());
    t.data.difference = diff;
    t.data.by = by.map(str::to_string);
    let mut tx = ctx.begin(&st.db).await?;
    let touched = record_links(st, &mut tx, ctx, t, a, payments).await?;
    save_line(&mut tx, ctx, t, "unmatched").await?;
    let details = json!({ "transaction_id": t.id, "links": t.data.links.len(), "by": by });
    ctx.audit_tx(&mut tx, "bank.matched", details).await?;
    crate::supplier_payments::settle_batches(st, &mut tx, ctx, &batches(&t.data.links)).await?;
    tx.commit().await?;
    Ok(touched)
}

/// The payment batches whose bills a match or an undo changes, in the order they are locked.
fn batches(links: &[Link]) -> Vec<Uuid> {
    links.iter().filter_map(|l| l.batch).collect::<BTreeSet<_>>().into_iter().collect()
}

/// Takes the row locks of the documents a match or its undo writes, in one order whatever the order of the links: the
/// invoices, the batches, their purchases, each by id.
async fn lock_documents(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, links: &[Link]) -> AppResult<()> {
    let ids = |kinds: &[&str]| -> Vec<Uuid> {
        links.iter().filter(|l| kinds.contains(&l.kind.as_str())).map(|l| l.id).collect()
    };
    crate::orders::lock_invoices(&mut *tx, ctx, &ids(&["invoice", "payment"])).await?;
    crate::supplier_payments::lock_batches(tx, ctx, &batches(links), &ids(&["expense"])).await
}

/// The document changes of a match, in the transaction that saves its line: the checked `payments` on invoices, the
/// payments of bills, claims reimbursed, receipts deposited or moved.
async fn record_links(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    t: &mut Tx,
    a: &AccountData,
    payments: Vec<invoices::NewPayment>,
) -> AppResult<crate::cheques::Touched> {
    let ledger_code = a.ledger_code.as_str();
    let date = t.date.to_string();
    let reference = payment_reference(t);
    let mut touched = crate::cheques::Touched::default();
    lock_documents(&mut *tx, ctx, &t.data.links).await?;
    for mut p in payments {
        invoices::write_payment(st, &mut *tx, ctx, &mut p).await?;
        touched.stale_links.extend(p.stale);
        touched.invoices.push(p.s);
    }
    for l in t.data.links.iter_mut().filter(|l| l.kind == "expense" && l.settled && l.payment_id.is_none()) {
        // The bill's payment of what this line allocates to it, recorded by the line (a credit note's: money back).
        let payment = expenses::BillPayment {
            id: Uuid::now_v7(),
            date: date.clone(),
            amount: l.amount.abs(),
            method: if a.cash() { "cash" } else { "bank_transfer" }.into(),
            reference: Some(reference.clone()),
            account: Some(ledger_code.into()),
            applied_with: None,
            by: Some(t.id),
            // In the account's own foreign currency the bill is paid at the account's rate, in another at what the line
            // took for it (B063).
            rate: l.rate.or((a.currency != AED).then(|| a.rate())),
            rate_missing: None,
            cheque: None,
            cheque_date: None,
            reverse_settlement: false,
            cash_funded: false,
            paid_on: None,
            credited_vat: None,
            cleared: None,
            voucher: None,
        };
        let pid = payment.id;
        if l.batch.is_none() {
            expenses::lock_unbatched(&mut *tx, ctx, &[l.id]).await?;
        }
        expenses::change_payments(st, &mut *tx, ctx, l.id, false, |b, list| {
            expenses::ensure_payable_on(b, t.date)?;
            if payment.amount > b.open_balance() {
                return Err(AppError::field("links", "bill_amount_mismatch")); // paid meanwhile
            }
            list.push(payment);
            Ok(())
        })
        .await?;
        l.payment_id = Some(pid);
    }
    for l in t.data.links.iter().filter(|l| l.kind == "expense" && l.settled) {
        // A payment typed on the bill: this line stands for it, where it was or on the line's day and account.
        let Some(m) = &l.moved else { continue };
        expenses::change_payments(st, &mut *tx, ctx, l.id, false, |b, list| {
            let mut mine = list.iter_mut().filter(|p| Some(p.id) == l.payment_id && p.by.is_none());
            let p = mine.find(|p| (&p.date, &p.account) == (&m.date, &m.account)).ok_or_else(expenses::changed)?;
            p.by = Some(t.id);
            if !l.kept {
                expenses::ensure_payable_on(b, t.date)?;
                (p.date, p.account) = (date.clone(), Some(ledger_code.into()));
            }
            Ok(())
        })
        .await?;
    }
    for l in t.data.links.iter().filter(|l| l.kind == "expense" && !l.settled && l.before.is_some()) {
        let b = l.before.clone().unwrap_or_default();
        let paid = expenses::Paid {
            at: match &b.at {
                Some(at) if *at > date => Some(date.clone()),
                at => at.clone(),
            },
            account: Some(ledger_code.into()),
            method: if a.cash() { Some("cash".into()) } else { b.method },
        };
        if expenses::set_paid_tx(&mut *tx, ctx, l.id, paid, false, false).await? {
            expenses::follow_advance(st, &mut *tx, ctx, l.id).await?;
        }
    }
    let claims: Vec<Uuid> = t.data.links.iter().filter(|l| l.kind == "claim").map(|l| l.id).collect();
    if !claims.is_empty() {
        crate::claims::settle_bank(&mut *tx, ctx, &claims, t.id, Some((t.date, ledger_code))).await?;
    }
    for l in t.data.links.iter().filter(|l| l.kind == "payment") {
        let line = Some((t.id, ledger_code, date.as_str()));
        touched.invoices.extend(reconcile_payment(st, &mut *tx, ctx, l, line).await?);
    }
    Ok(touched)
}

/// A `payment` link's receipt reconciled with line `line` (its id, account and date: moved there, or deposited from
/// money in hand), or (`None`) put back as it was. Returns the document when it changed.
async fn reconcile_payment(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    l: &Link,
    line: Option<(Uuid, &str, &str)>,
) -> AppResult<Option<invoices::Stored>> {
    let Some(pid) = l.payment_id else { return Ok(None) };
    let mut doc = match invoices::load_in(&mut *tx, ctx, l.id).await {
        Err(AppError::Api { code: "not_found", .. }) if line.is_none() => return Ok(None), // gone: nothing to undo
        other => other?,
    };
    let Some(p) = doc.doc.payments.iter_mut().find(|p| p.id == pid) else {
        return if line.is_none() { Ok(None) } else { Err(AppError::field("links", "invalid")) };
    };
    if l.kept {
        let same = l.moved.as_ref().is_some_and(|m| (&m.account, &m.date) == (&p.account, &p.date));
        return if line.is_none() || same { Ok(None) } else { Err(invoices::changed()) };
    }
    match (line, &l.moved) {
        // Reconciled or changed since the match read it.
        (Some(_), m)
            if p.deposit.is_some() || m.as_ref().is_some_and(|m| (&m.account, &m.date) != (&p.account, &p.date)) =>
        {
            return Err(invoices::changed());
        }
        (Some((_, code, date)), Some(m)) => {
            let to = (Some(code.into()), date.into(), m.method.as_ref().map(|_| CASH_MEANS.into()));
            move_receipt(st, ctx, &mut doc, pid, to).await?;
        }
        (Some((id, code, date)), None) => {
            p.deposit = Some(invoices::Deposit { line: id, account: code.into(), date: date.into() })
        }
        (None, Some(m)) => {
            move_receipt(st, ctx, &mut doc, pid, (m.account.clone(), m.date.clone(), m.method.clone())).await?;
        }
        (None, None) => p.deposit = None,
    }
    invoices::save_in(&mut *tx, ctx, &mut [&mut doc]).await?;
    if l.moved.is_some()
        && let Some(p) = doc.doc.payments.iter().find(|p| p.id == pid)
    {
        crate::aml::after_checked(tx, ctx, &invoices::payment_movement(&doc.doc, p)).await?;
    }
    Ok(Some(doc))
}

/// The bank's reference and the line id: a payment an interrupted match left behind is recognised by
/// it (`recorded_by`), so a retry or an undo finds it instead of recording another.
fn payment_reference(t: &Tx) -> String {
    let bank: String = t.data.reference.as_deref().unwrap_or(&t.data.description).chars().take(60).collect();
    format!("{bank} · {}", t.id).trim_start_matches(" · ").to_string()
}

/// A bare line id is translated by the backup's ordinary id remap. A bank reference
/// can itself contain a middle dot, so only consider the final segment.
pub(crate) fn remap_payment_reference(reference: &mut String, mapped: impl FnOnce(Uuid) -> Option<Uuid>) {
    if let Some((bank, old)) = reference.rsplit_once(" · ")
        && let Ok(old) = old.parse::<Uuid>()
        && let Some(new) = mapped(old)
    {
        *reference = format!("{bank} · {new}");
    }
}

fn recorded_by(p: &invoices::Payment, line: Uuid) -> bool {
    p.reference.as_deref().is_some_and(|r| r.ends_with(&line.to_string()))
}

/// Takes back what a match of line `line` wrote on its documents (payments on invoices and bills, paid dates, claims,
/// receipts moved, a cheque, a pay run), in the transaction that saves the line: one document that refuses leaves the
/// whole match. A payment already deleted, or never written by an interrupted match, is fine.
async fn undo_links(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    line: Uuid,
    links: &[Link],
) -> AppResult<crate::cheques::Touched> {
    let mut touched = crate::cheques::Touched::default();
    lock_documents(&mut *tx, ctx, links).await?;
    for l in links.iter().filter(|l| l.kind == "invoice") {
        // Only a missing invoice means no payment; any other error keeps the line matched.
        let inv = match invoices::load_in(&mut *tx, ctx, l.id).await {
            Err(AppError::Api { code: "not_found", .. }) => continue,
            other => other?,
        };
        // No id: the match was interrupted before saving it, and its payment (if any) names the line.
        let mine = |p: &&invoices::Payment| l.payment_id.map_or_else(|| recorded_by(p, line), |id| p.id == id);
        if let Some(pid) = inv.doc.payments.iter().find(mine).map(|p| p.id) {
            touched.invoices.push(invoices::remove_payment_in(st, &mut *tx, ctx, l.id, pid, true).await?);
        }
    }
    // Before bills had payments, imported settlements used the bill id (ExpenseData::upgrade).
    let recorded = |l: &Link, p: &expenses::BillPayment| {
        l.payment_id.map_or_else(|| p.by == Some(line) || (p.by.is_none() && p.id == l.id), |id| p.id == id)
    };
    // A receipt the line moved goes back to its own date (the line's is checked by `reconcilable`).
    let moved = links.iter().filter(|l| l.kind == "payment" && !l.kept);
    let back: Vec<Date> = moved.filter_map(|l| v::parse_date(&l.moved.as_ref()?.date)).collect();
    crate::filings::ensure_books_open(&st.db, ctx.id, back).await?;
    let claims: Vec<Uuid> = links.iter().filter(|l| l.kind == "claim").map(|l| l.id).collect();
    if !claims.is_empty() {
        crate::claims::settle_bank(&mut *tx, ctx, &claims, line, None).await?;
    }
    for l in links {
        match (l.kind.as_str(), l.employee_id) {
            ("payment", _) => touched.invoices.extend(reconcile_payment(st, &mut *tx, ctx, l, None).await?),
            ("cheque", _) => crate::cheques::unclear(st, &mut *tx, ctx, l.id, line, &mut touched).await?,
            ("payroll_run", _) => crate::payroll::settle_bank(st, &mut *tx, ctx, l.id, line, None).await?,
            ("payroll_return", Some(e)) => {
                crate::payroll::record_return(st, &mut *tx, ctx, l.id, e, line, None).await?;
            }
            _ => {}
        }
    }
    // The expenses' payments go back (date, account): no entry of a closed period may change.
    for l in links.iter().filter(|l| l.kind == "expense" && (l.settled || l.before.is_some())) {
        let done = if l.settled {
            expenses::change_payments(st, &mut *tx, ctx, l.id, true, |_, list| {
                match &l.moved {
                    // Typed on the bill before the match: it stays, as it was typed.
                    Some(m) => {
                        for p in list.iter_mut().filter(|p| Some(p.id) == l.payment_id) {
                            (p.by, p.date, p.account) = (None, m.date.clone(), m.account.clone());
                        }
                    }
                    None => list.retain(|p| !recorded(l, p)),
                }
                Ok(())
            })
            .await
            .map(|_| ())
        } else {
            let paid = l.before.clone().unwrap_or_default();
            match expenses::load_locked(&mut *tx, ctx, l.id, false).await {
                Ok(now) => {
                    let mut back = now.clone();
                    (back.data.paid_at, back.data.payment_method, back.data.paid_account) =
                        (paid.at.clone(), paid.method.clone(), paid.account.clone());
                    expenses::ensure_payments_open(st, ctx, &now, &back).await?;
                }
                Err(AppError::Api { code: "not_found", .. }) => {} // in the trash: it posts nothing
                Err(e) => return Err(e),
            }
            match expenses::set_paid_tx(&mut *tx, ctx, l.id, paid, true, false).await {
                Ok(true) => expenses::follow_advance(st, &mut *tx, ctx, l.id).await,
                other => other.map(|_| ()),
            }
        };
        match done {
            Ok(()) => {
                if let Some(batch) = l.batch.filter(|_| l.settled) {
                    crate::supplier_payments::reopen_in(&mut *tx, ctx, batch).await?;
                }
            }
            Err(AppError::Api { code: "not_found", .. }) => {} // a bill purged from the trash
            Err(e) => return Err(e),
        }
    }
    Ok(touched)
}

async fn match_tx(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<MatchIn>,
) -> AppResult<Json<Value>> {
    let mut t = load_tx(&st, &ctx, id).await?;
    let a = load_account(&st, &ctx, t.account_id).await?;
    apply_match(&st, &ctx, &mut t, &a, req.links, req.difference, None).await?;
    Ok(Json(matched_json(&st, &ctx, &t).await?))
}

/// A line just matched, with what the match asks the user to check (`warnings`: a loan's final settlement that trued up
/// interest of earlier Tax Periods, `facilities::match_warnings`).
async fn matched_json(st: &AppState, ctx: &CompanyCtx, t: &Tx) -> AppResult<Value> {
    let mut out = tx_json(t);
    let warnings = crate::facilities::match_warnings(st, ctx, t.data.facility.as_ref(), t.date).await?;
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    Ok(out)
}

/// The document line `t` created and is matched to, still in the books: what its undo asks about.
enum Created {
    Purchase(Box<expenses::StoredExpense>),
    Invoice(Box<invoices::Stored>),
}

impl Created {
    /// The document and its version, as the question names them.
    fn version(&self) -> (Uuid, time::OffsetDateTime) {
        match self {
            Created::Purchase(e) => (e.id, e.updated_at),
            Created::Invoice(s) => (s.id, s.updated_at),
        }
    }

    /// What `409 created_document` says: `action` is what the answer `remove` does to it.
    async fn json(&self, st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
        let mut out = match self {
            Created::Purchase(e) => json!({
                "kind": "expense", "id": e.id, "label": e.data.supplier_name, "date": e.data.date,
                "amount": round2(to_supplier(&e.data)), "currency": e.data.currency,
                "action": if expenses::reversed_only(st, ctx, e).await? { "reverse" } else { "delete" },
            }),
            Created::Invoice(s) => json!({
                "kind": "invoice", "id": s.id, "label": s.number, "date": s.doc.input.issue_date,
                "amount": s.doc.totals().tax_inclusive, "currency": s.doc.input.currency, "action": "credit",
            }),
        };
        out["updated_at"] = json!(crate::rfc3339(self.version().1));
        Ok(out)
    }
}

/// See [`Created`]. `None` too when it left the books since: deleted, reversed or credited in full.
async fn created_document(st: &AppState, ctx: &CompanyCtx, t: &Tx) -> AppResult<Option<Created>> {
    let linked = |kind: &str, id: Uuid| t.data.links.iter().any(|l| l.kind == kind && l.id == id);
    if let Some(id) = t.data.created_invoice.filter(|id| linked("invoice", *id)) {
        let docs = invoices::load_all(st, ctx).await?;
        let gone = invoices::credits::in_full(&docs, id);
        let invoice = docs.into_iter().find(|s| s.id == id && !gone);
        return Ok(invoice.map(|s| Created::Invoice(Box::new(s))));
    }
    if !t.data.links.iter().any(|l| l.kind == "expense") {
        return Ok(None);
    }
    let id = match t.data.created_expense {
        Some(id) => Some(id),
        // Matched before the line kept it: the audit trail says so.
        None => sqlx::query_scalar::<_, String>(
            "SELECT details->>'expense_id' FROM audit_log WHERE company_id = $1 AND action = 'bank.matched' \
             AND details->>'transaction_id' = $2 AND details->>'created' = 'true' ORDER BY id DESC LIMIT 1",
        )
        .bind(ctx.id)
        .bind(t.id.to_string())
        .fetch_optional(&st.db)
        .await?
        .and_then(|id| id.parse().ok()),
    };
    let Some(id) = id.filter(|id| linked("expense", *id)) else { return Ok(None) };
    match expenses::load_one(st, ctx, id).await {
        Ok(e) => Ok(e.data.reversal.is_none().then(|| Created::Purchase(Box::new(e)))),
        Err(AppError::Api { code: "not_found", .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Undoes what reconciled line `t`. `remove`: the document the line created, as it was asked about, goes in the same
/// transaction (a purchase to the trash, or reversed where it may no longer be deleted; an invoice by a credit note of
/// all of it); `None`: it stays.
async fn reset_tx(st: &AppState, ctx: &CompanyCtx, t: &mut Tx, remove: Option<Created>) -> AppResult<()> {
    ctx.require(Role::Accountant)?;
    need_areas(ctx, t.data.links.iter().map(|l| l.kind.as_str()).chain(t.data.payout.map(|_| "payout")))?;
    // The lease first: a sign-off refuses while it is held (`reconciliation::save`), and `reconcilable` waits for one
    // being saved and sees it.
    let lease = lock_line(st, t.id).await?;
    let (mut facility_lease, mut document_lease) = (None, None);
    let done: AppResult<crate::cheques::Touched> = async {
        reconcilable(st, ctx, t).await?;
        // The undo is of the links as they are now: a match may have completed since the line was read.
        if load_tx(st, ctx, t.id).await?.updated_at != t.updated_at {
            return Err(AppError::conflict("already_reconciled", "This line was just reconciled elsewhere; reload it"));
        }
        if let Some(r) = &t.data.facility {
            facility_lease = Some(crate::facilities::hold(st, r.id).await?);
            crate::facilities::ensure_reset(st, ctx, r, t.date, t.updated_at, t.data.amount).await?;
        }
        let made = if remove.is_some() { created_document(st, ctx, t).await? } else { None };
        if made.as_ref().map(Created::version) != remove.as_ref().map(Created::version) {
            return Err(AppError::conflict("already_reconciled", "The document this line created changed; reload it"));
        }
        if let Some(Created::Purchase(e)) = &made {
            document_lease = Some(claim(st, e.id).await?);
            expenses::ensure_taken_back(st, ctx, e).await?;
        }
        let from = t.data.status();
        if reported(&t.data, &ledger::settings(st, ctx).await?.accounts) {
            crate::filings::ensure_unlocked(&st.db, ctx.id, t.date).await?;
        }
        let was = t.clone();
        let explicit = t.data.transfer_peer.take();
        let mut counterpart = explicit;
        if explicit.is_none() && !t.data.fixed_transfer && t.data.account.as_deref().is_some_and(bank_code_ok) {
            let accounts = load_accounts(st, ctx).await?.into_iter().collect();
            let lines = load_txs(st, ctx, None, Some("categorised")).await?;
            counterpart = transfer_pairs(&accounts, &lines).get(&t.id).map(|p| p.id);
        }
        let mut peer = if let Some(id) = counterpart {
            let mut other = load_tx(st, ctx, id).await?;
            let pair = [was, other.clone()];
            if other.data.transfer_peer.take() != explicit.map(|_| t.id) {
                return Err(AppError::conflict("already_reconciled", "The counterpart changed. Reload the statement"));
            }
            other.data.fixed_transfer = true;
            let stays = counterpart_stays(st, ctx, &other, t.date, &pair, std::slice::from_ref(&other)).await?;
            Some((other, stays))
        } else {
            None
        };
        // The pay runs that name this line while it does not know them (a match cut off in between) are freed with it.
        let mut links = std::mem::take(&mut t.data.links);
        if from == "unmatched" {
            links = unknown_runs(st, ctx).await?.remove(&t.id).unwrap_or_default();
            need_areas(ctx, links.iter().map(|l| l.kind.as_str()))?;
        }
        let a = load_account(st, ctx, t.account_id).await?;
        let mut tx = ctx.begin(&st.db).await?;
        let touched = Box::pin(undo_links(st, &mut tx, ctx, t.id, &links)).await?;
        match &made {
            Some(Created::Purchase(e)) => {
                Box::pin(expenses::take_back_in(st, &mut tx, ctx, e)).await?;
                t.data.created_expense = None;
            }
            Some(Created::Invoice(_)) => t.data.created_invoice = None,
            None => {}
        }
        t.data = TxData {
            links: Vec::new(),
            account: None,
            ignored: a.opened_after(t.date),
            by: None,
            rule_id: None,
            note: None,
            payout: None,
            rate: None,
            to_rate: None,
            vat: None,
            splits: Vec::new(),
            difference: None,
            facility: None,
            einvoice_reason: None,
            ..t.data.clone()
        };
        to_booked_day(&mut tx, st, ctx, t).await?;
        // A payment to the FTA this line recorded goes with its categorisation.
        if let Some((o, stays)) = peer.as_mut() {
            save_pair(&mut tx, ctx, t, from, (o, "categorised", *stays)).await?;
        } else {
            save_line(&mut tx, ctx, t, from).await?;
        }
        crate::tax_account::link_bank_line(&mut tx, ctx, t.id, None).await?;
        let taken = made.as_ref().map(|m| match m {
            Created::Purchase(e) => e.id,
            Created::Invoice(s) => s.id,
        });
        ctx.audit_tx(&mut tx, "bank.reset", json!({ "transaction_id": t.id, "removed": taken })).await?;
        crate::supplier_payments::settle_batches(st, &mut tx, ctx, &batches(&links)).await?;
        match made {
            // The credit note is issued in this transaction and commits it.
            Some(Created::Invoice(s)) => drop(Box::pin(invoices::credit_whole(st, ctx, tx, s.id)).await?),
            _ => tx.commit().await?,
        }
        Ok(touched)
    }
    .await;
    for held in [facility_lease, document_lease].into_iter().flatten() {
        held.release().await;
    }
    lease.release().await;
    done?.finish(st, ctx).await;
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ResetIn {
    /// Whether the document the line created goes with the match (`remove`) or stays in the books (`keep`).
    created_document: Option<String>,
    /// The document that answer is about, as `409 created_document` named it.
    document: Option<Asked>,
}

#[derive(Deserialize)]
struct Asked {
    id: Uuid,
    updated_at: String,
}

/// Undoes a line. One that created a purchase or an invoice needs an answer that names it and its version: without one
/// `409 created_document` says what it is now, and nothing changes.
async fn reset(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(req): v::InputOr<ResetIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut t = load_tx(&st, &ctx, id).await?;
    let remove = match req.created_document.as_deref() {
        // Deleting a purchase and issuing a credit note are critical, as on their own routes.
        Some("remove") => crate::integrations::require_full_scope(&ctx.auth).map(|_| true)?,
        Some("keep") | None => false,
        Some(_) => return Err(AppError::field("created_document", "invalid")),
    };
    let asked = req.document.filter(|_| req.created_document.is_some());
    let asked = match asked {
        Some(a) => v::version(&Some(a.updated_at))?.map(|at| (a.id, at)),
        None => None,
    };
    need_areas(&ctx, t.data.links.iter().map(|l| l.kind.as_str()))?;
    reconcilable(&st, &ctx, &t).await?; // no question about a line that cannot be undone
    let made = created_document(&st, &ctx, &t).await?;
    match &made {
        Some(made) if asked != Some(made.version()) => {
            let body = json!({
                "error": "created_document",
                "message": "This line created the document it is matched to: say whether it goes too (remove) or stays (keep), naming it as here",
                "document": made.json(&st, &ctx).await?,
            });
            return Ok((StatusCode::CONFLICT, Json(body)).into_response());
        }
        // An answer about a document the line has no more to do with: the match there now was never shown.
        None if asked.is_some_and(|(id, _)| !t.data.links.iter().any(|l| l.id == id)) => {
            return Err(AppError::conflict("already_reconciled", "This line was just reconciled elsewhere; reload it"));
        }
        _ => {}
    }
    let remove = made.filter(|_| remove);
    reset_tx(&st, &ctx, &mut t, remove).await?;
    Ok(Json(tx_json(&t)).into_response())
}

/// A marketplace payout: the line is the money the marketplace paid out of 1160 Marketplace clearing, so it
/// is categorised there, for exactly the payout's amount, once.
async fn match_payout(st: &AppState, ctx: &CompanyCtx, t: &mut Tx, a: &AccountData, id: Uuid) -> AppResult<()> {
    require_open(t)?;
    let payout = crate::marketplaces::payouts(st, ctx)
        .await?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| AppError::field("links", "invalid"))?;
    if a.currency != AED || payout.amount != t.data.amount {
        return Err(AppError::field("links", "allocations_must_equal_amount"));
    }
    // Two lines matched to one payout at once: only one gets past the check below.
    let lease = crate::try_lock(&st.db, &format!("payout:{id}"))
        .await?
        .ok_or_else(|| AppError::conflict("already_reconciled", "This payout is being matched right now; reload it"))?;
    let done = async {
        if payout_lines(st, ctx).await?.contains_key(&id) {
            return Err(AppError::field("links", "already_linked"));
        }
        t.data.payout = Some(id);
        categorise_tx(st, ctx, t, one(acct::MARKETPLACE, None), Some(payout.label), None, None, None, false).await
    }
    .await;
    lease.release().await;
    done
}

/// Both versions are checked in one transaction. Take the rows in a stable order even if
/// another member matches or undoes the same transfer from the other statement. `stays`: `counterpart_stays`.
async fn save_pair(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    t: &mut Tx,
    from: &str,
    (o, other_from, stays): (&mut Tx, &str, bool),
) -> AppResult<()> {
    if !stays {
        reconciliation::ensure_open_in(db, ctx, o.account_id, o.date).await?;
    }
    if t.id < o.id {
        save_line(db, ctx, t, from).await?;
        write_line(db, ctx, o, other_from).await
    } else {
        write_line(db, ctx, o, other_from).await?;
        save_line(db, ctx, t, from).await
    }
}

/// Whether the books of the counterpart `o`'s day are the same with the lines `is` as with `was`, when a line of `day` is
/// paired with it or parted from it: the transfer posts once, from the money out, and that entry stays. Then closed books
/// and a signed-off statement that hold `o` do not stand in the way; otherwise it must be open like any line.
async fn counterpart_stays(
    st: &AppState,
    ctx: &CompanyCtx,
    o: &Tx,
    day: Date,
    was: &[Tx],
    is: &[Tx],
) -> AppResult<bool> {
    let accounts: HashMap<Uuid, AccountData> = load_accounts(st, ctx).await?.into_iter().collect();
    let own = accounts.get(&o.account_id).map(|a| a.ledger_code.as_str());
    let held = |lines: &[Tx]| {
        let mut net: BTreeMap<String, Decimal> = BTreeMap::new();
        for p in build_postings(&accounts, lines).into_iter().filter(|p| p.date == o.date) {
            for l in p.lines {
                *net.entry(l.account).or_default() += l.debit - l.credit;
            }
        }
        // On one day `reconcilable` asked for the other line already: only the counterpart's account is left.
        net.retain(|code, x| !x.is_zero() && (day != o.date || own == Some(code)));
        net
    };
    let stays = held(was) == held(is);
    if !stays {
        reconcilable(st, ctx, o).await?;
    }
    Ok(stays)
}

/// A transfer between two of the company's accounts. Preserve the rate already booked on a
/// categorised counterpart. Accepting a same-currency shortfall confirms the bank fee.
async fn match_transfer(st: &AppState, ctx: &CompanyCtx, t: &mut Tx, a: &AccountData, other: Uuid) -> AppResult<()> {
    require_open(t)?;
    let mut o = load_tx(st, ctx, other).await.map_err(|_| AppError::field("links", "invalid"))?;
    let oa = load_account(st, ctx, o.account_id).await?;
    let from = o.data.status();
    let waits = from == "unmatched";
    if o.account_id == t.account_id
        || (oa.currency == a.currency && o.data.amount > -t.data.amount)
        || o.data.amount.is_sign_negative() == t.data.amount.is_sign_negative()
        || (t.date - o.date).whole_days().abs() > 5
        || !(waits || o.data.account.as_deref() == Some(a.ledger_code.as_str()))
    {
        return Err(AppError::field("links", "invalid"));
    }
    let was = o.clone();
    if !waits {
        let accounts = load_accounts(st, ctx).await?.into_iter().collect();
        let lines = load_txs(st, ctx, None, Some("categorised")).await?;
        if o.data.transfer_peer.is_some() || transfer_pairs(&accounts, &lines).contains_key(&o.id) {
            return Err(AppError::conflict("already_reconciled", "This transfer already has a counterpart"));
        }
    }
    t.data.account = Some(oa.ledger_code.clone());
    t.data.rate = (a.currency != AED).then(|| a.rate());
    t.data.to_rate = (oa.currency != AED).then(|| oa.rate());
    if waits {
        o.data.account = Some(a.ledger_code.clone());
        o.data.rate = (oa.currency != AED).then(|| oa.rate());
        o.data.to_rate = (a.currency != AED).then(|| a.rate());
    }
    (t.data.transfer_peer, o.data.transfer_peer) = (Some(o.id), Some(t.id));
    (t.data.fixed_transfer, o.data.fixed_transfer) = (true, true);
    let stays = counterpart_stays(st, ctx, &o, t.date, &[was], &[t.clone(), o.clone()]).await?;
    let mut tx = ctx.begin(&st.db).await?;
    save_pair(&mut tx, ctx, t, "unmatched", (&mut o, from, stays)).await?;
    for line in [&*t, &o] {
        let details =
            json!({"transaction_id":line.id,"account":line.data.account,"transfer_peer":line.data.transfer_peer});
        ctx.audit_tx(&mut tx, "bank.categorised", details).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// A cheque of the register the bank paid (`cheque`, B085): a deposit of a received cheque or the debit of an issued
/// one, for what it holds on its documents, on or after its date. The cheque's documents and the line are written in
/// one transaction; the line's undo takes the clearing back (`cheques::unclear`).
async fn match_cheque(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    a: &AccountData,
    id: Uuid,
    by: Option<&str>,
) -> AppResult<()> {
    require_open(t)?;
    if a.card() || a.clearing() || a.cash() {
        return Err(AppError::field("links", "payment_not_matchable")); // as `payer`: a cheque clears into a bank account
    }
    let lease = lock_line(st, t.id).await?;
    let done = async {
        let mut tx = ctx.begin(&st.db).await?;
        let account = (t.account_id, a.ledger_code.as_str(), a.currency.as_str());
        let (label, touched) =
            crate::cheques::clear_by_line(st, &mut tx, ctx, id, t.id, account, t.date, t.data.amount).await?;
        t.data.links =
            vec![Link { kind: "cheque".into(), id, amount: t.data.amount.abs(), label, ..Default::default() }];
        t.data.by = by.map(str::to_string);
        save_line(&mut tx, ctx, t, "unmatched").await?;
        ctx.audit_tx(&mut tx, "bank.matched", json!({ "transaction_id": t.id, "links": 1, "by": by })).await?;
        tx.commit().await?;
        touched.finish(st, ctx).await;
        Ok(())
    }
    .await;
    lease.release().await;
    done
}

/// A payroll run's WPS transfer (`payroll_run`, money out: exactly the run's net pay in AED), or one employee's
/// salary the bank returned (`payroll_return`, money in) or paid again (money out): the run records the payment
/// (`payroll::settle_bank`, `payroll::record_return`) and the line is matched to it in one transaction. A line is
/// matched once.
async fn match_payroll(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    a: &AccountData,
    l: &LinkIn,
    by: Option<&str>,
) -> AppResult<()> {
    require_open(t)?;
    if a.card() {
        return Err(AppError::field("links", "invalid"));
    }
    let aed = round2(t.data.amount * a.rate());
    let lease = lock_line(st, t.id).await?;
    let doc = match crate::try_lock(&st.db, &format!("bank-doc:{}", l.id)).await {
        Ok(Some(d)) => d,
        other => {
            lease.release().await;
            return Err(other.err().unwrap_or_else(|| {
                AppError::conflict("already_reconciled", "This run is being matched right now; reload it")
            }));
        }
    };
    let mut run = None;
    let done = async {
        let mut tx;
        let link = match (l.kind.as_str(), l.employee_id) {
            ("payroll_run", _) => {
                if aed >= Decimal::ZERO {
                    return Err(AppError::field("links", "money_in_matches_invoices"));
                }
                let (label, net) = crate::payroll::run_net(st, ctx, l.id).await?;
                if net != -aed {
                    return Err(AppError::field("links", "allocations_must_equal_amount"));
                }
                run = Some(crate::payroll::hold(st, l.id).await?);
                tx = ctx.begin(&st.db).await?;
                crate::payroll::settle_bank(st, &mut tx, ctx, l.id, t.id, Some((t.date, &a.ledger_code))).await?;
                Link { kind: l.kind.clone(), id: l.id, amount: -aed, label, ..Default::default() }
            }
            ("payroll_return", Some(e)) => {
                let entry = Some((t.date, a.ledger_code.as_str(), aed));
                tx = ctx.begin(&st.db).await?;
                let label = crate::payroll::record_return(st, &mut tx, ctx, l.id, e, t.id, entry).await?;
                Link {
                    kind: l.kind.clone(),
                    id: l.id,
                    amount: aed.abs(),
                    label,
                    employee_id: Some(e),
                    ..Default::default()
                }
            }
            _ => return Err(AppError::field("links", "invalid")),
        };
        t.data.links = vec![link];
        t.data.by = by.map(str::to_string);
        save_line(&mut tx, ctx, t, "unmatched").await?;
        ctx.audit_tx(&mut tx, "bank.matched", json!({ "transaction_id": t.id, "links": 1, "by": by })).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    if let Some(run) = run {
        run.release().await;
    }
    doc.release().await;
    lease.release().await;
    done
}

/// Payroll runs and returned salaries a line could be (`match_payroll`): a run whose net pay equals a payment out
/// within 7 days of its payment or due date, or with WPS or SALARY in the bank text; for owners and admins who
/// reach payroll, an employee's net pay coming back (or the return paid again) with such words in the text.
async fn payroll_candidates(st: &AppState, ctx: &CompanyCtx, t: &Tx, a: &AccountData) -> AppResult<Vec<Candidate>> {
    if a.card() || !ctx.payroll_totals {
        return Ok(Vec::new());
    }
    let text = t.data.text().to_uppercase();
    let wps = ["WPS", "SALAR", "PAYROLL"].iter().any(|w| text.contains(w));
    let aed = round2(t.data.amount * a.rate());
    let mut out = Vec::new();
    if aed < Decimal::ZERO {
        // A run a line paid already records it (`payable_runs` leaves it out).
        for (id, label, date, net) in crate::payroll::payable_runs(st, ctx).await? {
            let near = (t.date - date).whole_days().abs() <= 7;
            if net == -aed && (near || wps) {
                let score = 60 + if near { 20 } else { 0 } + if wps { 15 } else { 0 };
                let reasons =
                    [Some("amount"), near.then_some("date"), wps.then_some("name")].into_iter().flatten().collect();
                out.push(candidate("payroll_run", id, label, date.to_string(), net, score, reasons));
            }
        }
    }
    if wps && ctx.role >= Role::Admin && ctx.reaches(Area::Payroll, true) {
        for (run, employee, label, paid) in crate::payroll::returnable(st, ctx, aed, t.date).await? {
            let mut c = candidate("payroll_return", run, label, paid, aed.abs(), 70, vec!["amount", "name"]);
            c.employee_id = Some(employee);
            out.push(c);
        }
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CategoriseIn {
    account: String,
    note: Option<String>,
    /// For an income account: its VAT treatment (`INCOME_TREATMENTS`, out of scope when left out).
    vat: Option<String>,
    /// Money out to 2100, 2150 or 2600: the first day of the filed return it pays (`tax_account::link_bank_line`).
    #[serde(default)]
    tax_period: Option<String>,
    /// Several accounts instead of `account` (B077), adding up to the line.
    lines: Vec<Split>,
    /// Zero-rated income on or after the e-invoicing go-live without an e-invoice: why (B065, `EINVOICE_REASONS`).
    einvoice_reason: Option<String>,
    /// Tracking dimension values of `account` (B115).
    #[serde(default)]
    dims: crate::dimensions::Dims,
}

/// Why zero-rated income booked from a bank line on or after the e-invoicing go-live needs no e-invoice (B065): a sale
/// to a consumer (MD 244/2025 Art. 5(2)) or an Excluded Transaction (MD 243/2025 Art. 4(1)).
fn einvoice_reason_ok(r: &str, on: Date) -> bool {
    match r {
        "consumer" => true,
        "tax_group" => crate::mandate::tax_group_window(on),
        _ => crate::mandate::EXCLUSIONS.contains(&r),
    }
}

/// One account for the whole line.
fn one(code: &str, vat: Option<String>) -> Vec<Split> {
    vec![Split { account: code.into(), vat, ..Default::default() }]
}

/// Categorises a line to one account (`splits` of one: the whole line) or several (B077: `splits` adding up to the
/// line, each with its VAT treatment). Zero-rated income on or after the company's e-invoicing go-live needs an
/// e-invoice (MD 243/2025 Art. 3, 6(1); a zero-rated supply needs a tax invoice anyway, Decree-Law Art. 65(1)): it is
/// refused (`422 vat: needs_einvoice`) unless `reason` says why there is none, which is audited (B065). `member`: a
/// member entered the splits, so those on income or expense accounts name the dimensions required on bank lines (B115);
/// what the app posts itself (rules, facility instalments, disputes, transfers) is never refused for a missing value.
#[allow(clippy::too_many_arguments)]
async fn categorise_tx(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    mut splits: Vec<Split>,
    note: Option<String>,
    rule: Option<Uuid>,
    reason: Option<String>,
    tax_period: Option<Date>,
    member: bool,
) -> AppResult<()> {
    ctx.require(Role::Accountant)?;
    let single = splits.len() == 1;
    let code = splits.first().map(|x| x.account.clone()).unwrap_or_default();
    // Moving a payout's line elsewhere unmatches the payout.
    need_areas(ctx, t.data.payout.filter(|_| !single || code != acct::MARKETPLACE).map(|_| "payout"))?;
    reconcilable(st, ctx, t).await?;
    if t.data.transfer_peer.is_some()
        || (t.data.facility.is_some() && t.data.status() == "categorised")
        || !matches!(t.data.status(), "unmatched" | "categorised")
    {
        return Err(AppError::conflict("already_reconciled", "Undo the current reconciliation of this line first"));
    }
    if note.as_ref().is_some_and(|n| n.chars().count() > 500) {
        return Err(AppError::field("note", "too_long"));
    }
    let accounts = load_accounts(st, ctx).await?;
    let custom = ledger::settings(st, ctx).await?.accounts;
    let own = accounts.iter().find(|(id, _)| *id == t.account_id).map(|(_, a)| a);
    let chart = ledger_accounts(&accounts, &custom);
    let mut e = Errors::default();
    if splits.is_empty() || splits.len() > 20 {
        e.add("lines", "out_of_range");
    }
    let field = |i: usize, f: &str| if single { f.to_string() } else { format!("lines.{i}.{f}") };
    let dimensions = crate::dimensions::load(st, ctx).await?;
    for (i, x) in splits.iter_mut().enumerate() {
        let pl = matches!(ledger::kind_by_code(&x.account), ledger::AccountType::Income | ledger::AccountType::Expense);
        let required = (member && pl).then_some("bank");
        if !x.dims.is_empty() || required.is_some() {
            crate::dimensions::check(&dimensions, &x.dims, &field(i, "dims"), required, &mut e);
        }
        x.note = x.note.take().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        if own.is_some_and(|a| a.ledger_code == x.account) || !chart.iter().any(|(c, _)| *c == x.account) {
            e.add(field(i, "account"), "invalid");
        } else if holds_input_vat(&x.account, &custom) {
            e.add(field(i, "account"), "vat_account");
        } else if !single && (module_code(&x.account, &custom) || x.account == acct::MARKETPLACE) {
            e.add(field(i, "account"), "transfer"); // transfers and payouts are a whole line (`build_postings`)
        }
        let income = is_income(&x.account, &custom);
        if x.vat.as_deref().is_some_and(|v| !income || !INCOME_TREATMENTS.contains(&v)) {
            e.add(field(i, "vat"), "invalid");
        }
        // A rule saved before the choice was kept books as it always did, for the return to list (`RuleData::parts`).
        if income && rule.is_none() {
            x.vat.get_or_insert_with(|| "out_of_scope".into());
        }
        if single {
            x.amount = t.data.amount.abs();
        } else if t.data.facility.is_none() || x.amount >= Decimal::ZERO {
            e.decimal(&field(i, "amount"), x.amount, Decimal::new(1, 2), Decimal::from(1_000_000_000_000i64), 2);
        }
        if x.note.as_ref().is_some_and(|n| n.chars().count() > 200) {
            e.add(field(i, "note"), "too_long");
        }
    }
    // Saturating: an amount beyond the limit is refused above and must not overflow first.
    if !single && splits.iter().fold(Decimal::ZERO, |a, x| a.saturating_add(x.amount)) != t.data.amount.abs() {
        e.add("lines", "allocations_must_equal_amount");
    }
    e.finish()?;
    let zero = splits.iter().any(|x| x.vat.as_deref() == Some("zero"));
    let reason = reason.filter(|_| zero);
    if zero && t.date >= crate::filings::einvoicing_golive(st, ctx, t.date, t.date).await? {
        match reason.as_deref() {
            None => return Err(AppError::field("vat", "needs_einvoice")),
            Some(r) if !einvoice_reason_ok(r, t.date) => return Err(AppError::field("einvoice_reason", "invalid")),
            Some(_) => {}
        }
    }
    let from = t.data.status();
    let was_reported = reported(&t.data, &custom);
    let previous_transfer = t.data.account.as_ref().is_some_and(|c| accounts.iter().any(|(_, a)| a.ledger_code == *c));
    if single {
        let x = splits.remove(0);
        (t.data.account, t.data.vat, t.data.splits, t.data.dims) = (Some(x.account), x.vat, Vec::new(), x.dims);
    } else {
        (t.data.account, t.data.vat, t.data.splits) = (None, None, splits);
        t.data.dims.clear();
    }
    t.data.keep_split_signs = !single;
    t.data.einvoice_reason = reason;
    if was_reported || reported(&t.data, &custom) {
        crate::filings::ensure_unlocked(&st.db, ctx.id, t.date).await?;
    }
    // The Central Bank's rate of the line's date, as a document's (IAS 21.21; Decree-Law Art. 69 for the VAT of income
    // booked here); the account's own rate only when none can be had.
    t.data.rate = match own.filter(|a| a.currency != AED) {
        Some(a) => {
            // No tax is charged on these lines: while the bank's site is down the latest rate at hand does.
            let rate = crate::fx::quote(st, ctx, true, false, &a.currency, t.date).await;
            Some(rate.map_or_else(|_| a.rate(), |q| q.rate))
        }
        None => None,
    };
    let target = accounts.iter().find(|(_, a)| single && a.ledger_code == code);
    t.data.to_rate = target.filter(|(_, a)| a.currency != AED).map(|(_, a)| a.rate());
    if !single || code != acct::MARKETPLACE {
        t.data.payout = None; // no longer the marketplace's payout
    }
    t.data.note = note;
    t.data.rule_id = rule;
    t.data.by = rule.map(|_| "rule".to_string());
    // Money paid to the FTA for a filed return (docs/TAX-FILING.md "FTA account"): the payment in the same transaction.
    let kind = crate::tax_account::KINDS.into_iter().find(|k| single && crate::tax_account::payable_account(k) == code);
    let payment = match (tax_period, kind) {
        (None, _) => None,
        (Some(start), Some(kind)) if t.data.amount < Decimal::ZERO => {
            Some((kind, start, round2(-t.data.amount * t.rate(own.expect("the line's account"))), t.date))
        }
        _ => return Err(AppError::field("tax_period", "invalid")),
    };
    let mut tx = ctx.begin(&st.db).await?;
    let mut peer = None;
    if previous_transfer || target.is_some() {
        // Serialize reciprocal categorisations before looking for the other leg.
        sqlx::query("SELECT id FROM bank_accounts WHERE company_id=$1 ORDER BY id FOR UPDATE")
            .bind(ctx.id)
            .fetch_all(&mut *tx)
            .await?;
        let chart = accounts.iter().cloned().collect::<HashMap<_, _>>();
        let mut lines = load_txs(st, ctx, None, Some("categorised")).await?;
        let paired = transfer_pairs(&chart, &lines);
        if paired.contains_key(&t.id) {
            return Err(AppError::conflict("already_reconciled", "Undo this transfer first"));
        }
        if let (Some((id, to)), Some(own)) = (target, own) {
            let mut spread = false;
            let pick = lines.iter().position(|o| {
                if o.account_id != *id
                    || o.data.account.as_deref() != Some(&own.ledger_code)
                    || paired.contains_key(&o.id)
                    || o.data.transfer_peer.is_some()
                    || (o.date - t.date).whole_days().abs() > 5
                    || o.data.amount.is_sign_negative() == t.data.amount.is_sign_negative()
                {
                    return false;
                }
                if own.currency == to.currency {
                    // Prefer an exact counterpart. A receipt short by what may be a bank fee needs confirmation, even
                    // for a rule; a wider gap is another transfer, whose own counterpart may not be imported yet.
                    let fee = -(t.data.amount + o.data.amount);
                    let sent = t.data.amount.abs().max(o.data.amount.abs());
                    spread |= fee > Decimal::ZERO && fee <= Decimal::ONE_HUNDRED.max(sent / Decimal::TEN);
                    return fee.is_zero();
                }
                spread = true;
                let sent = round2(t.data.amount * t.rate(own));
                let received = round2(o.data.amount * o.rate(to));
                (sent + received).abs() * Decimal::ONE_HUNDRED <= sent.max(received)
            });
            if let Some(index) = pick {
                let mut o = lines.swap_remove(index);
                let was = o.clone();
                (t.data.transfer_peer, t.data.fixed_transfer) = (Some(o.id), true);
                o.data.transfer_peer = Some(t.id);
                let stays = counterpart_stays(st, ctx, &o, t.date, &[was], &[t.clone(), o.clone()]).await?;
                peer = Some((o, stays));
            } else if spread {
                return Err(AppError::field("account", "confirm_transfer"));
            }
            t.data.fixed_transfer = true;
        }
    }
    if let Some((o, stays)) = peer.as_mut() {
        save_pair(&mut tx, ctx, t, from, (o, "categorised", *stays)).await?;
    } else {
        save_line(&mut tx, ctx, t, from).await?;
    }
    crate::tax_account::link_bank_line(&mut tx, ctx, t.id, payment).await?;
    let parts: Vec<&str> = t.data.parts().into_iter().map(|p| p.0).collect();
    let details =
        json!({ "transaction_id": t.id, "account": parts.join(","), "tax_period": tax_period.map(|d| d.to_string()) });
    ctx.audit_tx(&mut tx, "bank.categorised", details).await?;
    if let Some(r) = &t.data.einvoice_reason {
        let details = json!({ "transaction_id": t.id, "reason": r });
        ctx.audit_tx(&mut tx, "bank.zero_rated_without_einvoice", details).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn categorise(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CategoriseIn>,
) -> AppResult<Json<Value>> {
    let tax_period = match req.tax_period.as_deref().map(v::parse_date) {
        Some(None) => return Err(AppError::field("tax_period", "invalid_date")),
        other => other.flatten(),
    };
    let mut t = load_tx(&st, &ctx, id).await?;
    let splits = if req.lines.is_empty() {
        vec![Split { dims: req.dims, ..one(&req.account, req.vat).remove(0) }]
    } else {
        req.lines
    };
    categorise_tx(&st, &ctx, &mut t, splits, req.note, None, req.einvoice_reason, tax_period, true).await?;
    Ok(Json(tx_json(&t)))
}

#[derive(Deserialize)]
struct IgnoreIn {
    ignored: bool,
}

async fn ignore(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<IgnoreIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut t = load_tx(&st, &ctx, id).await?;
    if !matches!(t.data.status(), "unmatched" | "ignored") {
        return Err(AppError::conflict("already_reconciled", "Undo the current reconciliation of this line first"));
    }
    // An ignored line is a reconciling item of a signed-off statement (B078).
    reconciliation::ensure_open(&st, &ctx, t.account_id, t.date).await?;
    let from = t.data.status();
    t.data.ignored = req.ignored || load_account(&st, &ctx, t.account_id).await?.opened_after(t.date);
    let mut tx = ctx.begin(&st.db).await?;
    if !req.ignored {
        to_booked_day(&mut tx, &st, &ctx, &mut t).await?;
    }
    save_line(&mut tx, &ctx, &mut t, from).await?;
    tx.commit().await?;
    Ok(Json(tx_json(&t)))
}

/// Reset detaches a rule or facility purchase, but the sealed line history still identifies it (including
/// resets before this check). Never infer ownership from a supplier, amount or provider reference.
async fn prior_purchase(st: &AppState, ctx: &CompanyCtx, line: Uuid) -> AppResult<Option<Uuid>> {
    let changes: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id, data FROM revisions WHERE company_id = $1 AND kind = 'bank_transactions' AND record_id = $2 ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .bind(line)
    .fetch_all(&st.db)
    .await?;
    #[derive(Deserialize)]
    struct Change {
        before: Option<TxData>,
    }
    for (id, data) in changes {
        let change: Change = open_doc(&ctx.dek, "revisions", id, &data)?;
        if let Some(t) = change.before
            && (t.by.as_deref() == Some("rule") || t.facility.as_ref().is_some_and(|r| r.part == "charge"))
            && let [l] = t.links.as_slice()
            && l.kind == "expense"
        {
            return Ok(Some(l.id));
        }
    }
    Ok(None)
}

fn purchase_link(e: &expenses::StoredExpense) -> Link {
    Link {
        kind: "expense".into(),
        id: e.id,
        payment_id: None,
        amount: e.data.totals().total_aed,
        label: format!("{} · {}", e.data.supplier_name, e.data.date),
        ..Default::default()
    }
}

/// Returns the linked purchase and whether it was newly created.
async fn expense_for_line(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    mut data: ExpenseData,
    by: Option<&str>,
    allow_duplicate: bool,
) -> AppResult<(expenses::StoredExpense, bool)> {
    ctx.require(Role::Accountant)?;
    need_areas(ctx, ["expense"])?;
    require_open(t)?;
    reconcilable(st, ctx, t).await?;
    if t.data.amount >= Decimal::ZERO && !(by == Some("rule") && data.credit_note && t.data.amount > Decimal::ZERO) {
        return Err(AppError::conflict("not_money_out", "Only money paid out becomes an expense"));
    }
    data.normalize();
    let a = load_account(st, ctx, t.account_id).await?;
    if data.due_date.is_some() || data.intended_payment_method.is_some() {
        return Err(AppError::field("due_date", "bank_payment_required"));
    }
    if data.currency != a.currency
        || data.credit_note != (t.data.amount > Decimal::ZERO)
        || data.paid_at.as_deref().is_some_and(|p| v::parse_date(p) != Some(t.date))
        || (!a.cash() && matches!(data.payment_method.as_deref(), Some("cash" | "employee" | "marketplace")))
    {
        return Err(AppError::field("payment_method", "bank_payment_required"));
    }
    if data.tax_point() != Some(t.date) {
        data.paid_at = Some(t.date.to_string());
    }
    if a.cash() {
        data.payment_method = Some("cash".into()); // out of a cash float (MD 256/2026 Art. 4(1))
    }
    data.paid_account = Some(a.ledger_code); // paid from this line's account
    let date = data.validate()?;
    if round2(to_supplier(&data)) != t.data.amount.abs() {
        return Err(AppError::field("net_amount", "allocations_must_equal_amount"));
    }
    if by.is_none() {
        // Entered by a person (a bank rule's expense carries no custom fields).
        crate::custom_fields::check(st, ctx, "expense", None, &mut data.custom_fields).await?;
    }
    let prior = match by == Some("rule") || t.data.facility.as_ref().is_some_and(|r| r.part == "charge") {
        true => prior_purchase(st, ctx, t.id).await?,
        false => None,
    };
    // A person books a facility's charge again once its purchase was taken out of the books; a rule never does.
    let gone = async |id: Uuid| -> AppResult<bool> {
        match expenses::load_one(st, ctx, id).await {
            Ok(e) => Ok(e.data.reversal.is_some()),
            Err(AppError::Api { code: "not_found", .. }) => Ok(true),
            Err(e) => Err(e),
        }
    };
    if let Some(id) = prior
        && (by.is_some() || !gone(id).await?)
    {
        let lease = claim(st, id).await?;
        let done = async {
            let e = expenses::load_one(st, ctx, id).await?;
            if !books_on_bank(&e)
                || e.is_bill()
                || e.data.paid_account != data.paid_account
                || e.data.currency != data.currency
                || e.data.date != data.date
                || e.data.credit_note != data.credit_note
                || to_supplier(&e.data) != t.data.amount.abs()
                || linked_expenses(st, ctx).await?.contains(&id)
            {
                return Err(AppError::field("links", "payment_not_matchable"));
            }
            t.data.links = vec![purchase_link(&e)];
            t.data.created_expense = Some(id);
            t.data.by = by.map(str::to_string);
            let mut tx = ctx.begin(&st.db).await?;
            save_line(&mut tx, ctx, t, "unmatched").await?;
            let details = json!({ "transaction_id": t.id, "expense_id": id, "by": by });
            ctx.audit_tx(&mut tx, "bank.matched", details).await?;
            tx.commit().await?;
            Ok(e)
        }
        .await;
        lease.release().await;
        return Ok((done?, false));
    }
    let (e, mut tx) = expenses::insert_tx(st, ctx, data, date, None, allow_duplicate).await?;
    // Insertion applies the approval policy and can turn a future payment into an unpaid bill.
    // Roll back both writes unless this purchase itself pays the line.
    if e.is_bill() || !books_on_bank(&e) || e.data.paid_date() != Some(t.date) {
        return Err(AppError::field("payment_method", "bank_payment_required"));
    }
    crate::review::consider_in(&mut tx, ctx, "expense", e.id, by).await?;
    t.data.links = vec![purchase_link(&e)];
    t.data.created_expense = Some(e.id);
    t.data.by = by.map(str::to_string);
    // One commit with the expense: a second request for the line gets a 409 and creates nothing.
    save_line(&mut tx, ctx, t, "unmatched").await?;
    let details = json!({ "transaction_id": t.id, "expense_id": e.id, "created": true, "by": by });
    ctx.audit_tx(&mut tx, "bank.matched", details).await?;
    tx.commit().await?;
    expenses::inserted(st, ctx, &e).await;
    Ok((e, true))
}

// --- Manual entries and cash counts (B080) ---------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct EntryIn {
    date: String,
    /// In the account's currency: money in positive, out negative.
    amount: Decimal,
    description: String,
    counterparty: Option<String>,
    reference: Option<String>,
    /// What it is, as on a statement line: posted to an account (`account` with `vat`, or `lines`), a purchase
    /// (`expense`, money out), a transfer from or to another own account (`transfer_account_id`), a bank facility's
    /// movement (`facility`); none of them: a line to reconcile later.
    account: Option<String>,
    vat: Option<String>,
    /// Tracking dimension values of `account` (B115).
    dims: crate::dimensions::Dims,
    lines: Vec<Split>,
    note: Option<String>,
    expense: Option<expenses::ExpenseIn>,
    transfer_account_id: Option<Uuid>,
    facility: Option<LinkIn>,
    einvoice_reason: Option<String>,
}

/// Adds a line to an account by hand (B080): a cash float has no statement, and a bank account may be kept without one.
/// It is reconciled at once like a statement line would be; a failure removes it again.
async fn create_entry(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EntryIn>,
) -> AppResult<Response> {
    let t = add_entry(&st, &ctx, id, req).await?;
    Ok((StatusCode::CREATED, Json(matched_json(&st, &ctx, &t).await?)).into_response())
}

async fn add_entry(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: EntryIn) -> AppResult<Tx> {
    ctx.require(Role::Accountant)?;
    let a = load_account(st, ctx, id).await?;
    if a.archived {
        return Err(archived());
    }
    let mut e = Errors::default();
    let date = v::parse_date(&req.date);
    match date {
        None => e.add("date", if req.date.is_empty() { "required" } else { "invalid_date" }),
        // The opening balance holds it already. A float is what the books say, whatever its opening day.
        Some(d) if !a.cash() && a.opened_after(d) => e.add("date", "before_opening"),
        _ => {}
    }
    let max = Decimal::from(1_000_000_000);
    e.decimal("amount", req.amount, -max, max, 2);
    if req.amount.is_zero() {
        e.add("amount", "required");
    }
    e.text("description", req.description.trim(), 1, 500);
    e.opt_text("counterparty", &req.counterparty, 200);
    e.opt_text("reference", &req.reference, 200);
    let actions = [req.account.is_some() || !req.lines.is_empty(), req.expense.is_some()]
        .into_iter()
        .chain([req.transfer_account_id.is_some(), req.facility.is_some()])
        .filter(|x| *x)
        .count();
    if actions > 1 {
        e.add("account", "one_of");
    }
    if req.expense.as_ref().is_some_and(|e| e.pay_later) {
        e.add("expense", "bank_payment_required");
    }
    if req.expense.is_some() && req.amount > Decimal::ZERO {
        e.add("expense", "not_money_out");
    }
    e.finish()?;
    let date = date.expect("validated");
    crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?;
    reconciliation::ensure_open(st, ctx, id, date).await?;
    let transfer = match req.transfer_account_id {
        Some(other) if other != id => {
            let o =
                load_account(st, ctx, other).await.map_err(|_| AppError::field("transfer_account_id", "invalid"))?;
            Some(o.ledger_code)
        }
        Some(_) => return Err(AppError::field("transfer_account_id", "invalid")),
        None => None,
    };
    let tid = Uuid::now_v7();
    let data = TxData {
        amount: req.amount,
        description: req.description.trim().to_string(),
        counterparty: req.counterparty.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()),
        reference: req.reference.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()),
        manual: true,
        ..Default::default()
    };
    let mut tx = ctx.begin(&st.db).await?;
    check_destination(&lock_account(&mut tx, ctx, id).await?, &a.currency)?;
    reconciliation::ensure_open_in(&mut tx, ctx, id, date).await?;
    // Its own id is its duplicate key: two entries alike are two entries.
    let updated_at: time::OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO bank_transactions (id, company_id, account_id, import_id, date, dedupe, data) \
         VALUES ($1, $2, $3, NULL, $4, uuid_send($1), $5) RETURNING updated_at",
    )
    .bind(tid)
    .bind(ctx.id)
    .bind(id)
    .bind(date)
    .bind(seal_doc(&ctx.dek, "bank_transactions", tid, &data))
    .fetch_one(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "bank.entry_created", json!({ "account_id": id, "transaction_id": tid })).await?;
    tx.commit().await?;
    let mut t = Tx { id: tid, account_id: id, import_id: None, date, data, provisional: false, updated_at };
    let done = match (req.account, req.lines, req.expense, transfer, req.facility) {
        (Some(code), lines, ..) if lines.is_empty() => {
            let split = vec![Split { dims: req.dims, ..one(&code, req.vat).remove(0) }];
            categorise_tx(st, ctx, &mut t, split, req.note, None, req.einvoice_reason, None, true).await
        }
        (_, lines, ..) if !lines.is_empty() => {
            categorise_tx(st, ctx, &mut t, lines, req.note, None, req.einvoice_reason, None, true).await
        }
        (_, _, Some(expense), ..) => {
            expense_for_line(st, ctx, &mut t, expense.data, None, expense.allow_duplicate).await.map(|_| ())
        }
        (_, _, _, Some(code), _) => {
            categorise_tx(st, ctx, &mut t, one(&code, None), req.note, None, None, None, false).await
        }
        (.., Some(f)) if f.kind == "facility" => apply_match(st, ctx, &mut t, &a, vec![f], None, None).await,
        (.., Some(_)) => Err(AppError::field("facility", "invalid")),
        _ => Ok(()),
    };
    if let Err(err) = done {
        // A sign-off could have included the entry while its categorisation was running.
        let mut tx = ctx.begin(&st.db).await?;
        reconciliation::ensure_open_in(&mut tx, ctx, id, date).await?;
        sqlx::query(
            "DELETE FROM bank_transactions WHERE id = $1 AND company_id = $2 AND status = 'unmatched' \
             AND updated_at = $3",
        )
        .bind(tid)
        .bind(ctx.id)
        .bind(updated_at)
        .execute(&mut *tx)
        .await?;
        ctx.audit_tx(&mut tx, "bank.entry_removed", json!({ "transaction_id": tid })).await?;
        tx.commit().await?;
        return Err(err);
    }
    crate::review::consider(st, ctx, "bank_transaction", tid, None).await?;
    Ok(t)
}

/// Removes a line entered by hand that is not reconciled (B080): voided, out of lists and balances, kept for record
/// retention.
async fn delete_entry(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let t = load_tx(&st, &ctx, id).await?;
    if !t.data.manual {
        return Err(AppError::conflict(
            "not_manual",
            "Only lines entered by hand can be removed; undo an import instead",
        ));
    }
    if !matches!(t.data.status(), "unmatched" | "ignored") {
        return Err(AppError::conflict("already_reconciled", "Undo the current reconciliation of this line first"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    reconciliation::ensure_open_in(&mut tx, &ctx, t.account_id, t.date).await?;
    let n = sqlx::query(
        "UPDATE bank_transactions t SET voided_at = now(), updated_at = clock_timestamp() \
         WHERE t.id = $1 AND t.company_id = $2 AND t.updated_at = $3 AND t.voided_at IS NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(t.updated_at)
    .execute(&mut *tx)
    .await?;
    if n.rows_affected() == 0 {
        return Err(AppError::conflict("already_reconciled", "This line was just changed elsewhere; reload it"));
    }
    ctx.audit_tx(&mut tx, "bank.entry_removed", json!({ "transaction_id": id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct CountIn {
    date: String,
    counted: Decimal,
}

/// A cash count (B080): what the float holds in the books on `date` against what was counted; a difference is posted
/// over or short to 7350 Cash over and short, as a till's is (docs/POS.md), by an entry on the float.
async fn count_cash(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CountIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let a = load_account(&st, &ctx, id).await?;
    if !a.cash() || a.archived {
        return Err(AppError::field("account", "not_cash"));
    }
    let mut e = Errors::default();
    let date = v::parse_date(&req.date);
    if date.is_none() {
        e.add("date", "invalid_date");
    }
    e.decimal("counted", req.counted, Decimal::ZERO, Decimal::from(1_000_000_000), 2);
    e.finish()?;
    let date = date.expect("validated");
    crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?;
    // Two counts at once would both post the same difference.
    let lease = crate::try_lock(&st.db, &format!("cash-count:{id}"))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "This float is being counted right now"))?;
    let done: AppResult<Value> = async {
        let book = float_balances(&st, &ctx, std::slice::from_ref(&a.ledger_code), date).await?[&a.ledger_code];
        let difference = req.counted - book;
        let mut line = Value::Null;
        if !difference.is_zero() {
            let entry = EntryIn {
                date: date.to_string(),
                amount: difference,
                description: format!("Cash count: counted {}, books {}", req.counted, book),
                account: Some(acct::CASH_OVER_SHORT.into()),
                ..Default::default()
            };
            line = tx_json(&add_entry(&st, &ctx, id, entry).await?);
        }
        ctx.audit(&st.db, "bank.cash_counted", json!({ "account_id": id, "transaction_id": line["id"] })).await;
        Ok(json!({ "date": date.to_string(), "book": book, "counted": req.counted, "difference": difference, "line": line }))
    }
    .await;
    lease.release().await;
    Ok(Json(done?))
}

/// A bank facility's movement (`facilities.rs`): the line is posted as the facility says (a loan's principal and
/// interest, a margin held or released) or becomes its charge's purchase, and is linked to it.
async fn match_facility(
    st: &AppState,
    ctx: &CompanyCtx,
    t: &mut Tx,
    a: &AccountData,
    l: &LinkIn,
    by: Option<&str>,
) -> AppResult<()> {
    require_open(t)?;
    // Booking a loan's settlement gap against interest is critical, as in MCP (`registry::effective_access`).
    if l.book_gap.is_some() {
        crate::integrations::require_full_scope(&ctx.auth)?;
    }
    let part = l.part.clone().unwrap_or_default();
    // Two lines for one instalment at once would both pay it; an edit or event of the facility meanwhile would plan on
    // what it no longer is.
    let lease = crate::facilities::hold(st, l.id).await?;
    let done = async {
        let plan = crate::facilities::plan(
            st,
            ctx,
            l.id,
            &part,
            (t.date, t.data.amount),
            (&a.currency, &a.ledger_code),
            (l.interest, l.payoff, l.book_gap),
        )
        .await?;
        let trued_up = match &plan {
            crate::facilities::Plan::Post(_, trued_up) => *trued_up,
            crate::facilities::Plan::Charge { .. } => None,
        };
        t.data.facility = Some(crate::facilities::Ref { id: l.id, part: part.clone(), trued_up, payoff: l.payoff });
        match plan {
            crate::facilities::Plan::Post(splits, _) => {
                categorise_tx(st, ctx, t, splits, None, None, None, None, false).await
            }
            crate::facilities::Plan::Charge { supplier, treatment } => {
                let mut draft = expense_draft(t, a, &supplier, "bank_charges", &treatment);
                // A debit establishes payment, not receipt of a tax invoice (VAT Decree-Law Art. 55).
                // Keep the payment date when the accountant later records receipt on the purchase.
                draft.paid_at = Some(t.date.to_string());
                draft.recoverable_percent = Decimal::ZERO;
                expense_for_line(st, ctx, t, draft, by, false).await.map(|_| ())
            }
        }
    }
    .await;
    lease.release().await;
    if done.is_err() {
        t.data.facility = None;
    }
    done
}

/// What the user confirms of a match that books what a loan's final settlement leaves of its principal against interest
/// (`registry::effective_access`): the line, the loan and the amount, in words and by name (`agent::described`); `None`
/// when no link does.
pub(crate) async fn describe_gap(st: &AppState, ctx: &CompanyCtx, input: &Value) -> Option<(String, Value)> {
    let (mut loans, mut facts) = (Vec::new(), Vec::new());
    for l in input["links"].as_array()?.iter().filter(|l| !l["book_gap"].is_null()) {
        let id = str_arg(l, "id").unwrap_or_default();
        let name = match id.parse() {
            Ok(id) => crate::facilities::label(st, ctx, id).await.unwrap_or_default(),
            Err(_) => String::new(),
        };
        let amount = decimal_arg(&l["book_gap"]);
        let gap = amount.map_or_else(|| l["book_gap"].to_string(), |g| g.to_string());
        let name = if name.is_empty() { &id } else { &name };
        loans.push(format!("{name}: AED {gap} of principal booked against interest"));
        facts.extend(amount.map(|a| json!({ "name": name, "amount": a })));
    }
    if loans.is_empty() {
        return None;
    }
    let line = match str_arg(input, "transaction_id").and_then(|s| s.parse().ok()) {
        Some(id) => load_tx(st, ctx, id).await.ok(),
        None => None,
    };
    let by = line.as_ref().map(|t| format!(" by bank line {} {}", t.date, t.data.amount)).unwrap_or_default();
    let line = line.map(|t| json!({ "date": t.date.to_string(), "amount": t.data.amount }));
    let text = format!("Final settlement of a loan{by}. {}", loans.join("; "));
    // A difference that is no number is only quoted.
    let facts = if facts.len() == loans.len() { json!({ "line": line, "loans": facts }) } else { Value::Null };
    Some((text, facts))
}

/// The bank lines linked to a facility, whose schedule counts them (`facility_lines`).
pub(crate) async fn facility_line_ids(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashSet<Uuid>> {
    Ok(load_txs(st, ctx, None, None).await?.into_iter().filter(|t| t.data.facility.is_some()).map(|t| t.id).collect())
}

/// The days bank lines paid bill `bill` partly from the margin of credit `facility` (`facilities::settlement`).
pub(crate) async fn margin_payments(
    st: &AppState,
    ctx: &CompanyCtx,
    facility: Uuid,
    bill: Uuid,
) -> AppResult<Vec<Date>> {
    let lines = load_txs(st, ctx, None, Some("matched")).await?.into_iter();
    let settled = lines.filter(|t| {
        t.data.facility.as_ref().is_some_and(|f| f.id == facility && f.part == "settlement")
            && t.data.links.iter().any(|l| l.kind == "expense" && l.id == bill)
    });
    Ok(settled.map(|t| t.date).collect())
}

/// The lines linked to bank facilities (`facilities.rs`): `(facility and part, date, matched at, signed AED, splits)`.
pub(crate) async fn facility_lines(
    st: &AppState,
    ctx: &CompanyCtx,
) -> AppResult<Vec<(crate::facilities::Ref, Date, time::OffsetDateTime, Decimal, Vec<Split>)>> {
    let accounts: HashMap<Uuid, AccountData> = load_accounts(st, ctx).await?.into_iter().collect();
    Ok(load_txs(st, ctx, None, None)
        .await?
        .into_iter()
        .filter(|t| t.data.status() != "unmatched")
        .filter_map(|t| {
            let f = t.data.facility.clone()?;
            if f.part == "settlement" {
                return Some((f, t.date, t.updated_at, t.data.difference.as_ref()?.amount, Vec::new()));
            }
            let rate = accounts.get(&t.account_id).map_or(Decimal::ONE, |a| t.rate(a));
            let parts = if t.data.splits.is_empty() {
                let parts = t.data.parts().into_iter();
                parts
                    .map(|(account, amount, _)| Split { account: account.into(), amount, ..Default::default() })
                    .collect()
            } else {
                t.data.splits.clone()
            };
            Some((f, t.date, t.updated_at, round2(t.data.amount * rate), parts))
        })
        .collect())
}

#[derive(Deserialize)]
struct InvoiceFromLineIn {
    customer_id: Uuid,
    description: String,
}

/// "Create invoice from this line" (B065): money in that is a zero-rated supply gets its tax invoice (Decree-Law Art.
/// 65(1)) and, after the go-live, its e-invoice (MD 243/2025 Art. 3): a draft of one zero-rated service line for the
/// line's amount, issued today (queued for transmission when e-invoicing applies) and matched.
async fn invoice_from_line(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<InvoiceFromLineIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    ctx.need(Area::Sales, true)?;
    let lease = lock_line(&st, id).await?;
    let (mut t, a, issued) = match Box::pin(issue_for_line(&st, &ctx, id, req)).await {
        Ok(result) => result,
        Err(e) => {
            lease.release().await;
            return Err(e);
        }
    };
    let link = LinkIn {
        kind: "invoice".into(),
        id: issued.id,
        amount: None,
        employee_id: None,
        payment_id: None,
        part: None,
        interest: None,
        payoff: false,
        book_gap: None,
    };
    let plan = MatchIn { links: vec![link], difference: None };
    match_documents(&st, &ctx, &mut t, &a, plan, None, lease).await?;
    Ok(Json(json!({ "invoice_id": issued.id, "number": issued.number, "transaction": tx_json(&t) })))
}

async fn issue_for_line(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    req: InvoiceFromLineIn,
) -> AppResult<(Tx, AccountData, invoices::Stored)> {
    let mut t = load_tx(st, ctx, id).await?;
    let a = load_account(st, ctx, t.account_id).await?;
    require_open(&t)?;
    reconcilable(st, ctx, &t).await?;
    if t.data.amount <= Decimal::ZERO || a.card() {
        return Err(AppError::field("amount", "money_in_only"));
    }
    let description = req.description.trim();
    let description = if description.is_empty() { t.data.description.as_str() } else { description };
    // A credit transfer names the payee's IBAN (PINT AE ibr-192-ae): without one in the profile, the means stays open.
    let iban = ctx.profile(&st.db).await?.bank.is_some_and(|b| b.iban.is_some());
    // IBT-002 is today. Earlier payment fixes the supply date (Decree-Law Art. 25,
    // MoF e-invoicing guidelines §12.2(23)), and the match keeps the bank date.
    let today = invoices::today();
    let bank_day = t.date.to_string();
    let input: invoices::InvoiceInput = serde_json::from_value(json!({
        "kind": "invoice", "customer_id": req.customer_id, "issue_date": today.to_string(), "currency": a.currency,
        "supply_date": (t.date < today).then_some(&bank_day),
        "payment_means": if iban { "30" } else { "1" }, "transaction_flags": "00000000",
        "lines": [{ "description": description.chars().take(500).collect::<String>(), "item_type": "S", "quantity": "1",
                    "unit_code": "C62", "unit_price": t.data.amount.to_string(), "tax_category": "Z" }],
    }))
    .map_err(|_| AppError::field("lines", "invalid"))?;
    // Only drafts can be deleted, and they carry no number: a deleted one frees the line for a new draft.
    let saved = match t.data.created_invoice {
        Some(id) => match invoices::load(st, ctx, id).await {
            Err(AppError::Api { code: "not_found", .. }) => None,
            other => Some(other?),
        },
        None => None,
    };
    let draft = if let Some(mut saved) = saved {
        let original = &saved.doc.input;
        if original.customer_id != input.customer_id
            || original.currency != input.currency
            || original.supply_date.as_ref().is_some_and(|d| d != &bank_day)
            || (saved.issued() && original.supply_date.is_none() && original.issue_date > bank_day)
            || saved.doc.totals().tax_inclusive != t.data.amount
            || !matches!(original.lines.as_slice(), [l] if l.tax_category == "Z" && l.description == input.lines[0].description)
        {
            return Err(AppError::conflict("invoice_changed", "Check the invoice already created from this line"));
        }
        // An interrupted issue may have left yesterday's draft or one dated on receipt.
        // Reuse the same version under issue_loaded's conditional write. Never redate an issued invoice.
        if !saved.issued() {
            let d = &mut saved.doc.input;
            d.issue_date = input.issue_date;
            d.supply_date = input.supply_date;
            d.issue_date_reason = None;
            if d.due_date.as_ref().is_some_and(|due| due < &d.issue_date) {
                d.due_date = None;
            }
            // Older drafts inherited the bank rate. It belongs on the match alone.
            d.reset_rate(None);
            saved.doc.fx_source = invoices::vat_rate(st, ctx, d).await?;
            invoices::validate(d)?;
        }
        saved
    } else {
        // Persist the association before numbering. A retry after interruption resumes this draft or its issued sale.
        let (draft, _, mut tx) = invoices::insert_draft_tx(st, ctx, input, false, None).await?;
        t.data.created_invoice = Some(draft.id);
        save_line(&mut tx, ctx, &mut t, "unmatched").await?;
        tx.commit().await?;
        invoices::draft_inserted(st, ctx, &draft).await;
        draft
    };
    let issued = if draft.issued() {
        draft
    } else {
        Box::pin(invoices::issue_loaded(st, ctx, draft, None, None, None, None, None)).await?
    };
    Ok((t, a, issued))
}

async fn create_expense(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<expenses::ExpenseIn>,
) -> AppResult<Json<Value>> {
    let mut t = load_tx(&st, &ctx, id).await?;
    if req.pay_later {
        return Err(AppError::field("pay_later", "bank_payment_required"));
    }
    let (e, _) = expense_for_line(&st, &ctx, &mut t, req.data, None, req.allow_duplicate).await?;
    Ok(Json(json!({ "transaction": tx_json(&t), "expense": expenses::to_json_for(&st, &ctx, &e).await? })))
}

/// Net and VAT from the amount paid: VAT-inclusive for a UAE supplier; reverse charge and imports pay
/// the supplier the net only and self-assess 5% on it (boxes 3/6 and 10).
fn split_vat(total: Decimal, treatment: &str, currency: &str) -> (Decimal, Decimal) {
    match treatment {
        "standard" => {
            let net = round2(total * Decimal::ONE_HUNDRED / Decimal::from(105));
            (net, total - net)
        }
        "reverse_charge" | "import_goods" => (total, expenses::self_assessed_vat(total, currency)),
        _ => (total, Decimal::ZERO),
    }
}

fn expense_draft(t: &Tx, a: &AccountData, supplier: &str, category: &str, treatment: &str) -> ExpenseData {
    let (net, vat) = split_vat(-t.data.amount, treatment, &a.currency);
    ExpenseData {
        date: t.date.to_string(),
        supplier_name: supplier.chars().take(200).collect(),
        description: t.data.description.chars().take(500).collect(),
        category: category.into(),
        currency: a.currency.clone(),
        exchange_rate: a.exchange_rate,
        net_amount: net,
        vat_amount: vat,
        treatment: treatment.into(),
        // Input VAT on entertainment and private vehicles is blocked by default.
        recoverable_percent: if expenses::BLOCKED_CATEGORIES.contains(&category) {
            Decimal::ZERO
        } else {
            Decimal::ONE_HUNDRED
        },
        notes: Some(format!("From bank line {}", t.data.reference.as_deref().unwrap_or(""))),
        ..Default::default()
    }
}

// --- AI ---------------------------------------------------------------------

const AI_SYSTEM: &str = "You help a UAE business reconcile bank statement lines. From the line text decide what it most likely is. \
'expense' for a purchase or bill (give the supplier, category and VAT treatment: 'standard' for UAE suppliers charging 5% VAT, \
'reverse_charge' for services from foreign suppliers such as cloud software, 'out_of_scope' for government fees, fines and salaries); \
'customer_payment' for money received from a customer; 'bank_charges' for fees and commissions; 'owner_drawings' or \
'owner_contribution' for money taken out or put in by the owner; 'transfer' between the company's own accounts; 'vat_payment' \
for VAT paid to or refunded by the FTA; 'corporate_tax_payment'; 'other_income' for interest or other income. \
Never invent a supplier: use null when the text does not name one. Set confidence low when unsure.";

fn ai_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "supplier_name", "supplier_country", "category", "treatment", "description", "confidence", "notes"],
        "properties": {
            "kind": { "type": "string", "enum": ["expense", "customer_payment", "bank_charges", "owner_drawings", "owner_contribution",
                                                 "transfer", "vat_payment", "corporate_tax_payment", "other_income", "other"] },
            "supplier_name": ai::nullable("Supplier or payee named in the text"),
            "supplier_country": ai::nullable("Supplier country, ISO 3166 alpha-2"),
            "category": { "type": "string", "enum": CATEGORIES },
            "treatment": { "type": "string", "enum": TREATMENTS },
            "description": ai::nullable("Short description, max 120 characters"),
            "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
            "notes": ai::nullable("Anything the accountant should check"),
        }
    })
}

/// Ledger account for the non-expense kinds the model can choose.
fn kind_account(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "bank_charges" => acct::BANK_CHARGES,
        "owner_drawings" => acct::OWNER_DRAWINGS,
        "owner_contribution" => acct::SHARE_CAPITAL,
        "vat_payment" => acct::VAT_OUTPUT,
        "corporate_tax_payment" => acct::CORPORATE_TAX_PAYABLE,
        "other_income" => acct::OTHER_INCOME,
        _ => return None,
    })
}

async fn ai_suggest(st: &AppState, ctx: &CompanyCtx, t: &Tx, a: &AccountData) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let settings = ai::load(st, ctx).await?;
    let prompt = format!(
        "Bank line on {date}: {direction} {amount} {currency}.\nText: {text}",
        date = t.date,
        direction = if t.data.amount > Decimal::ZERO { "money in" } else { "money out" },
        amount = t.data.amount.abs(),
        currency = a.currency,
        text = t.data.text().chars().take(1000).collect::<String>(),
    );
    let raw =
        ai::json_call(st, ctx, &settings, "bank_categorise", AI_SYSTEM, vec![Part::Text(prompt)], ai_schema()).await?;
    let kind = raw["kind"].as_str().unwrap_or("other").to_string();
    let mut out =
        json!({ "kind": kind, "account": kind_account(&kind), "confidence": raw["confidence"], "notes": raw["notes"] });
    if kind == "expense" && t.data.amount < Decimal::ZERO {
        let treatment = raw["treatment"].as_str().unwrap_or("standard");
        let (net, vat) = split_vat(-t.data.amount, treatment, &a.currency);
        let mut fields = raw.clone();
        fields["date"] = json!(t.date.to_string());
        fields["currency"] = json!(a.currency);
        fields["net_amount"] = json!(net.to_string());
        fields["vat_amount"] = json!(vat.to_string());
        out["expense"] = expenses::sanitize(&fields)["suggestion"].clone();
    }
    Ok(out)
}

async fn ai_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let t = load_tx(&st, &ctx, id).await?;
    let a = load_account(&st, &ctx, t.account_id).await?;
    Ok(Json(ai_suggest(&st, &ctx, &t, &a).await?))
}

// --- Bulk -------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct BulkIn {
    account_id: Option<Uuid>,
}

/// Accepts every unmatched line whose best suggestion is high-confidence and clearly ahead.
async fn accept_clear(st: &AppState, ctx: &CompanyCtx, account: Option<Uuid>) -> AppResult<usize> {
    ctx.require(Role::Accountant)?;
    let accounts: HashMap<Uuid, AccountData> =
        load_accounts(st, ctx).await?.into_iter().filter(|(_, a)| !a.archived).collect(); // their lines wait
    let mut open = load_txs(st, ctx, account, Some("unmatched")).await?;
    open.reverse(); // oldest first: earlier payments settle earlier invoices
    let mut book = load_book(st, ctx).await?;
    let mut n = 0;
    for t in open.iter_mut() {
        let Some(a) = accounts.get(&t.account_id) else { continue };
        let cands = suggest(&t.data, (t.id, t.date), (t.account_id, &a.currency, &a.ledger_code), &book);
        let Some(pick) = clear_winner(&cands).cloned() else { continue };
        match apply_match(st, ctx, t, a, pick.links_in(), None, Some("auto")).await {
            Ok(()) => {
                n += 1;
                consume(&mut book, &pick, t.data.amount);
            }
            Err(e) => tracing::debug!("bank: suggestion for {} not applied: {e:?}", t.id),
        }
    }
    Ok(n)
}

/// Keeps the in-memory book in step after a match so one document is not matched twice.
fn consume(book: &mut Book, pick: &Candidate, amount: Decimal) {
    if pick.kind == "invoice" {
        if let Some(i) = book.invoices.iter_mut().find(|i| i.id == pick.id) {
            i.due -= amount.min(i.due);
        }
        book.invoices.retain(|i| i.due > Decimal::ZERO);
    } else {
        book.expenses.retain(|e| e.id != pick.id);
        book.claims.retain(|c| c.id != pick.id);
        book.payouts.retain(|p| p.id != pick.id);
        book.batches.retain(|b| b.id != pick.id);
        let used: Vec<Uuid> = pick.links_in().iter().filter_map(|l| l.payment_id).collect();
        book.receipts.retain(|r| !used.contains(&r.payment));
        book.legs.retain(|l| l.0 != pick.id);
        book.cheques.retain(|c| c.id != pick.id);
    }
}

async fn accept_route(State(st): State<AppState>, ctx: CompanyCtx, Json(req): Json<BulkIn>) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "matched": accept_clear(&st, &ctx, req.account_id).await? })))
}

// --- Rules ------------------------------------------------------------------

/// `old`: the rule an edit changes.
async fn validate_rule(st: &AppState, ctx: &CompanyCtx, r: &mut RuleData, old: Option<&RuleData>) -> AppResult<()> {
    let accounts = load_accounts(st, ctx).await?;
    let custom = ledger::settings(st, ctx).await?.accounts;
    let chart = ledger_accounts(&accounts, &custom);
    let mut ids: Vec<Uuid> = accounts.iter().map(|(id, _)| *id).collect();
    ids.extend(old.iter().flat_map(|o| &o.account_ids));
    let mut e = rule_errors(r, &chart, &ids, &custom);
    // Values a categorised line takes (an expense rule's take its supplier's, as any purchase): active ones only.
    let all = crate::dimensions::load(st, ctx).await?;
    let held = old.iter().flat_map(|o| std::iter::once(&o.dims).chain(o.splits.iter().map(|x| &x.dims)));
    let all = crate::dimensions::keeping(&all, held);
    if r.makes_expense() || !r.splits.is_empty() {
        r.dims.clear();
    }
    crate::dimensions::check(&all, &r.dims, "dims", None, &mut e);
    for (i, x) in r.splits.iter().enumerate() {
        crate::dimensions::check(&all, &x.dims, &format!("splits.{i}.dims"), None, &mut e);
    }
    if r.makes_expense()
        && let Some(id) = r.supplier_id
    {
        // The supplier's own record names the expenses (its TRN and country too).
        match crate::suppliers::load(st, ctx, id).await {
            Ok(p) => r.supplier = Some(p.data.name),
            // Deleted since: the rule books by the name it kept.
            Err(AppError::Api { code: "not_found", .. }) if old.is_some_and(|o| o.supplier_id == Some(id)) => {}
            Err(AppError::Api { code: "not_found", .. }) => e.add("supplier_id", "not_found"),
            Err(err) => return Err(err),
        }
    }
    if r.makes_expense() {
        match &r.supplier {
            Some(s) => e.text("supplier", s, 1, 200),
            None => e.add("supplier", "required"),
        }
    }
    e.finish()
}

/// What is wrong with a rule, given the company's chart and bank accounts (`validate_rule` adds its supplier's record).
pub(crate) fn rule_errors(
    r: &mut RuleData,
    chart: &[(String, String)],
    accounts: &[Uuid],
    custom: &[ledger::CustomAccount],
) -> Errors {
    if r.direction.is_empty() {
        r.direction = "any".into();
    }
    if r.makes_expense() && r.treatment.is_none() {
        r.treatment = Some("standard".into());
    }
    r.contains = r.contains.trim().to_string();
    r.vat_chosen = true;
    let mut e = Errors::default();
    if !r.contains.is_empty() || r.conditions.is_empty() {
        e.text("contains", &r.contains, 2, 100);
    }
    if !["in", "out", "any"].contains(&r.direction.as_str()) {
        e.add("direction", "invalid");
    }
    if r.conditions.len() > 10 {
        e.add("conditions", "too_long");
    }
    let amount_ok = |x: &str| x.parse::<Decimal>().is_ok_and(|d| d >= Decimal::ZERO && d.scale() <= 2);
    for (i, c) in r.conditions.iter_mut().enumerate() {
        let (value, to) = (c.value.trim().to_string(), c.to.take().map(|t| t.trim().to_string()));
        (c.value, c.to) = (value, to.filter(|_| c.op == "between"));
        let ok = match c.field.as_str() {
            "amount" => {
                amount_ok(&c.value)
                    && match c.op.as_str() {
                        "equals" => true,
                        "between" => c.to.as_deref().is_some_and(|t| {
                            amount_ok(t) && t.parse::<Decimal>().ok() >= c.value.parse::<Decimal>().ok()
                        }),
                        _ => false,
                    }
            }
            f if CONDITION_FIELDS.contains(&f) => {
                TEXT_OPS.contains(&c.op.as_str()) && (1..=100).contains(&c.value.chars().count())
            }
            _ => false,
        };
        if !ok {
            e.add(format!("conditions.{i}"), "invalid");
        }
    }
    r.account_ids.dedup();
    if r.account_ids.len() > 20 || r.account_ids.iter().any(|id| !accounts.contains(id)) {
        e.add("account_ids", "invalid");
    }
    if !(-1000..=1000).contains(&r.priority) {
        e.add("priority", "out_of_range");
    }
    let income = |code: &str| is_income(code, custom);
    let vat_ok = |code: &str, vat: &Option<String>| {
        vat.as_deref().is_none_or(|v| income(code) && INCOME_TREATMENTS.contains(&v))
    };
    if let Some(code) = &r.account {
        if !chart.iter().any(|(c, _)| c == code) || holds_input_vat(code, custom) {
            e.add("account", "invalid");
        }
        if !vat_ok(code, &r.vat) {
            e.add("vat", "invalid");
        }
        if income(code) {
            r.vat.get_or_insert_with(|| "out_of_scope".into());
        }
        r.splits.clear();
    } else if !r.splits.is_empty() {
        r.vat = None;
        if !(2..=10).contains(&r.splits.len()) {
            e.add("splits", "out_of_range");
        }
        let mut rest = 0;
        for (i, x) in r.splits.iter_mut().enumerate() {
            if !chart.iter().any(|(c, _)| *c == x.account)
                || module_code(&x.account, custom)
                || holds_input_vat(&x.account, custom)
                || x.account == acct::MARKETPLACE
            {
                e.add(format!("splits.{i}.account"), "invalid");
            }
            if !vat_ok(&x.account, &x.vat) {
                e.add(format!("splits.{i}.vat"), "invalid");
            }
            if income(&x.account) {
                x.vat.get_or_insert_with(|| "out_of_scope".into());
            }
            match (x.percent, x.amount) {
                (Some(_), Some(_)) => e.add(format!("splits.{i}.amount"), "one_of"),
                (Some(p), None) => {
                    e.decimal(&format!("splits.{i}.percent"), p, Decimal::new(1, 2), Decimal::ONE_HUNDRED, 2)
                }
                (None, Some(a)) => {
                    e.decimal(&format!("splits.{i}.amount"), a, Decimal::new(1, 2), Decimal::from(1_000_000_000), 2)
                }
                (None, None) => rest += 1,
            }
        }
        // Allocations must equal the line: one split takes the rest, or shares of exactly 100%.
        // Saturating: a percent beyond the limit is refused above and must not overflow first.
        let percent = r.splits.iter().filter_map(|x| x.percent).fold(Decimal::ZERO, Decimal::saturating_add);
        let fixed = r.splits.iter().any(|x| x.amount.is_some());
        if rest > 1
            || (rest == 0 && (fixed || percent != Decimal::ONE_HUNDRED))
            || (rest == 1 && percent >= Decimal::ONE_HUNDRED)
        {
            e.add("splits", "allocations_must_equal_amount");
        }
    }
    if r.makes_expense() {
        if r.direction == "in" {
            e.add("direction", "expense_rules_are_money_out");
        }
        if !r.category.as_deref().is_some_and(|c| CATEGORIES.contains(&c)) {
            e.add("category", "invalid");
        }
        if !r.treatment.as_deref().is_some_and(|t| TREATMENTS.contains(&t)) {
            e.add("treatment", "invalid");
        }
    } else {
        (r.supplier, r.supplier_id, r.category, r.treatment) = (None, None, None, None);
    }
    e
}

/// Rules in the order automation tries them: highest priority, then the more specific, then the older (B079).
fn ordered(mut rules: Vec<(Uuid, RuleData)>) -> Vec<(Uuid, RuleData)> {
    rules.sort_by_key(|(id, r)| (std::cmp::Reverse(r.priority), std::cmp::Reverse(r.specificity()), *id));
    rules
}

async fn insert_rule(st: &AppState, ctx: &CompanyCtx, mut r: RuleData) -> AppResult<(Uuid, RuleData)> {
    ctx.require(Role::Accountant)?;
    validate_rule(st, ctx, &mut r, None).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    // A rule books lines on its own: what it was, and who made or deleted it, stays in its history (B046).
    crate::revisions::track(&mut tx, ctx, "bank_rules", id, &r).await?;
    sqlx::query("INSERT INTO bank_rules (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "bank_rules", id, &r))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "bank.rule_created", json!({ "rule_id": id })).await;
    Ok((id, r))
}

async fn update_rule(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut r, seen): Edit<RuleData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let old = load_rules(&st, &ctx).await?.into_iter().find(|(x, _)| *x == id).ok_or_else(AppError::not_found)?.1;
    validate_rule(&st, &ctx, &mut r, Some(&old)).await?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "bank_rules", ctx.id, id, seen).await?;
    crate::revisions::track(&mut tx, &ctx, "bank_rules", id, &r).await?;
    let at: time::OffsetDateTime = sqlx::query_scalar(
        "UPDATE bank_rules SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "bank_rules", id, &r))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "bank.rule_updated", json!({ "rule_id": id })).await;
    let mut out = rule_json(id, &r);
    out["updated_at"] = json!(crate::rfc3339(at));
    Ok(Json(out))
}

/// Why categorising refuses what a rule books of its own (`categorise_tx`): a dimension value archived since the rule was
/// saved, zero-rated income on or after the e-invoicing go-live, which only a person can explain.
async fn rule_refused(
    st: &AppState,
    ctx: &CompanyCtx,
    dimensions: &[crate::dimensions::Dimension],
    parts: &[Split],
    on: Date,
) -> AppResult<Option<&'static str>> {
    let mut e = Errors::default();
    parts.iter().for_each(|x| crate::dimensions::check(dimensions, &x.dims, "dims", None, &mut e));
    if let Err(AppError::Validation(found)) = e.finish() {
        return Ok(found.into_iter().next().map(|(_, code)| code));
    }
    let zero = parts.iter().any(|x| x.vat.as_deref() == Some("zero"));
    Ok((zero && on >= crate::filings::einvoicing_golive(st, ctx, on, on).await?).then_some("needs_einvoice"))
}

/// A dry run (B079): the lines of the last 90 days the rule (saved or not) matches, and what it would post or why it
/// cannot; nothing is written.
async fn test_rule(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut r): Input<RuleData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let given = r.clone();
    validate_rule(&st, &ctx, &mut r, Some(&given)).await?; // saving it checks who it names
    let since = crate::filings::today() - time::Duration::days(90);
    let lines: Vec<Tx> = load_txs(&st, &ctx, None, None)
        .await?
        .into_iter()
        .filter(|t| t.date >= since && r.matches(&t.data, t.account_id))
        .collect();
    let dimensions = crate::dimensions::load(&st, &ctx).await?;
    let currencies: HashMap<Uuid, String> =
        load_accounts(&st, &ctx).await?.into_iter().map(|(id, a)| (id, a.currency)).collect();
    let mut list = Vec::new();
    for t in lines.iter().take(50) {
        let parts = r.parts(t.data.amount);
        let refused = match r.unfit(t.data.amount) {
            None => rule_refused(&st, &ctx, &dimensions, parts.as_deref().unwrap_or_default(), t.date).await?,
            unfit => unfit,
        };
        let would = match refused {
            Some(_) => Value::Null,
            None if r.makes_expense() => json!({ "expense": r.supplier }),
            None => json!({ "parts": parts }),
        };
        list.push(json!({ "id": t.id, "date": t.date.to_string(), "amount": t.data.amount,
                    "currency": currencies.get(&t.account_id), "description": t.data.description,
                    "status": t.data.status(), "would": would, "refused": refused }));
    }
    Ok(Json(json!({ "matched": lines.len(), "lines": list })))
}

fn rule_json(id: Uuid, r: &RuleData) -> Value {
    let mut j = json!(r);
    j["id"] = json!(id);
    j
}

async fn list_rules(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let seen = v::versions(&st.db, "bank_rules", ctx.id).await?;
    let rules = ordered(load_rules(&st, &ctx).await?);
    let row = |(id, r): &(Uuid, RuleData)| {
        let mut j = rule_json(*id, r);
        j["updated_at"] = json!(seen.get(id));
        j
    };
    Ok(Json(json!(rules.iter().map(row).collect::<Vec<_>>())))
}

async fn create_rule(State(st): State<AppState>, ctx: CompanyCtx, Input(r): Input<RuleData>) -> AppResult<Response> {
    let (id, r) = insert_rule(&st, &ctx, r).await?;
    Ok((StatusCode::CREATED, Json(rule_json(id, &r))).into_response())
}

async fn delete_rule(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, &ctx, "bank_rules", id, &Value::Null).await?;
    let n = sqlx::query("DELETE FROM bank_rules WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    if n.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    tx.commit().await?;
    ctx.audit(&st.db, "bank.rule_deleted", json!({ "rule_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn apply_rules_route(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    Ok(Json(automate(&st, &ctx).await?))
}

// ---------------------------------------------------------------------------
// Automation and ledger
// ---------------------------------------------------------------------------

/// Applies automatic rules to new lines and matches invoices that are unambiguous (paid in full,
/// number in the bank text, no other candidate). Runs when a member opens the app and after imports.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    // One run per company at a time, across tabs and instances: a line is never matched twice.
    let key = format!("automate:bank:{}", ctx.id);
    crate::with_lease(&st.db, &key, automate_held(st, ctx)).await?.unwrap_or_else(|| Ok(json!({ "skipped": "busy" })))
}

/// Puts right what versions that wrote a match's documents and its line one after the other left behind when they were
/// cut off in between: a line with some of its payments goes back to unmatched without them, a line its pay run names
/// is matched to it, a batch whose bills are all paid is paid. Each once, and never in a closed or filed period (the
/// checks of a match and its undo). Before the reminders and rules of the same run act on what is left.
pub(crate) async fn repair(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let (mut undone, mut completed) = (0, 0);
    for mut t in half_matched(st, ctx).await? {
        match reset_tx(st, ctx, &mut t, None).await {
            Ok(()) => undone += 1,
            Err(e) => tracing::warn!("bank: half-matched line {} not undone: {e:?}", t.id),
        }
    }
    for (id, links) in unknown_runs(st, ctx).await? {
        match complete_run(st, ctx, id, &links).await {
            Ok(done) => completed += usize::from(done),
            Err(e) => tracing::warn!("bank: pay run of line {id} not matched: {e:?}"),
        }
    }
    let batches = crate::supplier_payments::settle_interrupted(st, ctx).await?;
    Ok(json!({ "undone": undone, "completed": completed, "batches": batches }))
}

/// Matches line `id` to the pay run (or returned salary) that names it; the run is freed when the line is gone or was
/// reconciled with something else meanwhile. An ignored line is left as the member put it.
async fn complete_run(st: &AppState, ctx: &CompanyCtx, id: Uuid, links: &[Link]) -> AppResult<bool> {
    let line = match load_tx(st, ctx, id).await {
        Err(AppError::Api { code: "not_found", .. }) => None,
        other => Some(other?),
    };
    match (line, links) {
        (Some(t), _) if t.data.ignored => return Ok(false),
        (Some(mut t), [l]) if t.data.status() == "unmatched" => {
            let a = load_account(st, ctx, t.account_id).await?;
            let link = LinkIn {
                kind: l.kind.clone(),
                id: l.id,
                amount: None,
                employee_id: l.employee_id,
                payment_id: None,
                part: None,
                interest: None,
                payoff: false,
                book_gap: None,
            };
            apply_match(st, ctx, &mut t, &a, vec![link], None, None).await?;
        }
        _ => {
            need_areas(ctx, links.iter().map(|l| l.kind.as_str()))?;
            let lease = lock_line(st, id).await?;
            let done: AppResult<()> = async {
                let mut tx = ctx.begin(&st.db).await?;
                Box::pin(undo_links(st, &mut tx, ctx, id, links)).await?;
                tx.commit().await?;
                Ok(())
            }
            .await;
            lease.release().await;
            done?;
        }
    }
    Ok(true)
}

/// The pay runs and returned salaries that name a bank line which does not know them, by line.
async fn unknown_runs(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, Vec<Link>>> {
    let named = crate::payroll::named_lines(st, ctx).await?;
    if named.is_empty() {
        return Ok(HashMap::new());
    }
    let known: HashSet<(Uuid, Uuid, Option<Uuid>)> = load_txs(st, ctx, None, Some("matched"))
        .await?
        .iter()
        .flat_map(|t| t.data.links.iter().map(|l| (t.id, l.id, l.employee_id)))
        .collect();
    let mut out: HashMap<Uuid, Vec<Link>> = HashMap::new();
    for (line, id, employee_id) in named.into_iter().filter(|n| !known.contains(n)) {
        let kind = if employee_id.is_some() { "payroll_return" } else { "payroll_run" };
        out.entry(line).or_default().push(Link { kind: kind.into(), id, employee_id, ..Default::default() });
    }
    Ok(out)
}

/// Matched lines whose documents do not all show the match. A document that is gone says nothing.
async fn half_matched(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Tx>> {
    let mut lines = load_txs(st, ctx, None, Some("matched")).await?;
    let ids = |kinds: &[&str]| -> Vec<Uuid> {
        let links = lines.iter().flat_map(|t| &t.data.links);
        links.filter(|l| kinds.contains(&l.kind.as_str())).map(|l| l.id).collect()
    };
    let docs: HashMap<Uuid, invoices::Stored> = match ids(&["invoice", "payment"]).is_empty() {
        true => HashMap::new(),
        false => invoices::load_all(st, ctx).await?.into_iter().map(|s| (s.id, s)).collect(),
    };
    let bills: HashMap<Uuid, expenses::StoredExpense> =
        expenses::load_ids(st, ctx, &ids(&["expense"])).await?.into_iter().map(|e| (e.id, e)).collect();
    let owed = crate::claims::owed(st, ctx, &ids(&["claim"])).await?;
    let codes: HashMap<Uuid, String> = account_codes(st, ctx).await?;
    lines.retain(|t| {
        let target = (codes.get(&t.account_id), t.date.to_string());
        let moved = |account: &Option<String>, date: Option<&str>| {
            (account.as_ref(), date) == (target.0, Some(target.1.as_str()))
        };
        t.data.links.iter().any(|l| match l.kind.as_str() {
            "invoice" => docs
                .get(&l.id)
                .is_some_and(|s| l.payment_id.is_none_or(|pid| !s.doc.payments.iter().any(|p| p.id == pid))),
            "payment" => docs
                .get(&l.id)
                .and_then(|s| s.doc.payments.iter().find(|p| Some(p.id) == l.payment_id))
                .is_some_and(|p| match &l.moved {
                    Some(_) if l.kept => false,
                    // Still where it was before the match, which is not where the match puts it.
                    Some(m) => (&p.account, &p.date) == (&m.account, &m.date) && !moved(&m.account, Some(&m.date)),
                    None => p.deposit.as_ref().is_none_or(|d| d.line != t.id),
                }),
            "expense" if l.settled => bills.get(&l.id).is_some_and(|e| match l.payment_id {
                Some(pid) => !e.data.paid().iter().any(|p| p.id == pid),
                None => !legacy_settled(e, t.id),
            }),
            "expense" => l.before.as_ref().zip(bills.get(&l.id)).is_some_and(|(b, e)| {
                let later = b.at.as_ref().is_some_and(|at| *at > target.1);
                expenses::Paid::of(&e.data) == *b && (later || b.account.as_ref() != target.0)
            }),
            "claim" => owed.contains(&l.id),
            _ => false,
        })
    });
    Ok(lines)
}

async fn automate_held(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let mut open = load_txs(st, ctx, None, Some("unmatched")).await?;
    // A notified line waits for its statement line (`feed_import`): booked by a rule or a match before the statement
    // confirms it, a posting that never pairs would be booked twice. A person may still reconcile it at once.
    open.retain(|t| !t.provisional && !t.data.aggregate);
    let (mut by_rule, mut expenses_made, mut invoices_matched) = (0, 0, 0);
    // Lines a rule fits and could not book: they wait for a person, who is told why.
    let mut refused = Vec::new();
    if open.is_empty() {
        return Ok(json!({ "rules": 0, "expenses": 0, "invoices": 0, "refused": [] }));
    }
    open.reverse();
    let accounts: HashMap<Uuid, AccountData> =
        load_accounts(st, ctx).await?.into_iter().filter(|(_, a)| !a.archived).collect();
    let rules = ordered(load_rules(st, ctx).await?.into_iter().filter(|(_, r)| r.auto).collect());
    // Expense rules naming a supplier's record put its TRN and country on the expenses (B079).
    let mut suppliers: HashMap<Uuid, crate::suppliers::Profile> = HashMap::new();
    for id in rules.iter().filter_map(|(_, r)| r.supplier_id) {
        if let Ok(p) = crate::suppliers::load(st, ctx, id).await {
            suppliers.insert(id, p);
        }
    }
    let mut book: Option<Book> = None;
    for t in open.iter_mut() {
        let Some(a) = accounts.get(&t.account_id).filter(|a| !a.opened_after(t.date)) else { continue };
        if let Some((rid, rule)) = rules.iter().find(|(_, r)| r.matches(&t.data, t.account_id)) {
            let result = match (rule.parts(t.data.amount), &rule.supplier, &rule.category) {
                (Some(parts), ..) => {
                    categorise_tx(st, ctx, t, parts, None, Some(*rid), None, None, false).await.map(|_| by_rule += 1)
                }
                (None, Some(supplier), Some(category)) if rule.makes_expense() && t.data.amount < Decimal::ZERO => {
                    let mut draft =
                        expense_draft(t, a, supplier, category, rule.treatment.as_deref().unwrap_or("standard"));
                    if let Some(p) = rule.supplier_id.and_then(|id| suppliers.get(&id)) {
                        (draft.supplier_trn, draft.supplier_country) = (p.data.trn.clone(), p.data.country.clone());
                    }
                    t.data.rule_id = Some(*rid);
                    expense_for_line(st, ctx, t, draft, Some("rule"), false)
                        .await
                        .map(|(_, created)| expenses_made += usize::from(created))
                }
                _ => Err(AppError::field("rule", rule.unfit(t.data.amount).unwrap_or("invalid"))),
            };
            if let Err(e) = result {
                tracing::debug!("bank rule {rid} not applied to {}: {e:?}", t.id);
                let code: &str = match &e {
                    AppError::Validation(fields) => fields.first().map_or("invalid", |(_, code)| *code),
                    AppError::Api { code, .. } => code,
                    AppError::Internal(_) => "failed",
                };
                refused.push(json!({ "transaction_id": t.id, "rule_id": rid, "error": code }));
            }
            continue;
        }
        // A clearing account's money out may be a refund recorded on a credit note (`payment`).
        if (t.data.amount <= Decimal::ZERO && !a.clearing()) || a.card() {
            continue;
        }
        if book.is_none() {
            book = Some(load_book(st, ctx).await?);
        }
        let b = book.as_mut().expect("loaded above");
        let cands = suggest(&t.data, (t.id, t.date), (t.account_id, &a.currency, &a.ledger_code), b);
        let Some(pick) = auto_pick(&cands).cloned() else { continue };
        match apply_match(st, ctx, t, a, pick.links_in(), None, Some("auto")).await {
            Ok(()) => {
                invoices_matched += 1;
                consume(b, &pick, t.data.amount);
            }
            Err(e) => tracing::debug!("bank auto-match of {} failed: {e:?}", t.id),
        }
    }
    Ok(json!({ "rules": by_rule, "expenses": expenses_made, "invoices": invoices_matched, "refused": refused }))
}

/// Ledger postings for lines categorised straight to an account (in AED).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Posting>> {
    let accounts: HashMap<Uuid, AccountData> = load_accounts(st, ctx).await?.into_iter().collect();
    let mut txs = load_txs(st, ctx, None, None).await?;
    // Categorised lines, and matched ones with a difference (B077): the documents post the rest themselves.
    txs.retain(|t| t.data.status() == "categorised" || t.data.difference.is_some());
    Ok(build_postings(&accounts, &txs))
}

/// Match each bank credit to at most one debit. An explicit match survives later changes to
/// exchange rates and takes precedence over the historical estimate for separately categorised lines.
fn transfer_pairs<'a>(accounts: &HashMap<Uuid, AccountData>, txs: &'a [Tx]) -> HashMap<Uuid, &'a Tx> {
    let own: HashMap<&str, Uuid> = accounts.iter().map(|(id, a)| (a.ledger_code.as_str(), *id)).collect();
    let mut pairs = HashMap::new();
    for received in txs.iter().filter(|t| t.data.amount > Decimal::ZERO) {
        let Some(target) = received.data.account.as_deref() else { continue };
        let Some(source) = own.get(target) else { continue };
        let Some(to) = accounts.get(&received.account_id) else { continue };
        let aed = round2(received.data.amount * received.rate(to));
        let sent = txs.iter().find(|t| {
            if t.account_id != *source
                || t.data.amount >= Decimal::ZERO
                || t.data.account.as_deref() != Some(&to.ledger_code)
                || pairs.contains_key(&t.id)
            {
                return false;
            }
            match (t.data.transfer_peer, received.data.transfer_peer) {
                (Some(credit), Some(debit)) => credit == received.id && debit == t.id,
                (None, None) if !t.data.fixed_transfer && !received.data.fixed_transfer => {
                    let sent = round2(-t.data.amount * t.rate(&accounts[source]));
                    (sent - aed).abs() * Decimal::ONE_HUNDRED <= aed && (t.date - received.date).whole_days().abs() <= 5
                }
                _ => false,
            }
        });
        if let Some(sent) = sent {
            pairs.insert(received.id, sent);
            pairs.insert(sent.id, received);
        }
    }
    pairs
}

fn build_postings(accounts: &HashMap<Uuid, AccountData>, txs: &[Tx]) -> Vec<Posting> {
    let pairs = transfer_pairs(accounts, txs);
    let mut out = Vec::new();
    for t in txs {
        let Some(a) = accounts.get(&t.account_id) else { continue };
        let aed = round2(t.data.amount.abs() * t.rate(a));
        let entry = |lines: Vec<PostLine>| Posting {
            date: t.date,
            source: "bank",
            source_id: Some(t.id),
            reference: t.data.reference.clone().unwrap_or_default(),
            memo: t.data.description.chars().take(200).collect(),
            lines,
        };
        let posting = |debit: &str, credit: &str, amount: Decimal| {
            entry(vec![PostLine::debit(debit, amount), PostLine::credit(credit, amount)])
        };
        // A match's difference (B077): what the documents left of the line, on its account; no VAT moves.
        if let Some(d) = &t.data.difference {
            let x = round2(d.amount.abs() * t.rate(a));
            out.push(if d.amount < Decimal::ZERO {
                posting(&d.account, &a.ledger_code, x)
            } else {
                posting(&a.ledger_code, &d.account, x)
            });
        }
        // A line split across accounts (B077): one entry, each account its share, the last taking the rounding.
        if !t.data.splits.is_empty() {
            let shares = t.data.shares_aed(&t.data.splits.iter().map(|x| x.amount).collect::<Vec<_>>(), t.rate(a), aed);
            let incoming = t.data.amount > Decimal::ZERO;
            let mut lines = vec![if incoming {
                PostLine::debit(&a.ledger_code, aed)
            } else {
                PostLine::credit(&a.ledger_code, aed)
            }];
            // A share against the line's direction (a facility's interest adjustment) is on the other side.
            lines.extend(t.data.splits.iter().zip(shares).map(|(x, share)| {
                if incoming == (share < Decimal::ZERO) {
                    PostLine::debit(&x.account, share.abs()).with_dims(&x.dims)
                } else {
                    PostLine::credit(&x.account, share.abs()).with_dims(&x.dims)
                }
            }));
            out.push(entry(lines));
            continue;
        }
        let Some(target) = t.data.account.as_deref() else { continue };
        // The debit posts the transfer once. The credit posts only the spread on arrival (IAS 21.28).
        if t.data.amount > Decimal::ZERO
            && let Some(sent) = pairs.get(&t.id)
        {
            let source = &accounts[&sent.account_id];
            // Only a newly confirmed pair can recognise a fee. Preserve legacy estimates.
            let fee = if t.data.fixed_transfer && sent.data.fixed_transfer && source.currency == a.currency {
                round2((-sent.data.amount - t.data.amount) * t.rate(a))
            } else {
                Decimal::ZERO
            };
            if fee > Decimal::ZERO {
                out.push(posting(acct::BANK_CHARGES, &a.ledger_code, fee));
            }
            let diff = aed + fee - round2(-sent.data.amount * sent.rate(source));
            if !diff.is_zero() {
                let mut spread = if diff > Decimal::ZERO {
                    posting(&a.ledger_code, acct::FX_DIFFERENCES, diff)
                } else {
                    posting(acct::FX_DIFFERENCES, &a.ledger_code, -diff)
                };
                let (currency, amount) = if source.currency == "AED" {
                    (&a.currency, t.data.amount)
                } else {
                    (&source.currency, -sent.data.amount)
                };
                for line in spread.lines.iter_mut().filter(|l| l.account == acct::FX_DIFFERENCES) {
                    line.transfer = Some(crate::ledger::Fcy { currency: currency.clone(), amount });
                }
                out.push(spread);
            }
            continue;
        }
        let mut p = if t.data.amount > Decimal::ZERO {
            posting(&a.ledger_code, target, aed)
        } else {
            posting(target, &a.ledger_code, aed)
        };
        for l in p.lines.iter_mut().filter(|l| l.account == target) {
            // The outgoing entry also moves the destination bank balance. Only the exact
            // incoming statement line can clear it there, and only from its arrival date.
            l.bank_line = pairs.get(&t.id).map(|p| p.id);
            l.dims.clone_from(&t.data.dims);
        }
        out.push(p);
    }
    out
}

// ---------------------------------------------------------------------------
// Tools (agent and MCP)
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_bank_accounts",
        description: "Bank accounts with the balances the dashboard shows, the latest statement balance and how many lines still need reconciling.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
    Tool {
        name: "list_bank_transactions",
        description: "Imported bank statement lines, newest first. Amounts are signed (money in positive). Filter by account and status.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({
                    "account_id": { "type": "string" },
                    "status": { "type": "string", "enum": ["unmatched", "matched", "categorised", "ignored"] },
                    "limit": { "type": "integer", "description": "default 30, max 200" }
                }),
                &[],
            )
        },
    },
    Tool {
        name: "suggest_bank_matches",
        description: "Ranked reconciliation suggestions for one bank line: open invoices for money in, expenses for money out, marketplace payouts, with confidence and reasons. For money out, also `loans`: each open loan on the line's account with its next instalment, the principal outstanding as the app shows it (for a prepayment or a final settlement of another amount) and whether its rate is variable. A suggestion with interest_required (a variable-rate instalment) is matched only with the interest of the bank's statement: ask the user for it.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "transaction_id": { "type": "string" } }), &["transaction_id"]),
    },
    Tool {
        name: "reconcile_bank_transaction",
        description: "Match a bank line to invoices (records the payments; allocations must add up to the line amount), to existing expenses, (money out) to approved expense claims it reimburses, alone to a marketplace settlement payout of exactly its amount (kind payout, from the suggestions), or alone to a supplier payment batch the bank paid as one debit (kind batch, from the suggestions), or alone to a payroll run's WPS transfer of exactly its net pay (kind payroll_run, from the suggestions), \
                      to payments already recorded on invoices (kind payment with payment_id, or the links of a suggested set), \
                      or alone to the other leg of a transfer between own accounts (kind transfer, id: that line). A short same-currency receipt confirms the difference as bank charges (7100).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "transaction_id": { "type": "string" },
                    "links": { "type": "array", "items": { "type": "object", "properties": {
                        "kind": { "type": "string", "enum": ["invoice", "expense", "claim", "payout", "batch", "payroll_run", "payment", "transfer", "facility"] },
                        "id": { "type": "string" },
                        "payment_id": { "type": "string", "description": "kind payment: the recorded payment on invoice id" },
                        "part": { "type": "string", "enum": crate::facilities::PARTS, "description": "kind facility (a loan, letter of credit or guarantee, from the suggestions): what the line moves" },
                        "amount": { "type": "string", "description": "invoice allocation (in the invoice's currency); default: the open balance" },
                        "interest": { "type": "string", "description": "kind facility, part instalment: the interest of this repayment as the bank's statement shows it; always required for a variable-rate loan (loans variable, suggestions interest_required), and for a fixed rate unless the line is exactly the next scheduled instalment (a prepayment, an early payoff, less than due)" },
                        "payoff": { "type": "boolean", "description": "kind facility, part instalment, with interest: the bank's final settlement of the loan, closing it; what its split leaves of the principal the app shows (the loan's outstanding) is booked against interest. While an instalment is due more than 7 days after the line, a gap above AED 1.00 is refused (principal_left): usually a prepayment or an ordinary instalment marked by mistake" },
                        "book_gap": { "type": "string", "description": "with payoff, after principal_left: the gap the user confirmed as the bank's final figure, booked against interest: the loan's outstanding (suggest_bank_matches loans) less the line's principal (the line less its interest), to the fils; another figure is refused (principal_left). The user confirms it in the app" }
                    }, "required": ["kind", "id"] } }
                }),
                &["transaction_id", "links"],
            )
        },
    },
    Tool {
        name: "categorise_bank_transaction",
        description: "Post a bank line straight to a ledger account: 7100 bank charges, 3200 owner drawings, 3000 capital paid in, \
                      2100 VAT paid to or refunded by the FTA, 2600 Corporate Tax paid, 4100 other income, or another own bank account's code for a transfer. \
                      For an income account give vat: 'out_of_scope' (the default: interest a bank pays on a deposit or account, dividends), 'exempt' (interest on loans the company gives) or 'zero'.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "transaction_id": { "type": "string" }, "account": { "type": "string" }, "note": { "type": "string" },
                        "vat": { "type": "string", "enum": INCOME_TREATMENTS },
                        "dims": crate::dimensions::schema(),
                        "einvoice_reason": { "type": "string", "description": "zero-rated income on or after the e-invoicing go-live without an e-invoice: consumer, or an exclusion (financial_services, sovereign, airline_ticket, airline_ancillary, airway_bill, tax_group); else issue an invoice" } }),
                &["transaction_id", "account"],
            )
        },
    },
    Tool {
        name: "create_bank_rule",
        description: "Create a reconciliation rule: bank lines containing a phrase are categorised to a ledger account, or (money out) \
                      become an expense with a supplier, category and VAT treatment. An income account needs vat: 'out_of_scope' (interest a bank pays on a \
                      deposit or account, dividends), 'exempt' (interest on loans the company gives) or 'zero'. auto=true applies it automatically from now on.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "contains": { "type": "string" },
                    "direction": { "type": "string", "enum": ["in", "out", "any"] },
                    "account": { "type": "string" },
                    "vat": { "type": "string", "enum": INCOME_TREATMENTS },
                    "supplier": { "type": "string" },
                    "category": { "type": "string", "enum": CATEGORIES },
                    "treatment": { "type": "string", "enum": TREATMENTS },
                    "auto": { "type": "boolean" }
                }),
                &["contains"],
            )
        },
    },
];

fn str_arg(input: &Value, key: &str) -> Option<String> {
    input[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn uuid_arg(input: &Value, key: &str) -> AppResult<Uuid> {
    str_arg(input, key).and_then(|s| s.parse().ok()).ok_or_else(|| AppError::field(key, "invalid"))
}

/// Models send amounts as numbers or strings.
fn decimal_arg(v: &Value) -> Option<Decimal> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let card = |summary: String| {
        Some(ChatAction { tool: name.into(), ok: true, summary, link: Some(format!("/c/{}/bank", ctx.id)) })
    };
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_bank_accounts" => Ok((accounts_overview(st, ctx).await?, None)),
            "list_bank_transactions" => {
                let account = str_arg(input, "account_id").and_then(|s| s.parse().ok());
                let status = str_arg(input, "status");
                let limit = input["limit"].as_u64().unwrap_or(30).min(200) as usize;
                let all = load_txs(st, ctx, account, status.as_deref()).await?;
                Ok((
                    json!({ "total": all.len(), "items": all.iter().take(limit).map(tx_json).collect::<Vec<_>>() }),
                    None,
                ))
            }
            "suggest_bank_matches" => {
                let t = load_tx(st, ctx, uuid_arg(input, "transaction_id")?).await?;
                let a = load_account(st, ctx, t.account_id).await?;
                let mut book = load_book(st, ctx).await?;
                book.batches.retain(|b| b.account_id == t.account_id);
                let mut suggestions =
                    suggest(&t.data, (t.id, t.date), (t.account_id, &a.currency, &a.ledger_code), &book);
                suggestions.truncate(5);
                let loans: Vec<Value> = book
                    .facilities
                    .iter()
                    .filter(|f| t.data.amount < Decimal::ZERO && f.currency == a.currency && f.outstanding.is_some())
                    .filter(|f| f.code.as_deref().is_none_or(|c| c == a.ledger_code))
                    .map(|f| {
                        json!({ "id": f.id, "label": f.label, "next_due": f.date, "next_instalment": f.amount.abs(),
                                "outstanding": f.outstanding, "variable": f.variable })
                    })
                    .collect();
                Ok((json!({ "transaction": tx_json(&t), "suggestions": suggestions, "loans": loans }), None))
            }
            "reconcile_bank_transaction" => {
                let mut t = load_tx(st, ctx, uuid_arg(input, "transaction_id")?).await?;
                let a = load_account(st, ctx, t.account_id).await?;
                let links: Vec<LinkIn> = input["links"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| {
                        Ok(LinkIn {
                            kind: str_arg(l, "kind").unwrap_or_default(),
                            id: uuid_arg(l, "id")?,
                            amount: decimal_arg(&l["amount"]),
                            employee_id: None,
                            payment_id: crate::agent::tool_id(l, "payment_id", "links.payment_id")?,
                            part: str_arg(l, "part"),
                            interest: match &l["interest"] {
                                Value::Null => None,
                                v => {
                                    Some(decimal_arg(v).ok_or_else(|| AppError::field("interest", "invalid_decimal"))?)
                                }
                            },
                            payoff: l["payoff"].as_bool().unwrap_or(false),
                            book_gap: match &l["book_gap"] {
                                Value::Null => None,
                                v => {
                                    Some(decimal_arg(v).ok_or_else(|| AppError::field("book_gap", "invalid_decimal"))?)
                                }
                            },
                        })
                    })
                    .collect::<AppResult<_>>()?;
                apply_match(st, ctx, &mut t, &a, links, None, None).await?;
                let labels = t.data.links.iter().map(|l| l.label.clone()).collect::<Vec<_>>().join(", ");
                let out = matched_json(st, ctx, &t).await?;
                // The card is what a confirmed action keeps (`agent::decide_action`): it carries the true-up too.
                let trued = out["warnings"].as_array().into_iter().flatten().map(crate::facilities::advice);
                let summary =
                    format!("Bank line {} {} matched to {labels}{}", t.date, t.data.amount, trued.collect::<String>());
                Ok((out, card(summary)))
            }
            "categorise_bank_transaction" => {
                let mut t = load_tx(st, ctx, uuid_arg(input, "transaction_id")?).await?;
                let code = str_arg(input, "account").unwrap_or_default();
                let reason = str_arg(input, "einvoice_reason");
                let mut split = one(&code, str_arg(input, "vat"));
                split[0].dims = crate::dimensions::from_json(&input["dims"], "dims")?;
                categorise_tx(st, ctx, &mut t, split, str_arg(input, "note"), None, reason, None, true).await?;
                Ok((tx_json(&t), card(format!("Bank line {} {} posted to account {code}", t.date, t.data.amount))))
            }
            "create_bank_rule" => {
                let r = RuleData {
                    contains: str_arg(input, "contains").unwrap_or_default(),
                    direction: str_arg(input, "direction").unwrap_or_default(),
                    account: str_arg(input, "account"),
                    vat: str_arg(input, "vat"),
                    supplier: str_arg(input, "supplier"),
                    category: str_arg(input, "category"),
                    treatment: str_arg(input, "treatment"),
                    auto: input["auto"].as_bool().unwrap_or(false),
                    ..Default::default()
                };
                // It books on its own from now on: the treatment is said, not the default of a single line.
                if let (Some(code), None) = (&r.account, &r.vat)
                    && is_income(code, &ledger::settings(st, ctx).await?.accounts)
                {
                    return Err(AppError::field("vat", "required"));
                }
                let (id, r) = insert_rule(st, ctx, r).await?;
                Ok((rule_json(id, &r), card(format!("Bank rule for \"{}\"", r.contains))))
            }
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/bank";
    Router::new()
        .route(&format!("{p}/accounts"), get(list_accounts).post(create_account))
        .route(&format!("{p}/balances"), get(balances))
        .route(&format!("{p}/accounts/{{id}}"), put(update_account).delete(delete_account))
        .route(&format!("{p}/accounts/{{id}}/archive"), post(archive_account))
        .route(&format!("{p}/accounts/{{id}}/preview"), post(preview))
        .route(&format!("{p}/accounts/{{id}}/import"), post(import))
        .route(&format!("{p}/imports"), get(list_imports))
        .route(&format!("{p}/imports/{{id}}"), delete(undo_import))
        .route(&format!("{p}/transactions"), get(list_transactions))
        .route(&format!("{p}/transactions/{{id}}/suggestions"), get(suggestions))
        .route(&format!("{p}/transactions/{{id}}/match"), post(match_tx))
        .route(&format!("{p}/transactions/{{id}}/categorise"), post(categorise))
        .route(&format!("{p}/transactions/{{id}}/ignore"), post(ignore))
        .route(&format!("{p}/transactions/{{id}}/reset"), post(reset))
        .route(&format!("{p}/transactions/{{id}}/expense"), post(create_expense))
        .route(&format!("{p}/transactions/{{id}}/ai"), post(ai_route))
        .route(&format!("{p}/accept-suggestions"), post(accept_route))
        .route(&format!("{p}/rules"), get(list_rules).post(create_rule))
        .route(&format!("{p}/rules/{{id}}"), put(update_rule).delete(delete_rule))
        .route(&format!("{p}/rules/apply"), post(apply_rules_route))
        .route(&format!("{p}/rules/test"), post(test_rule))
        .route(&format!("{p}/transactions/{{id}}/candidates"), get(candidates))
        .route(&format!("{p}/transactions/{{id}}/invoice/issue"), post(invoice_from_line))
        .route(&format!("{p}/transactions/{{id}}"), delete(delete_entry))
        .route(&format!("{p}/accounts/{{id}}/entries"), post(create_entry))
        .route(&format!("{p}/accounts/{{id}}/count"), post(count_cash))
        .merge(reconciliation::routes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn day(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }
    fn line(amount: &str, text: &str) -> TxData {
        TxData { amount: d(amount), description: text.into(), ..Default::default() }
    }

    /// EUR 1,000 of a cheque marked cleared by hand, posted at 4.00: runs saved before they counted it leave it out.
    #[test]
    fn a_run_counts_a_cheque_cleared_by_hand_when_saved_so() {
        let money = vec![(day("2026-11-10"), d("1000"), d("4000"))];
        let mut account = FxAccount::of("1011", "EUR", Default::default(), money);
        account.lines[0].direct = Some(Direct::Cheque);
        let run = |cheques| crate::fx::RunData { complete_bank: true, cheques, ..Default::default() };
        let at = |on: &str, rules: Option<&crate::fx::RunData>| account.at(day(on), rules);
        assert_eq!(at("2026-11-30", Some(&run(true))), (d("1000"), d("4000")));
        assert_eq!(at("2026-11-30", Some(&run(false))), (d("0"), d("0")));
        assert_eq!((at("2026-11-09", None).0, at("2026-11-10", None).0), (d("0"), d("1000")));
    }

    /// AED 36,725 sent to a dollar account at 3.6725, its own line not entered: 10,000 there, in runs saved so only; with
    /// the dollar line entered, none on the way. EUR 1,000 sent at 4.00 to it are 4,000 dirhams.
    #[test]
    fn a_transfer_with_one_side_counts_on_the_other_account() {
        let (aed, usd, eur) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let account = |code: &str, currency: &str, rate: Option<&str>| AccountData {
            ledger_code: code.into(),
            currency: currency.into(),
            exchange_rate: rate.map(d),
            ..Default::default()
        };
        let accounts = HashMap::from([
            (aed, account("1010", "AED", None)),
            (usd, account("1011", "USD", Some("3.6725"))),
            (eur, account("1012", "EUR", Some("4"))),
        ]);
        let tx = |id: u128, account_id, amount: &str, to: &str, to_rate: Option<&str>| Tx {
            id: Uuid::from_u128(id),
            account_id,
            import_id: None,
            date: day("2026-12-20"),
            data: TxData { account: Some(to.into()), to_rate: to_rate.map(d), ..line(amount, "x") },
            provisional: false,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let sent = || tx(10, aed, "-36725", "1011", Some("3.6725"));
        let way = |txs: &[Tx]| {
            let list = one_sided(&accounts, txs).into_iter();
            list.map(|(code, t)| (code, t.currency, t.amount, t.aed, t.to_rate)).collect::<Vec<_>>()
        };
        assert_eq!(
            way(&[sent(), tx(11, eur, "-1000", "1011", None)]),
            [
                ("1011".into(), "AED".into(), d("36725"), d("36725"), Some(d("3.6725"))),
                ("1011".into(), "EUR".into(), d("1000"), d("4000"), None),
            ]
        );
        assert_eq!(way(&[sent(), tx(12, usd, "10000", "1010", None)]), []);
        // The dollar line dated four days later: the money is there from the day it was sent, until that line.
        let later = Tx { date: day("2026-12-24"), ..tx(12, usd, "10000", "1010", None) };
        let sent_before = one_sided(&accounts, &[sent(), later]);
        assert_eq!(
            sent_before.iter().map(|(_, t)| (t.day, t.until)).collect::<Vec<_>>(),
            [(day("2026-12-20"), Some(day("2026-12-24")))]
        );
        let mut held =
            FxAccount::of("1011", "USD", Default::default(), vec![(day("2026-12-20"), d("10000"), d("36725"))]);
        held.lines[0].direct = Some(Direct::Moved);
        let run = |moved| crate::fx::RunData { complete_bank: true, moved, ..Default::default() };
        assert_eq!(held.at(day("2026-12-31"), Some(&run(false))), (d("0"), d("0")));
        assert_eq!(held.at(day("2026-12-31"), Some(&run(true))), (d("10000"), d("36725")));
        assert_eq!((held.balance(day("2026-12-31")), held.moved(day("2026-12-31"))), (d("10000"), d("36725")));
        held.lines[0].until = Some(day("2026-12-24"));
        assert_eq!((held.balance(day("2026-12-23")), held.balance(day("2026-12-24"))), (d("10000"), d("0")));
    }

    #[test]
    fn payouts_wait_for_their_settlement_day() {
        let paid = |reference: &str, amount: &str, day: &str, net: &str, batch: Option<&str>| invoices::Payment {
            date: "2026-12-01".into(),
            amount: d(amount),
            reference: Some(reference.into()),
            payout: Some(Box::new(crate::payments::Payout {
                date: day.into(),
                net: d(net),
                reference: batch.map(str::to_string),
            })),
            ..Default::default()
        };
        let ps = [
            paid("P1", "100", "2026-12-09", "97.50", Some("B1")),
            paid("P2", "50", "2026-12-09", "50", Some("B1")),
            paid("P3", "20", "2026-12-09", "19", None),
            // Settles today: its batch may still grow.
            paid("P4", "10", "2026-12-10", "9", Some("B2")),
            invoices::Payment { reference: Some("P5".into()), amount: d("5"), ..Default::default() },
        ];
        let rows = payout_rows(ps.iter(), day("2026-12-10"));
        let row = |date: &str, what: &str, reference: &str, amount: &str| {
            (date.to_string(), what.to_string(), reference.to_string(), d(amount))
        };
        assert_eq!(
            rows,
            [
                row("2026-12-01", "Provider charge", "P1", "100"),
                row("2026-12-09", "Provider fee", "P1", "-2.50"),
                row("2026-12-01", "Provider charge", "P2", "50"),
                row("2026-12-01", "Provider charge", "P3", "20"),
                row("2026-12-09", "Provider fee", "P3", "-1"),
                row("2026-12-01", "Provider charge", "P4", "10"),
                row("2026-12-09", "Provider payout", "2026-12-09", "-19"),
                row("2026-12-09", "Provider payout", "B1", "-147.50"),
            ]
        );
    }

    fn book() -> Book {
        Book {
            virtual_accounts: HashMap::from([(
                Uuid::from_u128(10),
                vec![("000012345678".into(), None), ("AE300330000000012345678".into(), None)],
            )]),
            invoices: vec![
                InvoiceCandidate {
                    id: Uuid::from_u128(1),
                    number: "INV-00004".into(),
                    customer: "Oasis Retail L.L.C".into(),
                    due: d("1050.00"),
                    currency: "AED".into(),
                    rate: Decimal::ONE,
                    issued: day("2026-11-01"),
                    customer_id: Some(Uuid::from_u128(10)),
                },
                InvoiceCandidate {
                    id: Uuid::from_u128(2),
                    number: "INV-00005".into(),
                    customer: "Desert Rose Trading".into(),
                    due: d("1050.00"),
                    currency: "AED".into(),
                    rate: Decimal::ONE,
                    issued: day("2026-11-02"),
                    customer_id: Some(Uuid::from_u128(11)),
                },
            ],
            expenses: vec![ExpenseCandidate {
                id: Uuid::from_u128(3),
                supplier: "Dubai Electricity & Water Authority".into(),
                number: Some("DEWA-99".into()),
                gross: d("1050.00"),
                currency: "AED".into(),
                rate: Decimal::ONE,
                date: day("2026-12-03"),
                bill: true,
            }],
            claims: vec![ExpenseCandidate {
                id: Uuid::from_u128(4),
                supplier: "Lina Haddad".into(),
                number: Some("EC-00001".into()),
                gross: d("315.00"),
                currency: "AED".into(),
                rate: Decimal::ONE,
                date: day("2026-12-01"),
                bill: true,
            }],
            payouts: vec![
                crate::marketplaces::PayoutRef {
                    id: Uuid::from_u128(5),
                    label: "noon payout 2026-12-01 – 2026-12-07".into(),
                    marketplace: "noon",
                    reference: Some("ST-2026-49".into()),
                    amount: d("1260.00"),
                    date: day("2026-12-10"),
                },
                crate::marketplaces::PayoutRef {
                    id: Uuid::from_u128(6),
                    label: "Amazon.ae payout".into(),
                    marketplace: "Amazon.ae",
                    reference: None,
                    amount: d("-80.00"),
                    date: day("2026-12-10"),
                },
            ],
            batches: vec![crate::supplier_payments::Candidate {
                id: Uuid::from_u128(7),
                number: "PAY-00003".into(),
                account_id: Uuid::from_u128(8),
                currency: "AED".into(),
                total: d("4310.50"),
                date: day("2026-12-14"),
            }],
            receipts: Vec::new(),
            legs: Vec::new(),
            credit_notes: vec![ExpenseCandidate {
                id: Uuid::from_u128(9),
                supplier: "Gulf Office Supplies".into(),
                number: Some("CN-77".into()),
                gross: d("210.00"),
                currency: "AED".into(),
                rate: Decimal::ONE,
                date: day("2026-12-02"),
                bill: true,
            }],
            facilities: vec![crate::facilities::Expected {
                id: Uuid::from_u128(11),
                part: "instalment",
                label: "ENBD term loan".into(),
                amount: d("-10327.97"),
                currency: "AED".into(),
                code: Some("1010".into()),
                date: day("2027-02-01"),
                words: vec!["Emirates NBD".into(), "TL-4471".into()],
                outstanding: None,
                variable: false,
            }],
            cheques: Vec::new(),
        }
    }

    /// A reference learned on one bank account names its customer there only: another bank gives it to another payer.
    #[test]
    fn a_learned_reference_counts_on_its_own_account() {
        let mut b = book();
        let (at, elsewhere) = (Uuid::from_u128(21), Uuid::from_u128(22));
        b.virtual_accounts = HashMap::from([(Uuid::from_u128(10), vec![("RENT2026".into(), Some(at))])]);
        let named = |account: Uuid| {
            let c = suggest(
                &line("1050.00", "TT REF RENT2026"),
                (Uuid::nil(), day("2026-12-05")),
                (account, "AED", "1010"),
                &b,
            );
            (c.iter().any(|c| c.reasons.contains(&"virtual_account")), auto_pick(&c).map(|c| c.id))
        };
        assert_eq!(named(at), (true, Some(Uuid::from_u128(1))));
        assert_eq!(named(elsewhere), (false, None), "both customers owe 1,050: nothing says who paid");
    }

    /// Money back from a supplier equal to its open credit note is suggested; a facility's instalment too
    /// (B082), on its account only; the find-and-match search lists every open document of the line's direction.
    #[test]
    fn credit_notes_and_facilities_are_suggested() {
        let b = book();
        let c = suggest(
            &line("210.00", "REFUND GULF OFFICE CN77"),
            (Uuid::nil(), day("2026-12-05")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].kind, c[0].id, c[0].confidence), ("expense", Uuid::from_u128(9), "high"));
        assert!(c[0].reasons.contains(&"credit_note"));
        let c = suggest(
            &line("-10327.97", "LOAN REPAYMENT TL-4471"),
            (Uuid::nil(), day("2027-02-01")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].kind, c[0].part, c[0].confidence), ("facility", Some("instalment"), "high"));
        assert!(
            suggest(&line("-10327.97", "LOAN"), (Uuid::nil(), day("2027-02-01")), (Uuid::nil(), "AED", "1011"), &b)
                .iter()
                .all(|c| c.kind != "facility"),
            "another account"
        );
        let found = browse(&line("-50.00", "x"), day("2026-12-05"), "AED", &b, "", None);
        assert!(found.iter().any(|c| c.kind == "claim") && found.iter().all(|c| c.kind != "invoice"));
        let found = browse(&line("1050.00", "x"), day("2026-12-05"), "AED", &b, "oasis", None);
        assert_eq!(found.iter().map(|c| c.id).collect::<Vec<_>>(), [Uuid::from_u128(1)]);
        assert_eq!(
            browse(&line("1050.00", "x"), day("2026-12-05"), "AED", &b, "", Some("invoice"))[0].reasons,
            ["amount"]
        );
    }

    /// A variable-rate loan's instalment of the schedule's amount, on its day with the bank's reference, is the
    /// schedule's estimate: a medium suggestion that needs the bank's interest, never accepted by itself, and a bill of
    /// the same amount clearly named still is.
    #[test]
    fn a_variable_rate_instalment_waits_for_the_banks_interest() {
        let mut b = book();
        b.facilities[0].variable = true;
        let c = suggest(
            &line("-10327.97", "LOAN REPAYMENT TL-4471"),
            (Uuid::nil(), day("2027-02-01")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].kind, c[0].confidence, c[0].interest_required), ("facility", "medium", true));
        assert!(clear_winner(&c).is_none());
        let mut loan = candidate("facility", Uuid::from_u128(11), "Loan".into(), String::new(), d("1"), 90, vec![]);
        loan.interest_required = true;
        let bill = candidate("expense", Uuid::from_u128(12), "Bill".into(), String::new(), d("1"), 85, vec![]);
        assert_eq!(clear_winner(&[loan, bill]).map(|c| c.id), Some(Uuid::from_u128(12)));
    }

    #[test]
    fn batch_suggestions_need_the_exact_total() {
        let b = book();
        let c = suggest(
            &line("-4310.50", "BULK PAYMENT PAY-00003"),
            (Uuid::nil(), day("2026-12-14")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].kind, c[0].id, c[0].confidence), ("batch", Uuid::from_u128(7), "high"));
        assert_eq!(c[0].reasons, ["amount", "date", "number"]);
        assert!(
            suggest(&line("-4310.00", "PAY-00003"), (Uuid::nil(), day("2026-12-14")), (Uuid::nil(), "AED", "1010"), &b)
                .iter()
                .all(|c| c.kind != "batch")
        );
        assert!(
            suggest(&line("4310.50", "PAY-00003"), (Uuid::nil(), day("2026-12-14")), (Uuid::nil(), "AED", "1010"), &b)
                .iter()
                .all(|c| c.kind != "batch")
        );
    }

    #[test]
    fn card_codes_are_liabilities() {
        assert!(bank_code_ok("1010") && bank_code_ok("1099") && bank_code_ok("2020") && bank_code_ok("2049"));
        assert!(!bank_code_ok("2000") && !bank_code_ok("2050") && !bank_code_ok("1100"));
        let card = |code: &str| {
            (Uuid::new_v4(), AccountData { kind: "card".into(), ledger_code: code.into(), ..Default::default() })
        };
        assert_eq!(next_code("card", &[card("2020")], &[], &HashSet::new()), Some("2021".into()));
        assert_eq!(next_code("", &[card("2020")], &[], &HashSet::new()), Some("1010".into()));
        assert_eq!(next_code("clearing", &[card("2020")], &[], &HashSet::new()), Some("1011".into()));
        // Cash floats (B080): 1001-1009, skipping a company's own account on one of them.
        let own =
            ledger::CustomAccount { code: "1001".into(), name: "Petty cash".into(), kind: ledger::AccountType::Asset };
        assert_eq!(next_code("cash", &[], std::slice::from_ref(&own), &HashSet::new()), Some("1002".into()));
        assert!(bank_code_ok("1001") && bank_code_ok("1009") && cash_code("1009") && !cash_code("1010"));
        assert!(!bank_code_ok("1000"), "1000 Cash stays the default cash account");
        // An own account made on 1001 before floats took the range books like any other account.
        let mine = std::slice::from_ref(&own);
        assert!(!module_code("1001", mine) && module_code("1002", mine) && module_code("1010", mine));
        assert_eq!(ledger::kind_by_code("2021"), ledger::AccountType::Liability);
    }

    #[test]
    fn payout_suggestions_need_the_exact_amount() {
        let b = book();
        let c = suggest(
            &line("1260.00", "NOON AD HOLDINGS PAYOUT ST-2026-49"),
            (Uuid::nil(), day("2026-12-11")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].kind, c[0].id, c[0].confidence), ("payout", Uuid::from_u128(5), "high"));
        assert_eq!(c[0].reasons, ["amount", "date", "name", "number"]);
        assert!(clear_winner(&c).is_some());
        assert!(auto_pick(&c).is_none(), "automation matches invoices only");
        // Money out to the marketplace; never in another currency or for another amount.
        let c = suggest(
            &line("-80.00", "AMAZON SELLER DEBIT"),
            (Uuid::nil(), day("2026-12-12")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].kind, c[0].id), ("payout", Uuid::from_u128(6)));
        assert!(
            suggest(&line("1260.00", "NOON"), (Uuid::nil(), day("2026-12-11")), (Uuid::nil(), "USD", "1010"), &b)
                .iter()
                .all(|c| c.kind != "payout")
        );
        assert!(
            suggest(&line("1259.00", "NOON"), (Uuid::nil(), day("2026-12-11")), (Uuid::nil(), "AED", "1010"), &b)
                .iter()
                .all(|c| c.kind != "payout")
        );
    }

    #[test]
    fn invoice_suggestions_rank_number_and_name() {
        let b = book();
        for text in ["DESERT ROSE TRADING REF INV-000040", "XINV00004", "90000123456789"] {
            let candidates =
                suggest(&line("1050.00", text), (Uuid::nil(), day("2026-12-05")), (Uuid::nil(), "AED", "1010"), &b);
            assert!(auto_pick(&candidates).is_none(), "{text}");
        }
        let c = suggest(
            &line("1050.00", "IPI TT REF INV00004 OASIS RETAIL"),
            (Uuid::nil(), day("2026-12-05")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].id, c[0].confidence), (Uuid::from_u128(1), "high"));
        assert_eq!(c[0].reasons, ["amount", "number", "name"]);
        assert_eq!(c[1].confidence, "low", "same amount, nothing else");
        assert!(clear_winner(&c).is_some());
        assert_eq!(auto_pick(&c).map(|x| x.id), Some(Uuid::from_u128(1)), "the number decides between equal amounts");
        let c = suggest(
            &line("1050.00", "INV-00004 INV-00005"),
            (Uuid::nil(), day("2026-12-05")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!(auto_pick(&c).map(|x| x.id), None, "two invoice numbers need a person");
        let c =
            suggest(&line("1050.00", "transfer"), (Uuid::nil(), day("2026-12-05")), (Uuid::nil(), "AED", "1010"), &b);
        assert!(clear_winner(&c).is_none(), "two equally likely invoices need a person");
        // Paid into a customer's virtual account (its number or IBAN in the bank's text): that customer's invoice.
        for text in ["INWARD TT BENE ACCT:000012345678", "CREDIT AE30 0330 0000 0001 2345 678"] {
            let c = suggest(&line("1050.00", text), (Uuid::nil(), day("2026-12-05")), (Uuid::nil(), "AED", "1010"), &b);
            assert_eq!(
                (c[0].id, c[0].reasons.as_slice()),
                (Uuid::from_u128(1), ["amount", "virtual_account"].as_slice())
            );
            assert_eq!(auto_pick(&c).map(|x| x.id), Some(Uuid::from_u128(1)), "{text}");
        }
        let c = suggest(
            &line("500.00", "BENE ACCT:000012345678"),
            (Uuid::nil(), day("2026-12-05")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!(c[0].id, Uuid::from_u128(1), "a part payment is still that customer's");
        assert!(auto_pick(&c).is_none(), "but not matched by itself");
        let c = suggest(
            &line("1050.00", "000012345678 INV-00005"),
            (Uuid::nil(), day("2026-12-05")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert!(auto_pick(&c).is_none(), "the account of one customer, the invoice of another: a person decides");
        assert!(
            suggest(&line("1050.00", "INV-00004"), (Uuid::nil(), day("2026-12-05")), (Uuid::nil(), "USD", "1010"), &b)
                .is_empty(),
            "currency must match"
        );
    }

    #[test]
    fn expense_suggestions_need_amount_and_weigh_dates() {
        let b = book();
        let c = suggest(
            &line("-1050.00", "DEWA ELECTRICITY BILL"),
            (Uuid::nil(), day("2026-12-04")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].id, c[0].confidence), (Uuid::from_u128(3), "high"));
        let c = suggest(&line("-1052.00", "card"), (Uuid::nil(), day("2026-12-03")), (Uuid::nil(), "AED", "1010"), &b);
        assert_eq!(c[0].reasons, ["amount_close", "date"]);
        assert!(
            suggest(&line("-500.00", "DEWA"), (Uuid::nil(), day("2026-12-03")), (Uuid::nil(), "AED", "1010"), &b)
                .is_empty()
        );
        // An approved expense claim is reimbursed to the claimant.
        let c = suggest(
            &line("-315.00", "TRANSFER LINA HADDAD EC00001"),
            (Uuid::nil(), day("2026-12-04")),
            (Uuid::nil(), "AED", "1010"),
            &b,
        );
        assert_eq!((c[0].kind, c[0].id, c[0].confidence), ("claim", Uuid::from_u128(4), "high"));
    }

    #[test]
    fn categorised_lines_post_balanced_entries_and_transfers_once() {
        let (a, b) = (Uuid::from_u128(10), Uuid::from_u128(11));
        let acc = |code: &str, currency: &str, rate: Option<&str>| AccountData {
            name: code.into(),
            ledger_code: code.into(),
            currency: currency.into(),
            exchange_rate: rate.map(d),
            ..Default::default()
        };
        let accounts = HashMap::from([(a, acc("1010", "AED", None)), (b, acc("1011", "USD", Some("3.6725")))]);
        let tx = |id: u128, account, date: &str, amount: &str, code: &str| Tx {
            id: Uuid::from_u128(id),
            account_id: account,
            import_id: None,
            date: day(date),
            data: TxData { account: Some(code.into()), ..line(amount, "x") },
            provisional: false,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let txs = [
            tx(1, a, "2026-12-01", "-25.00", acct::BANK_CHARGES),
            tx(2, a, "2026-12-02", "-3672.50", "1011"),
            tx(3, b, "2026-12-03", "1000.00", "1010"),
            tx(4, b, "2026-12-04", "-10.00", acct::BANK_CHARGES),
        ];
        let p = build_postings(&accounts, &txs);
        assert!(p.iter().all(Posting::is_balanced));
        assert_eq!(p.len(), 3, "the transfer posts from the money-out side only");
        assert_eq!(p[0].lines, [PostLine::debit("7100", d("25.00")), PostLine::credit("1010", d("25.00"))]);
        let mut incoming = PostLine::debit("1011", d("3672.50"));
        incoming.bank_line = Some(txs[2].id);
        assert_eq!(p[1].lines, [incoming, PostLine::credit("1010", d("3672.50"))]);
        assert_eq!(p[2].lines[1], PostLine::credit("1011", d("36.73")), "USD converted at the account rate");
    }

    /// B079: conditions on the amount and text, all or any; a 70/30 split adds up to the line, the last taking the
    /// rounding; fixed amounts with the rest; the higher priority, then the more specific, wins; a text rule as before.
    #[test]
    fn rules_test_conditions_and_split_lines() {
        let cond = |field: &str, op: &str, value: &str, to: Option<&str>| Condition {
            field: field.into(),
            op: op.into(),
            value: value.into(),
            to: to.map(str::to_string),
        };
        let dewa = RuleData {
            direction: "out".into(),
            conditions: vec![cond("amount", "between", "99", Some("101")), cond("text", "contains", "dewa", None)],
            account: Some("6200".into()),
            ..Default::default()
        };
        let acc = Uuid::from_u128(1);
        assert!(dewa.matches(&line("-100.00", "DEWA BILL 12345"), acc));
        assert!(!dewa.matches(&line("-150.00", "DEWA BILL 12345"), acc), "outside the range");
        assert!(!dewa.matches(&line("100.00", "DEWA REFUND"), acc), "money in");
        assert!(
            dewa.matches(&line("-99.00", "dewa"), acc) && dewa.matches(&line("-101.00", "Dewa"), acc),
            "bounds included"
        );
        assert!(!dewa.matches(&line("-98.99", "DEWA"), acc) && !dewa.matches(&line("-101.01", "DEWA"), acc));
        let any = RuleData { any: true, ..dewa.clone() };
        assert!(any.matches(&line("-150.00", "DEWA"), acc) && any.matches(&line("-100.00", "SALIK"), acc));
        let scoped = RuleData { account_ids: vec![Uuid::from_u128(2)], ..dewa.clone() };
        assert!(!scoped.matches(&line("-100.00", "DEWA"), acc), "another bank account");
        let starts =
            RuleData { conditions: vec![cond("description", "starts_with", "pos ", None)], ..Default::default() };
        assert!(
            starts.matches(&line("-5.00", "POS 1234 CAFE"), acc) && !starts.matches(&line("-5.00", "REFUND POS"), acc)
        );
        // A text rule of before (no conditions) behaves as it did.
        let old = RuleData {
            contains: "fee".into(),
            direction: "any".into(),
            account: Some("7100".into()),
            ..Default::default()
        };
        assert!(
            old.matches(&line("-26.25", "MONTHLY ACCOUNT FEE"), acc) && !old.matches(&line("-26.25", "SALIK"), acc)
        );
        assert_eq!(old.parts(d("-26.25")).unwrap()[0].account, "7100");
        // An older rule books its income as exempt because nobody chose: the lines it makes say so, whatever it was saved
        // with. One saved now keeps its choice.
        for (vat_chosen, vat) in [(false, None), (true, Some("exempt"))] {
            let interest = RuleData {
                account: Some("4150".into()),
                vat: Some("exempt".into()),
                splits: Vec::new(),
                vat_chosen,
                ..Default::default()
            };
            assert_eq!(interest.parts(d("50")).unwrap()[0].vat.as_deref(), vat);
        }
        // Its dimension values go with the line it categorises (B115), a split's with that split.
        let branch: crate::dimensions::Dims = [(Uuid::now_v7(), d("100"))].into();
        let tagged = RuleData { dims: branch.clone(), ..old.clone() };
        assert_eq!(tagged.parts(d("-26.25")).unwrap()[0].dims, branch);

        let split = |percent: Option<&str>, amount: Option<&str>, account: &str| RuleSplit {
            account: account.into(),
            percent: percent.map(d),
            amount: amount.map(d),
            vat: None,
            dims: Default::default(),
        };
        let seventy = RuleData {
            splits: vec![
                split(Some("70"), None, "6100"),
                RuleSplit { dims: branch.clone(), ..split(Some("30"), None, "6200") },
            ],
            ..Default::default()
        };
        let parts = seventy.parts(d("-100.01")).unwrap();
        assert_eq!((parts[0].dims.is_empty(), &parts[1].dims), (true, &branch));
        assert_eq!(
            parts.iter().map(|p| p.amount).collect::<Vec<_>>(),
            [d("70.01"), d("30.00")],
            "the last takes the rounding"
        );
        let settlement = RuleData {
            splits: vec![split(None, None, "4000"), split(Some("2.5"), None, "7100")],
            ..Default::default()
        };
        let parts = settlement.parts(d("1000.00")).unwrap();
        assert_eq!(parts.iter().map(|p| p.amount).collect::<Vec<_>>(), [d("975.00"), d("25.00")]);
        let fixed =
            RuleData { splits: vec![split(None, Some("50"), "7100"), split(None, None, "6100")], ..Default::default() };
        assert_eq!(fixed.parts(d("-80")).unwrap()[1].amount, d("30"));
        assert!(fixed.parts(d("-50")).is_none(), "nothing left for the rest");

        // Priority first, then the narrower rule, then the older.
        let broad = RuleData {
            contains: "dewa".into(),
            direction: "any".into(),
            account: Some("7900".into()),
            ..Default::default()
        };
        let rules = ordered(vec![(Uuid::from_u128(1), broad.clone()), (Uuid::from_u128(2), dewa.clone())]);
        assert_eq!(rules[0].0, Uuid::from_u128(2), "more specific");
        let urgent = RuleData { priority: 5, ..broad };
        let rules = ordered(vec![(Uuid::from_u128(2), dewa), (Uuid::from_u128(3), urgent)]);
        assert_eq!(rules[0].0, Uuid::from_u128(3), "higher priority");
    }

    /// The bank's closing balance of 31 December and the opening journal of 1 January are one balance of 100,000: one called
    /// so, or one that opens the rent deposit too. Money of the same amount is money: from a customer the next day, from the
    /// owner days or weeks later, or a second time.
    #[test]
    fn an_opening_journal_of_the_next_days_is_no_money_received() {
        let day = |s: &str| v::parse_date(s).unwrap();
        let hundred = Decimal::from(100_000);
        let a = AccountData {
            ledger_code: "1010".into(),
            opening_balance: hundred,
            opening_date: Some("2025-12-31".into()),
            ..Default::default()
        };
        let journal = |date: &str, other: &str| Posting {
            date: day(date),
            source: "journal",
            source_id: None,
            reference: String::new(),
            memo: String::new(),
            lines: vec![PostLine::debit("1010", hundred), PostLine::credit(other, hundred)],
        };
        let moved = |entries: &[Posting]| moved_in_books(entries, &a, &[], day("2026-12-31"));
        let named = |date: &str, memo: &str| Posting { memo: memo.into(), ..journal(date, "3000") };
        let several = |date: &str| {
            let mut p = journal(date, "3000");
            p.lines = vec![
                PostLine::debit("1010", hundred),
                PostLine::debit("1400", Decimal::from(5_000)),
                PostLine::credit("3000", Decimal::from(105_000)),
            ];
            p
        };
        for p in [
            journal("2025-12-30", "3000"),
            journal("2025-12-31", "3000"),
            named("2026-01-01", "Opening balances"),
            named("2026-01-20", " opening balance at 1 January"),
            named("2026-01-01", "الأرصدة الافتتاحية"),
            several("2026-01-01"),
            several("2026-01-07"),
        ] {
            assert_eq!(moved(std::slice::from_ref(&p)), Decimal::ZERO, "{} {}", p.date, p.memo);
        }
        for p in [
            journal("2026-01-01", "4000"),
            journal("2026-01-01", "3000"),
            journal("2026-01-03", "3000"),
            journal("2026-02-01", "3000"),
            named("2026-01-03", "Capital paid in"),
            several("2026-01-08"),
        ] {
            assert_eq!(moved(std::slice::from_ref(&p)), hundred, "{} {}", p.date, p.memo);
        }
        assert_eq!(moved(&[named("2026-01-01", "Opening balances"), journal("2026-01-03", "3000")]), hundred);
        // 5,000 of cheques the bank had not paid yet: the ledger's 95,000 bring the same opening balance. Entered wrong,
        // reversed and entered again, they still do. Without the name another amount is money.
        let less = |mut p: Posting| {
            p.lines = vec![PostLine::debit("1010", d("95000")), PostLine::credit("3000", d("95000"))];
            p
        };
        for date in ["2025-12-30", "2025-12-31", "2026-01-01"] {
            assert_eq!(moved(&[less(named(date, "Opening balances"))]), Decimal::ZERO, "{date}");
        }
        let mut undone = less(named("2026-01-02", "Reversal: Opening balances"));
        for l in &mut undone.lines {
            (l.debit, l.credit) = (l.credit, l.debit);
        }
        let again = [less(named("2026-01-01", "Opening balances")), undone, named("2026-01-02", "Opening balances")];
        assert_eq!(moved(&again), Decimal::ZERO);
        assert_eq!(moved(&[less(journal("2025-12-31", "3000"))]), d("95000"));
    }

    /// AED 3,700 from the dirham account to the dollar one, 3,672.50 there and 27.50 lost on exchange, is money moved. A
    /// journal that only restates the dollars, alone, with a receivable or with an account in pounds, moves none; dollars
    /// sold for pounds at a realised loss move.
    #[test]
    fn a_journal_with_an_exchange_difference_still_moves_its_money() {
        let a = AccountData { ledger_code: "1011".into(), currency: "USD".into(), ..Default::default() };
        let pounds = [FxAccount::of("1012", "GBP", (Decimal::ZERO, Decimal::ZERO), Vec::new())];
        let moved = |lines: Vec<PostLine>| {
            let p = Posting {
                date: day("2026-12-05"),
                source: "journal",
                source_id: None,
                reference: String::new(),
                memo: String::new(),
                lines,
            };
            moved_in_books(&[p], &a, &pounds, day("2026-12-31"))
        };
        let (dr, cr) = (|c: &str, x: &str| PostLine::debit(c, d(x)), |c: &str, x: &str| PostLine::credit(c, d(x)));
        assert_eq!(moved(vec![dr("1011", "3672.50"), dr("7300", "27.50"), cr("1010", "3700")]), d("3672.50"));
        assert_eq!(moved(vec![cr("1011", "3700"), dr("1000", "3672.50"), dr("7300", "27.50")]), d("-3700"));
        assert_eq!(moved(vec![dr("1011", "50"), cr("7300", "50")]), d("0"));
        assert_eq!(moved(vec![dr("1011", "50"), dr("1100", "20"), cr("7310", "70")]), d("0"));
        assert_eq!(moved(vec![dr("1011", "100"), cr("1012", "200"), dr("7310", "100")]), d("0"));
        assert_eq!(moved(vec![cr("1011", "200"), dr("1012", "190"), dr("7300", "10")]), d("-200"));
        // From the dirham account it is money, whatever the difference was booked to.
        assert_eq!(moved(vec![dr("1011", "3672.50"), dr("7310", "27.50"), cr("1010", "3700")]), d("3672.50"));
    }

    /// B077: a split line posts one balanced entry, each account its share (the last taking the rounding); a match's
    /// difference posts against the bank on its own.
    #[test]
    fn foreign_splits_keep_the_sign_of_each_share() {
        let mut parts = vec![d("1000.12"); 6];
        parts.push(d("0.20"));
        let shares = parts_aed(&parts, d("0.0441"), d("264.64"));
        assert!(shares.iter().all(|x| *x >= Decimal::ZERO), "{shares:?}");
        assert_eq!(shares[6], d("0.01"));
        assert_eq!(shares.iter().sum::<Decimal>(), d("264.64"));
        // Eight tiny shares can round up to eight fils when only four arrived.
        let tiny = parts_aed(&[d("0.01"); 8], d("0.5"), d("0.04"));
        assert!(tiny.iter().all(|x| *x >= Decimal::ZERO));
        assert_eq!(tiny.iter().sum::<Decimal>(), d("0.04"));
        // A genuine adjustment against the line still reduces the total.
        let negative = parts_aed(&[d("10"), d("-0.50")], d("4.1"), d("38.95"));
        assert_eq!(negative, [d("41"), d("-2.05")]);
    }

    #[test]
    fn split_lines_and_differences_post_balanced() {
        let a = Uuid::from_u128(10);
        let accounts = HashMap::from([(
            a,
            AccountData {
                name: "Main".into(),
                ledger_code: "1010".into(),
                currency: "AED".into(),
                ..Default::default()
            },
        )]);
        let mut loan = line("-5000.00", "LOAN INSTALMENT");
        loan.splits = vec![
            Split { account: "2610".into(), amount: d("4200.00"), ..Default::default() },
            Split { account: "7150".into(), amount: d("800.00"), ..Default::default() },
        ];
        let mut receipt = line("2985.00", "TT ACME");
        receipt.links = vec![Link { kind: "invoice".into(), amount: d("3000"), ..Default::default() }];
        receipt.difference = Some(Split { account: "7100".into(), amount: d("-15.00"), ..Default::default() });
        let mut adjust = line("-100.00", "FINAL");
        adjust.splits = vec![
            Split { account: "2610".into(), amount: d("90.00"), ..Default::default() },
            Split { account: "2620".into(), amount: d("12.00"), ..Default::default() },
            Split { account: "7150".into(), amount: d("-2.00"), ..Default::default() },
        ];
        let tx = |id: u128, data: TxData| Tx {
            id: Uuid::from_u128(id),
            account_id: a,
            import_id: None,
            date: day("2027-01-31"),
            data,
            provisional: false,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let p = build_postings(&accounts, &[tx(1, loan), tx(2, receipt), tx(3, adjust)]);
        assert!(p.iter().all(Posting::is_balanced));
        assert_eq!(
            p[0].lines,
            [
                PostLine::credit("1010", d("5000.00")),
                PostLine::debit("2610", d("4200.00")),
                PostLine::debit("7150", d("800.00"))
            ]
        );
        assert_eq!(p[1].lines, [PostLine::debit("7100", d("15.00")), PostLine::credit("1010", d("15.00"))]);
        assert_eq!(p[2].lines[3], PostLine::credit("7150", d("2.00")), "paid less interest than accrued");
        assert_eq!(parts_aed(&[d("70.00"), d("30.01")], d("3.6725"), d("367.29")), [d("257.08"), d("110.21")]);
    }

    #[test]
    fn statement_balance_survives_repeated_balances_and_days_netting_to_zero() {
        // (date, amount, balance), newest day first as the lines are loaded.
        let closing = |lines: &[(&str, &str, Option<&str>)]| {
            let txs: Vec<Tx> = lines
                .iter()
                .map(|(date, amount, balance)| Tx {
                    id: Uuid::nil(),
                    account_id: Uuid::nil(),
                    import_id: None,
                    date: day(date),
                    data: TxData { balance: balance.map(d), ..line(amount, "x") },
                    provisional: false,
                    updated_at: time::OffsetDateTime::UNIX_EPOCH,
                })
                .collect();
            statement_balance(&txs.iter().collect::<Vec<_>>())
        };
        // 100 -> 120 -> 110 -> 120 in one day, in any file order: every balance is also a start.
        let day2 =
            [("2026-12-02", "10", Some("120")), ("2026-12-02", "-10", Some("110")), ("2026-12-02", "20", Some("120"))];
        for order in [[0, 1, 2], [1, 0, 2], [2, 1, 0], [1, 2, 0]] {
            assert_eq!(closing(&order.map(|i| day2[i])), Some(d("120")), "{order:?}");
        }
        // A day that ends where it began closes on the day before's, listed either way.
        let (down, up) = (("2026-12-03", "-20", Some("500")), ("2026-12-03", "20", Some("520")));
        let (before, first) = (("2026-12-02", "400", Some("500")), ("2026-12-01", "-50", Some("100")));
        assert_eq!(closing(&[down, up, before, first]), Some(d("500")));
        assert_eq!(closing(&[up, down, before, first]), Some(d("500")));
        assert_eq!(closing(&[down, up]), None, "nothing before: unknown");
        // Another statement before it, ending elsewhere: not carried over.
        assert_eq!(closing(&[down, up, first]), None, "100 does not lead to 500");
        assert_eq!(closing(&[down, up, ("2026-12-02", "-20", Some("520")), first]), Some(d("520")), "520 does");
        assert_eq!(closing(&[("2026-12-04", "5", None), first]), Some(d("100")), "lines without a balance");
        assert_eq!(closing(&[("2026-12-04", "5", None)]), None);
    }

    #[test]
    fn duplicate_keys_are_salted_and_count_identical_lines() {
        let l = Line {
            date: day("2026-12-01"),
            amount: d("-5.00"),
            description: "COFFEE".into(),
            batch_identity: None,
            fitid: None,
            reference: None,
            counterparty: None,
            balance: None,
            corrects: None,
        };
        let k = dedupe_keys("salt", &[l.clone(), l.clone()]);
        assert_ne!(k[0], k[1], "two identical coffees are two lines");
        assert_eq!(dedupe_keys("salt", std::slice::from_ref(&l))[0], k[0]);
        assert_ne!(dedupe_keys("other", &[l])[0], k[0]);
        assert_eq!(split_vat(d("1050.00"), "standard", "AED"), (d("1000.00"), d("50.00")));
        assert_eq!(split_vat(d("99.99"), "out_of_scope", "AED"), (d("99.99"), d("0")));
        // The supplier is paid the net; the 5% is self-assessed on top.
        assert_eq!(split_vat(d("10000.00"), "reverse_charge", "AED"), (d("10000.00"), d("500.00")));
        assert_eq!(split_vat(d("10000.00"), "import_goods", "AED"), (d("10000.00"), d("500.00")));
    }

    #[test]
    fn rule_conditions_read_each_field_and_bad_rules_are_refused() {
        let cond = |field: &str, op: &str, value: &str| Condition {
            field: field.into(),
            op: op.into(),
            value: value.into(),
            to: None,
        };
        let t = TxData {
            amount: d("-250.00"),
            description: "SALIK TOPUP".into(),
            reference: Some("REF-77".into()),
            counterparty: Some("Salik PJSC".into()),
            ..Default::default()
        };
        assert!(cond("amount", "equals", "250").holds(&t) && !cond("amount", "equals", "250.01").holds(&t));
        assert!(!cond("amount", "between", "200").holds(&t), "a range needs its upper bound");
        assert!(cond("reference", "equals", " ref-77 ").holds(&t) && !cond("reference", "equals", "REF-7").holds(&t));
        assert!(
            cond("counterparty", "ends_with", "pjsc").holds(&t) && !cond("counterparty", "equals", "SALIK").holds(&t)
        );
        assert!(cond("text", "contains", "ref-77").holds(&t), "text is the description, counterparty and reference");
        assert!(!cond("description", "matches", "SALIK").holds(&t), "an unknown test never holds");

        // Every way a rule can be wrong is named, so nothing is posted by a rule nobody could have meant.
        let chart: Vec<(String, String)> =
            ["4000", "4100", "6100", "6200", "1300"].iter().map(|c| (c.to_string(), String::new())).collect();
        let own = Uuid::from_u128(1);
        let errors = |mut r: RuleData| -> BTreeMap<String, &'static str> {
            rule_errors(&mut r, &chart, &[own], &[]).0.into_iter().collect()
        };
        let base = RuleData { contains: "SALIK".into(), account: Some("6100".into()), ..Default::default() };
        assert_eq!(errors(base.clone()), BTreeMap::new());
        let amount = RuleData { conditions: vec![cond("amount", "equals", "250.00")], ..base.clone() };
        assert_eq!(errors(amount), BTreeMap::new(), "an exact amount is a condition");
        let many = RuleData { conditions: vec![cond("text", "contains", "SALIK"); 11], ..base.clone() };
        assert_eq!(errors(many).get("conditions"), Some(&"too_long"));
        let other = RuleData { account_ids: vec![own, Uuid::from_u128(2)], priority: 1001, ..base.clone() };
        let e = errors(other);
        assert_eq!((e.get("account_ids"), e.get("priority")), (Some(&"invalid"), Some(&"out_of_range")));
        let vat_on_cost = RuleData { vat: Some("zero".into()), ..base.clone() };
        assert_eq!(errors(vat_on_cost).get("vat"), Some(&"invalid"), "VAT treatments are for income only");
        let split = |account: &str, percent: Option<&str>, amount: Option<&str>, vat: Option<&str>| RuleSplit {
            account: account.into(),
            percent: percent.map(d),
            amount: amount.map(d),
            vat: vat.map(str::to_string),
            dims: Default::default(),
        };
        let splits = RuleData {
            account: None,
            splits: vec![split("6100", Some("50"), Some("10"), Some("zero")), split("4000", None, None, Some("zero"))],
            ..base.clone()
        };
        let e = errors(splits);
        assert_eq!((e.get("splits.0.vat"), e.get("splits.0.amount")), (Some(&"invalid"), Some(&"one_of")), "{e:?}");
        assert_eq!(e.get("splits.1.vat"), None, "zero-rated income is a treatment");
        let expense = RuleData {
            contains: "SALIK".into(),
            direction: "out".into(),
            supplier: Some("Salik".into()),
            category: Some("vehicles".into()),
            treatment: Some("charged".into()),
            ..Default::default()
        };
        assert_eq!(errors(expense).get("treatment"), Some(&"invalid"));
    }
}
