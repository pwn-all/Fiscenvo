//! Purchase orders and expense approvals.
//!
//! A purchase order is a commitment to a supplier: draft → sent → partially received → received →
//! billed, or cancelled. Receiving goods records stock receipts for tracked catalogue items (owed to
//! the supplier until billed); billing turns the order into an expense and links those receipts to
//! it. Nothing reaches the VAT return or Corporate Tax before the bill.
//!
//! Expense approvals (off by default): when on, expenses entered by accountants, and by admins above
//! a threshold, wait for an admin or the owner. Until approved they stay out of the VAT return, the
//! ledger, Corporate Tax and dashboards (`expenses::load_range` returns approved expenses only).
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::{self, round2};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, ExpenseData, PurchaseLine, StoredExpense};
use crate::mail::{self, Outgoing};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, invoices, items, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "purchase_orders.data",
        aad: "purchase_orders",
        select: "SELECT id, data FROM purchase_orders WHERE company_id = $1",
        update: "UPDATE purchase_orders SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "expenses.approval_enc",
        aad: "expenses-approval",
        select: "SELECT id, approval_enc AS data FROM expenses WHERE company_id = $1 AND approval_enc IS NOT NULL",
        update: "UPDATE expenses SET approval_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "purchasing_settings.data",
        aad: "purchasing_settings",
        select: "SELECT company_id AS id, data FROM purchasing_settings WHERE company_id = $1",
        update: "UPDATE purchasing_settings SET data = $2 WHERE company_id = $1",
    },
];

/// VAT categories a supplier can charge on an order line (reverse charge is the buyer's business).
const LINE_CATEGORIES: [&str; 4] = ["S", "Z", "E", "O"];
const MAX: i64 = 1_000_000_000;

fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

pub(crate) use crate::sales::grouped;

// ---------------------------------------------------------------------------
// Purchase orders: model
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Supplier {
    pub lead_time_days: Option<u16>,
    pub safety_days: Option<u16>,
    pub name: String,
    pub trn: Option<String>,
    pub email: Option<String>,
    pub country: String,
    pub address: Option<String>,
}

impl Supplier {
    pub fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        self.trn = self.trn.take().map(|t| v::compact_upper(&t)).filter(|t| !t.is_empty());
        self.email = self.email.take().map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty());
        self.country =
            if self.country.trim().is_empty() { "AE".into() } else { self.country.trim().to_ascii_uppercase() };
        self.address = self.address.take().map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
    }

    /// Field errors under `prefix` (`supplier.` on orders and items).
    pub fn check(&self, e: &mut Errors, prefix: &str) {
        let f = |k: &str| format!("{prefix}{k}");
        e.text(&f("name"), &self.name, 1, 200);
        e.opt(&f("trn"), &self.trn, v::is_trn, "invalid_trn");
        e.opt(&f("email"), &self.email, v::is_email, "invalid_email");
        if !v::is_country(&self.country) {
            e.add(f("country"), "invalid");
        }
        e.opt_text(&f("address"), &self.address, 500);
    }

    /// Orders and purchases of one supplier: same TRN, else same name.
    pub fn key(&self) -> String {
        self.trn.clone().unwrap_or_else(|| self.name.to_lowercase())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PoLine {
    /// Catalogue item; tracked items get a stock receipt when the goods arrive.
    pub item_id: Option<Uuid>,
    pub description: String,
    pub quantity: Decimal,
    pub unit_code: String,
    pub unit_price: Decimal,
    pub tax_category: String,
    /// Quantity received so far (kept by the server).
    pub received: Decimal,
    /// Quantity billed so far, by every bill recorded against the order (kept by the server).
    pub billed: Decimal,
}

impl Default for PoLine {
    fn default() -> Self {
        Self {
            item_id: None,
            description: String::new(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: Decimal::ZERO,
            tax_category: "S".into(),
            received: Decimal::ZERO,
            billed: Decimal::ZERO,
        }
    }
}

impl PoLine {
    fn net(&self, qty: Decimal) -> Decimal {
        round2(qty * self.unit_price)
    }

    fn stock_unit_cost(&self, fx: Decimal) -> Decimal {
        (self.unit_price * fx).round_dp(4)
    }
}

/// What a user edits while the order is a draft.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PoInput {
    pub supplier: Supplier,
    /// The supplier profile the order belongs to (`link_supplier`); `None`: none, or several fit and nobody chose yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_id: Option<Uuid>,
    pub issue_date: String,
    pub expected_date: Option<String>,
    pub currency: String,
    pub exchange_rate: Option<Decimal>,
    pub lines: Vec<PoLine>,
    /// Delivery address, instructions and terms for the supplier.
    pub notes: Option<String>,
    /// Stock location the goods are received into (default: the receiver's default location).
    pub location_id: Option<Uuid>,
    /// Custom fields of purchases (docs/CUSTOMIZATION.md), carried to the purchase the order is billed as.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
}

impl Default for PoInput {
    fn default() -> Self {
        Self {
            supplier: Supplier::default(),
            supplier_id: None,
            issue_date: String::new(),
            expected_date: None,
            currency: "AED".into(),
            exchange_rate: None,
            lines: Vec::new(),
            notes: None,
            location_id: None,
            custom_fields: Default::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ReceivedLine {
    pub line: usize,
    pub quantity: Decimal,
    /// Batches, serials and bins of a tracked item's units (docs/ITEMS.md "Batches, serials and bins").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<items::LotLine>,
    /// Excise goods: `import` (this company owes the excise) or `duty_paid` (it was paid before they arrived here).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excise: Option<String>,
    /// The customs declaration of an import, and the supplier's proof of the excise it paid (as on a stock movement).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permit_no: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_excise_declaration: Option<crate::excise::Declaration>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Receipt {
    pub date: String,
    pub lines: Vec<ReceivedLine>,
    /// Stock movements recorded for tracked items.
    pub movements: Vec<Uuid>,
    pub by: String,
    pub at: String,
    /// Earlier whole-receipt link. New bills allocate units on each stock movement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expense_id: Option<Uuid>,
}

/// The encrypted document in `purchase_orders.data`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PoDoc {
    #[serde(flatten)]
    pub input: PoInput,
    pub receipts: Vec<Receipt>,
    pub sent_at: Option<String>,
    pub sent_to: Vec<String>,
    pub created_by: Option<String>,
    /// The supplier's answer in its portal (docs/SUPPLIERS.md), written in by the next member request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_ack: Option<SupplierAck>,
    /// The bills recorded against the order, oldest first (an order billed before several bills has none: `decode`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bills: Vec<PoBill>,
    /// When it was closed with goods still to arrive (`close`): nothing more is received.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    /// Goods entered as received that were not, taken back from `receipts` (`take_back_receipt`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub taken_back: Vec<ReceiptTakenBack>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ReceiptTakenBack {
    /// The receipt's date.
    pub date: String,
    pub lines: Vec<ReceivedLine>,
    pub reason: String,
    pub by: String,
    pub at: String,
}

/// One supplier bill against the order: what it billed of each line and how that matched (B089).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PoBill {
    pub expense_id: Uuid,
    pub date: String,
    pub document_number: Option<String>,
    pub lines: Vec<BilledLine>,
    /// Differences from the order beyond the company's tolerances: the bill is held from payment batches until an
    /// admin approves it (`approvals`, kind `bill`).
    pub variances: Vec<Variance>,
    /// An earlier version regrouped the purchase's lines as a whole: none says what an order line cost.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub regrouped: bool,
    /// Reversed without a corrected copy, deleted or rejected (`take_off`): it bills nothing of the order until it is
    /// restored or approved (`put_on`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub out: bool,
    pub by: String,
    pub at: String,
}

impl PoBill {
    /// After a change of the purchase whose lines were `before` and are `parts` now, each line of `before` where `kept`
    /// says: takes over the prices of the lines that are still there and returns the amounts that are on no order line.
    fn follow(&mut self, kept: &[Option<usize>], before: &[ExpenseData], parts: &[ExpenseData]) -> Vec<Decimal> {
        if self.regrouped {
            return parts.iter().map(|p| p.net_amount).collect();
        }
        let was: Vec<Option<usize>> = self
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| (!l.regrouped).then_some(l.purchase_line.unwrap_or(i)))
            .collect();
        for (i, l) in self.lines.iter_mut().enumerate() {
            let part = l.purchase_line.unwrap_or(i);
            let to = kept.get(part).copied().flatten();
            l.regrouped |= to.is_none();
            // A line that is gone names one that exists: its goods clear their receipt from there, at the receipt's price.
            l.purchase_line = Some(to.unwrap_or(part).min(parts.len() - 1));
        }
        let mut unordered = Vec::new();
        for (n, part) in parts.iter().enumerate() {
            let old = kept.iter().position(|to| *to == Some(n)).filter(|old| was.contains(&Some(*old)));
            let Some(old) = old else {
                unordered.push(part.net_amount);
                continue;
            };
            let here: Vec<usize> = (0..was.len()).filter(|i| was[*i] == Some(old)).collect();
            let billed: Decimal = here.iter().map(|i| self.lines[*i].net).sum();
            match here.as_slice() {
                [one] if billed >= before[old].net_amount => {
                    let l = &mut self.lines[*one];
                    if l.net != part.net_amount {
                        l.net = part.net_amount;
                        l.unit_price = l.net.checked_div(l.quantity).map_or(l.net, |x| x.round_dp(4));
                    }
                }
                // One line of the purchase for several of the order, or with a charge the order does not have: a new amount
                // does not say which it is for, so all of it is shown for review instead of being assigned by guesswork.
                _ if part.net_amount != before[old].net_amount => unordered.push(part.net_amount),
                _ => unordered.extend(Some(part.net_amount - billed).filter(|rest| *rest > Decimal::ZERO)),
            }
        }
        unordered
    }

    /// Whether its lines still name their purchase lines. A bill entered from the order has no line outside it, so
    /// such a difference tells one regrouped before `regrouped` was recorded.
    fn mapped(&self) -> bool {
        let entered_here = self.lines.iter().all(|l| l.purchase_line.is_none());
        !self.regrouped && !(entered_here && self.variances.iter().any(|v| v.kind == "unordered"))
    }
}

/// What a bill charged for one order line, in the order's currency.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct BilledLine {
    pub line: usize,
    /// When supplier lines include unordered charges or are grouped for VAT,
    /// the corresponding purchase line can differ from this bill's position.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purchase_line: Option<usize>,
    pub quantity: Decimal,
    pub unit_price: Decimal,
    /// The line's amount as billed (excluding VAT).
    pub net: Decimal,
    /// The purchase no longer has this line (`rematch`): it does not say what the goods cost.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub regrouped: bool,
}

/// A difference between a bill and its order: `quantity` (billed in all above what was received, or ordered,
/// plus the tolerance), `price` (above the order's price plus the tolerance) or `unordered` (a bill line that is on
/// no order line). `expected` and `actual` are quantities (cumulative) or line amounts.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Variance {
    pub line: Option<usize>,
    pub kind: String,
    pub expected: Decimal,
    pub actual: Decimal,
}

/// How bills are matched to their orders (purchasing settings, sealed).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Matching {
    /// "ordered" (two-way: up to what was ordered) or "received" (three-way: up to what arrived).
    pub bill_on: String,
    /// How far above the allowed quantity, and above the order's price, a bill may go and still match (percent).
    pub quantity_tolerance_pct: Decimal,
    pub price_tolerance_pct: Decimal,
}

impl Default for Matching {
    fn default() -> Self {
        Self { bill_on: "ordered".into(), quantity_tolerance_pct: Decimal::ZERO, price_tolerance_pct: Decimal::ZERO }
    }
}

/// Where a bill differs from its order beyond the tolerances. `bill` holds this bill's lines; the order's lines carry
/// what earlier bills billed (`billed`) and what arrived (`received`).
pub fn variances(lines: &[PoLine], bill: &[BilledLine], m: &Matching, unordered: &[Decimal]) -> Vec<Variance> {
    let pct = |p: Decimal| Decimal::ONE + p / Decimal::ONE_HUNDRED;
    let mut out = Vec::new();
    for b in bill {
        let Some(l) = lines.get(b.line) else { continue };
        let base = if m.bill_on == "received" { l.received } else { l.quantity };
        let (limit, total) = (base * pct(m.quantity_tolerance_pct), l.billed + b.quantity);
        if total > limit {
            out.push(Variance { line: Some(b.line), kind: "quantity".into(), expected: base, actual: total });
        }
        let allowed = round2(b.quantity * l.unit_price * pct(m.price_tolerance_pct));
        if b.net > allowed {
            out.push(Variance { line: Some(b.line), kind: "price".into(), expected: l.net(b.quantity), actual: b.net });
        }
    }
    out.extend(unordered.iter().map(|net| Variance {
        line: None,
        kind: "unordered".into(),
        expected: Decimal::ZERO,
        actual: *net,
    }));
    out
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SupplierAck {
    /// "accepted" or "rejected".
    pub decision: String,
    pub at: String,
    pub note: Option<String>,
}

impl PoInput {
    /// VAT Decree-Law Art. 48(1). The buyer accounts for reverse charge.
    /// Use the same category on the supplier's documents and on the bill.
    pub(crate) fn supplier_category<'a>(&self, line: &'a PoLine) -> &'a str {
        if self.supplier.country != "AE" && line.tax_category == "S" { "AE" } else { &line.tax_category }
    }

    fn fx(&self) -> Decimal {
        if self.currency == "AED" { Decimal::ONE } else { self.exchange_rate.unwrap_or(Decimal::ONE) }
    }

    fn normalize(&mut self) {
        self.supplier.normalize();
        self.currency = self.currency.trim().to_ascii_uppercase();
        if self.currency == "AED" {
            self.exchange_rate = None;
        }
        self.expected_date = self.expected_date.take().filter(|d| !d.is_empty());
        self.notes = self.notes.take().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        for l in &mut self.lines {
            l.description = l.description.trim().to_string();
            l.unit_code = l.unit_code.trim().to_ascii_uppercase();
            l.tax_category = l.tax_category.trim().to_ascii_uppercase();
            (l.received, l.billed) = (Decimal::ZERO, Decimal::ZERO);
        }
    }

    fn validate(&self, catalogue: &[items::Item]) -> AppResult<()> {
        let mut e = Errors::default();
        self.supplier.check(&mut e, "supplier.");
        let issue = v::parse_date(&self.issue_date);
        if issue.is_none() {
            e.add("issue_date", if self.issue_date.is_empty() { "required" } else { "invalid_date" });
        }
        match (self.expected_date.as_deref().map(v::parse_date), issue) {
            (Some(None), _) => e.add("expected_date", "invalid_date"),
            (Some(Some(x)), Some(i)) if x < i => e.add("expected_date", "out_of_range"),
            _ => {}
        }
        if !v::is_currency(&self.currency) {
            e.add("currency", "invalid");
        }
        match self.exchange_rate {
            None if self.currency != "AED" => e.add("exchange_rate", "required"),
            Some(r) => e.decimal("exchange_rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
            None => {}
        }
        if self.lines.is_empty() {
            e.add("lines", "required");
        }
        if self.lines.len() > 200 {
            e.add("lines", "too_many");
        }
        let max = Decimal::from(MAX);
        for (i, l) in self.lines.iter().enumerate() {
            let f = |k: &str| format!("lines.{i}.{k}");
            e.text(&f("description"), &l.description, 1, 500);
            if l.quantity <= Decimal::ZERO {
                e.add(f("quantity"), "out_of_range");
            } else {
                e.decimal(&f("quantity"), l.quantity, Decimal::ZERO, max, 4);
            }
            if !(1..=3).contains(&l.unit_code.len()) || !l.unit_code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                e.add(f("unit_code"), "invalid");
            }
            e.decimal(&f("unit_price"), l.unit_price, Decimal::ZERO, max, 4);
            if !LINE_CATEGORIES.contains(&l.tax_category.as_str()) {
                e.add(f("tax_category"), "invalid");
            }
            if l.item_id.is_some_and(|id| !catalogue.iter().any(|it| it.id == id)) {
                e.add(f("item_id"), "invalid");
            }
        }
        e.opt_text("notes", &self.notes, 2000);
        e.finish()
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PoTotals {
    pub net: Decimal,
    pub vat: Decimal,
    pub total: Decimal,
    pub total_aed: Decimal,
    /// Net value of what has been received.
    pub received_net: Decimal,
}

impl PoDoc {
    pub fn totals(&self) -> PoTotals {
        let lines = &self.input.lines;
        let net: Decimal = lines.iter().map(|l| l.net(l.quantity)).sum();
        // Only standard-rated lines carry supplier VAT. Round the category once, as on the PDF.
        let standard: Decimal =
            lines.iter().filter(|l| self.input.supplier_category(l) == "S").map(|l| l.net(l.quantity)).sum();
        let vat = round2(standard * calc::charged_rate("S") / Decimal::ONE_HUNDRED);
        PoTotals {
            net,
            vat,
            total: net + vat,
            total_aed: round2((net + vat) * self.input.fx()),
            received_net: lines.iter().map(|l| l.net(l.received)).sum(),
        }
    }

    /// Billed when every line is billed in full, partly billed when anything was; else received when every line
    /// arrived in full, partly received when anything arrived.
    fn progress(&self) -> &'static str {
        let lines = &self.input.lines;
        // Closed: nothing more is expected than what arrived.
        let closed = self.closed_at.is_some() && lines.iter().any(|l| l.billed > Decimal::ZERO);
        if lines.iter().all(|l| l.billed >= if closed { l.received.min(l.quantity) } else { l.quantity }) {
            "billed"
        } else if lines.iter().any(|l| l.billed > Decimal::ZERO) {
            "partially_billed"
        } else if lines.iter().all(|l| l.received >= l.quantity) {
            "received"
        } else if lines.iter().any(|l| l.received > Decimal::ZERO) {
            "partially_received"
        } else {
            "sent"
        }
    }

    /// A header charge gives no quantity. Only one unused line with exactly this
    /// outstanding value and description can identify it. Receipt checks still apply.
    pub(crate) fn match_charge(
        &self,
        bill: &[BilledLine],
        reason: Option<&str>,
        net: Decimal,
        position: usize,
    ) -> Option<BilledLine> {
        let name = v::fold(reason?);
        if name.is_empty() {
            return None;
        }
        let mut candidates = self.input.lines.iter().enumerate().filter(|(i, l)| {
            l.quantity > l.billed
                && l.net(l.quantity - l.billed) == net
                && v::fold(&l.description) == name
                && !bill.iter().any(|b| b.line == *i)
        });
        let (line, l) = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        Some(BilledLine {
            line,
            purchase_line: Some(position),
            quantity: l.quantity - l.billed,
            unit_price: l.unit_price,
            net,
            regrouped: false,
        })
    }

    /// The stock movement of each line of `receipt` (`item`: the item of one), and whether every movement found its line.
    /// Only tracked lines have movements, in the order received: the item and position together tell them, including
    /// repeated items at different prices.
    fn line_movements(&self, receipt: &Receipt, item: impl Fn(Uuid) -> Option<Uuid>) -> (Vec<Option<Uuid>>, bool) {
        let mut moves = receipt.movements.iter().copied().peekable();
        let mut lines = Vec::new();
        for r in &receipt.lines {
            let wanted = self.input.lines[r.line].item_id;
            lines.push(moves.next_if(|id| item(*id).is_some_and(|i| Some(i) == wanted)));
        }
        (lines, moves.next().is_none())
    }

    /// The bills that count (`PoBill::out`), oldest first.
    fn live_bills(&self) -> impl Iterator<Item = &PoBill> {
        self.bills.iter().filter(|b| !b.out)
    }

    /// The order as its letter to the supplier states it: only while it says the same is it the order that was sent.
    fn terms(&self) -> Value {
        let mut input = self.input.clone();
        input.custom_fields.clear();
        for l in &mut input.lines {
            (l.received, l.billed) = (Decimal::ZERO, Decimal::ZERO);
        }
        json!(input)
    }

    /// What the next bill covers when it names no lines: what arrived and is not billed yet; when nothing arrived at
    /// all, what was ordered and is not billed yet.
    fn billable(&self) -> Vec<BilledLine> {
        let lines = &self.input.lines;
        let any_received = lines.iter().any(|l| l.received > Decimal::ZERO);
        lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let q = (if any_received { l.received } else { l.quantity } - l.billed).max(Decimal::ZERO);
                BilledLine { line: i, quantity: q, unit_price: l.unit_price, net: l.net(q), ..Default::default() }
            })
            .filter(|b| b.quantity > Decimal::ZERO)
            .collect()
    }
}

/// Which actions an order in `status` allows. Drafts are the only editable state; anything received
/// cannot be cancelled (bill it, or correct stock). A partly billed order takes more goods and bills until it is
/// billed in full or closed (nothing more is expected).
pub fn allowed(status: &str, action: &str) -> bool {
    matches!(
        (status, action),
        ("draft", "edit" | "delete" | "send" | "cancel")
            | ("sent", "send" | "receive" | "bill" | "cancel")
            | ("partially_received", "send" | "receive" | "bill")
            | ("received", "bill")
            | ("partially_billed", "receive" | "bill" | "close")
            | ("cancelled", "delete")
    )
}

fn not_allowed(status: &str) -> AppError {
    AppError::conflict("status", format!("Not possible for a purchase order that is {status}"))
}

pub struct Po {
    pub id: Uuid,
    pub number: String,
    pub status: String,
    pub expense_id: Option<Uuid>,
    pub doc: PoDoc,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl Po {
    /// Whether purchase `id` bills this order, or did before it left it.
    fn names(&self, id: Uuid) -> bool {
        self.doc.bills.iter().any(|b| b.expense_id == id) || self.doc.bills.is_empty() && self.expense_id == Some(id)
    }

    /// The quantities billed, the last bill and the status as the bills on the order make them.
    fn recount(&mut self) {
        let mut billed = vec![Decimal::ZERO; self.doc.input.lines.len()];
        for b in self.doc.live_bills().flat_map(|b| &b.lines) {
            if let Some(q) = billed.get_mut(b.line) {
                *q += b.quantity;
            }
        }
        for (l, q) in self.doc.input.lines.iter_mut().zip(billed) {
            l.billed = q;
        }
        self.expense_id = self.doc.live_bills().last().map(|b| b.expense_id);
        self.status = self.doc.progress().into();
    }

    pub fn can_receive(&self) -> bool {
        // Closing a short delivery also sets "billed", but leaves lines partly billed.
        (allowed(&self.status, "receive") || (self.status == "billed" && self.doc.progress() == "billed"))
            && self.doc.closed_at.is_none()
            && self.doc.input.lines.iter().any(|l| l.received < l.quantity)
    }

    pub fn summary(&self) -> Value {
        let t = self.doc.totals();
        json!({
            "id": self.id, "number": self.number, "status": self.status, "expense_id": self.expense_id,
            "supplier_name": self.doc.input.supplier.name, "supplier_trn": self.doc.input.supplier.trn,
            "issue_date": self.doc.input.issue_date, "expected_date": self.doc.input.expected_date,
            "currency": self.doc.input.currency, "total": t.total, "total_aed": t.total_aed,
            "supplier_ack": self.doc.supplier_ack.as_ref().map(|a| &a.decision),
            "created_at": rfc3339(self.created_at),
        })
    }

    fn to_json(&self) -> Value {
        let mut out = serde_json::to_value(&self.doc).expect("purchase order serialises");
        let o = out.as_object_mut().expect("object");
        o.insert("id".into(), json!(self.id));
        o.insert("number".into(), json!(self.number));
        o.insert("status".into(), json!(self.status));
        o.insert("expense_id".into(), json!(self.expense_id));
        o.insert("can_receive".into(), json!(self.can_receive()));
        o.insert("totals".into(), json!(self.doc.totals()));
        o.insert("created_at".into(), json!(rfc3339(self.created_at)));
        o.insert("updated_at".into(), json!(rfc3339(self.updated_at)));
        out
    }
}

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Po> {
    let id: Uuid = r.get("id");
    let status: String = r.get("status");
    let mut doc: PoDoc = open_doc(&ctx.dek, "purchase_orders", id, r.get::<Vec<u8>, _>("data").as_slice())?;
    // An order billed once, before several bills: its one bill covered what arrived, or all of it.
    if status == "billed" && doc.bills.is_empty() {
        for b in doc.billable() {
            doc.input.lines[b.line].billed = b.quantity;
        }
    }
    Ok(Po {
        id,
        number: r.get("number"),
        status,
        expense_id: r.get("expense_id"),
        doc,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Po>> {
    let rows = sqlx::query(
        "SELECT id, number, status, expense_id, data, created_at, updated_at FROM purchase_orders WHERE company_id = $1 ORDER BY created_at DESC LIMIT 1000"
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

/// Every order `keep` takes, whatever its age, newest first; read one by one, so a long history is never held at once.
pub async fn load_where(st: &AppState, ctx: &CompanyCtx, keep: impl Fn(&Po) -> bool) -> AppResult<Vec<Po>> {
    use futures_util::TryStreamExt;
    let mut rows = sqlx::query(
        "SELECT id, number, status, expense_id, data, created_at, updated_at FROM purchase_orders \
         WHERE company_id = $1 ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .fetch(&st.db);
    let mut out = Vec::new();
    while let Some(row) = rows.try_next().await? {
        out.extend(Some(decode(ctx, &row)?).filter(&keep));
    }
    Ok(out)
}

pub async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Po> {
    let r = sqlx::query("SELECT id, number, status, expense_id, data, created_at, updated_at FROM purchase_orders WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

pub(crate) async fn save(st: &AppState, ctx: &CompanyCtx, po: &mut Po) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, ctx, po).await?;
    tx.commit().await?;
    Ok(())
}

/// Writes the order if nobody wrote it since it was loaded (`409 purchase_order_changed`): two receipts or
/// bills of one order at once never both land.
async fn save_in(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, po: &mut Po) -> AppResult<()> {
    po.updated_at = sqlx::query_scalar(
        "UPDATE purchase_orders SET status = $3, expense_id = $4, data = $5, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $6 RETURNING updated_at",
    )
    .bind(po.id)
    .bind(ctx.id)
    .bind(&po.status)
    .bind(po.expense_id)
    .bind(seal_doc(&ctx.dek, "purchase_orders", po.id, &po.doc))
    .bind(po.updated_at)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| {
        AppError::conflict("purchase_order_changed", "This purchase order was changed meanwhile; reload it")
    })?;
    Ok(())
}

pub async fn checked(st: &AppState, ctx: &CompanyCtx, mut input: PoInput) -> AppResult<PoInput> {
    input.normalize();
    input.validate(&items::load_items(st, ctx).await?)?;
    if input.location_id.is_some() {
        crate::inventory::location_for(st, ctx, input.location_id).await?;
    }
    Ok(input)
}

/// Links the order to the profile it belongs to: the one chosen (which must fit, `422 supplier_id: invalid`), else the
/// only one there can be (`suppliers::order_profiles`). An edit that keeps the supplier of `old` keeps its link.
async fn link_supplier(st: &AppState, ctx: &CompanyCtx, input: &mut PoInput, old: Option<&PoInput>) -> AppResult<()> {
    if let Some(old) = old.filter(|o| o.supplier_id.is_some()) {
        let kept =
            old.supplier.trn == input.supplier.trn && v::fold(&old.supplier.name) == v::fold(&input.supplier.name);
        if input.supplier_id.is_none_or(|id| Some(id) == old.supplier_id) {
            input.supplier_id = old.supplier_id.filter(|_| kept);
            if kept {
                return Ok(());
            }
        }
    }
    let all = crate::suppliers::load_all(st, ctx).await?;
    let fits = crate::suppliers::order_profiles(&all, &input.supplier);
    input.supplier_id = match (input.supplier_id, fits.as_slice()) {
        (Some(id), fits) if fits.iter().any(|p| p.id == id) => Some(id),
        (Some(_), _) => return Err(AppError::field("supplier_id", "invalid")),
        (None, [one]) => Some(one.id),
        (None, _) => None,
    };
    Ok(())
}

#[derive(Deserialize)]
struct SupplierPick {
    supplier_id: Uuid,
}

/// Says which of the suppliers that fit an order it belongs to, whatever its status: only that one's portal shows it.
async fn pick_supplier(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<SupplierPick>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    v::check_seen(seen, po.updated_at)?;
    let all = crate::suppliers::load_all(&st, &ctx).await?;
    if !crate::suppliers::order_profiles(&all, &po.doc.input.supplier).iter().any(|p| p.id == req.supplier_id) {
        return Err(AppError::field("supplier_id", "invalid"));
    }
    let before = po.doc.input.supplier_id.replace(req.supplier_id);
    let version = po.updated_at;
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, &ctx, &mut po).await?;
    // What was approved names this supplier by the same name or TRN: it stays approved.
    crate::approvals::carry(&mut tx, &ctx, "purchase_order", id, version, po.updated_at).await?;
    // Read under the order's lock, which an answer takes too: accepted by one supplier is not accepted by another.
    let answered: Option<Uuid> = sqlx::query_scalar(
        "SELECT p.supplier_id FROM supplier_portal_answers a JOIN supplier_portals p ON p.id = a.portal_id \
         WHERE a.po_id = $1 AND a.company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    if (po.doc.supplier_ack.is_some() || answered.is_some()) && ![before, answered].contains(&Some(req.supplier_id)) {
        return Err(AppError::conflict(
            "order_answered",
            "The supplier has answered this order: it stays with that supplier. Make a new order for the other one",
        ));
    }
    let details = json!({ "purchase_order_id": id, "from": before, "to": req.supplier_id });
    ctx.audit_tx(&mut tx, "purchase_order.supplier_chosen", details).await?;
    tx.commit().await?;
    for supplier in before.into_iter().chain([req.supplier_id]) {
        crate::supplier_portal::touch(&st, &ctx, supplier).await;
    }
    Ok(Json(with_holds(&st, &ctx, &po).await?))
}

pub async fn create_po(st: &AppState, ctx: &CompanyCtx, input: PoInput) -> AppResult<Po> {
    ctx.require(Role::Accountant)?;
    let mut input = checked(st, ctx, input).await?;
    link_supplier(st, ctx, &mut input, None).await?;
    let id = Uuid::now_v7();
    let doc = PoDoc { input, created_by: Some(ctx.auth.name.clone()), ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    let seq: i64 = sqlx::query_scalar("UPDATE companies SET po_seq = po_seq + 1 WHERE id = $1 RETURNING po_seq")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    let number = format!("PO-{seq:05}");
    let r = sqlx::query(
        "INSERT INTO purchase_orders (id, company_id, number, status, data) VALUES ($1, $2, $3, 'draft', $4) \
         RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&number)
    .bind(seal_doc(&ctx.dek, "purchase_orders", id, &doc))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "purchase_order.created", json!({ "purchase_order_id": id, "number": number })).await;
    crate::rules::emit(st, ctx.id, "purchase_order", id, "created", &[], &[]).await;
    Ok(Po {
        id,
        number,
        status: "draft".into(),
        expense_id: None,
        doc,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

// ---------------------------------------------------------------------------
// Purchase orders: handlers
// ---------------------------------------------------------------------------

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    crate::supplier_portal::apply_answers(&st, &ctx).await?; // suppliers' answers from their portal
    Ok(Json(load_all(&st, &ctx).await?.iter().map(Po::summary).collect()))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(mut input): Input<PoInput>) -> AppResult<Response> {
    crate::custom_fields::check(&st, &ctx, "purchase_order", None, &mut input.custom_fields).await?;
    let po = create_po(&st, &ctx, input).await?;
    Ok((StatusCode::CREATED, Json(po.to_json())).into_response())
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    crate::supplier_portal::apply_answers(&st, &ctx).await?;
    let po = load(&st, &ctx, id).await?;
    let mut out = with_holds(&st, &ctx, &po).await?;
    out["approval"] = crate::approvals::state_of(&st, &ctx, "purchase_order", id).await?;
    Ok(Json(out))
}

async fn download_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let po = load(&st, &ctx, id).await?;
    crate::sales::pdf_response(pdf_doc(&po, ctx.profile(&st.db).await?)).await
}

/// The order laid out like our other documents: we issue it, the supplier is the addressee.
fn pdf_doc(po: &Po, us: crate::company::CompanyProfile) -> crate::pdf::Doc {
    let i = &po.doc.input;
    let lines: Vec<invoices::Line> = i
        .lines
        .iter()
        .map(|l| invoices::Line {
            description: l.description.clone(),
            quantity: l.quantity,
            unit_code: l.unit_code.clone(),
            unit_price: l.unit_price,
            tax_category: i.supplier_category(l).into(),
            ..Default::default()
        })
        .collect();
    let s = &i.supplier;
    let supplier = crate::customers::CustomerData {
        kind: "business".into(),
        name: s.name.clone(),
        trn: s.trn.clone(),
        email: s.email.clone(),
        address: crate::company::Address {
            street: s.address.clone().unwrap_or_default(),
            country: s.country.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    crate::pdf::Doc {
        kind: "purchase_order".into(),
        draft: po.status == "draft",
        number: po.number.clone(),
        type_code: None,
        totals: calc::compute(&lines, &[], i.fx()),
        input: invoices::InvoiceInput {
            issue_date: i.issue_date.clone(),
            due_date: i.expected_date.clone(),
            currency: i.currency.clone(),
            exchange_rate: i.exchange_rate,
            notes: i.notes.clone(),
            lines,
            ..Default::default()
        },
        seller: us,
        buyer: Some(crate::customers::Customer {
            id: Uuid::nil(),
            data: supplier,
            created_at: String::new(),
            updated_at: String::new(),
        }),
        pay_url: None,
        uuid: None,
        simplified: false,
        principal: None,
        fields: Vec::new(),
        proforma: false,
    }
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(input, seen): Edit<PoInput>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    v::check_seen(seen, po.updated_at)?;
    if !allowed(&po.status, "edit") {
        return Err(not_allowed(&po.status));
    }
    let mut input = checked(&st, &ctx, input).await?;
    link_supplier(&st, &ctx, &mut input, Some(&po.doc.input)).await?;
    po.doc.input = input;
    let changed =
        crate::custom_fields::check(&st, &ctx, "purchase_order", Some(id), &mut po.doc.input.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, &ctx, "purchase_orders", id, &po.doc).await?;
    save_in(&mut tx, &ctx, &mut po).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "purchase_order.updated", json!({ "purchase_order_id": id })).await;
    crate::rules::emit(&st, ctx.id, "purchase_order", id, "updated", &changed, &[]).await;
    Ok(Json(po.to_json()))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let po = load(&st, &ctx, id).await?;
    if !allowed(&po.status, "delete") {
        return Err(not_allowed(&po.status));
    }
    if !po.doc.bills.is_empty() {
        // A bill taken off it can still be edited or restored, and its hold is decided here.
        return Err(AppError::conflict("has_bills", "Bills were recorded against this order: it stays, cancelled"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let gone = sqlx::query("DELETE FROM purchase_orders WHERE id = $1 AND company_id = $2 AND updated_at = $3")
        .bind(id)
        .bind(ctx.id)
        .bind(v::version(&shown.updated_at)?.unwrap_or(po.updated_at))
        .execute(&mut *tx)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(AppError::conflict(
            "purchase_order_changed",
            "This purchase order was changed meanwhile; reload it",
        ));
    }
    tx.commit().await?;
    ctx.audit(&st.db, "purchase_order.deleted", json!({ "purchase_order_id": id, "number": po.number })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(shown): v::InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    v::check_seen(v::version(&shown.updated_at)?, po.updated_at)?;
    if !allowed(&po.status, "cancel") {
        return Err(not_allowed(&po.status));
    }
    po.status = "cancelled".into();
    save(&st, &ctx, &mut po).await?;
    ctx.audit(&st.db, "purchase_order.cancelled", json!({ "purchase_order_id": id })).await;
    Ok(Json(po.to_json()))
}

/// The order with its approval (`202`) when the company's rules make it wait before it goes out.
async fn waiting(st: &AppState, ctx: &CompanyCtx, po: &Po) -> AppResult<Response> {
    let mut out = po.to_json();
    out["approval"] = crate::approvals::state_of(st, ctx, "purchase_order", po.id).await?;
    Ok((StatusCode::ACCEPTED, Json(out)).into_response())
}

/// For orders sent outside the app (phone, WhatsApp, the supplier's portal).
async fn mark_sent(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(shown): v::InputOr<v::Shown>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    v::check_seen(v::version(&shown.updated_at)?, po.updated_at)?;
    if po.status != "draft" {
        return Err(not_allowed(&po.status));
    }
    if crate::approvals::gate_po(&st, &ctx, &po).await? {
        return waiting(&st, &ctx, &po).await;
    }
    po.status = "sent".into();
    po.doc.sent_at.get_or_insert_with(now);
    save(&st, &ctx, &mut po).await?;
    ctx.audit(&st.db, "purchase_order.marked_sent", json!({ "purchase_order_id": id })).await;
    crate::supplier_portal::touch_order(&st, &ctx, &po.doc.input).await; // to acknowledge in its portal
    crate::rules::emit(&st, ctx.id, "purchase_order", id, "sent", &[], &[]).await;
    Ok(Json(po.to_json()).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SendIn {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub message: Option<String>,
    /// `updated_at` of the order the page showed.
    pub updated_at: Option<String>,
}

/// Plain-text order in English and Arabic.
fn compose(company: &str, po: &Po, message: Option<&str>) -> (String, String) {
    let d = &po.doc.input;
    let t = po.doc.totals();
    let cur = &d.currency;
    let lines: Vec<String> = d
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            format!(
                "{}. {} — {} {} × {cur} {} = {cur} {}",
                i + 1,
                l.description,
                l.quantity.normalize(),
                l.unit_code,
                crate::sales::unit_price(l.unit_price),
                grouped(l.net(l.quantity))
            )
        })
        .collect();
    let expected = d.expected_date.as_deref().map(|x| format!("Expected delivery: {x}\n")).unwrap_or_default();
    let expected_ar = d.expected_date.as_deref().map(|x| format!("موعد التسليم المتوقع: {x}\n")).unwrap_or_default();
    let notes = d.notes.as_deref().map(|n| format!("\n{n}\n")).unwrap_or_default();
    let note = message.map(|m| format!("{m}\n\n")).unwrap_or_default();
    let subject = format!("Purchase order {} from {company} / أمر شراء", po.number);
    let body = format!(
        "{note}Purchase order {num} from {company}\nDate: {date}\n{expected}\n{lines}\n\n\
         Total excl. VAT: {cur} {net}\nVAT: {cur} {vat}\nTotal: {cur} {total}\n{notes}\n\
         Please confirm the order and the delivery date by replying to this email, and quote {num} on your invoice.\n\n\
         أمر شراء رقم {num} من {company}\nالتاريخ: {date}\n{expected_ar}\
         الإجمالي شامل الضريبة: {cur} {total}\n\
         يرجى تأكيد الطلب وموعد التسليم بالرد على هذه الرسالة، وذكر الرقم {num} في فاتورتكم.{footer}",
        num = po.number,
        date = d.issue_date,
        lines = lines.join("\n"),
        net = grouped(t.net),
        vat = grouped(t.vat),
        total = grouped(t.total),
        footer = mail::FOOTER,
    );
    (subject, body)
}

/// Emails the order. `Ok((order, false))` when it waits for approval instead (`approvals::gate_po`): nothing is sent.
pub async fn send_po(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: SendIn) -> AppResult<(Po, bool)> {
    ctx.require(Role::Accountant)?;
    let po = load(st, ctx, id).await?;
    v::check_seen(v::version(&req.updated_at)?, po.updated_at)?;
    if !allowed(&po.status, "send") {
        return Err(not_allowed(&po.status));
    }
    let mut e = Errors::default();
    for (i, a) in req.to.iter().enumerate() {
        if !v::is_email(a) {
            e.add(format!("to.{i}"), "invalid_email");
        }
    }
    for (i, a) in req.cc.iter().enumerate() {
        if !v::is_email(a) {
            e.add(format!("cc.{i}"), "invalid_email");
        }
    }
    if req.to.len() + req.cc.len() > 10 {
        e.add("to", "too_many");
    }
    e.opt_text("message", &req.message, 2000);
    e.finish()?;
    let to = if req.to.is_empty() { po.doc.input.supplier.email.clone().into_iter().collect() } else { req.to };
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    if crate::approvals::gate_po(st, ctx, &po).await? {
        return Ok((po, false));
    }
    let mailer = crate::smtp::mailer(st, ctx)
        .await?
        .ok_or_else(|| AppError::conflict("email_disabled", "No SMTP server is configured for this company"))?;
    st.guard.hit(&format!("supplier-email:{}", ctx.id), 200, 3600).await?;
    let profile = ctx.profile(&st.db).await?;
    let (subject, body) = compose(profile.display_name(), &po, req.message.as_deref());
    let terms = po.doc.terms();
    let doc = pdf_doc(&po, profile.clone());
    let attachments = vec![(doc.filename(), "application/pdf".to_string(), crate::sales::render_pdf(doc).await?)];
    let out = Outgoing {
        to: to.clone(),
        cc: req.cc.clone(),
        reply_to: profile.email.clone().or_else(|| Some(ctx.auth.email.clone())),
        from_name: Some(profile.display_name().to_string()),
        subject,
        body,
        attachments,
    };
    let sent = mailer.send_full(&out).await;
    ctx.audit(
        &st.db,
        "purchase_order.email",
        json!({ "purchase_order_id": id, "ok": sent.is_ok(), "recipients": to.len() + req.cc.len() }),
    )
    .await;
    if let Err(err) = sent {
        tracing::warn!("purchase order email {id} failed: {err}");
        return Err(crate::mail::not_sent(&err));
    }
    // The email took a while: what it changes goes onto the order as it is now (a receipt may have landed).
    let mut po = load(st, ctx, id).await?;
    if po.doc.terms() != terms {
        return Err(crate::sales::edited_while_sending());
    }
    if po.status == "draft" {
        po.status = "sent".into();
    }
    po.doc.sent_at = Some(now());
    po.doc.sent_to = to;
    save(st, ctx, &mut po).await?;
    let data = json!({ "object": "purchase_order", "id": po.id, "number": po.number, "status": po.status });
    crate::webhooks::emit(st, ctx.id, "purchase_order.sent", data).await;
    crate::supplier_portal::touch_order(st, ctx, &po.doc.input).await;
    Ok((po, true))
}

async fn email(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendIn>,
) -> AppResult<Response> {
    match send_po(&st, &ctx, id, req).await? {
        (po, true) => Ok(Json(po.to_json()).into_response()),
        (po, false) => waiting(&st, &ctx, &po).await,
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ReceiveIn {
    pub date: Option<String>,
    /// Explicitly receive everything outstanding instead of naming individual quantities.
    pub receive_all: bool,
    pub lines: Vec<ReceivedLine>,
    /// Where the goods go (default: the order's location, else the receiver's default location).
    pub location_id: Option<Uuid>,
    /// `updated_at` of the order the page showed.
    pub updated_at: Option<String>,
}

/// Books goods in: tracked catalogue items get a stock receipt at the order price, in AED at the rate of that day.
pub async fn receive_po(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: ReceiveIn) -> AppResult<Po> {
    ctx.require(Role::Accountant)?;
    let mut po = load(st, ctx, id).await?;
    v::check_seen(v::version(&req.updated_at)?, po.updated_at)?;
    if !po.can_receive() {
        return Err(not_allowed(&po.status));
    }
    let date = req.date.filter(|d| !d.is_empty()).unwrap_or_else(|| invoices::today().to_string());
    let mut e = Errors::default();
    if v::parse_date(&date).is_none() {
        e.add("date", "invalid_date");
    }
    if req.receive_all && !req.lines.is_empty() {
        return Err(AppError::field("lines", "invalid"));
    }
    let wanted: Vec<ReceivedLine> = if req.receive_all {
        po.doc
            .input
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.received < l.quantity)
            .map(|(i, l)| ReceivedLine { line: i, quantity: l.quantity - l.received, ..Default::default() })
            .collect()
    } else {
        req.lines.into_iter().filter(|r| !r.quantity.is_zero()).collect()
    };
    if wanted.is_empty() {
        e.add("lines", "required");
    }
    let mut seen = std::collections::HashSet::new();
    for (i, r) in wanted.iter().enumerate() {
        match po.doc.input.lines.get(r.line) {
            None => e.add(format!("lines.{i}.line"), "invalid"),
            Some(_) if !seen.insert(r.line) => e.add(format!("lines.{i}.line"), "invalid"),
            // What is left, not what it would come to: a quantity beyond the limit must not overflow the check.
            Some(l) if r.quantity < Decimal::ZERO || r.quantity > l.quantity - l.received => {
                e.add(format!("lines.{i}.quantity"), "out_of_range")
            }
            Some(_) => e.decimal(&format!("lines.{i}.quantity"), r.quantity, Decimal::ZERO, Decimal::from(MAX), 4),
        }
    }
    e.finish()?;
    let location = crate::inventory::location_for(st, ctx, req.location_id.or(po.doc.input.location_id)).await?;
    // The goods cost what the price is worth on the day they come in (IAS 21.21-22): the Central Bank's rate, as on the
    // bill; the order's on its own day, and when none was published or could be read.
    let d = &po.doc.input;
    let mut rate = d.exchange_rate.filter(|_| date == d.issue_date);
    crate::fx::vat_rate(st, ctx, &d.currency, &date, &mut rate).await?;
    let fx = rate.unwrap_or_else(|| d.fx());
    let foreign = d.currency != "AED";
    let catalogue = items::load_items(st, ctx).await?;
    // Importing excise goods is a taxable event of the importer (Excise Decree-Law 7/2017 Arts. 2, 4 and 10): goods
    // from abroad say who paid their excise.
    let profile = crate::excise::load_profile(st, ctx).await?;
    let importer = po.doc.input.supplier.country != "AE" && v::parse_date(&date).is_some_and(|d| profile.active_on(d));
    let mut e = Errors::default();
    for (i, r) in wanted.iter().enumerate() {
        let item = po.doc.input.lines[r.line].item_id.and_then(|id| catalogue.iter().find(|i| i.id == id));
        let goods = item.is_some_and(|i| i.data.track_stock && i.data.excise.is_some());
        match r.excise.as_deref() {
            None if goods && importer => e.add(format!("lines.{i}.excise"), "required"),
            Some(x) if !goods || !["import", "duty_paid"].contains(&x) => e.add(format!("lines.{i}.excise"), "invalid"),
            _ => {}
        }
    }
    e.finish()?;
    let mut checked = Vec::new();
    for (i, r) in wanted.iter().enumerate() {
        let line = &po.doc.input.lines[r.line];
        let Some(item) = line.item_id.and_then(|iid| catalogue.iter().find(|i| i.id == iid)) else { continue };
        if !item.data.track_stock {
            continue;
        }
        let m = items::MovementData {
            kind: "receipt".into(),
            date: date.clone(),
            quantity: r.quantity,
            unit_cost: Some(line.stock_unit_cost(fx)),
            expense_id: None,
            reason: Some(po.number.clone()),
            location_id: Some(location),
            lots: r.lots.clone(),
            excise: r.excise.clone().filter(|x| x == "import"),
            permit_no: r.permit_no.clone(),
            supplier_excise_declaration: r.supplier_excise_declaration.clone(),
            ..Default::default()
        };
        let mut m = items::checked_movement(st, ctx, item, m).await.map_err(|e| match e {
            AppError::Validation(f) => {
                AppError::Validation(f.into_iter().map(|(k, code)| (format!("lines.{i}.{k}"), code)).collect())
            }
            e => e,
        })?;
        (m.exchange_rate, m.foreign) =
            (foreign.then_some(fx), foreign.then(|| line.net(line.received + r.quantity) - line.net(line.received)));
        checked.push((i, item, m));
    }
    // The stock and the order change together: a second receipt of the same units at once (or a retry
    // after a failure) finds the order changed and books nothing.
    let mut tx = ctx.begin(&st.db).await?;
    // Batches and serials arrive with the goods, all lines checked together (a serial on two lines is one
    // too many); errors name the received line (`lines.<i>.lots`).
    if let Some(day) = v::parse_date(&date) {
        let wants = checked
            .iter_mut()
            .map(|(i, item, m)| crate::lots::Want {
                item_id: item.id,
                quantity: m.quantity,
                lots: &mut m.lots,
                field: format!("lines.{i}.lots"),
            })
            .collect();
        crate::lots::resolve(st, ctx, &mut tx, location, day, wants, false).await?;
    }
    let mut movements = Vec::new();
    for (_, item, m) in &checked {
        movements.push(items::insert_movement(&mut tx, ctx, item.id, m).await?);
    }
    for r in &wanted {
        po.doc.input.lines[r.line].received += r.quantity;
    }
    po.doc.receipts.push(Receipt {
        date,
        lines: wanted,
        movements: movements.clone(),
        by: ctx.auth.name.clone(),
        at: now(),
        expense_id: None,
    });
    po.status = po.doc.progress().into();
    save_in(&mut tx, ctx, &mut po).await?;
    link_stock(&mut tx, ctx, &po, po.doc.receipts.len() - 1, None).await?;
    for (mid, (_, item, m)) in movements.iter().zip(&checked) {
        let details = json!({ "item_id": item.id, "movement_id": mid, "kind": m.kind });
        ctx.audit_tx(&mut tx, "stock.movement_recorded", details).await?;
    }
    ctx.audit_tx(&mut tx, "purchase_order.received", json!({ "purchase_order_id": id, "status": po.status })).await?;
    tx.commit().await?;
    Ok(po)
}

async fn receive(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ReceiveIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(receive_po(&st, &ctx, id, req).await?.to_json()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TakeBackLine {
    line: usize,
    quantity: Decimal,
    /// Which batches or serial numbers never came; needed when only some of several are taken back.
    lots: Vec<items::LotLine>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TakeBackIn {
    /// The receipt: its place on the order and when it was entered (`receipts[].at`).
    receipt: usize,
    at: String,
    /// Default: everything of it that is not billed.
    lines: Vec<TakeBackLine>,
    reason: String,
}

/// Takes a receipt of the order back, whole or in part, as far as no bill covers it: the units leave stock as if they
/// had never been entered (`items::store_taken_back`), and the order waits for them again.
async fn take_back_receipt(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    req: TakeBackIn,
    seen: Option<OffsetDateTime>,
) -> AppResult<Po> {
    ctx.require(Role::Accountant)?;
    let reason = items::taken_back_reason(&req.reason)?;
    // Always asked for: what a part of a receipt taken back leaves looks like the receipt, and could be taken back again.
    let seen = seen.ok_or_else(|| AppError::field("updated_at", "required"))?;
    let mut po = load(st, ctx, id).await?;
    v::check_seen(Some(seen), po.updated_at)?;
    let changed =
        || AppError::conflict("purchase_order_changed", "This purchase order was changed meanwhile; reload it");
    let receipt = po.doc.receipts.get(req.receipt).filter(|r| r.at == req.at).cloned().ok_or_else(changed)?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::lots::lock(&mut tx, ctx).await?;
    // The order before its movements, as billing it takes them; read again under the lock.
    let at: Option<OffsetDateTime> =
        sqlx::query_scalar("SELECT updated_at FROM purchase_orders WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?;
    if at != Some(po.updated_at) {
        return Err(changed());
    }
    let old = items::lock_movements(&mut tx, ctx, &receipt.movements).await?;
    let (moves, all) = po.doc.line_movements(&receipt, |m| old.iter().find(|o| o.id == m).map(|o| o.item_id));
    if !all {
        return Err(changed());
    }
    let catalogue = items::load_items(st, ctx).await?;
    let serial = |m: &items::StoredMovement| catalogue.iter().any(|i| i.id == m.item_id && i.data.tracking == "serial");
    let stored = |line: usize| moves[line].and_then(|m| old.iter().find(|o| o.id == m));
    // What no bill covers of each line of the receipt.
    let free = |i: usize| {
        let (r, l) = (&receipt.lines[i], &po.doc.input.lines[receipt.lines[i].line]);
        let linked: Decimal = stored(i).map(|m| m.data.shares().iter().map(|b| b.quantity).sum()).unwrap_or_default();
        (r.quantity - linked).min(l.received - l.billed).max(Decimal::ZERO)
    };
    let mut wanted = req.lines;
    if wanted.is_empty() {
        let all = receipt.lines.iter().enumerate().map(|(i, r)| (r.line, free(i)));
        wanted = all.map(|(line, quantity)| TakeBackLine { line, quantity, lots: Vec::new() }).collect();
    }
    wanted.retain(|w| !w.quantity.is_zero());
    if wanted.is_empty() {
        return Err(AppError::conflict(
            "receipt_billed",
            "A bill covers all of this receipt: reverse or delete that bill first",
        ));
    }
    let mut e = Errors::default();
    // The receipt's lines after it, and the movements as they are stored from now on.
    let (mut left, mut edits, mut seen) = (receipt.clone(), Vec::new(), BTreeSet::new());
    let mut gone = Vec::new();
    let back = items::TakenBack::now(st, ctx, reason.clone()).await?;
    for (k, w) in wanted.iter_mut().enumerate() {
        let at = receipt.lines.iter().position(|r| r.line == w.line).filter(|i| seen.insert(*i));
        let Some(i) = at else {
            e.add(format!("lines.{k}.line"), "invalid");
            continue;
        };
        if w.quantity < Decimal::ZERO || w.quantity > free(i) {
            e.add(format!("lines.{k}.quantity"), "out_of_range");
            continue;
        }
        let kept = receipt.lines[i].quantity - w.quantity;
        if let Some(m) = stored(i) {
            let units = match taken_lots(&m.data.lots, w, kept, serial(m)) {
                Ok(units) => units,
                Err(code) => {
                    e.add(format!("lines.{k}.lots"), code);
                    continue;
                }
            };
            left.lines[i].lots = items::LotLine::minus(&m.data.lots, &units);
            // Its share of the line's amount in the order's currency, as if only these had come in.
            let line = &po.doc.input.lines[w.line];
            let before: Decimal = po.doc.receipts[..req.receipt]
                .iter()
                .flat_map(|r| r.lines.iter().filter(|r| r.line == w.line))
                .map(|r| r.quantity)
                .sum();
            let foreign = m.data.foreign.map(|_| line.net(before + kept) - line.net(before));
            edits.extend(split_receipt(m, kept, units, foreign, &back));
        }
        left.lines[i].quantity = kept;
        gone.push(ReceivedLine { line: w.line, quantity: w.quantity, lots: w.lots.clone(), ..Default::default() });
    }
    e.finish()?;
    items::ensure_takeable(st, ctx, &old).await?;
    let touched: Vec<_> = old.iter().filter(|o| edits.iter().any(|x| x.id == o.id)).cloned().collect();
    items::store_taken_back(st, ctx, &mut tx, &touched, &mut edits).await?;
    left.movements.retain(|m| !edits.iter().any(|x| x.id == *m && x.data.taken_back.is_some()));
    left.lines.retain(|l| !l.quantity.is_zero());
    let progress = po.doc.progress();
    if po.status == "billed" && progress != "billed" {
        po.doc.closed_at.get_or_insert_with(now); // closed by an earlier version, which left no mark
    }
    for g in &gone {
        po.doc.input.lines[g.line].received -= g.quantity;
    }
    if left.lines.is_empty() {
        po.doc.receipts.remove(req.receipt);
    } else {
        po.doc.receipts[req.receipt] = left;
    }
    let by = ctx.auth.name.clone();
    po.doc.taken_back.push(ReceiptTakenBack { date: receipt.date, lines: gone, reason, by, at: now() });
    if po.doc.closed_at.is_none() {
        po.status = po.doc.progress().into();
    }
    save_in(&mut tx, ctx, &mut po).await?;
    let details = json!({ "purchase_order_id": id, "status": po.status });
    ctx.audit_tx(&mut tx, "purchase_order.receipt_taken_back", details).await?;
    tx.commit().await?;
    Ok(po)
}

/// The batches, serials and bins (of `lots`, a receipt's) of the units `w` takes back, `kept` staying: those named, or all.
/// Which of several batches never came nobody else can say.
fn taken_lots(
    lots: &[items::LotLine],
    w: &mut TakeBackLine,
    kept: Decimal,
    serial: bool,
) -> Result<Vec<items::LotLine>, &'static str> {
    items::LotLine::normalize(&mut w.lots);
    // A serial number is one whole unit.
    if serial && (!w.quantity.fract().is_zero() || w.lots.iter().any(|l| !l.quantity.fract().is_zero())) {
        return Err("invalid");
    }
    if w.lots.is_empty() {
        let named: BTreeSet<_> = lots.iter().filter_map(|l| l.lot.as_ref()).collect();
        if !kept.is_zero() && named.len() > 1 {
            return Err("required");
        }
        w.lots = items::LotLine::first(lots, w.quantity);
        return Ok(w.lots.clone());
    }
    if w.lots.iter().any(|l| l.quantity <= Decimal::ZERO) {
        return Err("invalid");
    }
    let (named, all) = (items::LotLine::total(&w.lots), items::LotLine::total(lots));
    if named != w.quantity || items::LotLine::total(&items::LotLine::minus(lots, &w.lots)) != all - named {
        return Err("mismatch");
    }
    Ok(w.lots.clone())
}

/// Receipt movement `m` once all but `kept` of its units are taken back, `lots` among them: itself, marked, when nothing
/// stays; else itself with what stays, `foreign` its amount in the order's currency, and a new one that holds the rest.
fn split_receipt(
    m: &items::StoredMovement,
    kept: Decimal,
    lots: Vec<items::LotLine>,
    foreign: Option<Decimal>,
    back: &items::TakenBack,
) -> Vec<items::StoredMovement> {
    let mut gone = m.clone();
    gone.data.taken_back = Some(back.clone());
    if kept.is_zero() {
        return vec![gone];
    }
    let mut stays = m.clone();
    stays.data.quantity = kept;
    stays.data.lots = items::LotLine::minus(&m.data.lots, &lots);
    stays.data.foreign = foreign;
    if foreign.is_some() {
        // Its bills' shares add up to what it is worth now.
        let (price, mut used, mut cost) = (stays.data.unit_worth().unwrap_or_default(), Decimal::ZERO, Decimal::ZERO);
        for b in &mut stays.data.receipt_bills {
            used += b.quantity;
            b.amount = round2(used * price) - cost;
            cost += b.amount;
        }
    }
    gone.id = Uuid::now_v7();
    gone.data.quantity = m.data.quantity - kept;
    gone.data.lots = lots;
    gone.data.foreign = m.data.foreign.zip(foreign).map(|(all, stays)| all - stays);
    gone.data.receipt_bills.clear();
    // The units that stay keep the supplier's proof.
    gone.data.supplier_excise_declaration = None;
    vec![stays, gone]
}

async fn take_back(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<TakeBackIn>,
) -> AppResult<Json<Value>> {
    let po = take_back_receipt(&st, &ctx, id, req, seen).await?;
    Ok(Json(with_holds(&st, &ctx, &po).await?))
}

/// What a bill charges for one order line.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct BillLineIn {
    pub line: usize,
    pub quantity: Decimal,
    /// The supplier's price per unit, excluding VAT (default: the order's).
    pub unit_price: Option<Decimal>,
    /// For an overseas supplier's taxable lines, a customs treatment or "not_declared" (box 3).
    pub customs: Option<String>,
    pub import_value: Option<Decimal>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct BillIn {
    pub date: Option<String>,
    pub supply_date: Option<String>,
    pub permit_no: Option<String>,
    /// Default for catalogue goods. Services stay in box 3.
    pub customs: Option<String>,
    /// The supplier's invoice number.
    pub document_number: Option<String>,
    pub category: Option<String>,
    /// Record it although a purchase with this supplier and number is already recorded (the duplicate check of
    /// manual entry, FTA checklist 2.17).
    pub allow_duplicate: bool,
    /// What this bill charges, per order line; empty: everything billable (`PoDoc::billable`).
    pub lines: Vec<BillLineIn>,
    /// `updated_at` of the order the page showed.
    pub updated_at: Option<String>,
}

/// The lines a bill request charges (those at 0 are not on it), checked against the order; field errors name the
/// request's own positions (`lines.N`).
fn bill_lines(po: &Po, req: &[BillLineIn]) -> AppResult<Vec<BilledLine>> {
    let wanted: Vec<(usize, &BillLineIn)> = req.iter().enumerate().filter(|(_, r)| !r.quantity.is_zero()).collect();
    if wanted.is_empty() {
        if !req.is_empty() {
            return Err(AppError::field("lines", "required"));
        }
        let all = po.doc.billable();
        if all.is_empty() {
            return Err(AppError::conflict(
                "nothing_to_bill",
                "Everything that arrived on this order is billed: receive more, name the lines, or close the order",
            ));
        }
        return Ok(all);
    }
    let (mut e, max) = (Errors::default(), Decimal::from(MAX));
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (i, r) in wanted {
        let f = |k: &str| format!("lines.{i}.{k}");
        match po.doc.input.lines.get(r.line) {
            Some(l) if seen.insert(r.line) => {
                let price = r.unit_price.unwrap_or(l.unit_price);
                if r.quantity < Decimal::ZERO {
                    e.add(f("quantity"), "out_of_range");
                }
                e.decimal(&f("quantity"), r.quantity, Decimal::ZERO, max, 4);
                e.decimal(&f("unit_price"), price, Decimal::ZERO, max, 4);
                out.push(BilledLine {
                    line: r.line,
                    quantity: r.quantity,
                    unit_price: price,
                    // Saturating: a quantity or price beyond the limit is refused above and must not overflow first.
                    net: round2(r.quantity.saturating_mul(price)),
                    ..Default::default()
                });
            }
            _ => e.add(f("line"), "invalid"),
        }
    }
    e.finish()?;
    Ok(out)
}

/// The purchase a bill of the order records: a line per billed order line with its own VAT treatment, so a bill
/// mixing categories reports each in its box. Each category's VAT is rounded on the category's total, shared over its
/// lines. FTA VAT Returns User Guide, boxes 3 and 6: goods declared to UAE Customs are imports. The
/// other reverse charges, including services, stay in box 3.
fn bill_data(
    po: &Po,
    catalogue: &[items::Item],
    date: String,
    bill: &[BilledLine],
    req: &BillIn,
) -> AppResult<ExpenseData> {
    let d = &po.doc.input;
    let foreign = d.supplier.country != "AE";
    let item = |l: &PoLine| l.item_id.and_then(|id| catalogue.iter().find(|i| i.id == id));
    let stock = |l: &PoLine| item(l).is_some_and(|i| i.data.track_stock);
    let billed: Vec<(&PoLine, &BilledLine)> = bill.iter().map(|b| (&d.lines[b.line], b)).collect();
    let valid = |c: &str| expenses::CUSTOMS.contains(&c) || c == "not_declared";
    if req.customs.as_deref().is_some_and(|c| !foreign || !valid(c)) {
        return Err(AppError::field("customs", "invalid"));
    }
    let mut lines = Vec::with_capacity(billed.len());
    for (l, b) in &billed {
        let chosen = req.lines.iter().enumerate().find(|(_, x)| x.line == b.line && !x.quantity.is_zero());
        let category = l.tax_category.as_str();
        let overseas = foreign && matches!(category, "S" | "AE");
        let goods = item(l).is_some_and(|i| i.data.item_type == "G" || i.data.track_stock);
        let mut customs =
            if overseas && goods { req.customs.as_deref().unwrap_or("reverse_charge") } else { "not_declared" };
        let mut import_value = None;
        if let Some((i, x)) = chosen {
            if let Some(c) = x.customs.as_deref() {
                if !overseas || !valid(c) {
                    return Err(AppError::field(format!("lines.{i}.customs"), "invalid"));
                }
                customs = c;
            }
            if let Some(v) = x.import_value {
                if matches!(customs, "not_declared" | "suspended")
                    || v < Decimal::ZERO
                    || v > Decimal::from(MAX)
                    || v.scale() > 2
                {
                    return Err(AppError::field(format!("lines.{i}.import_value"), "out_of_range"));
                }
                import_value = Some(v);
            }
        }
        let treatment = match (foreign, category) {
            (true, "S" | "AE") if customs != "not_declared" => "import_goods",
            (true, "S" | "AE") | (false, "AE") => "reverse_charge",
            (false, "S") => "standard",
            (_, "Z") => "zero",
            (_, "E") => "exempt",
            _ => "out_of_scope",
        };
        lines.push(PurchaseLine {
            description: if l.description.trim().is_empty() { po.number.clone() } else { l.description.clone() },
            category: if stock(l) { "cost_of_sales" } else { "other" }.into(),
            // Stock clears against the matching bill line, including its dimensions.
            account: item(l).filter(|_| !stock(l)).and_then(|i| i.data.purchase_account.clone()),
            dims: item(l).map(|i| i.data.dims.clone()).unwrap_or_default(),
            net_amount: b.net,
            treatment: treatment.into(),
            customs: if treatment == "import_goods" { customs } else { "reverse_charge" }.into(),
            import_value,
            ..Default::default()
        });
    }
    // Cumulative rounding preserves the category VAT even on a long list of low-price lines: rounding each line
    // independently can overdraw it before a small final line (Executive Regulation Art. 61). Self-assessed tax keeps
    // the exact 5% of a foreign net until it is converted to dirhams.
    for (t, c) in [
        ("standard", "reverse_charge"),
        ("reverse_charge", "reverse_charge"),
        ("import_goods", "reverse_charge"),
        ("import_goods", "paid_at_customs"),
    ] {
        let mut base = Decimal::ZERO;
        let mut vat = Decimal::ZERO;
        for l in lines.iter_mut().filter(|l| l.treatment == t && l.customs == c) {
            base += l.import_value.unwrap_or(l.net_amount);
            let total = if t != "standard" && c == "reverse_charge" {
                expenses::self_assessed_vat(base, &d.currency)
            } else {
                round2(base * Decimal::new(5, 2))
            };
            l.vat_amount = total - vat;
            vat = total;
        }
    }
    let descriptions: Vec<&str> = billed.iter().map(|(l, _)| l.description.as_str()).collect();
    Ok(ExpenseData {
        date,
        permit_no: req.permit_no.clone(),
        supply_date: req.supply_date.clone(),
        supplier_name: d.supplier.name.clone(),
        supplier_trn: d.supplier.trn.clone(),
        supplier_country: d.supplier.country.clone(),
        description: format!("{}: {}", po.number, descriptions.join("; ")).chars().take(500).collect(),
        currency: d.currency.clone(),
        lines,
        notes: Some(format!("From purchase order {}", po.number)),
        custom_fields: d.custom_fields.clone(),
        ..Default::default()
    })
}

pub async fn bill_po(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: BillIn) -> AppResult<(Po, StoredExpense)> {
    ctx.require(Role::Accountant)?;
    let mut po = load(st, ctx, id).await?;
    v::check_seen(v::version(&req.updated_at)?, po.updated_at)?;
    if !allowed(&po.status, "bill") {
        return Err(not_allowed(&po.status));
    }
    let lines = bill_lines(&po, &req.lines)?;
    let matching = settings(st, ctx).await?.matching;
    let catalogue = items::load_items(st, ctx).await?;
    let date = req.date.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| invoices::today().to_string());
    let mut data = bill_data(&po, &catalogue, date, &lines, &req)?;
    data.document_number = req.document_number.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if let Some(c) = req.category.filter(|c| !c.is_empty()) {
        data.category = c.clone();
        for l in &mut data.lines {
            l.category = c.clone();
        }
    }
    data.normalize();
    // The supplier bill has its own date of supply (VAT Law Art. 69).
    data.generated_rate(st, ctx, po.doc.input.exchange_rate).await?;
    data.due_date = Some(crate::suppliers::due_date(st, ctx, &data).await?);
    let day = data.validate()?;
    if !crate::filings::purchase_registration(st, ctx).await?(day) {
        data.recover_nothing();
    }
    // The duplicate check of manual entry (FTA checklist 2.17) in the transaction that claims the order: a second
    // click waits for the first and finds the quantities billed.
    let (expense, mut tx) = expenses::insert_tx(st, ctx, data, day, None, req.allow_duplicate).await?;
    let held = claim_bill(st, &mut tx, ctx, &mut po, &expense, lines, &[], &matching).await?;
    tx.commit().await?;
    expenses::inserted(st, ctx, &expense).await;
    billed(st, ctx, &po, &expense, held).await;
    Ok((po, expense))
}

/// Records on the order what `expense` bills of it (`bill`; `unordered`: the amounts of a supplier invoice's lines
/// that are on no order line), in the transaction that records the expense: an order billed meanwhile (`409
/// purchase_order_changed`) rolls the expense back, so no quantity is billed twice. Only this bill's share of each received
/// line is linked. A bill beyond the matching tolerances is held from payment batches until an admin
/// approves it (an approval request of kind `bill`): returns whether it is held.
#[allow(clippy::too_many_arguments)]
pub async fn claim_bill(
    st: &AppState,
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    po: &mut Po,
    expense: &StoredExpense,
    bill: Vec<BilledLine>,
    unordered: &[Decimal],
    matching: &Matching,
) -> AppResult<bool> {
    if !allowed(&po.status, "bill") {
        return Err(not_allowed(&po.status));
    }
    let found = variances(&po.doc.input.lines, &bill, matching, unordered);
    for b in &bill {
        po.doc.input.lines[b.line].billed += b.quantity;
    }
    po.doc.bills.push(PoBill {
        expense_id: expense.id,
        date: expense.data.date.clone(),
        document_number: expense.data.document_number.clone(),
        lines: bill,
        variances: found.clone(),
        by: ctx.auth.name.clone(),
        at: now(),
        ..Default::default()
    });
    po.status = po.doc.progress().into();
    po.expense_id = Some(expense.id);
    save_in(db, ctx, po).await?;
    link_stock(db, ctx, po, 0, Some(expense.id)).await?;
    // Also while it waits for approval: it could not be approved.
    let booked = StoredExpense { approval: None, ..expense.clone() };
    items::ensure_effects_open(st, ctx, &[], &items::bill_effects(db, ctx, &booked).await?).await?;
    let held = !found.is_empty();
    let details = json!({ "purchase_order_id": po.id, "expense_id": expense.id, "held": held });
    ctx.audit_tx(&mut *db, "purchase_order.billed", details).await?;
    if held {
        submit_bill(db, ctx, po, expense.id, &expense.data, found, Some(ctx.auth.user_id)).await?;
    }
    Ok(held)
}

async fn submit_bill(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    po: &Po,
    expense_id: Uuid,
    data: &ExpenseData,
    variances: Vec<Variance>,
    by: Option<Uuid>,
) -> AppResult<crate::approvals::Submitted> {
    let doc = crate::approvals::Submitted {
        label: format!("{} · {}", po.number, po.doc.input.supplier.name),
        amount_aed: data.totals().total_aed,
        version: crate::approvals::bill_version(data),
        parent: Some(po.id),
        variances,
        ..Default::default()
    };
    crate::approvals::submit_as(db, ctx, by, "bill", expense_id, &doc).await?;
    Ok(doc)
}

/// The order purchase `id` bills, or billed before it left it. Only its last bill has a plaintext link, so check the sealed
/// lists of every order that went out. Start with the known parent or last bill. Do not truncate to the most recent orders.
pub(crate) async fn order_for_bill(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    parent: Option<Uuid>,
) -> AppResult<Option<Po>> {
    use futures_util::TryStreamExt;
    let mut rows = sqlx::query(
        "SELECT id, number, status, expense_id, data, created_at, updated_at FROM purchase_orders \
         WHERE company_id = $1 AND ($3::uuid IS NULL OR id = $3) \
         AND status <> 'draft' \
         ORDER BY (expense_id = $2) DESC NULLS LAST, created_at DESC",
    )
    .bind(ctx.id)
    .bind(id)
    .bind(parent)
    .fetch(db);
    while let Some(row) = rows.try_next().await? {
        let po = decode(ctx, &row)?;
        if po.names(id) {
            return Ok(Some(po));
        }
    }
    Ok(None)
}

/// The corrected copy `copy` takes the place of the reversed bill `old`: the receipts it covers, its order's lines and
/// a hold by the order's matching, submitted again. Returns the hold.
pub(crate) async fn replace_bill(
    st: &AppState,
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    old: &StoredExpense,
    copy: &StoredExpense,
) -> AppResult<Option<crate::approvals::Submitted>> {
    // Who entered the copy never releases its hold, also when another member's approval of the copy brought it here.
    let held = rematch(st, &mut *db, ctx, old, &copy.data, copy.id, copy.submitted_by).await?;
    // An order billed once by an earlier version names its bill here only.
    sqlx::query("UPDATE purchase_orders SET expense_id = $3 WHERE company_id = $1 AND expense_id = $2")
        .bind(ctx.id)
        .bind(old.id)
        .bind(copy.id)
        .execute(db)
        .await?;
    Ok(held)
}

/// Where each line of a purchase (`before`) is after an edit or on its corrected copy (`after`), `None` when it is gone or
/// nothing tells which one it became: the same wording and net, else the same wording at another price, else the same net
/// in other words. The line in its own place comes first, one elsewhere counts when it is the only one that fits. A line
/// that took another one's wording is not told from that one moved.
pub(crate) fn kept_lines(before: &[ExpenseData], after: &[ExpenseData]) -> Vec<Option<usize>> {
    if before.len() == 1 && after.len() == 1 {
        return vec![Some(0)];
    }
    let mut to: Vec<Option<usize>> = vec![None; before.len()];
    for step in 0..3 {
        let fits = |old: &ExpenseData, new: &ExpenseData| match step {
            0 => old.description == new.description && old.net_amount == new.net_amount,
            1 => old.description == new.description,
            _ => old.net_amount == new.net_amount && before.iter().all(|b| b.description != new.description),
        };
        for (i, old) in before.iter().enumerate() {
            if to[i].is_none() && !to.contains(&Some(i)) && after.get(i).is_some_and(|new| fits(old, new)) {
                to[i] = Some(i);
            }
        }
        for (i, old) in before.iter().enumerate().filter(|(i, _)| to[*i].is_none()).collect::<Vec<_>>() {
            let open: Vec<usize> =
                (0..after.len()).filter(|j| !to.contains(&Some(*j)) && fits(old, &after[*j])).collect();
            let Some(&j) = open.first() else { continue };
            // Lines alike in everything are interchangeable.
            let only = open.len() == 1
                && before.iter().enumerate().filter(|(k, b)| to[*k].is_none() && fits(b, &after[j])).count() == 1
                && !before.get(j).is_some_and(|b| to[j].is_none() && b.net_amount == after[j].net_amount);
            if step == 0 || only {
                to[i] = Some(j);
            }
        }
    }
    to
}

/// Match the edited purchase while its row is locked. The original quantities still clear the same
/// receipts. Only this bill's money and its decision change, never quantities on later bills. `id` is the purchase
/// that bills the order from now on: `old` itself, or its corrected copy (`replace_bill`), entered by `by`.
pub(crate) async fn rematch(
    st: &AppState,
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    old: &StoredExpense,
    data: &ExpenseData,
    id: Uuid,
    by: Option<Uuid>,
) -> AppResult<Option<crate::approvals::Submitted>> {
    let copied = id != old.id;
    let (parts, before) = (data.parts(), old.data.parts());
    let kept = kept_lines(&before, &parts);
    if copied || kept.iter().enumerate().any(|(i, to)| *to != Some(i)) {
        // The purchase's row is locked by the caller and its order below: no new link can name the old bill.
        items::relink_bill(&mut *db, ctx, old.id, id, &kept).await?;
    }
    let latest = crate::approvals::latest_of(&mut *db, ctx, "bill", old.id).await?;
    let version = crate::approvals::bill_version(data);
    if !copied
        && crate::approvals::bill_version(&old.data) == version
        && latest.as_ref().is_none_or(|r| crate::approvals::matches_bill(r, old))
    {
        return Ok(None);
    }
    let parent = latest.as_ref().and_then(|r| r.doc.parent);
    // An order billed once by an earlier version says nothing of the bill's lines.
    let order = order_for_bill(db, ctx, old.id, parent).await?.filter(|po| !po.doc.bills.is_empty());
    let Some(mut po) = order else {
        return if latest.is_some() {
            Err(AppError::conflict("purchase_order_changed", "Reload the purchase order before editing this bill"))
        } else {
            Ok(None)
        };
    };
    expenses::lock_unbatched(db, ctx, &[old.id]).await?;
    let same_supplier =
        v::fold(&old.data.supplier_name) == v::fold(&data.supplier_name) && data.supplier_trn == old.data.supplier_trn;
    if data.currency != po.doc.input.currency
        || data.credit_note
        || (old.data.due_date.is_some() && data.due_date.is_none())
        || data.category == "supplier_advance"
        || (!same_supplier && !copied)
    {
        return Err(AppError::conflict(
            "linked_bill",
            "Keep the original supplier, currency and bill type for this purchase order",
        ));
    }

    let pos = po.doc.bills.iter().position(|b| b.expense_id == old.id).expect("bill on this order");
    let mut lines = po.doc.input.lines.clone();
    for line in &mut lines {
        line.billed = Decimal::ZERO;
    }
    for prev in po.doc.bills[..pos].iter().filter(|b| !b.out) {
        for b in &prev.lines {
            if let Some(l) = lines.get_mut(b.line) {
                l.billed += b.quantity;
            }
        }
    }
    let bill = &mut po.doc.bills[pos];
    bill.regrouped = !bill.mapped();
    let unordered = bill.follow(&kept, &before, &parts);
    let matching = settings(st, ctx).await?.matching;
    let found = variances(&lines, &bill.lines, &matching, &unordered);
    bill.variances.clone_from(&found);
    bill.document_number.clone_from(&data.document_number);
    bill.date.clone_from(&data.date);
    bill.expense_id = id;
    save_in(&mut *db, ctx, &mut po).await?;
    // A prior exception, including a dispute, cannot be released by the person editing the bill, nor another supplier
    // paid for the order's goods.
    if found.is_empty() && latest.is_none() && same_supplier {
        return Ok(None);
    }
    if copied {
        // Still undecided: the request goes on with the copy. A decision stays with the bill it was made on.
        sqlx::query(
            "UPDATE approval_requests SET record_id = $3 \
             WHERE company_id = $1 AND kind = 'bill' AND record_id = $2 AND status = 'pending'",
        )
        .bind(ctx.id)
        .bind(old.id)
        .bind(id)
        .execute(&mut *db)
        .await?;
    }
    Ok(Some(submit_bill(db, ctx, &po, id, data, found, by).await?))
}

/// Notify approvers after committing a bill held by its matching.
pub async fn billed(st: &AppState, ctx: &CompanyCtx, po: &Po, expense: &StoredExpense, held: bool) {
    if held {
        let label = format!("{} · {}", po.number, po.doc.input.supplier.name);
        crate::approvals::notify_submitted(st, ctx, "bill", &label, expense.data.totals().total_aed).await;
    }
}

/// Order quantities are consumed in recording order on each side. The same
/// intersection is found whether the delivery or the invoice arrived first.
/// Cumulative rounding assigns every fils of a receipt exactly once. `used`, `cost`: its units billed already, at AED.
fn receipt_shares(
    queue: &mut VecDeque<Billed>,
    (mut used, mut cost): (Decimal, Decimal),
    quantity: Decimal,
    unit_cost: Decimal,
) -> Vec<items::ReceiptBill> {
    let mut out = Vec::new();
    while used < quantity {
        let Some(b) = queue.front_mut() else { break };
        let take = b.left.min(quantity - used);
        used += take;
        b.left -= take;
        let through = round2(used * unit_cost);
        out.push(items::ReceiptBill {
            expense_id: b.expense,
            part: b.part,
            quantity: take,
            amount: through - cost,
            billed: b.of.map(|of| (of - b.left, of)),
            rate: None,
            foreign: None,
            legacy_cash: false,
        });
        cost = through;
        if b.left.is_zero() {
            queue.pop_front();
        }
    }
    out
}

/// Nothing of a receipt billed yet.
const NONE: (Decimal, Decimal) = (Decimal::ZERO, Decimal::ZERO);

/// Units of one order line on a bill that no receipt took yet.
#[derive(Clone)]
struct Billed {
    expense: Uuid,
    /// The purchase's line.
    part: usize,
    left: Decimal,
    /// All the units that line bills; `None` when it covers other goods too, or the bill no longer has the line, so it does
    /// not say what these cost.
    of: Option<Decimal>,
}

/// The bills of each line, in the same order for deliveries and remaining commitments.
fn bill_queues(po: &Po) -> Vec<VecDeque<Billed>> {
    let mut queues = vec![VecDeque::new(); po.doc.input.lines.len()];
    for b in po.doc.live_bills() {
        let parts: Vec<usize> = b.lines.iter().enumerate().map(|(i, l)| l.purchase_line.unwrap_or(i)).collect();
        for (line, part) in b.lines.iter().zip(&parts) {
            if line.quantity > Decimal::ZERO {
                let same = b.lines.iter().zip(&parts).filter(|(l, p)| *p == part && !l.regrouped).count();
                let alone = b.mapped() && !line.regrouped && same == 1;
                let of = alone.then_some(line.quantity);
                queues[line.line].push_back(Billed { expense: b.expense_id, part: *part, left: line.quantity, of });
            }
        }
    }
    if po.doc.bills.is_empty()
        && let Some(id) = po.expense_id
    {
        // Older orders with just one bill predate the per-line invoice list.
        for (i, l) in po.doc.input.lines.iter().enumerate() {
            if l.billed > Decimal::ZERO {
                queues[i].push_back(Billed { expense: id, part: 0, left: l.billed, of: None });
            }
        }
    }
    queues
}

/// Stock on billed orders. A manual receipt against the same purchase has no part in the delivery.
#[derive(Default)]
pub(crate) struct OrderStock {
    pub receipts: BTreeSet<Uuid>,
    pub pending: Vec<(items::ReceiptBill, Option<time::Date>)>,
}

impl OrderStock {
    pub fn add(&mut self, po: &Po, tracked: &BTreeSet<Uuid>) -> AppResult<()> {
        self.receipts.extend(po.doc.receipts.iter().flat_map(|r| &r.movements));
        let closed = v::version(&po.doc.closed_at)?.map(|t| t.to_offset(time::macros::offset!(+4)).date());
        if closed.is_none() && !po.can_receive() {
            return Ok(());
        }
        for (line, mut queue) in po.doc.input.lines.iter().zip(bill_queues(po)) {
            let expected = line.billed.min(line.quantity) - line.received;
            if expected > Decimal::ZERO && line.item_id.is_some_and(|id| tracked.contains(&id)) {
                receipt_shares(&mut queue, NONE, line.received, Decimal::ZERO);
                let cost = line.unit_price * po.doc.input.fx();
                let links = receipt_shares(&mut queue, NONE, expected, cost);
                self.pending.extend(links.into_iter().map(|b| (b, closed)));
            }
        }
        Ok(())
    }
}

pub(crate) async fn order_stock(st: &AppState, ctx: &CompanyCtx, items: &[items::Item]) -> AppResult<OrderStock> {
    let tracked = items.iter().filter(|i| i.data.track_stock).map(|i| i.id).collect();
    stock_for(&st.db, ctx, &tracked).await
}

pub(crate) async fn stock_for(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    tracked: &BTreeSet<Uuid>,
) -> AppResult<OrderStock> {
    let rows = sqlx::query(
        "SELECT id, number, status, expense_id, data, created_at, updated_at FROM purchase_orders
         WHERE company_id=$1 AND expense_id IS NOT NULL AND status IN ('partially_billed','billed')",
    )
    .bind(ctx.id)
    .fetch_all(db)
    .await?;
    let mut stock = OrderStock::default();
    for row in &rows {
        stock.add(&decode(ctx, row)?, tracked)?;
    }
    Ok(stock)
}

/// Undelivered units reserve their cost against other receipts and landed charges while the order is open.
pub(crate) async fn expected_stock(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<items::ReceiptBill>> {
    let stock = order_stock(st, ctx, &items::load_items(st, ctx).await?).await?;
    Ok(stock.pending.into_iter().filter(|x| x.1.is_none()).map(|x| x.0).collect())
}

/// Save new allocations inside the order transaction. A pending bill reserves
/// its units but clears no cost until it enters the books (items::postings).
/// What is linked already stays: the units still free on each side meet in recording order, on the receipts from
/// `first` on and with `bill`'s units only (`None`: every bill's). Bills taken off the order (`PoBill::out`) lose their
/// links.
async fn link_stock(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    po: &Po,
    first: usize,
    bill: Option<Uuid>,
) -> AppResult<()> {
    let mut queues = bill_queues(po);
    let receipts = &po.doc.receipts;
    let ids: Vec<_> = receipts.iter().flat_map(|r| r.movements.iter().copied()).collect();
    let out: BTreeSet<Uuid> = po.doc.bills.iter().filter(|b| b.out).map(|b| b.expense_id).collect();
    let nothing = || receipts[first..].iter().all(|r| r.movements.is_empty()) || queues.iter().all(VecDeque::is_empty);
    if ids.is_empty() || (out.is_empty() && nothing()) {
        return Ok(());
    }
    if bill.is_none() {
        // Move undelivered commitments to actual receipt links under the same
        // locks as manual receipts and landed charges, always in bill order.
        let bills: BTreeSet<_> = queues.iter().flatten().map(|b| b.expense).collect();
        for id in bills {
            crate::assembly::lock_purchase(db, id).await?;
        }
    }
    let rows = sqlx::query(
        "SELECT id, item_id, data FROM stock_movements WHERE company_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(&ids)
    .fetch_all(&mut *db)
    .await?;
    let mut stock = BTreeMap::new();
    for row in rows {
        let id: Uuid = row.get("id");
        let data: items::MovementData = open_doc(&ctx.dek, "stock_movements", id, &row.get::<Vec<u8>, _>("data"))?;
        stock.insert(id, (row.get::<Uuid, _>("item_id"), data));
    }
    let changed = || AppError::conflict("purchase_order_changed", "The stock receipt no longer matches this order");
    // Every received line with its movement: (receipt, order line, quantity, movement).
    let mut received = Vec::new();
    for (i, receipt) in receipts.iter().enumerate() {
        let (moves, all) = po.doc.line_movements(receipt, |id| stock.get(&id).map(|(item, _)| *item));
        if i >= first && !all {
            return Err(changed());
        }
        received.extend(receipt.lines.iter().zip(moves).map(|(r, movement)| (i, r.line, r.quantity, movement)));
    }
    let mut dropped = BTreeSet::new();
    for (i, line, quantity, movement) in &received {
        let Some((id, (_, m))) = movement.and_then(|id| Some((id, stock.get_mut(&id)?))) else { continue };
        if *i >= first && (m.quantity != *quantity || m.kind != "receipt") {
            return Err(changed());
        }
        let links = m.shares().len();
        m.receipt_bills.retain(|b| !out.contains(&b.expense_id));
        m.expense_id = m.expense_id.filter(|id| !out.contains(id));
        if links != m.shares().len() {
            dropped.insert(id);
        }
        for b in m.shares() {
            if let Some(q) = queues[*line].iter_mut().find(|q| q.expense == b.expense_id) {
                q.left = (q.left - b.quantity).max(Decimal::ZERO);
            }
        }
    }
    for queue in &mut queues {
        queue.retain(|q| q.left > Decimal::ZERO);
    }
    for (i, line, quantity, movement) in received {
        let Some((id, (_, m))) = movement.and_then(|id| Some((id, stock.get_mut(&id)?))) else {
            receipt_shares(&mut queues[line], NONE, quantity, Decimal::ZERO);
            continue;
        };
        let linked = m.shares().iter().fold(NONE, |(q, a), b| (q + b.quantity, a + b.amount));
        let shares = receipt_shares(&mut queues[line], linked, quantity, m.unit_worth().unwrap_or_default());
        let before = m.receipt_bills.len();
        for mut share in shares {
            share.rate = m.exchange_rate;
            if i >= first && bill.is_none_or(|id| id == share.expense_id) {
                m.receipt_bills.push(share);
            }
        }
        if before != m.receipt_bills.len() || dropped.contains(&id) {
            sqlx::query("UPDATE stock_movements SET data=$3 WHERE id=$1 AND company_id=$2")
                .bind(id)
                .bind(ctx.id)
                .bind(seal_doc(&ctx.dek, "stock_movements", id, &*m))
                .execute(&mut *db)
                .await?;
        }
    }
    Ok(())
}

/// What the order's bills in the books do to its receipts (`items::bill_effects`).
pub(crate) async fn effects(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
) -> AppResult<Vec<items::BillEffect>> {
    let mut bills = expenses::load_ids_in(&mut *db, ctx, ids).await?;
    expenses::date_advances(&mut *db, ctx, &mut bills).await?;
    let mut out = Vec::new();
    for bill in bills {
        out.extend(items::bill_effects(&mut *db, ctx, &bill).await?);
    }
    Ok(out)
}

/// Purchase `id` left the books for good (deleted, or reversed without a corrected copy) or was rejected: in the same
/// transaction its order gets the quantities back, and the goods it covered meet the order's other bills, else they are
/// owed again. They stay owed where another bill could only have them by changing a closed period.
pub(crate) async fn take_off(st: &AppState, db: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let Some(mut po) = order_for_bill(db, ctx, id, None).await? else { return Ok(()) };
    if po.doc.bills.is_empty() {
        // Billed once by an earlier version: written down as its one bill was read, so it can come back the same.
        let all = |(i, l): (usize, &PoLine)| BilledLine {
            line: i,
            purchase_line: Some(0),
            quantity: l.billed,
            unit_price: l.unit_price,
            net: l.net(l.billed),
            ..Default::default()
        };
        let lines = po.doc.input.lines.iter().enumerate().filter(|(_, l)| l.billed > Decimal::ZERO).map(all).collect();
        let bill = match expenses::load_locked(db, ctx, id, true).await {
            Ok(e) => PoBill { date: e.data.date, document_number: e.data.document_number, ..Default::default() },
            Err(AppError::Api { code: "not_found", .. }) => PoBill::default(), // purged from the trash
            Err(e) => return Err(e),
        };
        po.doc.bills.push(PoBill { expense_id: id, lines, regrouped: true, at: now(), ..bill });
    }
    if po.status == "billed" && po.doc.progress() != "billed" {
        po.doc.closed_at.get_or_insert_with(now); // closed by an earlier version, which left no mark
    }
    let Some(bill) = po.doc.bills.iter_mut().find(|b| b.expense_id == id && !b.out) else { return Ok(()) };
    bill.out = true;
    // The remaining bills still have their original quantities and receipt links in the transaction.
    let ids: Vec<_> = po.doc.live_bills().map(|b| b.expense_id).collect();
    let before = effects(&mut *db, ctx, &ids).await?;
    for r in po.doc.receipts.iter_mut().filter(|r| r.expense_id == Some(id)) {
        r.expense_id = None;
    }
    po.recount();
    save_in(&mut *db, ctx, &mut po).await?;
    // Past the last receipt nothing is linked anew, only the links of the bill that left go.
    link_stock(&mut *db, ctx, &po, po.doc.receipts.len(), None).await?;
    let mut again = sqlx::Connection::begin(&mut *db).await?;
    link_stock(&mut again, ctx, &po, 0, None).await?;
    let after = effects(&mut again, ctx, &ids).await?;
    match items::ensure_effects_open(st, ctx, &before, &after).await {
        Ok(()) => again.commit().await?,
        Err(AppError::Api { code: "period_locked", .. }) => {
            again.rollback().await?;
            // Even leaving the goods owed can change what another bill holds in transit.
            let unlinked = effects(&mut *db, ctx, &ids).await?;
            items::ensure_effects_open(st, ctx, &before, &unlinked).await?;
        }
        Err(e) => return Err(e),
    }
    ctx.audit_tx(db, "purchase_order.bill_removed", json!({ "purchase_order_id": po.id, "expense_id": id })).await
}

/// Purchase `e`, restored from the trash, approved after all or submitted again, bills its order's quantities again
/// (`take_off`): `409 order_billed` when the order's other bills leave no room for them. On a cancelled order it stands on its
/// own. The caller checks the periods it posts to.
pub(crate) async fn put_on(
    st: &AppState,
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    e: &StoredExpense,
) -> AppResult<()> {
    let Some(mut po) = order_for_bill(db, ctx, e.id, None).await?.filter(|po| po.status != "cancelled") else {
        return Ok(());
    };
    let Some(at) = po.doc.bills.iter().position(|b| b.expense_id == e.id && b.out) else { return Ok(()) };
    let mut bill = po.doc.bills.remove(at);
    let lines = &po.doc.input.lines;
    let taken = |b: &BilledLine| {
        lines.get(b.line).is_some_and(|l| l.billed > Decimal::ZERO && l.billed + b.quantity > l.quantity)
    };
    if bill.lines.iter().any(taken) {
        return Err(AppError::conflict(
            "order_billed",
            "Another bill of the purchase order covers these quantities: reverse or delete that one first",
        ));
    }
    let unordered: Vec<Decimal> = bill.variances.iter().filter(|v| v.kind == "unordered").map(|v| v.actual).collect();
    let found = variances(lines, &bill.lines, &settings(st, ctx).await?.matching, &unordered);
    // A difference it did not have before waits for a decision; one decided on keeps it.
    let held = !found.is_empty() && found != bill.variances;
    bill.variances.clone_from(&found);
    bill.out = false;
    po.doc.bills.push(bill); // what it covers comes after what the others took meanwhile
    po.recount();
    save_in(&mut *db, ctx, &mut po).await?;
    link_stock(&mut *db, ctx, &po, 0, Some(e.id)).await?;
    let details = json!({ "purchase_order_id": po.id, "expense_id": e.id, "held": held });
    ctx.audit_tx(&mut *db, "purchase_order.billed", details).await?;
    if held {
        submit_bill(db, ctx, &po, e.id, &e.data, found, e.submitted_by.or(Some(ctx.auth.user_id))).await?;
    }
    Ok(())
}

/// Orders whose bill was reversed, deleted or rejected before orders gave its quantities back (`take_off`), put right on
/// the company's next visit. Returns how many bills left their orders.
// shortcut: opens every billed order and its bills on each visit, like the other repairs; mark repaired companies when one
// has tens of thousands.
pub(crate) async fn free_orders(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let billed = load_where(st, ctx, |po| matches!(po.status.as_str(), "partially_billed" | "billed")).await?;
    let legacy = |po: &Po| po.expense_id.filter(|_| po.doc.bills.is_empty());
    let ids: Vec<Uuid> =
        billed.iter().flat_map(|po| po.doc.live_bills().map(|b| b.expense_id).chain(legacy(po))).collect();
    // One reversed with a corrected copy bills through it: the copy may stand off this order, never the goods twice.
    let stands = |(id, live, sealed): &(Uuid, bool, Vec<u8>)| -> AppResult<bool> {
        if !live {
            return Ok(false);
        }
        let reversal = open_doc::<ExpenseData>(&ctx.dek, "expenses", *id, sealed)?.reversal;
        Ok(reversal.is_none_or(|r| r.replaced_by.is_some()))
    };
    let query = "SELECT id, deleted_at IS NULL AND approval IS DISTINCT FROM 'rejected', data FROM expenses \
                 WHERE company_id = $1 AND id = ANY($2)";
    let rows: Vec<(Uuid, bool, Vec<u8>)> = sqlx::query_as(query).bind(ctx.id).bind(&ids).fetch_all(&st.db).await?;
    let mut standing = BTreeSet::new();
    for row in &rows {
        if stands(row)? {
            standing.insert(row.0);
        }
    }
    let locked = "SELECT id, deleted_at IS NULL AND approval IS DISTINCT FROM 'rejected', data FROM expenses \
                  WHERE company_id = $1 AND id = $2 FOR UPDATE";
    let mut freed = 0;
    for id in ids.into_iter().filter(|id| !standing.contains(id)) {
        let mut tx = ctx.begin(&st.db).await?;
        // Restored or approved meanwhile: looked at again under the lock those take first.
        let now: Option<(Uuid, bool, Vec<u8>)> =
            sqlx::query_as(locked).bind(ctx.id).bind(id).fetch_optional(&mut *tx).await?;
        if now.as_ref().map(stands).transpose()? == Some(true) {
            continue;
        }
        match take_off(st, &mut tx, ctx, id).await {
            Ok(()) => {
                tx.commit().await?;
                freed += 1;
            }
            // The next visit tries again.
            Err(AppError::Api { code, .. }) => tracing::warn!("purchase order of bill {id} not put right: {code}"),
            Err(e) => return Err(e),
        }
    }
    Ok(freed)
}

/// The order with the approval state of each bill held by its matching (`hold`: pending, approved or rejected).
pub async fn with_holds(st: &AppState, ctx: &CompanyCtx, po: &Po) -> AppResult<Value> {
    let mut out = po.to_json();
    if !po.doc.bills.is_empty() {
        let states = crate::approvals::latest(st, ctx, &["bill"]).await?;
        if let Some(bills) = out["bills"].as_array_mut() {
            for b in bills {
                let state = b["expense_id"].as_str().and_then(|e| e.parse().ok()).and_then(|e: Uuid| states.get(&e));
                b["hold"] = json!(state.map(|r| r.status.clone()));
                b["hold_request"] = json!(state.map(|r| r.summary()));
            }
        }
    }
    Ok(out)
}

async fn bill(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<BillIn>,
) -> AppResult<Json<Value>> {
    let (po, expense) = bill_po(&st, &ctx, id, req).await?;
    let expense = expenses::to_json_for(&st, &ctx, &expense).await?;
    Ok(Json(json!({ "purchase_order": with_holds(&st, &ctx, &po).await?, "expense": expense })))
}

/// An order whose rest will not come (a short delivery): partly billed, or billed in full ahead of goods that never
/// arrive. Billed and final: nothing more is received or billed (what was billed and not received stays the bill's
/// cost until the supplier credits it).
async fn close(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(shown): v::InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    v::check_seen(v::version(&shown.updated_at)?, po.updated_at)?;
    if !(allowed(&po.status, "close") || (po.status == "billed" && po.can_receive())) {
        return Err(not_allowed(&po.status));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let ids: Vec<_> = po.doc.live_bills().map(|b| b.expense_id).collect();
    let before = effects(&mut tx, &ctx, &ids).await?;
    po.status = "billed".into();
    po.doc.closed_at = Some(now());
    save_in(&mut tx, &ctx, &mut po).await?;
    let after = effects(&mut tx, &ctx, &ids).await?;
    items::ensure_effects_open(&st, &ctx, &before, &after).await?;
    ctx.audit_tx(&mut tx, "purchase_order.closed", json!({ "purchase_order_id": id })).await?;
    tx.commit().await?;
    Ok(Json(with_holds(&st, &ctx, &po).await?))
}

// Our numbers are PO-{seq:05}. Ignore formatting, keeping foreign references distinct from missing ones.
pub(crate) fn order_reference(invoice: &crate::inbound::Parsed) -> Option<String> {
    let n: String = v::fold(invoice.order_reference.as_deref()?).chars().filter(|c| c.is_alphanumeric()).collect();
    if n.is_empty() || n == "na" {
        return None;
    }
    Some(n.strip_prefix("po").map_or(n.clone(), |digits| format!("PO-{digits}")))
}

/// Whether the invoice can bill the order; `Some(false)`: only a person can say (`suppliers::received_from`).
fn matches_invoice(profiles: &[crate::suppliers::Profile], po: &Po, invoice: &crate::inbound::Parsed) -> Option<bool> {
    let (order, from) = (&po.doc.input, &invoice.supplier);
    if order.currency != invoice.currency || !allowed(&po.status, "bill") {
        return None;
    }
    let link = crate::suppliers::of_order(profiles, order).map(|p| p.id).or(order.supplier_id);
    let supplier = (order.supplier.trn.as_deref(), order.supplier.name.as_str());
    crate::suppliers::received_from(profiles, (from.trn.as_deref(), &from.name), link, supplier)
}

/// A named order (including a closed one) prevents substituting another. With a foreign
/// reference, or when several supplier profiles fit, offer deliberate choices only, unless the supplier already chose in
/// the portal.
pub(crate) async fn match_for(
    st: &AppState,
    ctx: &CompanyCtx,
    profiles: &[crate::suppliers::Profile],
    invoice: &crate::inbound::Parsed,
    selected: Option<Uuid>,
) -> AppResult<(Option<Po>, Vec<Po>)> {
    let reference = order_reference(invoice);
    let named: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM purchase_orders WHERE company_id = $1 AND number = $2")
            .bind(ctx.id)
            .bind(&reference)
            .fetch_optional(&st.db)
            .await?;
    if named.is_some() && selected.is_some() && named != selected {
        return Ok((None, vec![]));
    }
    if let Some(id) = named.or(selected) {
        return match load(st, ctx, id).await {
            Ok(po) => Ok((matches_invoice(profiles, &po, invoice).is_some().then_some(po), vec![])),
            // The order the supplier chose was cancelled and deleted since.
            Err(AppError::Api { code: "not_found", .. }) => Ok((None, vec![])),
            Err(e) => Err(e),
        };
    }
    let candidates = load_where(st, ctx, |p| matches_invoice(profiles, p, invoice).is_some()).await?;
    if reference.is_some() {
        return Ok((None, candidates));
    }
    let net = invoice.tax_exclusive;
    let tolerance = (net.abs() / Decimal::ONE_HUNDRED).max(Decimal::ONE);
    let (own, perhaps): (Vec<Po>, Vec<Po>) =
        candidates.into_iter().partition(|p| matches_invoice(profiles, p, invoice) == Some(true));
    let best = own
        .into_iter()
        .filter_map(|p| {
            let target: Decimal = p.doc.billable().iter().map(|b| b.net).sum();
            let gap = (target - net).abs();
            (gap <= tolerance).then_some((gap, p))
        })
        .min_by_key(|(gap, _)| *gap);
    Ok(match best {
        Some((_, p)) => (Some(p), vec![]),
        None => (None, perhaps),
    })
}

/// A supplier invoice line as `map_lines` reads it: the order line it names (BT-132), the company's item it is
/// (`inbound::line_items`: by GTIN, else the seller's item id), its description, quantity, unit price and amount.
pub type InvoiceLine = (Option<String>, Option<Uuid>, String, Decimal, Option<Decimal>, Decimal);

/// A supplier invoice's lines on the order's lines: by the order line it names (BT-132, numbered from 1 as on the
/// order), else the order line of the same item, else the same description, else the same position when both have as
/// many lines. Returns the billed lines and the amounts of the invoice lines that are on none (each order line takes
/// one invoice line).
pub fn map_lines(po: &PoDoc, lines: &[InvoiceLine]) -> (Vec<BilledLine>, Vec<Decimal>) {
    let order = &po.input.lines;
    let (mut taken, mut billed, mut unordered) = (std::collections::HashSet::new(), Vec::new(), Vec::new());
    for (i, (reference, item, description, quantity, price, net)) in lines.iter().enumerate() {
        let by_ref = reference.as_deref().and_then(|r| r.trim().parse::<usize>().ok()).and_then(|n| n.checked_sub(1));
        let by_item =
            || item.and_then(|item| (0..order.len()).find(|n| order[*n].item_id == Some(item) && !taken.contains(n)));
        let by_name = || order.iter().position(|l| v::fold(&l.description) == v::fold(description));
        let by_place = || (lines.len() == order.len()).then_some(i);
        let found = [by_ref.filter(|n| *n < order.len()), by_item(), by_name(), by_place()]
            .into_iter()
            .flatten()
            .find(|n| !taken.contains(n));
        match found {
            Some(n) => {
                taken.insert(n);
                let unit_price = price.unwrap_or_else(|| net.checked_div(*quantity).map_or(*net, |p| p.round_dp(4)));
                let purchase_line = Some(i);
                billed.push(BilledLine {
                    line: n,
                    purchase_line,
                    quantity: *quantity,
                    unit_price,
                    net: *net,
                    regrouped: false,
                });
            }
            None => unordered.push(*net),
        }
    }
    (billed, unordered)
}

/// Suppliers seen on orders and purchases, for the order form.
async fn suppliers(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    Ok(Json(known_suppliers(&st, &ctx).await?.into_iter().take(500).map(|s| json!(s)).collect()))
}

/// Suppliers seen on orders and purchases, by name (supplier profiles add bank details: `suppliers.rs`).
pub async fn known_suppliers(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Supplier>> {
    let mut by_key: BTreeMap<String, Supplier> = BTreeMap::new();
    for e in expenses::load_range(st, ctx, None, None).await? {
        let key = e.data.supplier_trn.clone().unwrap_or_else(|| e.data.supplier_name.to_lowercase());
        by_key.entry(key).or_insert_with(|| Supplier {
            name: e.data.supplier_name.clone(),
            trn: e.data.supplier_trn.clone(),
            country: e.data.supplier_country.clone(),
            ..Default::default()
        });
    }
    // Orders are newer and carry emails: they win.
    for p in load_all(st, ctx).await?.into_iter().rev() {
        let s = p.doc.input.supplier;
        by_key.insert(s.key(), s);
    }
    let mut list: Vec<Supplier> = by_key.into_values().collect();
    list.sort_by_key(|s| s.name.to_lowercase());
    Ok(list)
}

// ---------------------------------------------------------------------------
// Expense approvals
// ---------------------------------------------------------------------------

/// Who needs approval for one kind of document: with it on, accountants always; admins only above `threshold_aed`
/// (the total in AED, VAT included); the owner never.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Rule {
    pub enabled: bool,
    pub threshold_aed: Option<Decimal>,
}

/// The company's approval rules (`purchasing_settings`, sealed): expenses (stored flat, as before the other kinds),
/// sales invoices, credit notes, purchase orders and manual journals (`approvals.rs`), and how bills are matched to
/// their purchase orders.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ApprovalSettings {
    /// Concurrency marker returned with the rules, never part of their sealed revision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub expenses: Rule,
    pub invoices: Rule,
    pub credit_notes: Rule,
    pub purchase_orders: Rule,
    pub journals: Rule,
    /// Direct-debit collections, before they can be sent to the bank (`direct_debits.rs`).
    pub direct_debits: Rule,
    pub matching: Matching,
}

impl ApprovalSettings {
    /// The rule of an approval request kind (`approvals::KINDS`; bills held by matching have none).
    pub fn rule(&self, kind: &str) -> Option<&Rule> {
        Some(match kind {
            "invoice" => &self.invoices,
            "credit_note" => &self.credit_notes,
            "purchase_order" => &self.purchase_orders,
            "journal" => &self.journals,
            "dd_collection" => &self.direct_debits,
            _ => return None,
        })
    }
}

pub async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<ApprovalSettings> {
    let Some(row) = sqlx::query("SELECT data, updated_at FROM purchasing_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
    else {
        return Ok(ApprovalSettings::default());
    };
    let mut s: ApprovalSettings = open_doc(&ctx.dek, "purchasing_settings", ctx.id, &row.get::<Vec<u8>, _>("data"))?;
    s.updated_at = Some(rfc3339(row.get("updated_at")));
    Ok(s)
}

/// The rule itself, kept pure for tests.
pub fn needs_approval(s: &Rule, role: Role, total_aed: Decimal) -> bool {
    s.enabled && role != Role::Owner && (role < Role::Admin || s.threshold_aed.is_some_and(|t| total_aed > t))
}

/// Whether an expense entered (or changed) by this member now waits for approval.
pub async fn approval_needed(st: &AppState, ctx: &CompanyCtx, data: &ExpenseData) -> AppResult<bool> {
    let (_, role) = ctx.maker();
    if role == Role::Owner {
        return Ok(false);
    }
    Ok(needs_approval(&settings(st, ctx).await?.expenses, role, data.totals().total_aed))
}

/// Admins and the owner decide; nobody but the owner decides on their own expense.
fn can_decide(ctx: &CompanyCtx, e: &StoredExpense) -> bool {
    ctx.role >= Role::Admin && (ctx.role == Role::Owner || e.submitted_by != Some(ctx.auth.user_id))
}

/// Who decided, when and why (encrypted in `expenses.approval_enc`).
#[derive(Serialize, Deserialize)]
struct Decision {
    status: String,
    by: Uuid,
    by_name: String,
    at: String,
    comment: Option<String>,
}

fn approvals_link(st: &AppState, ctx: &CompanyCtx) -> String {
    format!("{}/c/{}/approvals", st.cfg.public_url, ctx.id)
}

/// Emails the approvers about a new pending expense (in the background).
pub async fn notify_submitted(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) {
    let rows: Result<Vec<(String, String)>, _> = sqlx::query_as(
        "SELECT u.email, s.name FROM memberships m JOIN users u ON u.id = m.user_id JOIN users s ON s.id = $2 \
         WHERE m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) \
         AND m.role IN ('owner', 'admin') AND m.user_id <> $2",
    )
    .bind(ctx.id)
    .bind(ctx.maker().0)
    .fetch_all(&st.db)
    .await;
    let Ok(rows) = rows else { return };
    let (to, names): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
    let Some(who) = names.first() else { return };
    let total = grouped(e.data.totals().total_aed);
    let (supplier, link) = (&e.data.supplier_name, approvals_link(st, ctx));
    let subject = format!("Expense to approve: {supplier}, AED {total} / مصروف بانتظار الموافقة");
    let body = format!(
        "{who} submitted an expense for approval: {supplier}, AED {total} ({date}).\n\
         It stays out of the VAT return and the books until it is approved. Review it here:\n{link}\n\n\
         أرسل {who} مصروفًا للموافقة: {supplier}، {total} درهم ({date}).\n\
         لن يُحتسب في إقرار ضريبة القيمة المضافة أو الدفاتر حتى تتم الموافقة عليه. راجعه هنا:\n{link}{footer}",
        date = e.data.date,
        footer = mail::FOOTER,
    );
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), to, subject, body);
}

async fn notify_decided(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense, approved: bool, comment: Option<&str>) {
    let Some(uid) = e.submitted_by.filter(|u| *u != ctx.auth.user_id) else { return };
    let Ok(Some(email)) = mail::member_email(&st.db, ctx.id, uid).await else { return };
    let total = grouped(e.data.totals().total_aed);
    let (supplier, who) = (&e.data.supplier_name, &ctx.auth.name);
    let link = format!("{}/c/{}/expenses?open={}", st.cfg.public_url, ctx.id, e.id);
    let why = comment.map(|c| format!("\n“{c}”\n")).unwrap_or_default();
    let (subject, en, ar) = if approved {
        (
            format!("Expense approved: {supplier}, AED {total} / تمت الموافقة"),
            format!("{who} approved your expense {supplier}, AED {total}. It is now in the books."),
            format!("وافق {who} على مصروفك {supplier}، {total} درهم، وأصبح مسجلًا في الدفاتر."),
        )
    } else {
        (
            format!("Expense rejected: {supplier}, AED {total} / تم الرفض"),
            format!("{who} rejected your expense {supplier}, AED {total}. Edit it to submit it again."),
            format!("رفض {who} مصروفك {supplier}، {total} درهم. عدّله لإرساله مرة أخرى."),
        )
    };
    let body = format!("{en}{why}\n{link}\n\n{ar}\n{link}{}", mail::FOOTER);
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), vec![email], subject, body);
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecisionIn {
    comment: Option<String>,
    /// `updated_at` of the version the approver reviewed: a decision on an expense edited since is refused.
    updated_at: Option<String>,
}

async fn decide(st: &AppState, ctx: &CompanyCtx, id: Uuid, approve: bool, req: DecisionIn) -> AppResult<Value> {
    ctx.require(Role::Admin)?;
    let comment = req.comment;
    let mut e = expenses::load_one(st, ctx, id).await?;
    let reviewed = v::version(&req.updated_at)?.unwrap_or(e.updated_at);
    match (e.approval.as_deref(), approve) {
        (Some("pending"), _) | (Some("rejected"), true) => {}
        _ => return Err(AppError::conflict("not_pending", "This expense is not waiting for approval")),
    }
    if !can_decide(ctx, &e) {
        return Err(AppError::conflict("own_expense", "Another admin or the owner must decide on your own expense"));
    }
    let comment = comment.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    let mut err = Errors::default();
    if approve {
        err.opt_text("comment", &comment, 500);
    } else {
        err.text("comment", comment.as_deref().unwrap_or(""), 1, 500);
    }
    err.finish()?;
    if approve {
        expenses::ensure_open(st, ctx, &e.data, e.imported).await?; // its payment and spread months post too
    }
    // The corrected copy of a posted purchase (`expenses::reverse`): approving it reverses the purchase it corrects.
    let original = match e.data.corrects.filter(|_| approve) {
        Some(oid) => {
            let gone = || AppError::conflict("already_reversed", "The purchase this corrects was reversed or deleted");
            let o = expenses::load_one(st, ctx, oid).await.map_err(|_| gone())?;
            match o.data.reversal.as_ref().map(|r| r.replaced_by) {
                Some(by) if by == Some(id) => None, // reversed with it already
                Some(_) => return Err(gone()),
                None => {
                    // The version the correction was made from: an edit since would be undone by reversing it.
                    if v::version(&e.data.corrects_version)?.is_some_and(|made| made != o.updated_at) {
                        return Err(AppError::conflict(
                            "correction_outdated",
                            "The purchase this corrects was changed since: reject this correction and correct it again",
                        ));
                    }
                    expenses::ensure_reversible(st, ctx, &o).await?;
                    Some(o)
                }
            }
        }
        None => None,
    };
    let decision = Decision {
        status: if approve { "approved" } else { "rejected" }.into(),
        by: ctx.auth.user_id,
        by_name: ctx.auth.name.clone(),
        at: now(),
        comment: comment.clone(),
    };
    let approval = (!approve).then(|| "rejected".to_string());
    let mut tx = ctx.begin(&st.db).await?;
    // Only the version that was reviewed, still waiting and not in the trash: an edit meanwhile (which may
    // change the amount) needs a new look.
    let decided: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE expenses SET approval = $3, approval_enc = $4, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $5 AND approval = $6 AND deleted_at IS NULL \
         RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&approval)
    .bind(seal_doc(&ctx.dek, "expenses-approval", id, &decision))
    .bind(reviewed)
    .bind(e.approval.as_deref())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(updated) = decided else {
        return Err(AppError::conflict("expense_changed", "This purchase was changed meanwhile; reload it"));
    };
    if !approve {
        take_off(st, &mut tx, ctx, id).await?;
    } else if e.approval.as_deref() == Some("rejected") {
        put_on(st, &mut tx, ctx, &e).await?;
    }
    let mut held = None;
    if let Some(o) = &original {
        held = expenses::reverse_tx(st, ctx, &mut tx, o, o.updated_at, Some(&e)).await?.1;
    }
    if approve {
        // Purchases already pending when per-line allocation was introduced
        // still need their stock links made on approval.
        let rows = sqlx::query(
            "SELECT id, number, status, expense_id, data, created_at, updated_at
            FROM purchase_orders WHERE company_id=$1 AND expense_id IS NOT NULL",
        )
        .bind(ctx.id)
        .fetch_all(&mut *tx)
        .await?;
        for row in &rows {
            let po = decode(ctx, row)?;
            if po.doc.bills.is_empty() && po.expense_id == Some(id)
                || po.doc.receipts.iter().any(|r| r.expense_id == Some(id))
            {
                link_stock(&mut tx, ctx, &po, 0, Some(id)).await?;
            }
        }
        if original.is_none() {
            let booked = StoredExpense { approval: None, ..e.clone() };
            let effects = items::bill_effects(&mut tx, ctx, &booked).await?;
            items::ensure_effects_open(st, ctx, &[], &effects).await?;
        }
    }
    ctx.audit_tx(&mut tx, if approve { "expense.approved" } else { "expense.rejected" }, json!({ "expense_id": id }))
        .await?;
    if let Some(o) = &original {
        ctx.audit_tx(&mut tx, "expense.reversed", json!({ "expense_id": o.id, "replaced_by": id })).await?;
    }
    tx.commit().await?;
    if let Some(doc) = held {
        // Who entered the copy cannot release its hold; who approved it can.
        let by = e.submitted_by.unwrap_or(ctx.auth.user_id);
        crate::approvals::notify_submitted_by(st, ctx, by, "bill", &doc.label, doc.amount_aed).await;
    }
    e.updated_at = updated;
    if approve {
        let data = json!({ "object": "expense", "id": id, "status": "approved" });
        crate::webhooks::emit(st, ctx.id, "expense.approved", data).await;
    }
    e.approval = approval;
    e.decision = Some(json!(decision));
    notify_decided(st, ctx, &e, approve, comment.as_deref()).await;
    expenses::to_json_for(st, ctx, &e).await
}

async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, id, true, req).await?))
}

async fn reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, id, false, req).await?))
}

/// The approval queue: pending and rejected expenses with who submitted them.
pub async fn queue(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let list = expenses::awaiting(st, ctx).await?;
    let ids: Vec<Uuid> = list.iter().filter_map(|e| e.submitted_by).collect();
    let names: BTreeMap<Uuid, String> = sqlx::query("SELECT id, name FROM users WHERE id = ANY($1)")
        .bind(&ids)
        .fetch_all(&st.db)
        .await?
        .iter()
        .map(|r| (r.get("id"), r.get("name")))
        .collect();
    let item = |e: &StoredExpense| {
        let mut j = expenses::to_json(e);
        j["submitted_by_name"] = json!(e.submitted_by.and_then(|u| names.get(&u)));
        j["can_decide"] = json!(can_decide(ctx, e));
        j
    };
    let (pending, rejected): (Vec<&StoredExpense>, Vec<&StoredExpense>) =
        list.iter().partition(|e| e.approval.as_deref() == Some("pending"));
    Ok(json!({
        "settings": settings(st, ctx).await?,
        "pending": pending.into_iter().map(item).collect::<Vec<_>>(),
        "rejected": rejected.into_iter().map(item).collect::<Vec<_>>(),
    }))
}

async fn get_queue(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(queue(&st, &ctx).await?))
}

/// For the navigation badge: what this member can decide, and their own rejected expenses.
async fn count(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let r = sqlx::query(
        "SELECT count(*) FILTER (WHERE approval = 'pending' AND ($2 OR submitted_by IS DISTINCT FROM $3)) AS to_decide, \
                count(*) FILTER (WHERE approval = 'rejected' AND submitted_by = $3) AS mine_rejected \
         FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval IS NOT NULL",
    )
    .bind(ctx.id)
    .bind(ctx.role == Role::Owner)
    .bind(ctx.auth.user_id)
    .fetch_one(&st.db)
    .await?;
    // With the invoices, orders, journals and held bills (`approvals`) this member can decide.
    let to_decide: i64 = if ctx.role >= Role::Admin { r.get("to_decide") } else { 0 };
    let others = crate::approvals::to_decide(&st, &ctx).await?;
    Ok(Json(json!({ "pending": to_decide + others, "rejected": r.get::<i64, _>("mine_rejected") })))
}

/// Expense approvals only (`{ enabled, threshold_aed }`), as before the other kinds: those keep their rules.
async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(input): Input<ApprovalSettings>,
) -> AppResult<Json<ApprovalSettings>> {
    ctx.require(Role::Admin)?;
    let s = ApprovalSettings { expenses: input.expenses, updated_at: input.updated_at, ..settings(&st, &ctx).await? };
    Ok(Json(save_settings(&st, &ctx, s).await?))
}

/// Every rule at once (`PUT /approvals/settings`).
pub async fn save_settings(st: &AppState, ctx: &CompanyCtx, mut s: ApprovalSettings) -> AppResult<ApprovalSettings> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    for (k, r) in [
        ("", &s.expenses),
        ("invoices.", &s.invoices),
        ("credit_notes.", &s.credit_notes),
        ("purchase_orders.", &s.purchase_orders),
        ("journals.", &s.journals),
        ("direct_debits.", &s.direct_debits),
    ] {
        if let Some(t) = r.threshold_aed {
            e.decimal(&format!("{k}threshold_aed"), t, Decimal::ZERO, Decimal::from(MAX), 2);
        }
    }
    let m = &s.matching;
    if !["ordered", "received"].contains(&m.bill_on.as_str()) {
        e.add("matching.bill_on", "invalid");
    }
    e.decimal("matching.quantity_tolerance_pct", m.quantity_tolerance_pct, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
    e.decimal("matching.price_tolerance_pct", m.price_tolerance_pct, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let expected = v::version(&s.updated_at.take())?;
    crate::revisions::track(&mut tx, ctx, "purchasing_settings", ctx.id, &s).await?;
    let updated = sqlx::query_scalar(
        "INSERT INTO purchasing_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = $2, \
         updated_at = greatest(now(), purchasing_settings.updated_at + interval '1 microsecond') \
         WHERE purchasing_settings.updated_at = $3 RETURNING updated_at",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "purchasing_settings", ctx.id, &s))
    .bind(expected)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::conflict("approvals_changed", "Approval rules changed. Reload them and try again."))?;
    s.updated_at = Some(rfc3339(updated));
    tx.commit().await?;
    ctx.audit(&st.db, "purchasing.approvals_updated", json!({ "enabled": s.expenses.enabled })).await;
    Ok(s)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/purchase-orders", get(list).post(create))
        .route("/api/companies/{cid}/purchase-orders/suppliers", get(suppliers))
        .route("/api/companies/{cid}/purchase-orders/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/purchase-orders/{id}/supplier", put(pick_supplier))
        .route("/api/companies/{cid}/purchase-orders/{id}/email", post(email))
        .route("/api/companies/{cid}/purchase-orders/{id}/pdf", get(download_pdf))
        .route("/api/companies/{cid}/purchase-orders/{id}/mark-sent", post(mark_sent))
        .route("/api/companies/{cid}/purchase-orders/{id}/receive", post(receive))
        .route("/api/companies/{cid}/purchase-orders/{id}/receipts/take-back", post(take_back))
        .route("/api/companies/{cid}/purchase-orders/{id}/bill", post(bill))
        .route("/api/companies/{cid}/purchase-orders/{id}/cancel", post(cancel))
        .route("/api/companies/{cid}/purchase-orders/{id}/close", post(close))
        .route("/api/companies/{cid}/expense-approvals", get(get_queue))
        .route("/api/companies/{cid}/expense-approvals/count", get(count))
        .route("/api/companies/{cid}/expense-approvals/settings", put(put_settings))
        .route("/api/companies/{cid}/expenses/{id}/approve", post(approve))
        .route("/api/companies/{cid}/expenses/{id}/reject", post(reject))
}

// ---------------------------------------------------------------------------
// AI tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_purchase_orders",
        description: "List purchase orders (newest first) with supplier, status (draft, sent, partially_received, received, billed, cancelled) and total. Pass an id or number for one order with its lines and receipts.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "order": { "type": "string", "description": "id or number, e.g. PO-00012" }, "status": { "type": "string" } }),
                &[],
            )
        },
    },
    Tool {
        name: "create_purchase_order",
        description: "Create a draft purchase order to a supplier. Lines may reference catalogue items (item_id from search_items); tax_category is S (5%), Z, E or O. Foreign currency needs exchange_rate.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "supplier": { "type": "object", "properties": {
                        "name": { "type": "string" }, "trn": { "type": "string" }, "email": { "type": "string" },
                        "country": { "type": "string", "description": "ISO alpha-2, default AE" }, "address": { "type": "string" } },
                        "required": ["name"] },
                    "issue_date": { "type": "string", "description": "YYYY-MM-DD, default today" },
                    "expected_date": { "type": "string" },
                    "currency": { "type": "string", "description": "default AED" },
                    "exchange_rate": { "type": "string" },
                    "lines": { "type": "array", "items": { "type": "object", "properties": {
                        "item_id": { "type": "string" }, "description": { "type": "string" }, "quantity": { "type": "string" },
                        "unit_code": { "type": "string" }, "unit_price": { "type": "string", "description": "excluding VAT" },
                        "tax_category": { "type": "string", "enum": LINE_CATEGORIES } },
                        "required": ["description", "quantity", "unit_price"] } },
                    "notes": { "type": "string" }
                }),
                &["supplier", "lines"],
            )
        },
    },
    Tool {
        name: "send_purchase_order",
        description: "Email a purchase order to the supplier (their email on the order unless `to` is given). Sends an email outside the company.",
        access: Access::Critical,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "order": { "type": "string", "description": "id or number" }, "to": { "type": "array", "items": { "type": "string" } }, "message": { "type": "string" } }),
                &["order"],
            )
        },
    },
    Tool {
        name: "list_expense_approvals",
        description: "Expenses waiting for approval and recently rejected ones, and (`requests`) invoices, credit notes, purchase orders, journals and bills held by their purchase order's matching that wait for approval. Approving or rejecting is done by an admin in the app only; the assistant cannot do it.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
    Tool {
        name: "create_recurring_bill",
        description: "Schedule a bill that repeats (rent, subscriptions, utilities): each run records the purchase dated on the run, covering its period, due on the supplier's terms. By default each one is an expected bill (out of the books until the supplier's invoice confirms it or its e-invoice replaces it); book=true books each as it is made. Runs are made when the app is opened.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "supplier_name": { "type": "string" }, "supplier_trn": { "type": "string" },
                    "description": { "type": "string" },
                    "supplier_country": { "type": "string", "description": "ISO alpha-2, default AE" },
                    "category": { "type": "string", "enum": crate::expenses::CATEGORIES },
                    "net_amount": { "type": "string" },
                    "vat_amount": { "type": "string", "description": "default 5% where the treatment bears VAT" },
                    "recoverable_percent": { "type": "string", "description": "0-100, default 100, and 0 for entertainment, vehicles and staff benefits" },
                    "treatment": { "type": "string", "enum": crate::expenses::TREATMENTS, "description": "default standard" },
                    "currency": { "type": "string", "description": "default AED" },
                    "frequency": { "type": "string", "enum": ["weekly", "monthly", "quarterly", "yearly"] },
                    "start_date": { "type": "string", "description": "first bill YYYY-MM-DD, default today" },
                    "end_date": { "type": "string" }, "max_runs": { "type": "integer" },
                    "book": { "type": "boolean" }
                }),
                &["supplier_name", "description", "net_amount", "frequency"],
            )
        },
    },
];

/// Models sometimes send numbers where the API takes decimal strings.
fn stringify_numbers(v: &mut Value) {
    match v {
        Value::Number(n) => *v = Value::String(n.to_string()),
        Value::Array(a) => a.iter_mut().for_each(stringify_numbers),
        Value::Object(o) => o.values_mut().for_each(stringify_numbers),
        _ => {}
    }
}

async fn find(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Po> {
    if let Ok(id) = key.trim().parse::<Uuid>() {
        return load(st, ctx, id).await;
    }
    load_all(st, ctx)
        .await?
        .into_iter()
        .find(|p| p.number.eq_ignore_ascii_case(key.trim()))
        .ok_or_else(AppError::not_found)
}

/// The card of `send_purchase_order`: the order, every address (written into the input) and the text.
pub(crate) async fn describe_send(st: &AppState, ctx: &CompanyCtx, input: &mut Value) -> AppResult<String> {
    let po = find(st, ctx, input["order"].as_str().unwrap_or_default()).await?;
    input["order"] = json!(po.id);
    input["updated_at"] = json!(rfc3339(po.updated_at));
    let to = crate::agent::recipients(input, po.doc.input.supplier.email.clone());
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    Ok(format!(
        "Send purchase order: {}, {} {}, {},{}",
        po.number,
        po.doc.input.currency,
        grouped(po.doc.totals().total),
        po.doc.input.supplier.name,
        crate::agent::letter(&to, crate::sales::text(input, "message"))
    ))
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let mut input = input.clone();
    stringify_numbers(&mut input);
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let card = |summary: String, id: Uuid| {
        Some(ChatAction {
            tool: name.into(),
            ok: true,
            summary,
            link: Some(format!("/c/{}/purchase-orders/{id}", ctx.id)),
        })
    };
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_purchase_orders" => match s("order") {
                Some(key) => Ok((find(st, ctx, &key).await?.to_json(), None)),
                None => {
                    let status = s("status");
                    let list: Vec<Value> = load_all(st, ctx)
                        .await?
                        .iter()
                        .filter(|p| status.as_deref().is_none_or(|x| p.status == x))
                        .take(50)
                        .map(Po::summary)
                        .collect();
                    Ok((json!({ "purchase_orders": list }), None))
                }
            },
            "create_purchase_order" => {
                let mut fields = input.clone();
                if fields["issue_date"].as_str().is_none_or(str::is_empty) {
                    fields["issue_date"] = json!(invoices::today().to_string());
                }
                let mut po_in: PoInput = serde_json::from_value(fields.clone())
                    .map_err(|e| AppError::bad_request(format!("Invalid purchase order: {e}")))?;
                let mut saved = po_in.clone();
                saved.normalize();
                crate::agent::taken(&fields, &saved)?;
                crate::custom_fields::check(st, ctx, "purchase_order", None, &mut po_in.custom_fields).await?;
                let po = create_po(st, ctx, po_in).await?;
                let t = po.doc.totals();
                let summary = format!(
                    "Draft {} to {}: {} {}",
                    po.number,
                    po.doc.input.supplier.name,
                    po.doc.input.currency,
                    grouped(t.total)
                );
                Ok((po.to_json(), card(summary, po.id)))
            }
            "send_purchase_order" => {
                let po = find(st, ctx, &s("order").unwrap_or_default()).await?;
                crate::agent::as_shown(&input, po.updated_at)?;
                let to =
                    input["to"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect());
                let req = SendIn { to: to.unwrap_or_default(), message: s("message"), ..Default::default() };
                let (po, sent) = send_po(st, ctx, po.id, req).await?;
                if !sent {
                    // The company's rules send it for approval first: a person decides, never the assistant.
                    let summary = format!("{} sent for approval", po.number);
                    return Ok((
                        json!({ "submitted_for_approval": true, "order": po.summary() }),
                        card(summary, po.id),
                    ));
                }
                let summary = format!("Sent {} to {}", po.number, po.doc.sent_to.join(", "));
                Ok((po.summary(), card(summary, po.id)))
            }
            "list_expense_approvals" => {
                let mut out = queue(st, ctx).await?;
                out["requests"] = json!(crate::approvals::queue(st, ctx).await?);
                Ok((out, None))
            }
            "create_recurring_bill" => {
                let t = |k: &str, d: &str| s(k).unwrap_or_else(|| d.to_string());
                let mut asked = serde_json::Map::new();
                for k in [
                    "supplier_name",
                    "supplier_trn",
                    "supplier_country",
                    "description",
                    "category",
                    "net_amount",
                    "vat_amount",
                    "recoverable_percent",
                    "treatment",
                    "currency",
                ] {
                    asked.extend(s(k).map(|v| (k.to_string(), json!(v))));
                }
                let asked = Value::Object(asked);
                let bill =
                    ExpenseData::asked(&asked).map_err(|e| AppError::bad_request(format!("Invalid bill: {e}")))?;
                let mut saved = bill.clone();
                saved.normalize();
                crate::agent::taken(&asked, &saved)?;
                let data = crate::sales::RecurringData {
                    frequency: t("frequency", "monthly"),
                    start_date: t("start_date", &invoices::today().to_string()),
                    end_date: s("end_date"),
                    max_runs: crate::agent::tool_decimal(&input, "max_runs", "max_runs")?
                        .and_then(|m| u32::try_from(m).ok()),
                    book: input["book"] == true || input["book"] == "true",
                    bill: Some(bill),
                    ..Default::default()
                };
                let r = crate::sales::insert_kind(st, ctx, data, "bill").await?;
                let summary = format!(
                    "Recurring {} bill: {} from {}",
                    r["frequency"].as_str().unwrap_or(""),
                    r["name"].as_str().unwrap_or(""),
                    r["next_run"].as_str().unwrap_or("-")
                );
                let link = Some(format!("/c/{}/recurring?kind=bill", ctx.id));
                Ok((
                    json!({ "created": { "id": r["id"], "next_run": r["next_run"], "upcoming": r["upcoming"] } }),
                    Some(ChatAction { tool: name.into(), ok: true, summary, link }),
                ))
            }
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn line(qty: &str, price: &str, cat: &str) -> PoLine {
        PoLine {
            description: "Paper".into(),
            quantity: d(qty),
            unit_price: d(price),
            tax_category: cat.into(),
            ..Default::default()
        }
    }

    fn order(lines: Vec<PoLine>) -> Po {
        Po {
            id: Uuid::nil(),
            number: "PO-00001".into(),
            status: "sent".into(),
            expense_id: None,
            doc: PoDoc {
                input: PoInput {
                    supplier: Supplier { name: "Gulf Paper".into(), country: "AE".into(), ..Default::default() },
                    issue_date: "2026-12-01".into(),
                    lines,
                    ..Default::default()
                },
                ..Default::default()
            },
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    /// 3 units for EUR 10.00 at 4.00, one billed: 2 taken back leave one for EUR 3.33, AED 13.32, all of it billed.
    #[test]
    fn a_receipt_split_keeps_every_fils() {
        let bill = items::ReceiptBill {
            expense_id: Uuid::nil(),
            quantity: d("1"),
            amount: d("13.33"),
            part: 0,
            billed: None,
            rate: Some(d("4")),
            foreign: None,
            legacy_cash: false,
        };
        let lot = |code: &str| items::LotLine { lot: Some(code.into()), quantity: d("1"), ..Default::default() };
        let data = items::MovementData {
            quantity: d("3"),
            unit_cost: Some(d("13.3333")),
            exchange_rate: Some(d("4")),
            foreign: Some(d("10.00")),
            receipt_bills: vec![bill],
            lots: vec![lot("A"), lot("B"), lot("C")],
            ..Default::default()
        };
        let m = items::StoredMovement { id: Uuid::now_v7(), item_id: Uuid::nil(), data };
        let mut two = TakeBackLine { line: 0, quantity: d("2"), lots: Vec::new() };
        assert_eq!(taken_lots(&m.data.lots, &mut two, d("1"), true), Err("required"), "which two?");
        let part = |quantity: &str, lots| TakeBackLine { line: 0, quantity: d(quantity), lots };
        let (one, half) = ([lot("S1")], items::LotLine { quantity: d("0.5"), ..lot("S1") });
        assert_eq!(taken_lots(&one, &mut part("0.5", vec![]), d("0.5"), true), Err("invalid"), "half a phone");
        assert_eq!(taken_lots(&one, &mut part("0.5", vec![half.clone()]), d("0.5"), true), Err("invalid"));
        assert_eq!(taken_lots(&one, &mut part("0.5", vec![]), d("0.5"), false), Ok(vec![half]), "half a batch can go");
        two.lots = vec![lot("A"), lot("D")];
        assert_eq!(taken_lots(&m.data.lots, &mut two, d("1"), true), Err("mismatch"));
        two.lots = vec![lot("A"), lot(" C ")];
        let units = taken_lots(&m.data.lots, &mut two, d("1"), true).unwrap();
        let back = items::TakenBack {
            at: String::new(),
            by: String::new(),
            reason: String::new(),
            value: d("0"),
            reversed: false,
        };
        let parts = split_receipt(&m, d("1"), units, Some(d("3.33")), &back);
        let [stays, gone] = &parts[..] else { panic!("two parts") };
        assert_eq!((stays.id, stays.data.worth(), stays.data.receipt_bills[0].amount), (m.id, d("13.32"), d("13.32")));
        assert_eq!((&stays.data.lots, stays.data.taken_back.is_none()), (&vec![lot("B")], true));
        assert_eq!((gone.data.quantity, gone.data.foreign, gone.data.worth()), (d("2"), Some(d("6.67")), d("26.68")));
        assert!(gone.data.taken_back.is_some() && gone.data.receipt_bills.is_empty());
        let whole = split_receipt(&m, d("0"), m.data.lots.clone(), Some(d("0")), &back);
        assert_eq!((whole.len(), whole[0].id, whole[0].data.quantity), (1, m.id, d("3")));
    }

    #[test]
    fn status_transitions() {
        assert!(allowed("draft", "edit") && allowed("draft", "send") && allowed("draft", "delete"));
        assert!(!allowed("draft", "receive") && !allowed("draft", "bill"));
        assert!(allowed("sent", "receive") && allowed("sent", "bill") && allowed("sent", "cancel"));
        assert!(!allowed("sent", "edit") && !allowed("sent", "delete"));
        assert!(allowed("partially_received", "receive") && !allowed("partially_received", "cancel"));
        assert!(allowed("received", "bill") && !allowed("received", "receive"));
        for a in ["edit", "send", "receive", "bill", "cancel", "delete"] {
            assert!(!allowed("billed", a), "status alone cannot authorize {a}");
        }
        assert!(allowed("cancelled", "delete") && !allowed("cancelled", "bill"));
        assert!(allowed("partially_billed", "receive") && allowed("partially_billed", "bill"));
        assert!(allowed("partially_billed", "close") && !allowed("partially_billed", "cancel"));
        assert!(!allowed("received", "close") && !allowed("billed", "close"));

        let mut po = order(vec![line("10", "2", "S"), line("1", "100", "Z")]);
        assert_eq!(po.doc.progress(), "sent");
        po.doc.input.lines[0].received = d("4");
        assert_eq!(po.doc.progress(), "partially_received");
        po.doc.input.lines[0].received = d("10");
        po.doc.input.lines[1].received = d("1");
        assert_eq!(po.doc.progress(), "received");
        po.doc.input.lines[0].billed = d("4");
        assert_eq!(po.doc.progress(), "partially_billed");
        po.doc.input.lines[0].billed = d("10");
        po.doc.input.lines[1].billed = d("1");
        assert_eq!(po.doc.progress(), "billed");
    }

    /// B089: a 100-unit order billed 40, 35 and 25 as the goods arrive; no unit is billed twice.
    #[test]
    fn several_bills_per_order() {
        let mut po = order(vec![line("100", "10", "S")]);
        let qty = |po: &Po| po.doc.billable().iter().map(|b| b.quantity).sum::<Decimal>();
        assert_eq!(qty(&po), d("100"), "nothing arrived: the whole order is billable");
        for (arrived, billed) in [("40", "40"), ("75", "35"), ("100", "25")] {
            po.doc.input.lines[0].received = d(arrived);
            let next = po.doc.billable();
            assert_eq!((next.len(), next[0].quantity, next[0].net), (1, d(billed), d(billed) * d("10")));
            po.doc.input.lines[0].billed += next[0].quantity;
        }
        assert!(po.doc.billable().is_empty(), "everything is billed: nothing left");
        assert_eq!(po.doc.progress(), "billed");
        // Explicit lines are checked against the order.
        let req = |line: usize, q: &str| BillLineIn { line, quantity: d(q), ..Default::default() };
        assert!(bill_lines(&po, &[req(1, "1")]).is_err(), "no such line");
        assert!(bill_lines(&po, &[req(0, "1"), req(0, "1")]).is_err(), "a line twice");
        assert!(bill_lines(&po, &[req(0, "-1")]).is_err(), "negative");
        let at = |r: &[BillLineIn]| match bill_lines(&po, r) {
            Err(AppError::Validation(f)) => f.into_iter().map(|(k, _)| k).collect::<Vec<_>>(),
            other => panic!("{:?}", other.map(|_| ())),
        };
        assert_eq!(at(&[req(0, "0"), req(5, "1")]), ["lines.1.line"], "the request's own position");
        assert_eq!(at(&[req(0, "0")]), ["lines"], "lines all at 0: nothing on the bill");
        assert!(matches!(bill_lines(&po, &[]), Err(AppError::Api { code: "nothing_to_bill", .. })));
        let one = bill_lines(
            &po,
            &[BillLineIn { line: 0, quantity: d("2"), unit_price: Some(d("10.5")), ..Default::default() }],
        )
        .unwrap();
        assert_eq!(
            one,
            [BilledLine { line: 0, quantity: d("2"), unit_price: d("10.5"), net: d("21.00"), ..Default::default() }]
        );
    }

    /// B089: quantity and price checks per line, against what arrived (three-way) or what was ordered (two-way).
    #[test]
    fn matching_finds_variances() {
        let three = Matching { bill_on: "received".into(), ..Default::default() };
        let mut po = order(vec![line("100", "10", "S")]);
        let b = |q: &str, net: &str| BilledLine {
            line: 0,
            quantity: d(q),
            unit_price: d("10"),
            net: d(net),
            ..Default::default()
        };
        // 60 of 100 arrived, a bill for 60: matched; a second one for 50: more than arrived.
        po.doc.input.lines[0].received = d("60");
        assert!(variances(&po.doc.input.lines, &[b("60", "600")], &three, &[]).is_empty());
        po.doc.input.lines[0].billed = d("60");
        let v = variances(&po.doc.input.lines, &[b("50", "500")], &three, &[]);
        assert_eq!(v, [Variance { line: Some(0), kind: "quantity".into(), expected: d("60"), actual: d("110") }]);
        // Two-way: up to what was ordered; 110 is still more than 100.
        let two = Matching::default();
        assert_eq!(variances(&po.doc.input.lines, &[b("40", "400")], &two, &[]), []);
        assert_eq!(variances(&po.doc.input.lines, &[b("50", "500")], &two, &[])[0].expected, d("100"));
        // An invoice for 100 against 80 received is 20 units over even when its total is the order's.
        po.doc.input.lines[0] = PoLine { received: d("80"), ..line("100", "10", "S") };
        let v = variances(&po.doc.input.lines, &[b("100", "1000")], &three, &[]);
        assert_eq!((v.len(), v[0].actual - v[0].expected), (1, d("20")));
        // A quantity tolerance of 5%: 84 of 80 received matches, 84.01 does not.
        let lax = Matching { quantity_tolerance_pct: d("5"), ..three.clone() };
        assert!(variances(&po.doc.input.lines, &[b("84", "840")], &lax, &[]).is_empty());
        assert_eq!(variances(&po.doc.input.lines, &[b("84.01", "840.10")], &lax, &[]).len(), 1);
        // Price 3% above the order with a 2% tolerance: an exception; exactly 2% above matches.
        let priced = Matching { price_tolerance_pct: d("2"), ..Matching::default() };
        let at = |net: &str| BilledLine {
            line: 0,
            quantity: d("10"),
            unit_price: d("0"),
            net: d(net),
            ..Default::default()
        };
        assert!(variances(&po.doc.input.lines, &[at("102")], &priced, &[]).is_empty());
        let v = variances(&po.doc.input.lines, &[at("103")], &priced, &[]);
        assert_eq!(v, [Variance { line: Some(0), kind: "price".into(), expected: d("100"), actual: d("103") }]);
        assert_eq!(variances(&po.doc.input.lines, &[at("100.01")], &Matching::default(), &[]).len(), 1, "0% tolerance");
        // A charge on no order line (freight the order did not have).
        let v = variances(&po.doc.input.lines, &[], &two, &[d("75")]);
        assert_eq!(v, [Variance { line: None, kind: "unordered".into(), expected: d("0"), actual: d("75") }]);
    }

    /// B089: a supplier e-invoice's lines on the order's: by the order line it names, by description, by position.
    #[test]
    fn invoice_lines_map_to_order_lines() {
        let mut po = order(vec![line("10", "5", "S"), line("2", "100", "S")]);
        po.doc.input.lines[0].description = "A4 paper".into();
        po.doc.input.lines[1].description = "Toner".into();
        let l = |r: Option<&str>, d_: &str, q: &str, net: &str| {
            (r.map(str::to_string), None, d_.to_string(), d(q), None, d(net))
        };
        // By reference (BT-132 "2" is the second line), by description, and a freight line on neither.
        let (billed, rest) = map_lines(
            &po.doc,
            &[l(Some("2"), "Cartridge", "2", "200"), l(None, "a4 PAPER", "10", "50"), l(None, "Freight", "1", "30")],
        );
        assert_eq!(
            billed.iter().map(|b| (b.line, b.quantity, b.unit_price)).collect::<Vec<_>>(),
            [(1, d("2"), d("100")), (0, d("10"), d("5"))]
        );
        assert_eq!(rest, [d("30")]);
        let (mapped, _) = map_lines(
            &po.doc,
            &[l(None, "Freight", "1", "30"), l(Some("2"), "Cartridge", "2", "200"), l(None, "A4 paper", "10", "50")],
        );
        assert_eq!((mapped[0].line, mapped[0].purchase_line), (1, Some(1)));
        // Same number of lines, other names: by position.
        let (billed, rest) = map_lines(&po.doc, &[l(None, "Paper", "10", "50"), l(None, "Ink", "2", "200")]);
        assert_eq!((billed.len(), billed[1].line, rest.len()), (2, 1, 0));
        // The company's item (by GTIN or the seller's item id) finds its order line before the description or place.
        let toner = Uuid::new_v4();
        po.doc.input.lines[1].item_id = Some(toner);
        let mut cartridge = l(None, "A4 paper", "2", "200");
        cartridge.1 = Some(toner);
        let (billed, rest) = map_lines(&po.doc, &[cartridge, l(None, "a4 paper", "10", "50")]);
        assert_eq!(billed.iter().map(|b| (b.line, b.quantity)).collect::<Vec<_>>(), [(1, d("2")), (0, d("10"))]);
        assert!(rest.is_empty());
        // A received line whose quantity is so small its price overflows: its amount is the price, never a panic.
        let tiny = l(Some("1"), "A4 paper", "0.0000000000000000000000000001", "10000000000000");
        assert_eq!(map_lines(&po.doc, &[tiny]).0[0].unit_price, d("10000000000000"));
    }

    /// The lines of a purchase as an edit leaves them: `(wording, net)`.
    fn parts(lines: &[(&str, &str)]) -> Vec<ExpenseData> {
        let part = |(name, net): &(&str, &str)| ExpenseData {
            description: name.to_string(),
            net_amount: d(net),
            ..Default::default()
        };
        lines.iter().map(part).collect()
    }

    /// A line added, taken off, moved, reworded or priced again leaves the others what they were; what nothing identifies
    /// is gone.
    #[test]
    fn bill_lines_are_followed_one_by_one() {
        let bill = [("red", "1200"), ("blue", "200")];
        for (after, to) in [
            (vec![("red", "1200"), ("blue", "200"), ("delivery", "30")], [Some(0), Some(1)]),
            (vec![("delivery", "30"), ("red", "1300"), ("blue", "200")], [Some(1), Some(2)]),
            (vec![("blue", "200"), ("red", "1200")], [Some(1), Some(0)]),
            (vec![("red", "1200"), ("azure", "200")], [Some(0), Some(1)]),
            (vec![("red", "1100"), ("azure", "200")], [Some(0), Some(1)]),
            (vec![("red", "1200")], [Some(0), None]),
            (vec![("blue", "200")], [None, Some(0)]),
            // The words changed places, or the lines did and both prices with them: not told apart.
            (vec![("blue", "1200"), ("red", "200")], [None, None]),
            // Another wording and another net.
            (vec![("red", "1200"), ("azure", "210")], [Some(0), None]),
            (vec![("all of it", "1400")], [None, None]),
        ] {
            assert_eq!(kept_lines(&parts(&bill), &parts(&after)), to, "{after:?}");
        }
        // One line stays the line, whatever it says; its wording is the purchase's own once another is added.
        assert_eq!(kept_lines(&parts(&[("PO-1: red", "1200")]), &parts(&[("red", "1300")])), [Some(0)]);
        let split = parts(&[("red", "1200"), ("delivery", "30")]);
        assert_eq!(kept_lines(&parts(&[("PO-1: red", "1200")]), &split), [Some(0)]);
        // Alike in all: each once.
        let two = parts(&[("paper", "50"), ("paper", "50")]);
        assert_eq!(kept_lines(&two, &two), [Some(0), Some(1)]);
    }

    /// Only a line that is new is not ordered, and only a line that is gone loses its price.
    #[test]
    fn a_line_added_to_a_bill_and_taken_off_again() {
        let billed = |line: usize, q: &str, net: &str| BilledLine {
            line,
            quantity: d(q),
            unit_price: d("12"),
            net: d(net),
            ..Default::default()
        };
        let mut bill = PoBill { lines: vec![billed(0, "100", "1200"), billed(1, "10", "200")], ..Default::default() };
        let two = parts(&[("red", "1200"), ("blue", "200")]);
        let three = parts(&[("delivery", "30"), ("red", "1300"), ("blue", "200")]);
        let change = |bill: &mut PoBill, before: &[ExpenseData], after: &[ExpenseData]| {
            bill.follow(&kept_lines(before, after), before, after)
        };
        let is = |bill: &PoBill| {
            bill.lines.iter().map(|l| (l.purchase_line, l.net, l.unit_price, l.regrouped)).collect::<Vec<_>>()
        };
        assert_eq!(change(&mut bill, &two, &three), [d("30")]);
        // 1,300 for 100 units is 13 each.
        assert_eq!(is(&bill), [(Some(1), d("1300"), d("13"), false), (Some(2), d("200"), d("12"), false)]);
        assert_eq!(change(&mut bill, &three, &two), [] as [Decimal; 0]);
        assert_eq!(is(&bill), [(Some(0), d("1200"), d("12"), false), (Some(1), d("200"), d("12"), false)]);
        // Blue in other words at another price: for review, and it stays without a price of its own.
        let azure = parts(&[("red", "1200"), ("azure", "210")]);
        assert_eq!(change(&mut bill, &two, &azure), [d("210")]);
        assert_eq!(change(&mut bill, &azure, &two), [d("200")]);
        assert_eq!(is(&bill)[1], (Some(1), d("200"), d("12"), true));

        // A supplier's line with a charge of 75 the order does not have (1,075 for 1,000 of goods): the charge stays the
        // difference while the line does, and a new amount is shown as a whole.
        let mut bill = PoBill { lines: vec![billed(0, "100", "1000")], ..Default::default() };
        let one = parts(&[("paper", "1075"), ("ink", "50")]);
        assert_eq!(change(&mut bill, &one, &parts(&[("paper", "1075"), ("ink", "60")])), [d("75"), d("60")]);
        assert_eq!(change(&mut bill, &one, &parts(&[("paper", "1080"), ("ink", "50")])), [d("1080"), d("50")]);
    }

    /// A bill off the order frees its quantities; an order closed short is billed once what arrived is.
    #[test]
    fn a_bill_off_the_order_bills_nothing() {
        let mut po = order(vec![line("100", "10", "S")]);
        let id = Uuid::now_v7;
        let bill = |q: &str| PoBill {
            expense_id: id(),
            lines: vec![BilledLine { quantity: d(q), ..Default::default() }],
            ..Default::default()
        };
        po.doc.bills = vec![bill("60"), bill("40")];
        po.recount();
        assert_eq!((po.status.as_str(), po.expense_id), ("billed", Some(po.doc.bills[1].expense_id)));
        po.doc.bills[1].out = true;
        po.recount();
        assert_eq!((po.status.as_str(), po.expense_id), ("partially_billed", Some(po.doc.bills[0].expense_id)));
        assert_eq!((po.doc.input.lines[0].billed, bill_queues(&po)[0].len()), (d("60"), 1));
        po.doc.input.lines[0].received = d("60");
        po.doc.closed_at = Some(now());
        po.recount();
        assert_eq!((po.status.as_str(), po.can_receive()), ("billed", false));
        po.doc.bills[0].out = true;
        po.recount();
        assert_eq!((po.status.as_str(), po.expense_id, po.can_receive()), ("partially_received", None, false));
        assert_eq!(po.doc.billable()[0].quantity, d("60"));
        assert!(!po.names(id()) && po.names(po.doc.bills[0].expense_id));
    }

    #[test]
    fn small_order_lines_never_get_a_negative_vat_residual() {
        let mut po = order(vec![line("1", "0.10", "S"), line("1", "0.10", "S"), line("1", "0.01", "S")]);
        for country in ["AE", "DE"] {
            po.doc.input.supplier.country = country.into();
            let mut bill = bill_data(&po, &[], "2026-12-05".into(), &po.doc.billable(), &BillIn::default()).unwrap();
            bill.normalize();
            assert_eq!(bill.lines.iter().map(|l| l.vat_amount).collect::<Vec<_>>(), [d("0.01"), d("0"), d("0")]);
            assert_eq!(bill.vat_amount, d("0.01"));
            assert!(bill.validate().is_ok());
        }
    }

    #[test]
    fn foreign_order_excludes_the_buyers_vat() {
        let mut po = order(vec![line("1", "1000", "S")]);
        assert_eq!(po.doc.totals().total, d("1050"));
        po.doc.input.supplier.country = "GB".into();
        po.doc.input.currency = "USD".into();
        po.doc.input.exchange_rate = Some(d("3.6725"));
        let t = po.doc.totals();
        assert_eq!((t.vat, t.total, t.total_aed), (d("0"), d("1000"), d("3672.50")));
        let pdf = pdf_doc(&po, Default::default());
        assert_eq!((pdf.totals.tax_total, pdf.totals.tax_inclusive), (d("0"), t.total));
        assert_eq!(pdf.input.lines[0].tax_category, "AE");
        assert!(compose("Trading", &po, None).1.contains("Total: USD 1,000.00"));
        let mut bill = bill_data(&po, &[], "2026-12-05".into(), &po.doc.billable(), &BillIn::default()).unwrap();
        bill.exchange_rate = po.doc.input.exchange_rate; // `bill_po` takes the rate of the bill's date of supply
        bill.normalize();
        assert_eq!((bill.vat_amount, bill.gross(), bill.totals().total_aed), (d("50"), t.total, t.total_aed));
    }

    #[test]
    fn totals_and_bill() {
        let mut po = order(vec![line("10", "2.50", "S"), line("1", "100", "Z")]);
        let t = po.doc.totals();
        assert_eq!((t.net, t.vat, t.total), (d("125.00"), d("1.25"), d("126.25")));
        let bill = |po: &Po| {
            let mut e = bill_data(po, &[], "2026-12-05".into(), &po.doc.billable(), &BillIn::default()).unwrap();
            e.normalize();
            e
        };
        let lines = |e: &ExpenseData| -> Vec<(String, Decimal, Decimal)> {
            e.lines.iter().map(|l| (l.treatment.clone(), l.net_amount, l.vat_amount)).collect()
        };
        let row = |t: &str, net: &str, vat: &str| (t.to_string(), d(net), d(vat));
        // Nothing received: the bill is the full order, a line per order line in its own box (no collapse).
        let e = bill(&po);
        assert_eq!((e.net_amount, e.vat_amount), (d("125.00"), d("1.25")));
        assert_eq!(lines(&e), [row("standard", "25.00", "1.25"), row("zero", "100.00", "0")]);
        assert!(e.description.starts_with("PO-00001: "));
        assert!(e.validate().is_ok());
        // Partly received: the bill covers what arrived; one line is the purchase itself.
        po.doc.input.lines[0].received = d("4");
        let e = bill(&po);
        assert_eq!((e.net_amount, e.vat_amount, e.lines.len()), (d("10.00"), d("0.50"), 0));
        // A foreign supplier: reverse charge, VAT self-assessed at 5%.
        po.doc.input.supplier.country = "DE".into();
        let e = bill(&po);
        assert_eq!((e.treatment.as_str(), e.vat_amount), ("reverse_charge", d("0.50")));
        assert!(e.validate().is_ok());
        // Only on what would be standard rated here: the zero-rated line stays zero rated, without VAT.
        po.doc.input.lines[0].received = Decimal::ZERO;
        let e = bill(&po);
        assert_eq!(lines(&e), [row("reverse_charge", "25.00", "1.25"), row("zero", "100.00", "0")]);
        // VAT is rounded per category, as on the PDF: 2 × 1.10 at 5% is 0.11, not 0.06 + 0.06.
        let po = order(vec![line("1", "1.10", "S"), line("1", "1.10", "S")]);
        assert_eq!((po.doc.totals().vat, po.doc.totals().total), (d("0.11"), d("2.31")));
        let e = bill(&po);
        assert_eq!((e.vat_amount, lines(&e)[1].2), (d("0.11"), d("0.05")), "the category rounds to eleven fils");
    }

    #[test]
    fn approval_rule() {
        let off = Rule::default();
        assert!(!needs_approval(&off, Role::Accountant, d("10")));
        let on = Rule { enabled: true, threshold_aed: Some(d("5000")) };
        assert!(needs_approval(&on, Role::Accountant, d("10")), "accountants always need approval");
        assert!(!needs_approval(&on, Role::Admin, d("5000")));
        assert!(needs_approval(&on, Role::Admin, d("5000.01")));
        assert!(!needs_approval(&on, Role::Owner, d("1000000")));
        let no_threshold = Rule { enabled: true, threshold_aed: None };
        assert!(!needs_approval(&no_threshold, Role::Admin, d("1000000")));
        // Stored before the other kinds: the flat rule is the expenses' and the others are off.
        let old: ApprovalSettings = serde_json::from_value(json!({ "enabled": true, "threshold_aed": "10" })).unwrap();
        assert_eq!(
            (old.expenses.clone(), old.invoices.enabled, old.matching.clone()),
            (Rule { enabled: true, threshold_aed: Some(d("10")) }, false, Matching::default())
        );
        assert_eq!(serde_json::to_value(&old).unwrap()["enabled"], true, "still flat");
        assert!(old.rule("journal").is_some() && old.rule("bill").is_none());
    }

    #[test]
    fn email_is_bilingual_and_grouped() {
        let po = order(vec![line("1000", "1234.5", "S")]);
        let (subject, body) = compose("Falcon Trading", &po, Some("Urgent"));
        assert!(subject.contains("PO-00001") && subject.contains("أمر شراء"));
        assert!(body.starts_with("Urgent"));
        assert!(body.contains("AED 1,234,500.00") && body.contains("Total: AED 1,296,225.00"), "{body}");
        let po = order(vec![line("10000", "0.0040", "S")]);
        let (_, body) = compose("Falcon Trading", &po, None);
        assert!(body.contains("× AED 0.004 = AED 40.00"), "{body}");
    }
}
