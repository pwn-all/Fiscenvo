//! Product and service catalogue (with AI-assisted entry) and inventory: stock movements, weighted
//! average cost and cost-of-sales postings. Item details and movements are encrypted; only ids,
//! the item link of a movement and timestamps are plaintext.
//!
//! Stock is valued in AED with a weighted moving average. Sales are not stored as movements: they
//! are derived from issued invoices and credit notes whose lines carry an `item_id`, so stock always
//! agrees with the documents.
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::ai::{self, Part, nullable};
use crate::calc::{self, round2};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::StoredExpense;
use crate::ledger::{self, Basis, PostLine, Posting, acct};
use crate::purchasing::{OrderStock, Supplier};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, expenses, inventory, invoices, rfc3339};

pub const ITEM_TYPES: [&str; 3] = ["G", "S", "B"];
/// UN/ECE Rec 20 and Rec 21 units the editors offer; any other code of those lists is taken (`validate::is_unit`).
pub const UNIT_CODES: [&str; 30] = [
    "H87", "C62", "HUR", "DAY", "MON", "KGM", "MTR", "LTR", "E48", "MIN", "WEE", "ANN", "GRM", "TNE", "CMT", "MMT",
    "KMT", "MTK", "MTQ", "MLT", "KWH", "SET", "PR", "DZN", "XBX", "XCT", "XPK", "XBG", "XPX", "LS",
];
pub const MOVEMENT_KINDS: [&str; 5] = ["opening", "receipt", "adjustment", "move", "value"];
/// How a stock item's units are told apart: not at all, by batch (lot, with an expiry date) or by serial number.
pub const TRACKING: [&str; 3] = ["none", "batch", "serial"];

// ---------------------------------------------------------------------------
// Catalogue
// ---------------------------------------------------------------------------

/// Fields a user edits (encrypted in `items.data`).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ItemData {
    pub name: String,
    /// Text for the invoice line; the name is used when empty.
    pub description: Option<String>,
    pub sku: Option<String>,
    /// G goods, S services, B both (as on invoice lines).
    pub item_type: String,
    pub unit_code: String,
    /// Selling price per unit, excluding VAT.
    pub price: Decimal,
    pub currency: String,
    /// VAT category of invoice lines (S, Z, E, O, AE).
    pub tax_category: String,
    /// Why an exempt (`E`) item is exempt: Decree-Law Art. 46 case `DL8.46.1`–`.4`, carried to invoice lines.
    pub exemption_code: Option<String>,
    pub hs_code: Option<String>,
    /// Service accounting code (PINT AE BTAE-17) for services and goods with services, carried to invoice lines:
    /// required by PINT AE 1.0.4 only (`pint_ae::VERSIONS`), which published no list of codes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_code: Option<String>,
    /// Purchase cost per unit in AED: the default for receipts and the average before any receipt.
    pub cost: Option<Decimal>,
    pub track_stock: bool,
    /// Overall reorder point on all stock; per-location points (`reorder`) replace it when set.
    pub lead_time_days: Option<u16>,
    pub safety_days: Option<u16>,
    pub reorder_level: Option<Decimal>,
    /// What to order at the overall reorder point (default: the reorder level itself).
    pub reorder_quantity: Option<Decimal>,
    pub reorder: Vec<ReorderRule>,
    /// Preferred supplier: reorder suggestions become purchase orders to them.
    pub supplier: Option<Supplier>,
    /// Excise goods: category and what the rate needs (docs/EXCISE.md); `None` for everything else.
    pub excise: Option<crate::excise::ExciseItem>,
    pub archived: bool,
    /// Groups items into tiles at the point of sale.
    pub category: Option<String>,
    /// What a scanner reads (EAN/UPC or the shop's own code); the point of sale finds items by it or the SKU.
    pub barcode: Option<String>,
    /// Stock items: `none`, `batch` (lots with expiry dates) or `serial` (one number per unit), `TRACKING`.
    pub tracking: String,
    /// Not stock-tracked: a kit, whose sale issues these stock items. Stock-tracked: its bill of materials,
    /// what an assembly order consumes to make one unit (docs/ITEMS.md "Kits and assembly").
    pub components: Vec<Component>,
    /// Kilograms per unit: landed costs can be shared by weight.
    pub weight: Option<Decimal>,
    /// Custom fields (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// Outside the Tax Refunds for Tourists Scheme (Cabinet Decision 41/2018: a motor vehicle, goods used in the
    /// State): a tax-free tag does not count it (`vat_records::tax_free_value`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tourist_refund_excluded: bool,
    /// The income account its sales are booked to (B116): an invoice line selling it without an account of its own
    /// takes it; none: sales (4000).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sales_account: Option<String>,
    /// The expense account a purchase order's bill books it to when it is not stock-tracked (stock is cost of sales
    /// until received); none: the bill's category decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purchase_account: Option<String>,
    /// Tracking dimension values its sales and purchases take when their lines name none (B115).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
}

/// One stock item in a kit or a bill of materials, per unit of the parent.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Component {
    pub item_id: Uuid,
    pub quantity: Decimal,
}

/// Which units of a document line or movement: a batch or serial number (`lot`), a bin of the location, how
/// many (always positive: the line says in or out), and the batch's expiry date when it comes in.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LotLine {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bin: Option<String>,
    pub quantity: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry: Option<String>,
}

impl LotLine {
    /// Trims the codes; an empty one means none.
    pub fn normalize(lots: &mut [LotLine]) {
        let code = |c: &mut Option<String>| *c = c.take().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        for l in lots {
            code(&mut l.lot);
            code(&mut l.bin);
            code(&mut l.expiry);
        }
    }

    /// The same `quantity` units put into `bin`: those `lots` name, and the rest that none names.
    pub fn into_bin(lots: &[LotLine], quantity: Decimal, bin: &Option<String>) -> Vec<LotLine> {
        let mut out = lots.to_vec();
        let rest = quantity.abs() - out.iter().map(|l| l.quantity).sum::<Decimal>();
        if rest > Decimal::ZERO && bin.is_some() {
            out.push(LotLine { quantity: rest, ..Default::default() });
        }
        out.iter_mut().for_each(|l| l.bin.clone_from(bin));
        out
    }

    /// What is left of `lots` once the units `taken` are gone (matched by lot and bin, then a lot named without
    /// its bin by lot): what a sold line can still bring back.
    pub fn minus(lots: &[LotLine], taken: &[LotLine]) -> Vec<LotLine> {
        let mut out = lots.to_vec();
        let mut rest: Vec<Decimal> = taken.iter().map(|t| t.quantity).collect();
        for same_bin in [true, false] {
            for (t, q) in taken.iter().zip(rest.iter_mut()) {
                for l in out.iter_mut().filter(|l| l.lot == t.lot && (!same_bin || l.bin == t.bin)) {
                    let x = (*q).min(l.quantity);
                    (l.quantity, *q) = (l.quantity - x, *q - x);
                }
            }
        }
        out.retain(|l| l.quantity > Decimal::ZERO);
        out
    }

    /// The first `quantity` units of `lots` (a partial return of a line: what comes back by default).
    pub fn first(lots: &[LotLine], quantity: Decimal) -> Vec<LotLine> {
        let mut left = quantity;
        let mut out = Vec::new();
        for l in lots {
            if left <= Decimal::ZERO {
                break;
            }
            let q = l.quantity.min(left);
            left -= q;
            out.push(LotLine { quantity: q, ..l.clone() });
        }
        out
    }

    /// The units `lots` hold, saturating: `check` refuses a quantity beyond the limit, which must not overflow first.
    pub fn total<'a>(lots: impl IntoIterator<Item = &'a LotLine>) -> Decimal {
        lots.into_iter().fold(Decimal::ZERO, |a, l| a.saturating_add(l.quantity))
    }

    /// The shape: a lot or serial of at most 40 printable characters, a bin of at most 20, a positive
    /// quantity, an expiry date.
    pub fn check(lots: &[LotLine], e: &mut Errors, prefix: &str) {
        if lots.len() > 1000 {
            e.add(prefix.trim_end_matches('.'), "too_many");
        }
        let ok = |x: &Option<String>, n: usize| {
            x.as_ref().is_none_or(|x| x.chars().count() <= n && !x.chars().any(char::is_control))
        };
        for (i, l) in lots.iter().enumerate() {
            if !ok(&l.lot, 40) {
                e.add(format!("{prefix}{i}.lot"), "invalid");
            }
            if !ok(&l.bin, 20) {
                e.add(format!("{prefix}{i}.bin"), "invalid");
            }
            if l.quantity <= Decimal::ZERO {
                e.add(format!("{prefix}{i}.quantity"), "out_of_range");
            } else {
                e.decimal(&format!("{prefix}{i}.quantity"), l.quantity, Decimal::ZERO, Decimal::from(MAX), 4);
            }
            if l.expiry.as_deref().is_some_and(|d| v::parse_date(d).is_none()) {
                e.add(format!("{prefix}{i}.expiry"), "invalid_date");
            }
        }
    }
}

/// A reorder point at one location (docs/ITEMS.md "Reorder points").
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ReorderRule {
    pub location_id: Uuid,
    /// Low when the location holds this much or less.
    pub level: Decimal,
    /// What to order (default: the level itself).
    pub quantity: Option<Decimal>,
}

impl Default for ItemData {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: None,
            sku: None,
            item_type: "S".into(),
            unit_code: "C62".into(),
            price: Decimal::ZERO,
            currency: "AED".into(),
            tax_category: "S".into(),
            exemption_code: None,
            hs_code: None,
            service_code: None,
            cost: None,
            track_stock: false,
            lead_time_days: None,
            safety_days: None,
            reorder_level: None,
            reorder_quantity: None,
            reorder: Vec::new(),
            supplier: None,
            excise: None,
            archived: false,
            category: None,
            barcode: None,
            tracking: "none".into(),
            components: Vec::new(),
            weight: None,
            custom_fields: Default::default(),
            tourist_refund_excluded: false,
            sales_account: None,
            purchase_account: None,
            dims: Default::default(),
        }
    }
}

const MAX: i64 = 1_000_000_000;

impl ItemData {
    pub fn normalize(&mut self) {
        self.item_type = self.item_type.to_ascii_uppercase();
        self.unit_code = self.unit_code.to_ascii_uppercase();
        self.currency = self.currency.to_ascii_uppercase();
        self.tax_category = self.tax_category.to_ascii_uppercase();
        // People type HS codes with dots or spaces (8471.30.00).
        self.hs_code = self
            .hs_code
            .take()
            .map(|h| h.chars().filter(char::is_ascii_alphanumeric).collect())
            .filter(|h: &String| !h.is_empty());
        if let Some(sup) = &mut self.supplier {
            sup.normalize();
        }
        self.supplier = self.supplier.take().filter(|s| !s.name.is_empty());
        self.category = self.category.take().map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
        if self.tax_category != "E" {
            self.exemption_code = None;
        }
        self.barcode = self.barcode.take().map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
        self.service_code = self.service_code.take().map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
        self.tracking = self.tracking.trim().to_ascii_lowercase();
        if self.tracking.is_empty() || !self.track_stock {
            self.tracking = "none".into();
        }
    }

    /// A kit: no stock of its own, its sale issues its components.
    pub fn is_kit(&self) -> bool {
        !self.track_stock && !self.components.is_empty()
    }

    /// Field errors, so suggestions can carry them without failing the whole request.
    pub fn errors(&self) -> Vec<(String, &'static str)> {
        let mut e = Errors::default();
        e.text("name", &self.name, 1, 200);
        e.opt_text("description", &self.description, 1000);
        e.opt_text("sku", &self.sku, 64);
        if !ITEM_TYPES.contains(&self.item_type.as_str()) {
            e.add("item_type", "invalid");
        }
        if !v::is_unit(&self.unit_code) {
            e.add("unit_code", "invalid"); // ibr-cl-23
        }
        e.decimal("price", self.price, Decimal::ZERO, Decimal::from(MAX), 4);
        if !v::is_currency(&self.currency) {
            e.add("currency", "invalid");
        }
        if !calc::CATEGORIES.contains(&self.tax_category.as_str()) {
            e.add("tax_category", "invalid");
        }
        e.opt(
            "hs_code",
            &self.hs_code,
            |h| (4..=12).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_digit()),
            "invalid",
        );
        e.opt_text("service_code", &self.service_code, 50);
        if let Some(c) = self.cost {
            e.decimal("cost", c, Decimal::ZERO, Decimal::from(MAX), 4);
        }
        let max = Decimal::from(MAX);
        if let Some(r) = self.reorder_level {
            e.decimal("reorder_level", r, Decimal::ZERO, max, 4);
        }
        if let Some(q) = self.reorder_quantity {
            e.decimal("reorder_quantity", q, Decimal::new(1, 4), max, 4);
        }
        if self.reorder.len() > 100 {
            e.add("reorder", "too_many");
        }
        for (i, r) in self.reorder.iter().enumerate() {
            if self.reorder[..i].iter().any(|x| x.location_id == r.location_id) {
                e.add(format!("reorder.{i}.location_id"), "invalid");
            }
            e.decimal(&format!("reorder.{i}.level"), r.level, Decimal::ZERO, max, 4);
            if let Some(q) = r.quantity {
                e.decimal(&format!("reorder.{i}.quantity"), q, Decimal::new(1, 4), max, 4);
            }
        }
        if let Some(sup) = &self.supplier {
            sup.check(&mut e, "supplier.");
        }
        if self.track_stock && self.item_type == "S" {
            e.add("track_stock", "invalid"); // services carry no stock
        }
        if let Some(x) = &self.excise {
            x.check(&mut e);
            if !self.track_stock {
                e.add("track_stock", "required"); // excise events are read from stock movements
            }
        }
        e.opt_text("category", &self.category, 60);
        if self.tax_category == "E"
            && !self.exemption_code.as_deref().is_some_and(|c| invoices::EXEMPTION_CODES.contains(&c))
        {
            e.add("exemption_code", "required");
        }
        e.opt("barcode", &self.barcode, |b| b.len() <= 64 && b.bytes().all(|c| c.is_ascii_graphic()), "invalid");
        if !TRACKING.contains(&self.tracking.as_str()) {
            e.add("tracking", "invalid");
        }
        if self.components.len() > 50 {
            e.add("components", "too_many");
        }
        for (i, c) in self.components.iter().enumerate() {
            if self.components[..i].iter().any(|x| x.item_id == c.item_id) {
                e.add(format!("components.{i}.item_id"), "invalid");
            }
            if c.quantity <= Decimal::ZERO {
                e.add(format!("components.{i}.quantity"), "out_of_range");
            } else {
                e.decimal(&format!("components.{i}.quantity"), c.quantity, Decimal::ZERO, max, 4);
            }
        }
        if !self.components.is_empty() && (self.item_type == "S" || self.excise.is_some()) {
            // Services carry no stock; excise goods are produced and consumed through their excise events.
            e.add("components", "invalid");
        }
        if let Some(w) = self.weight {
            e.decimal("weight", w, Decimal::ZERO, max, 4);
        }
        e.0
    }

    pub fn validate(&self) -> AppResult<()> {
        let e = self.errors();
        if e.is_empty() { Ok(()) } else { Err(AppError::Validation(e)) }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Item {
    pub id: Uuid,
    #[serde(flatten)]
    pub data: ItemData,
    pub created_at: String,
    pub updated_at: String,
}

fn item_from_row(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Item> {
    let id: Uuid = r.get("id");
    Ok(Item {
        id,
        data: open_doc(&ctx.dek, "items", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: rfc3339(r.get("created_at")),
        updated_at: rfc3339(r.get("updated_at")),
    })
}

/// Every item of the company (archived ones included), sorted by name.
pub async fn load_items(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Item>> {
    items_on(&st.db, ctx).await
}

async fn items_on(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<Vec<Item>> {
    let rows = sqlx::query("SELECT id, data, created_at, updated_at FROM items WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_all(db)
        .await?;
    let mut out = rows.iter().map(|r| item_from_row(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    out.sort_by_key(|i| i.data.name.to_lowercase());
    Ok(out)
}

pub async fn load_item(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Item> {
    let r = sqlx::query("SELECT id, data, created_at, updated_at FROM items WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    item_from_row(ctx, &r)
}

/// Validates and stores items in one transaction (API, bulk save of AI suggestions, agent).
pub async fn insert_items(st: &AppState, ctx: &CompanyCtx, list: Vec<ItemData>) -> AppResult<Vec<Item>> {
    ctx.require(Role::Accountant)?;
    let mut errors = Vec::new();
    let mut list = list;
    let prefix = list.len() > 1;
    let fields = crate::custom_fields::load(st, ctx).await?;
    for (i, d) in list.iter_mut().enumerate() {
        d.normalize();
        if let Some(x) = &d.excise {
            x.check_report(st, ctx).await?
        }
        let mut found = d.errors();
        let mode = crate::custom_fields::Mode::Create;
        match crate::custom_fields::check_values(st, ctx, &fields, "item", &mut d.custom_fields, mode).await {
            Err(AppError::Validation(v)) => found.extend(v),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        for (field, code) in found {
            errors.push((if prefix { format!("items.{i}.{field}") } else { field }, code));
        }
    }
    if !errors.is_empty() {
        return Err(AppError::Validation(errors));
    }
    check_rule_locations(st, ctx, &list).await?;
    check_ledger_fields(st, ctx, &list, None).await?;
    crate::assembly::check_components(st, ctx, &list, &[]).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut out = Vec::new();
    for data in list {
        let id = Uuid::now_v7();
        let now: OffsetDateTime =
            sqlx::query_scalar("INSERT INTO items (id, company_id, data) VALUES ($1, $2, $3) RETURNING created_at")
                .bind(id)
                .bind(ctx.id)
                .bind(seal_doc(&ctx.dek, "items", id, &data))
                .fetch_one(&mut *tx)
                .await?;
        out.push(Item { id, data, created_at: rfc3339(now), updated_at: rfc3339(now) });
    }
    ctx.audit_tx(&mut tx, "item.created", json!({ "item_ids": out.iter().map(|i| i.id).collect::<Vec<_>>() })).await?;
    tx.commit().await?;
    for i in &out {
        crate::rules::emit(st, ctx.id, "item", i.id, "created", &[], &[]).await;
    }
    Ok(out)
}

/// An item's sales account is an income account of the chart, its purchase account an expense account, its dimensions
/// active values of the company's (B115, B116). `old`: the item an edit changes.
async fn check_ledger_fields(
    st: &AppState,
    ctx: &CompanyCtx,
    list: &[ItemData],
    old: Option<&ItemData>,
) -> AppResult<()> {
    let accounts = list.iter().any(|d| d.sales_account.is_some() || d.purchase_account.is_some());
    if !accounts && list.iter().all(|d| d.dims.is_empty()) {
        return Ok(());
    }
    let chart = ledger::Chart::load(st, ctx).await?;
    let all = crate::dimensions::keeping(&crate::dimensions::load(st, ctx).await?, old.map(|o| &o.dims));
    let prefix = |i: usize, f: &str| if list.len() > 1 { format!("items.{i}.{f}") } else { f.to_string() };
    let mut e = Errors::default();
    for (i, d) in list.iter().enumerate() {
        for (field, account, kind) in [
            ("sales_account", &d.sales_account, ledger::AccountType::Income),
            ("purchase_account", &d.purchase_account, ledger::AccountType::Expense),
        ] {
            if account.as_ref().is_some_and(|a| !chart.0.get(a).is_some_and(|x| x.kind == kind)) {
                e.add(prefix(i, field), "invalid");
            }
        }
        crate::dimensions::check(&all, &d.dims, &prefix(i, "dims"), None, &mut e);
    }
    e.finish()
}

/// Reorder points must name locations of this company.
async fn check_rule_locations(st: &AppState, ctx: &CompanyCtx, list: &[ItemData]) -> AppResult<()> {
    if list.iter().all(|d| d.reorder.is_empty()) {
        return Ok(());
    }
    let locations = inventory::load_locations(st, ctx).await?;
    let mut e = Errors::default();
    for (i, d) in list.iter().enumerate() {
        for (j, r) in d.reorder.iter().enumerate() {
            if !locations.iter().any(|l| l.id == r.location_id) {
                let field = format!("reorder.{j}.location_id");
                e.add(if list.len() > 1 { format!("items.{i}.{field}") } else { field }, "invalid");
            }
        }
    }
    e.finish()
}

// ---------------------------------------------------------------------------
// Stock movements and valuation
// ---------------------------------------------------------------------------

/// The part of a receipt billed by one purchase. A single delivery can arrive
/// before or after several invoices. Quantity and AED value belong to this link.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReceiptBill {
    pub expense_id: Uuid,
    pub quantity: Decimal,
    pub amount: Decimal,
    pub part: usize,
    /// The units of the bill's line up to and including these, and all it bills: stock costs what the bill charges for
    /// them (IAS 2.10-11). Links saved without it keep the receipt's price, the difference stays in the bill's account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billed: Option<(Decimal, Decimal)>,
    /// The receipt's `MovementData::exchange_rate`. Links saved without it take the bill's whole difference as price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<Decimal>,
    /// The receipt's share in the order currency, read with its AED share (MovementData::shares).
    #[serde(skip)]
    pub foreign: Option<Decimal>,
    #[serde(skip)]
    pub legacy_cash: bool,
}

impl ReceiptBill {
    /// AED the units cost on `bill`, rounded cumulatively over the line so its links add up to it.
    pub(crate) fn cost(&self, bill: &StoredExpense) -> Decimal {
        self.share(ledger::part_cost(&bill.data, self.part))
    }

    /// The same without VAT.
    pub(crate) fn net(&self, bill: &expenses::ExpenseData) -> Decimal {
        self.share(bill.parts().get(self.part).map_or(Decimal::ZERO, |p| p.totals().net_aed))
    }

    fn share(&self, line: Decimal) -> Decimal {
        let Some((through, of)) = self.billed.filter(|b| b.1 > Decimal::ZERO) else { return self.amount };
        round2(line * through / of) - round2(line * (through - self.quantity) / of)
    }

    /// What `bill` charges for the units above or below the price they came in at on `received`, from the day both are
    /// in the books, less its `exchange` part.
    pub(crate) fn price(&self, bill: &StoredExpense, received: Date) -> Option<(Date, Decimal)> {
        self.billed.filter(|_| !bill.data.credit_note)?;
        let exchange = self.exchange(bill, received).map_or(Decimal::ZERO, |x| x.1);
        let difference = self.cost(bill) - self.amount - exchange;
        (!difference.is_zero()).then_some((bill.data.tax_point()?.max(received), difference))
    }

    /// Goods cost what they are worth at the rate of the day they come in; until their bill is entered they are owed in
    /// its currency, and what the rate moved by then is an exchange difference of that day (IAS 21.21-22, 28). Billed
    /// first, they cost what the bill booked.
    pub(crate) fn exchange(&self, bill: &StoredExpense, received: Date) -> Option<(Date, Decimal)> {
        self.billed.filter(|_| !bill.data.credit_note && bill.data.currency != "AED")?;
        let (rate, day) = (self.rate?, bill.data.tax_point().filter(|d| *d > received)?);
        let cost = self.cost(bill);
        // At the order price keep the receipt's own rounding, even for one share of a delivery.
        // Reprice in the order currency first. Only blocked tax has just an AED amount here.
        let part = bill.data.parts().into_iter().nth(self.part)?;
        let net = self.share(part.net_amount);
        let goods = if self.foreign == Some(net) { self.amount } else { round2(net * rate) };
        let tax = cost - self.share(part.totals().net_aed);
        let exchange = cost - goods - round2((tax * rate).checked_div(bill.data.fx())?);
        (!exchange.is_zero()).then_some((day, exchange))
    }

    /// What each advance paid before `bill` (`ledger::paid_ahead`) does to the units' cost, from the day they are in, the
    /// bill is booked and the advance is applied: what it adds to the bill's cost of them, and its part of `exchange`, which
    /// goes: units paid ahead cost what was paid and were never owed at the bill's rate (IFRIC 22.8). Money given once the
    /// units were in settles what was owed for them: what it adds is an exchange difference too (IAS 21.28).
    pub(crate) fn ahead(&self, bill: &StoredExpense, received: Date) -> Vec<(Date, Decimal, Decimal)> {
        let Some(from) = bill.data.tax_point() else { return Vec::new() };
        let exchange = self.exchange(bill, received).map_or(Decimal::ZERO, |x| x.1);
        let (mut part, mut gone) = (Decimal::ZERO, Decimal::ZERO);
        let list = ledger::paid_ahead(bill).into_iter().map(|a| {
            let (day, added) = (a.day.max(from).max(received), self.of_lines(bill, &a.added));
            if a.paid.is_some_and(|on| on > received) {
                return (day, added, -added);
            }
            part += a.part;
            let through = round2(exchange * part);
            (day, added, through - std::mem::replace(&mut gone, through))
        });
        list.filter(|x| !x.1.is_zero() || !x.2.is_zero()).collect()
    }

    /// The units' share of `lines`, amounts by line of `bill`. A receipt that keeps its own price has the part of the whole
    /// bill that it cost.
    fn of_lines(&self, bill: &StoredExpense, lines: &[Decimal]) -> Decimal {
        if self.billed.is_some() {
            return lines.get(self.part).map_or(Decimal::ZERO, |x| self.share(*x));
        }
        let cost: Decimal = (0..lines.len()).map(|part| ledger::part_cost(&bill.data, part)).sum();
        let part = self.amount.checked_div(cost).unwrap_or_default().min(Decimal::ONE);
        round2(lines.iter().sum::<Decimal>() * part)
    }

    /// Everything the bill changes of the price the units came in at: `price` and `ahead`.
    fn prices(&self, bill: &StoredExpense, received: Date) -> Vec<(Date, Decimal)> {
        let ahead = self.ahead(bill, received).into_iter().map(|(day, added, back)| (day, added + back));
        self.price(bill, received).into_iter().chain(ahead.filter(|x| !x.1.is_zero())).collect()
    }

    /// The exchange differences of the units: `exchange`, and what advances take back of it (`ahead`).
    fn exchanges(&self, bill: &StoredExpense, received: Date) -> Vec<(Date, Decimal)> {
        let back = self.ahead(bill, received).into_iter().map(|(day, _, back)| (day, -back));
        self.exchange(bill, received).into_iter().chain(back.filter(|x| !x.1.is_zero())).collect()
    }

    /// The same link once its bill's lines are where `lines` says (`purchasing::kept_lines`). A line that is gone no longer
    /// says what the units cost: they keep the price they came in at.
    pub(crate) fn moved(mut self, lines: &[Option<usize>]) -> Self {
        match lines.get(self.part).copied().flatten() {
            _ if self.legacy_cash => {}
            Some(part) => self.part = part,
            None => self.billed = None,
        }
        self
    }

    /// The share of each advance on its application day, even for units still on their way.
    fn advances(&self, bill: &StoredExpense) -> Vec<(Date, Decimal)> {
        let Some(from) = bill.data.tax_point() else { return Vec::new() };
        ledger::paid_ahead(bill)
            .into_iter()
            .map(|a| (a.day.max(from), self.of_lines(bill, &a.added)))
            .filter(|x| !x.1.is_zero())
            .collect()
    }

    /// The cost of receipt `id` that `bill` clears.
    fn linked(&self, bill: &StoredExpense, id: Uuid, date: Date, memo: String) -> Option<LinkedCost> {
        let amount = self.cost(bill);
        let advances = self.advances(bill);
        (amount > Decimal::ZERO || !advances.is_empty()).then_some(LinkedCost {
            id,
            bill: bill.id,
            date,
            amount,
            advances,
            part: self.part,
            legacy: self.legacy_cash,
            landed_number: None,
            memo,
        })
    }
}

/// A stored movement (encrypted in `stock_movements.data`). Sales are derived from invoices.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct MovementData {
    pub value: Option<Decimal>,
    pub supplier_excise_declaration: Option<crate::excise::Declaration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_paid_per_unit: Option<Decimal>,
    /// opening | receipt | adjustment | move | value
    pub kind: String,
    pub date: String,
    /// Positive for opening and receipts; signed for adjustments (negative = write-off).
    pub quantity: Decimal,
    /// AED per unit for opening stock and receipts. Adjustments use the current average.
    pub unit_cost: Option<Decimal>,
    /// Allocated by the purchase order, never supplied by a movement request.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub receipt_bills: Vec<ReceiptBill>,
    /// The purchase this receipt came with (its cost was booked to cost of sales).
    pub expense_id: Option<Uuid>,
    pub reason: Option<String>,
    /// Where the units are; recorded before locations existed: the main location.
    pub location_id: Option<Uuid>,
    /// Excise goods only: what the movement is for excise (`excise::MOVEMENT_EVENTS`), e.g. an import.
    pub excise: Option<String>,
    /// The customs declaration of an import (FAF PermitNo, String[20]).
    pub permit_no: Option<String>,
    /// Batches, serials and bins of the units (`LotLine`); for a move, where they are taken from.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<LotLine>,
    /// A move: the bin of the same location the units go to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_bin: Option<String>,
    /// Tracking dimension values of an adjustment's or write-down's cost (B115); left out, its location's.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
    /// Opening stock whose value the opening journal (the previous app's trial balance) has on 1200 already: it posts none.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub in_journal: bool,
    /// Set on every new import and production: production is absorbed in 5180, not owed to a supplier, and the duty is
    /// shared with units already sold short. A movement without it keeps the entries it was recorded with.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub excise_by_units: bool,
    /// AED per unit a write-down reached, kept by the server: what comes in before it later changes the amount written
    /// off, not what a unit is worth (IAS 2.9). A write-down without it keeps its amount.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written_to: Option<Decimal>,
    /// AED per unit of its order's currency on the day of a receipt, which `unit_cost` was worked out at; kept by the
    /// server (`purchasing::receive_po`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange_rate: Option<Decimal>,
    /// What the receipt costs in its order's currency; kept by the server. `unit_cost` is rounded, this is not (`worth`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreign: Option<Decimal>,
    /// Taken back (`take_back`), set by the server: it moves no stock and only the item's history shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taken_back: Option<TakenBack>,
    /// The entry this one took the place of (the first of several), kept by the server: a count approved since counted its
    /// units (`ensure_uncounted`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first: Option<Uuid>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TakenBack {
    pub at: String,
    pub by: String,
    pub reason: String,
    /// AED its own entry changed the stock by.
    pub value: Decimal,
    /// "Corrections by adjusting entries only" was on: the books keep that entry with its reversal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reversed: bool,
}

impl MovementData {
    fn event_kind(&self) -> EventKind {
        match self.kind.as_str() {
            "opening" => EventKind::Opening,
            "receipt" => EventKind::Receipt,
            "move" => EventKind::Move,
            "value" => EventKind::Value,
            _ => EventKind::Adjustment,
        }
    }

    /// Made here (`excise_by_units`), not bought.
    fn produced(&self) -> bool {
        self.excise_by_units && self.excise.as_deref() == Some("production")
    }

    /// AED the units came in at. In another currency: the line's amount at its rate, rounded once (IAS 21.21).
    pub(crate) fn worth(&self) -> Decimal {
        match (self.foreign, self.exchange_rate) {
            (Some(amount), Some(rate)) => round2(amount * rate),
            _ => round2(self.quantity * self.unit_cost.unwrap_or_default()),
        }
    }

    /// The same per unit, not rounded.
    pub(crate) fn unit_worth(&self) -> Option<Decimal> {
        self.foreign.and_then(|_| self.worth().checked_div(self.quantity)).or(self.unit_cost)
    }

    /// AED per unit of the order's currency that the receipt is owed at.
    fn owed_rate(&self) -> Option<Decimal> {
        self.foreign.and_then(|amount| self.worth().checked_div(amount)).or(self.exchange_rate)
    }

    /// Manual and earlier whole-receipt links keep their original valuation.
    pub(crate) fn shares(&self) -> Vec<ReceiptBill> {
        if let Some(expense_id) = self.expense_id {
            return vec![ReceiptBill {
                expense_id,
                quantity: self.quantity,
                amount: self.worth(),
                part: 0,
                billed: None,
                rate: None,
                foreign: None,
                legacy_cash: true,
            }];
        }
        let mut shares = self.receipt_bills.clone();
        if let Some(unit) = self.foreign.and_then(|a| a.checked_div(self.quantity)) {
            let mut used = Decimal::ZERO;
            for b in &mut shares {
                b.foreign = Some(round2((used + b.quantity) * unit) - round2(used * unit));
                used += b.quantity;
            }
        }
        shares
    }

    fn validate(&mut self) -> AppResult<()> {
        let mut e = Errors::default();
        if !MOVEMENT_KINDS.contains(&self.kind.as_str()) {
            e.add("kind", "invalid");
        }
        if v::parse_date(&self.date).is_none() {
            e.add("date", if self.date.is_empty() { "required" } else { "invalid_date" });
        }
        let max = Decimal::from(MAX);
        LotLine::normalize(&mut self.lots);
        LotLine::check(&self.lots, &mut e, "lots.");
        self.to_bin = self.to_bin.take().map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
        if self.kind != "move" {
            self.to_bin = None;
        }
        if self.kind != "value" {
            self.value = None;
        }
        self.in_journal &= self.kind == "opening";
        if self.kind == "value" {
            self.unit_cost = None;
            self.expense_id = None;
            if !self.quantity.is_zero() {
                e.add("quantity", "out_of_range");
            }
            let amount = self.value.unwrap_or_default();
            if amount.is_zero() {
                e.add("value", "required");
            } else {
                e.decimal("value", amount, -max, max, 2);
            }
            e.text("reason", self.reason.as_deref().unwrap_or(""), 1, 500);
        } else if self.kind == "move" {
            // Between bins of one location: no value, no ledger, no excise event.
            self.unit_cost = None;
            self.expense_id = None;
            self.excise = None;
            if self.quantity <= Decimal::ZERO {
                e.add("quantity", "out_of_range");
            } else {
                e.decimal("quantity", self.quantity, Decimal::ZERO, max, 4);
            }
            match &self.to_bin {
                None => e.add("to_bin", "required"),
                Some(b) if b.chars().count() > 20 => e.add("to_bin", "invalid"),
                Some(_) => {}
            }
            e.opt_text("reason", &self.reason, 500);
        } else if self.kind == "adjustment" {
            self.unit_cost = None;
            self.expense_id = None;
            if self.quantity.is_zero() {
                e.add("quantity", "out_of_range");
            } else {
                e.decimal("quantity", self.quantity, -max, max, 4);
            }
            e.text("reason", self.reason.as_deref().unwrap_or(""), 1, 500);
        } else {
            if self.quantity <= Decimal::ZERO {
                e.add("quantity", "out_of_range");
            } else {
                e.decimal("quantity", self.quantity, Decimal::ZERO, max, 4);
            }
            match self.unit_cost {
                None => e.add("unit_cost", "required"),
                Some(c) => e.decimal("unit_cost", c, Decimal::ZERO, max, 4),
            }
            e.opt_text("reason", &self.reason, 500);
            if self.kind == "opening" {
                self.expense_id = None;
            }
            if self.excise.as_deref() == Some("production") && self.expense_id.is_some() {
                e.add("expense_id", "invalid"); // made here: no supplier charged it
            }
        }
        self.permit_no = self.permit_no.take().map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        e.opt_text("permit_no", &self.permit_no, 20);
        if let Some(x) = &self.excise
            && !crate::excise::movement_event_ok(&self.kind, self.quantity, x)
        {
            e.add("excise", "invalid");
        }
        if LotLine::total(&self.lots) > self.quantity.abs() {
            e.add("lots", "mismatch");
        }
        e.finish()
    }
}

/// Declaration order is the same-day order of `value`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Opening,
    Receipt,
    /// Units leaving (−) or reaching (+) a location on a transfer: no change of company stock or value.
    Transfer,
    /// Units moved between bins of one location (put-away, picking): quantities per bin only.
    Move,
    /// Components consumed (−) or a finished item produced (+) by an assembly order (`unit_cost` set on +).
    Assembly,
    /// Excise on goods that stay in stock, capitalised (value only, `unit_cost` holds the AED amount).
    Excise,
    /// Cost of digital tax stamps applied to the goods, capitalised (value only, like `Excise`).
    Stamps,
    /// Freight, duty, insurance or clearing allocated to received goods (value only, like `Excise`).
    Landed,
    /// What the supplier's bill charges for a receipt above or below the price it came in at (value only): the stock
    /// takes the share it would hold had the receipt come in at the bill's price (`Trace`).
    Price,
    Adjustment,
    Return,
    Sale,
    /// Goods handed over on a delivery note (docs/SALES-ORDERS.md): a sale's cost at the delivery date; the
    /// invoice that bills them later moves nothing.
    Delivery,
    /// A write-down to net realisable value or its reversal (value only): last of its day, so it values the units
    /// left at the end of the day (IAS 2.9), not those sold that day.
    Value,
}

impl EventKind {
    fn value_only(self) -> bool {
        matches!(self, EventKind::Excise | EventKind::Stamps | EventKind::Landed | EventKind::Price)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LandedReceipt {
    pub id: Uuid,
    pub largest_remainder: bool,
}

/// One change of quantity, stored or derived. `quantity` is signed: + in, − out.
#[derive(Clone, Debug)]
pub struct Event {
    pub date: Date,
    /// A transfer's send or receipt sequence. Older legs and other sources sort by source id.
    pub transfer_order: Option<i64>,
    pub kind: EventKind,
    pub quantity: Decimal,
    pub unit_cost: Option<Decimal>,
    /// The value per unit a write-down reached (`MovementData::written_to`).
    pub written_to: Option<Decimal>,
    pub location: Uuid,
    pub source_id: Uuid,
    pub reference: String,
    /// Its cost is in the books by itself: on the receipt's purchase, or in the opening journal (`MovementData::in_journal`).
    pub expense_linked: bool,
    /// Made here (`MovementData::excise_by_units`), not bought. A price or landed cost: of a component, whose own entry
    /// owes it and books it as cost of sales.
    pub produced: bool,
    /// Which batches, serials and bins the units are (quantities positive); the rest has none.
    pub lots: Vec<LotLine>,
    /// The stock this cost belongs to: a receipt (its movement id), or a transfer for duty in transit.
    pub receipt: Option<LandedReceipt>,
    /// The tracking dimension values of its cost (B115): a sale's are its invoice line's, a movement's its own.
    pub dims: crate::dimensions::Dims,
}

/// An event after valuation: `value` is the signed AED change of the stock account.
#[derive(Serialize, Clone, Debug)]
pub struct Applied {
    #[serde(serialize_with = "ymd")]
    pub date: Date,
    pub kind: EventKind,
    pub quantity: Decimal,
    pub unit_cost: Decimal,
    pub value: Decimal,
    pub on_hand: Decimal,
    /// The average cost after it: the company's, or the location's once costs are kept per location.
    pub average: Decimal,
    pub location_id: Uuid,
    /// Units at `location_id` after this event.
    pub location_on_hand: Decimal,
    pub source_id: Uuid,
    pub reference: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<LotLine>,
    #[serde(skip)]
    pub expense_linked: bool,
    #[serde(skip)]
    pub produced: bool,
    /// Part of `value` that corrects cost of sales: a receipt settling units sold before they arrived.
    #[serde(skip)]
    pub variance: Decimal,
    /// Part of a supplier's price, or of a cost taken back, that changed the write-down of the units held, not their value.
    #[serde(skip)]
    pub written_down: Decimal,
    /// The costing pool it changed (`Valuation::pools`).
    #[serde(skip)]
    pub pool: Uuid,
    /// Of a supplier's price or another cost: what it changed of each pool's value and of its write-down.
    #[serde(skip)]
    pub priced: Vec<(Uuid, Decimal, Decimal)>,
    /// The receipt such a cost belongs to (`Event::receipt`).
    #[serde(skip)]
    pub receipt: Option<Uuid>,
    /// The documents its units left with and the units of each: of goods taken back, and of goods that came in after they
    /// were sold.
    #[serde(skip)]
    pub back: Vec<(Uuid, Decimal)>,
    #[serde(skip)]
    pub dims: crate::dimensions::Dims,
}

impl Applied {
    /// The signed quantity per (bin, lot) this event moved at its location; what no lot line names has neither.
    pub fn parts(&self) -> Vec<(Option<&str>, Option<&str>, Decimal)> {
        let sign = if self.quantity < Decimal::ZERO { -Decimal::ONE } else { Decimal::ONE };
        let mut rest = self.quantity.abs();
        let mut out: Vec<(Option<&str>, Option<&str>, Decimal)> =
            self.lots.iter().map(|l| (l.bin.as_deref(), l.lot.as_deref(), sign * l.quantity)).collect();
        rest -= self.lots.iter().map(|l| l.quantity).sum::<Decimal>();
        if !rest.is_zero() {
            out.push((None, None, sign * rest));
        }
        out
    }
}

/// Dates as YYYY-MM-DD (the `time` crate's default serialisation is a tuple).
fn ymd<S: serde::Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(d)
}

/// What each unit of a pool carries of one receipt still to be priced by its bill. Both mix with other units like the
/// average cost does.
#[derive(Clone, Copy, Debug, Default)]
struct Trace {
    /// The receipt's units.
    units: Decimal,
    /// They were here at a write-down. Units mix, so all of its loss is theirs to change.
    written_down: bool,
}

type Traces = BTreeMap<Uuid, Trace>;

/// `traces` of `held` units after `units` more came in that carry `new`.
fn mix(traces: &mut Traces, held: Decimal, new: &Traces, units: Decimal) {
    for id in new.keys() {
        traces.entry(*id).or_default();
    }
    for (id, t) in traces {
        let n = new.get(id).copied().unwrap_or_default();
        t.units = (held * t.units + units * n.units) / (held + units);
        t.written_down |= n.written_down;
    }
}

/// Units a document took out: what they cost by now, the write-down they left with and the receipts in them.
#[derive(Clone, Debug, Default)]
struct Left {
    units: Decimal,
    cost: Decimal,
    written_down: Decimal,
    traces: Traces,
}

/// Every sale and delivery by its document, for the credit notes that take goods back (`Links::returns`). Their cost
/// follows what corrects cost of sales later, so a sale credited in full leaves none of it behind. All of them are
/// kept, credited or not: they share a later cost in this order, which a credit note issued since must not change.
#[derive(Default)]
struct Sold(BTreeMap<Uuid, Left>);

impl Sold {
    fn add(&mut self, source: Uuid, units: Decimal, cost: Decimal, written_down: Decimal, traces: &Traces) {
        let l = self.0.entry(source).or_default();
        mix(&mut l.traces, l.units, traces, units);
        (l.units, l.cost) = (l.units + units, l.cost + cost);
        l.written_down += written_down;
    }

    /// Up to `quantity` units back from the documents in `from`, by their units on each, at the cost they left at. `short`:
    /// what each still owes where they come back (`Pool::short`); those come back first and carry no write-down, as they
    /// were not there when it was made. Returns how many of them with the units.
    /// `units_of` takes the units of each document.
    fn take_back(
        &mut self,
        from: &[(Uuid, Decimal)],
        quantity: Decimal,
        short: &[(Uuid, Decimal)],
        units_of: &mut Vec<(Uuid, Decimal)>,
    ) -> (Left, Decimal) {
        let all: Decimal = from.iter().map(|f| f.1).sum();
        let (mut out, mut through) = (Left::default(), Decimal::ZERO);
        let mut owed: BTreeMap<Uuid, Decimal> = BTreeMap::new();
        for (source, n) in short {
            *owed.entry(*source).or_default() += *n;
        }
        let mut never_here = Decimal::ZERO;
        // Twice: what one of them no longer has comes from the others.
        for (source, units) in from.iter().chain(from) {
            through += *units;
            let want = if through < all { (quantity * through / all).round_dp(4) } else { quantity } - out.units;
            let Some(l) = self.0.get_mut(source) else { continue };
            let n = want.min(l.units);
            if n <= Decimal::ZERO {
                continue;
            }
            units_of.push((*source, n));
            let cost = round2(l.cost * (l.units - n) / l.units);
            let owes = owed.entry(*source).or_default();
            let (here, back) = (l.units - *owes, n.min(*owes));
            let written_down =
                if here > Decimal::ZERO { round2(l.written_down * (here - (n - back)) / here) } else { l.written_down };
            (*owes, never_here) = (*owes - back, never_here + back);
            mix(&mut out.traces, out.units, &l.traces, n);
            (out.units, out.cost) = (out.units + n, out.cost + l.cost - cost);
            out.written_down += l.written_down - written_down;
            (l.units, l.cost, l.written_down) = (l.units - n, cost, written_down);
        }
        (out, never_here)
    }

    /// Units sold short (`covered`, by document) are those that came in now: their sales take the difference to what they
    /// were costed at, and carry `new` instead of `old`.
    fn settle(&mut self, covered: &[(Uuid, Decimal)], variance: Decimal, old: &Traces, new: &Traces) {
        let all: Decimal = covered.iter().map(|c| c.1).sum();
        let mut through = Decimal::ZERO;
        for (source, units) in covered {
            let before = round2(variance * through / all);
            through += *units;
            let share = round2(variance * through / all) - before;
            let Some(l) = self.0.get_mut(source).filter(|l| l.units > Decimal::ZERO) else { continue };
            l.cost = (l.cost - share).max(Decimal::ZERO);
            let part = (*units / l.units).min(Decimal::ONE);
            for id in new.keys() {
                l.traces.entry(*id).or_default();
            }
            for (id, t) in &mut l.traces {
                let of = |traces: &Traces| traces.get(id).map_or(Decimal::ZERO, |t| t.units);
                t.units = (t.units + part * (of(new) - of(old))).max(Decimal::ZERO);
                t.written_down &= part < Decimal::ONE;
            }
        }
    }
}

/// Quantity, value and average cost of one costing pool: the whole company, or (once costs are kept per
/// location) one location or one transfer in transit.
#[derive(Clone, Debug, Default)]
pub struct Pool {
    pub qty: Decimal,
    pub val: Decimal,
    pub avg: Decimal,
    written_down: Decimal,
    traces: Traces,
    /// Units given out that it did not have, by document, oldest first.
    short: Vec<(Uuid, Decimal)>,
}

impl Valuation {
    /// What write-downs took off the units still held.
    pub(crate) fn written_down(&self) -> Decimal {
        self.pools.values().map(|p| p.written_down).sum()
    }
}

impl Pool {
    fn take_loss(&mut self, units: Decimal) -> Decimal {
        if self.qty <= Decimal::ZERO || units <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let loss = round2(self.written_down * units.min(self.qty) / self.qty);
        self.written_down -= loss;
        loss
    }

    /// Whether the units of `t` are held at what they were written down to, or were when the last of them left.
    fn at_nrv(&self, t: &Trace) -> bool {
        t.written_down && (self.qty <= Decimal::ZERO || self.written_down > Decimal::ZERO)
    }

    /// What units leaving carry of its receipts; `written_down`: they leave at a value a later price does not change.
    fn carried(&self) -> Traces {
        self.traces.iter().map(|(id, t)| (*id, Trace { written_down: self.at_nrv(t), ..*t })).collect()
    }

    /// `units` go out for `source`: those it does not have are owed by the next to come in.
    fn owe(&mut self, source: Uuid, units: Decimal) {
        let short = units - self.qty.clamp(Decimal::ZERO, units);
        if short > Decimal::ZERO {
            self.short.push((source, short));
        }
    }

    /// The units short that `units` coming in replace: those of `own` documents first, then the oldest.
    fn cover(&mut self, units: Decimal, own: &[(Uuid, Decimal)]) -> Vec<(Uuid, Decimal)> {
        let mut left = units.min(-self.qty);
        let mut out = Vec::new();
        for mine in [true, false] {
            for (source, n) in self.short.iter_mut().filter(|s| !mine || own.iter().any(|o| o.0 == s.0)) {
                let k = left.min(*n);
                if k > Decimal::ZERO {
                    (*n, left) = (*n - k, left - k);
                    out.push((*source, k));
                }
            }
        }
        self.short.retain(|s| s.1 > Decimal::ZERO);
        out
    }

    /// Units coming in at `unit_cost` (value `change`), carrying `traces`. Units sold before they arrived were costed at the
    /// average of the day; this cost settles them and the difference corrects cost of sales (IAS 2.34), so
    /// the value stays quantity × average. Units still short keep the average they were sold at. `own`: the documents
    /// that gave out these very units (a return). Returns the variance and the units it settled, by document.
    fn inflow(
        &mut self,
        quantity: Decimal,
        unit_cost: Decimal,
        change: Decimal,
        traces: &Traces,
        own: &[(Uuid, Decimal)],
        sold: &mut Sold,
    ) -> (Decimal, Vec<(Uuid, Decimal)>) {
        let after = self.qty + quantity;
        let covered = self.cover(quantity, own);
        let old = if covered.is_empty() { Traces::new() } else { self.traces.clone() };
        if self.qty > Decimal::ZERO {
            mix(&mut self.traces, self.qty, traces, quantity);
        } else if after >= Decimal::ZERO {
            self.traces.clone_from(traces);
        }
        let variance = if self.qty < Decimal::ZERO {
            if after >= Decimal::ZERO {
                self.avg = unit_cost;
            }
            round2(after * self.avg) - (self.val + change)
        } else {
            self.avg = if self.qty.is_zero() { unit_cost } else { (self.val + change) / after };
            Decimal::ZERO
        };
        self.qty = after;
        self.val += change + variance;
        sold.settle(&covered, variance, &old, traces);
        (variance, covered)
    }

    /// Value of `quantity` (signed) leaving or returning at the average; the last units clear the value exactly,
    /// so no cents linger. `exact`: what stays is worth its quantity at the average, so issues never add up their own
    /// roundings; before that rule each was rounded by itself.
    fn at_average(&self, quantity: Decimal, exact: bool) -> Decimal {
        let after = self.qty + quantity;
        if exact || after.is_zero() { round2(after * self.avg) - self.val } else { round2(quantity * self.avg) }
    }

    /// `quantity` (signed) leaves for, or comes back from, `source` at the average. Returns the change of the value.
    fn at_cost(&mut self, source: Uuid, quantity: Decimal, exact: bool) -> Decimal {
        let change = self.at_average(quantity, exact);
        if quantity < Decimal::ZERO {
            self.owe(source, -quantity);
            self.take_loss(-quantity);
        } else {
            self.cover(quantity, &[]);
        }
        self.qty += quantity;
        self.val += change;
        change
    }

    /// `amount` (negative) comes off the units' cost: off their write-down first, as they are held at what they will sell
    /// for (IAS 2.9), then off the value, never below zero. Returns the change of the value and of the write-down.
    fn lower(&mut self, amount: Decimal) -> (Decimal, Decimal) {
        let written_down = amount.max(-self.written_down);
        self.written_down += written_down;
        if !written_down.is_zero() && self.written_down.is_zero() {
            self.traces.values_mut().for_each(|t| t.written_down = false);
        }
        ((amount - written_down).max(-self.val.max(Decimal::ZERO)), written_down)
    }

    /// The bill of receipt `r` makes its units cost `per_unit` more, `share` in all for those here. Units written down
    /// are held at what they will sell for, not at cost (IAS 2.9): their write-down takes the change, as far as it
    /// goes, and those sold short since are owed at that value (`exact`; before that rule at their average like others).
    /// Returns the change of the value and of the write-down.
    fn reprice(&mut self, r: Uuid, per_unit: Decimal, share: Decimal, exact: bool) -> (Decimal, Decimal) {
        let here = self.traces.get(&r).is_some_and(|t| self.at_nrv(t));
        if self.qty <= Decimal::ZERO {
            if here && exact {
                return (Decimal::ZERO, Decimal::ZERO);
            }
            // Units short are owed at the average they were sold at.
            self.avg += per_unit;
            self.val += share;
            return (share, Decimal::ZERO);
        }
        let written_down = if here { share.max(-self.written_down) } else { Decimal::ZERO };
        self.written_down += written_down;
        if here && exact && self.written_down.is_zero() {
            // Nothing is written down any more: the units are at cost again.
            self.traces.values_mut().for_each(|t| t.written_down = false);
        }
        // A cheaper bill never takes the stock below nothing.
        let change = (share - written_down).max(-self.val.max(Decimal::ZERO));
        self.val += change;
        self.avg = self.val / self.qty;
        (change, written_down)
    }
}

/// What an assembly order took of a component.
#[derive(Clone, Debug, Default)]
pub(crate) struct Used {
    /// AED they cost.
    value: Decimal,
    /// The component's units of each receipt still to be priced, by average (`Trace`), and of each with a landed cost,
    /// first in, first out (`Fifo`).
    priced: Vec<(Uuid, Decimal)>,
    landed: Vec<(Uuid, Decimal)>,
    /// Its share of each bill and landed cost of those receipts since, for what it made: a cost is rounded once over the
    /// stock, the sales and the orders that hold its units.
    later: Vec<Event>,
}

impl Used {
    fn share(&mut self, of: &Event, amount: Decimal) {
        if !amount.is_zero() {
            self.later.push(Event { unit_cost: Some(amount), produced: true, ..of.clone() });
        }
    }
}

/// What one finished unit of an assembly order carries of its components' receipts, as `Used`.
#[derive(Default)]
struct Made {
    /// AED all its units cost: the components as valued now, with the labour. `None`: as frozen on the order.
    cost: Option<Decimal>,
    priced: BTreeMap<Uuid, Decimal>,
    landed: BTreeMap<Uuid, Decimal>,
}

/// What the valuation of an item takes from other documents and items.
#[derive(Default)]
struct Links {
    /// `ledger::Rules::credited`: what happens from this day on follows the rules for goods returned at the cost they
    /// left at, for roundings that never add up and for finished goods that carry their components' cost.
    rules_from: Option<Date>,
    /// Per credit note: the documents its goods left with and their units on each.
    returns: HashMap<Uuid, Vec<(Uuid, Decimal)>>,
    /// Per assembly order that made the item.
    made: HashMap<Uuid, Made>,
}

impl Links {
    fn current(&self, day: Date) -> bool {
        self.rules_from.is_none_or(|from| day >= from)
    }

    /// The documents the goods of `e` left with, when it brings back goods of a sale.
    fn origins(&self, e: &Event) -> &[(Uuid, Decimal)] {
        let back = e.kind == EventKind::Return && e.quantity > Decimal::ZERO && self.current(e.date);
        self.returns.get(&e.source_id).filter(|_| back).map(Vec::as_slice).unwrap_or_default()
    }
}

/// Lot details read from the movements: the expiry the first receipt stated, and when it first came in.
#[derive(Serialize, Clone, Debug)]
pub struct LotInfo {
    #[serde(serialize_with = "ymd_opt")]
    pub expiry: Option<Date>,
    #[serde(serialize_with = "ymd")]
    pub received: Date,
}

fn ymd_opt<S: serde::Serializer>(d: &Option<Date>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => s.collect_str(d),
        None => s.serialize_none(),
    }
}

/// Units at one place: (location, bin, lot).
pub type Place = (Uuid, Option<String>, Option<String>);

#[derive(Serialize, Clone, Debug, Default)]
pub struct Valuation {
    /// Company-wide, units in transit included.
    pub on_hand: Decimal,
    pub average: Decimal,
    pub value: Decimal,
    /// Units per location (transfers sent but not received are in none of them).
    pub locations: BTreeMap<Uuid, Decimal>,
    pub history: Vec<Applied>,
    /// Units per location, bin and lot (non-zero only).
    #[serde(skip)]
    pub places: BTreeMap<Place, Decimal>,
    #[serde(skip)]
    pub lot_info: BTreeMap<String, LotInfo>,
    /// Costing pools: one (`Uuid::nil()`) for the company, or per location and transfer in transit once
    /// averages are kept per location (`per_location`).
    #[serde(skip)]
    pub pools: BTreeMap<Uuid, Pool>,
    #[serde(skip)]
    pub per_location: bool,
    /// Per assembly order, what it took of the item.
    #[serde(skip)]
    pub(crate) used: BTreeMap<Uuid, Used>,
}

impl Valuation {
    pub fn in_transit(&self) -> Decimal {
        self.on_hand - self.locations.values().copied().sum::<Decimal>()
    }
    pub fn at(&self, location: Uuid) -> Decimal {
        self.locations.get(&location).copied().unwrap_or_default()
    }
    /// The average cost units leave `location` at.
    pub fn average_at(&self, location: Uuid) -> Decimal {
        match self.per_location {
            true => self.pools.get(&location).map_or(self.average, |p| p.avg.round_dp(4)),
            false => self.average,
        }
    }
}

/// Weighted moving average (IAS 2.25, 2.27): one average per item for the whole company, or from
/// `per_location_from` on, one per location (docs/ITEMS.md "Valuation"). Same-day events apply opening →
/// receipts → transfers → bin moves → assemblies → value-only costs → adjustments → returns → sales, each kind
/// in the order its sources were created (ids are UUIDv7), except transfers in the order of the actual legs and goods
/// returned on the day they were sold, which come back after the sale. `start_average`
/// (the catalogue cost) values sales made before the first receipt.
pub fn value(events: Vec<Event>, start_average: Decimal) -> Valuation {
    value_with(events, start_average, None)
}

pub fn value_with(events: Vec<Event>, start_average: Decimal, per_location_from: Option<Date>) -> Valuation {
    value_pools(events, start_average, per_location_from, true, &Links::default())
}

fn value_pools(
    mut events: Vec<Event>,
    start_average: Decimal,
    per_location_from: Option<Date>,
    largest_remainder: bool,
    links: &Links,
) -> Valuation {
    // The duty sorts right after its transfer's dispatch, whose leg sequence it takes.
    let dispatched: BTreeMap<Uuid, Option<i64>> = events
        .iter()
        .filter(|e| e.kind == EventKind::Transfer && e.quantity < Decimal::ZERO)
        .map(|e| (e.source_id, e.transfer_order))
        .collect();
    // With separate cost pools the duty changes the transfer's value after dispatch and before
    // receipt, including when both legs fall on the same day. One company-wide average keeps its order.
    let transit_duty = |e: &Event| {
        e.kind == EventKind::Excise
            && dispatched.contains_key(&e.source_id)
            && e.receipt.is_some()
            && per_location_from.is_some_and(|d| e.date >= d)
    };
    let sold_on: HashMap<Uuid, Date> = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::Sale | EventKind::Delivery))
        .map(|e| (e.source_id, e.date))
        .collect();
    events.sort_by_key(|e| {
        let (kind, order, leg) = if transit_duty(e) {
            (EventKind::Transfer, dispatched.get(&e.source_id).copied().flatten(), 1)
        } else if links.origins(e).iter().any(|o| sold_on.get(&o.0) == Some(&e.date)) {
            (EventKind::Delivery, Some(i64::MAX), 0)
        } else if e.kind == EventKind::Transfer && e.quantity > Decimal::ZERO {
            (EventKind::Transfer, e.transfer_order, 2)
        } else {
            (e.kind, e.transfer_order, 0)
        };
        (e.date, kind as u8, order, e.source_id, leg)
    });
    let company = Uuid::nil();
    let mut pools: BTreeMap<Uuid, Pool> =
        BTreeMap::from([(company, Pool { avg: start_average, ..Default::default() })]);
    let mut split = false;
    let mut qty = Decimal::ZERO;
    let mut locations: BTreeMap<Uuid, Decimal> = BTreeMap::new();
    // Units sent on each transfer and not received yet.
    let mut transit: BTreeMap<Uuid, Decimal> = BTreeMap::new();
    let mut places: BTreeMap<Place, Decimal> = BTreeMap::new();
    let mut lot_info: BTreeMap<String, LotInfo> = BTreeMap::new();
    let mut history = Vec::with_capacity(events.len());
    // The receipts value-only costs belong to, and which of their units are where (`Fifo`).
    let landed = events.iter().filter(|e| e.kind != EventKind::Price);
    let watched: BTreeSet<Uuid> = landed.filter_map(|e| e.receipt.map(|r| r.id)).collect();
    // The receipts bills still have to price (`Trace`): their units, and how many bills.
    let mut unpriced: BTreeMap<Uuid, (Decimal, usize)> = BTreeMap::new();
    for r in events.iter().filter(|e| e.kind == EventKind::Price).filter_map(|e| e.receipt) {
        unpriced.entry(r.id).or_default().1 += 1;
    }
    let made = links.made.iter().map(|(id, m)| (*id, &m.landed)).collect();
    let mut fifo = Fifo { made, ..Default::default() };
    let mut sold = Sold::default();
    let mut used: BTreeMap<Uuid, Used> = BTreeMap::new();
    for e in events {
        if !split && per_location_from.is_some_and(|d| e.date >= d) {
            split = true;
            pools = split_pool(pools.remove(&company).unwrap_or_default(), &locations, &transit, largest_remainder);
        }
        // A location (or transfer) without a pool yet starts at the company's current average.
        let new_pool = |pools: &BTreeMap<Uuid, Pool>| {
            let (q, v) = pools.values().fold((Decimal::ZERO, Decimal::ZERO), |(q, v), p| (q + p.qty, v + p.val));
            if q > Decimal::ZERO {
                let mut traces = Traces::new();
                for p in pools.values() {
                    for (id, t) in &p.traces {
                        traces.entry(*id).or_default().units += p.qty * t.units / q;
                    }
                }
                return Pool { avg: v / q, traces, ..Default::default() };
            }
            pools.values().last().map_or(Pool { avg: start_average, ..Default::default() }, |p| Pool {
                avg: p.avg,
                traces: p.traces.clone(),
                ..Default::default()
            })
        };
        let key = if transit_duty(&e) {
            e.source_id
        } else if split {
            e.location
        } else {
            company
        };
        if !pools.contains_key(&key) {
            let pool = new_pool(&pools);
            pools.insert(key, pool);
        }
        let mut variance = Decimal::ZERO;
        let mut written_down = Decimal::ZERO;
        let (mut priced, mut settled) = (Vec::new(), Vec::new());
        let (unit_cost, change) = match e.kind {
            EventKind::Move => (pools[&key].avg, Decimal::ZERO),
            EventKind::Transfer if !split => (pools[&key].avg, Decimal::ZERO),
            // Per location: the units take the cost they left with into transit, and from there to the destination.
            EventKind::Transfer => {
                let (from, to) =
                    if e.quantity < Decimal::ZERO { (e.location, e.source_id) } else { (e.source_id, e.location) };
                let q = e.quantity.abs();
                let source = pools.get(&from).cloned().unwrap_or_else(|| new_pool(&pools));
                let moved = -source.at_average(-q, links.current(e.date));
                let p = pools.entry(from).or_insert_with(|| source.clone());
                p.owe(e.source_id, q);
                let loss = p.take_loss(q);
                p.qty -= q;
                p.val -= moved;
                let start = Pool { avg: source.avg, traces: source.traces.clone(), ..Default::default() };
                let unit = if q.is_zero() { source.avg } else { moved / q };
                let dest = pools.entry(to).or_insert(start);
                (variance, settled) = dest.inflow(q, unit, moved, &source.traces, &[], &mut sold);
                if !loss.is_zero() {
                    dest.written_down += round2(loss * dest.qty.clamp(Decimal::ZERO, q) / q);
                }
                (unit, Decimal::ZERO)
            }
            // Added to the value of the units on hand; with none on hand nothing is capitalised. The cost of one
            // receipt is split once, on its date: the share of its receipt's units still held joins the stock where they
            // are and moves with the average from then on; the share of those gone is cost of sales (IAS 2.34,
            // `item_postings`).
            EventKind::Value => {
                let p = pools.get_mut(&key).expect("pool");
                let amount = match e.written_to.filter(|_| p.qty > Decimal::ZERO) {
                    Some(unit) => round2(unit * p.qty - p.val),
                    None => e.unit_cost.unwrap_or_default(),
                };
                // IAS 2.33: only the loss on units still held is reversible.
                let change = if p.qty > Decimal::ZERO {
                    let change = amount.max(-p.val.max(Decimal::ZERO)).min(p.written_down);
                    p.val += change;
                    p.written_down -= change;
                    for t in p.traces.values_mut() {
                        t.written_down = change < Decimal::ZERO || t.written_down && !p.written_down.is_zero();
                    }
                    p.avg = p.val / p.qty;
                    change
                } else {
                    Decimal::ZERO
                };
                (amount, change)
            }
            // The bill's price of a receipt: every pool takes what it would hold had the units come in at it.
            EventKind::Price => {
                let amount = e.unit_cost.unwrap_or_default();
                let r = e.receipt.map_or(e.source_id, |r| r.id);
                let (received, bills) = unpriced.get_mut(&r).expect("counted above");
                let (mut through, mut change) = (Decimal::ZERO, Decimal::ZERO);
                for (pool, p) in pools.iter_mut().filter(|_| *received > Decimal::ZERO) {
                    let Some(per_unit) = p.traces.get(&r).map(|t| amount * t.units / *received) else { continue };
                    // Rounded cumulatively, so that units all held take the whole amount.
                    let share = round2(through + per_unit * p.qty) - round2(through);
                    through += per_unit * p.qty;
                    let (value, loss) = p.reprice(r, per_unit, share, links.current(e.date));
                    (change, written_down) = (change + value, written_down + loss);
                    priced.push((*pool, value, loss));
                }
                for (source, l) in sold.0.iter_mut().filter(|_| *received > Decimal::ZERO) {
                    let Some(t) = l.traces.get(&r).copied() else { continue };
                    let mut units = l.units;
                    if t.written_down {
                        // Those sold short are owed at the value written down to, whatever the bill says.
                        let short = pools.values().flat_map(|p| &p.short).filter(|s| s.0 == *source);
                        units = (units - short.map(|s| s.1).sum::<Decimal>()).max(Decimal::ZERO);
                    }
                    let next = through + amount * t.units / *received * units;
                    let share = round2(next) - round2(through);
                    // As `Pool::reprice`: what left written down comes back at that value, with the loss it has by then.
                    let loss = if t.written_down { share.max(-l.written_down) } else { Decimal::ZERO };
                    l.written_down += loss;
                    l.cost = (l.cost + share - loss).max(Decimal::ZERO);
                    through = next;
                }
                for u in used.values_mut().filter(|_| *received > Decimal::ZERO) {
                    let Some((_, units)) = u.priced.iter().find(|p| p.0 == r) else { continue };
                    let next = through + amount * units / *received;
                    u.share(&e, round2(next) - round2(through));
                    through = next;
                }
                *bills -= 1;
                if *bills == 0 {
                    pools.values_mut().for_each(|p| _ = p.traces.remove(&r));
                    sold.0.values_mut().for_each(|l| _ = l.traces.remove(&r));
                }
                (amount, change)
            }
            k if k.value_only() => {
                let amount = e.unit_cost.unwrap_or_default();
                let shares: Vec<(Uuid, Decimal)> = match e.receipt.filter(|r| !dispatched.contains_key(&r.id)) {
                    None => vec![(key, round2(amount))],
                    Some(LandedReceipt { id: r, largest_remainder }) => {
                        let received: Decimal = history
                            .iter()
                            .filter(|a: &&Applied| matches!(a.kind, EventKind::Receipt | EventKind::Assembly))
                            .filter(|a| a.quantity > Decimal::ZERO)
                            .map(|a| fifo.part(Some(a.source_id), r) * a.quantity)
                            .sum();
                        let at = fifo.held(r, e.date);
                        let weights: Vec<Decimal> = at.iter().map(|(_, n)| *n).collect();
                        let kept: Decimal = weights.iter().sum();
                        // What excise adds to units already sold stays in its own account.
                        if received > Decimal::ZERO && e.kind == EventKind::Landed {
                            let mut through = amount * kept / received;
                            let mut share = |layers: &Layers| {
                                let before = round2(through);
                                through += amount * fifo.units_of(layers, r) / received;
                                round2(through) - before
                            };
                            for (source, layers) in &fifo.sold {
                                let share = share(layers);
                                if let Some(l) = sold.0.get_mut(source) {
                                    // As `Pool::lower`: a lower cost is less of a loss first.
                                    let lower = share < Decimal::ZERO && links.current(e.date);
                                    let loss = if lower { share.max(-l.written_down) } else { Decimal::ZERO };
                                    l.written_down += loss;
                                    l.cost = (l.cost + share - loss).max(Decimal::ZERO);
                                }
                            }
                            for (order, layers) in &fifo.used {
                                let share = share(layers);
                                if let Some(u) = used.get_mut(order) {
                                    u.share(&e, share);
                                }
                            }
                        }
                        let part =
                            if received > Decimal::ZERO { round2(amount * kept / received) } else { Decimal::ZERO };
                        let places = at.iter().map(|(p, _)| if split { *p } else { company });
                        places.zip(crate::assembly::pool_shares(part, &weights, largest_remainder)).collect()
                    }
                };
                let mut change = Decimal::ZERO;
                for (pool, share) in shares {
                    if let Some(p) = pools.get_mut(&pool).filter(|p| p.qty > Decimal::ZERO) {
                        let (value, loss) = match share < Decimal::ZERO && links.current(e.date) {
                            true => p.lower(share),
                            false => (share, Decimal::ZERO),
                        };
                        p.val += value;
                        p.avg = p.val / p.qty;
                        (change, written_down) = (change + value, written_down + loss);
                        priced.push((pool, value, loss));
                    }
                }
                (amount, change)
            }
            EventKind::Opening | EventKind::Receipt | EventKind::Assembly if e.quantity > Decimal::ZERO => {
                let p = pools.get_mut(&key).expect("pool");
                let made = links.made.get(&e.source_id);
                let cost = made.and_then(|m| m.cost).map(|cost| cost / e.quantity);
                let c = cost.or(e.unit_cost).unwrap_or(p.avg);
                let change = round2(e.quantity * c);
                let mut traces = Traces::new();
                for (r, units) in made.iter().flat_map(|m| &m.priced) {
                    if let Some((received, _)) = unpriced.get_mut(r) {
                        *received += units * e.quantity;
                        traces.insert(*r, Trace { units: *units, written_down: false });
                    }
                }
                if e.kind == EventKind::Receipt
                    && let Some((received, _)) = unpriced.get_mut(&e.source_id)
                {
                    *received += e.quantity;
                    traces.insert(e.source_id, Trace { units: Decimal::ONE, written_down: false });
                }
                (variance, settled) = p.inflow(e.quantity, c, change, &traces, &[], &mut sold);
                (c, change)
            }
            // Goods of a sale come back at the cost they left at, with their write-down; any beyond it at the average.
            EventKind::Return if !links.origins(&e).is_empty() => {
                let from = links.origins(&e);
                let p = pools.get_mut(&key).expect("pool");
                let (back, short) = sold.take_back(from, e.quantity, &p.short, &mut settled);
                let mut change = back.cost;
                if back.units > Decimal::ZERO {
                    let unit = back.cost / back.units;
                    variance = p.inflow(back.units, unit, back.cost, &back.traces, from, &mut sold).0;
                    let here = back.units - short;
                    if here > Decimal::ZERO {
                        p.written_down += round2(back.written_down * p.qty.clamp(Decimal::ZERO, here) / here);
                    }
                }
                if e.quantity > back.units {
                    change += p.at_cost(e.source_id, e.quantity - back.units, true);
                }
                (change / e.quantity, change)
            }
            _ => {
                let p = pools.get_mut(&key).expect("pool");
                let sale = matches!(e.kind, EventKind::Sale | EventKind::Delivery);
                let out = e.quantity < Decimal::ZERO && (sale || e.kind == EventKind::Assembly);
                let carried = if out { p.carried() } else { Traces::new() };
                let loss = p.written_down;
                let change = p.at_cost(e.source_id, e.quantity, links.current(e.date));
                if out && sale {
                    sold.add(e.source_id, -e.quantity, -change, loss - p.written_down, &carried);
                } else if out {
                    let priced = carried.iter().filter(|(_, t)| !t.written_down && !t.units.is_zero());
                    let priced = priced.map(|(r, t)| (*r, -e.quantity * t.units)).collect();
                    used.insert(e.source_id, Used { value: -change, priced, ..Default::default() });
                }
                (p.avg, change)
            }
        };
        if e.produced && e.kind.value_only() && change.is_zero() && written_down.is_zero() {
            continue; // a component's cost that reached none of these units
        }
        // Quantities: company-wide (transfers and bin moves change none), per location, per bin and lot.
        if !matches!(e.kind, EventKind::Transfer | EventKind::Move) {
            qty += e.quantity;
        }
        if e.kind == EventKind::Transfer {
            *transit.entry(e.source_id).or_default() -= e.quantity;
        }
        let here = locations.entry(e.location).or_default();
        if e.kind != EventKind::Move {
            *here += e.quantity;
        }
        let location_on_hand = *here;
        if !watched.is_empty() {
            let named = if links.current(e.date) { e.lots.as_slice() } else { &[] };
            fifo.apply(&e, &watched, links.origins(&e), named);
        }
        let applied = Applied {
            date: e.date,
            kind: e.kind,
            quantity: e.quantity,
            unit_cost: unit_cost.round_dp(4),
            value: change + variance,
            variance,
            written_down,
            pool: key,
            priced,
            receipt: e.receipt.map(|r| r.id),
            back: settled,
            on_hand: qty,
            average: pools.get(&key).map_or(start_average, |p| p.avg).round_dp(4),
            location_id: e.location,
            location_on_hand,
            source_id: e.source_id,
            reference: e.reference,
            lots: e.lots,
            expense_linked: e.expense_linked,
            produced: e.produced,
            dims: e.dims,
        };
        for (bin, lot, q) in applied.parts() {
            *places.entry((e.location, bin.map(str::to_string), lot.map(str::to_string))).or_default() += q;
        }
        if applied.quantity > Decimal::ZERO && !matches!(e.kind, EventKind::Transfer | EventKind::Move) {
            for l in &applied.lots {
                let Some(lot) = &l.lot else { continue };
                let info = lot_info.entry(lot.clone()).or_insert(LotInfo { expiry: None, received: e.date });
                if info.expiry.is_none() {
                    info.expiry = l.expiry.as_deref().and_then(v::parse_date);
                }
            }
        }
        history.push(applied);
    }
    for (order, u) in &mut used {
        let Some(units) = fifo.used.get(order) else { continue };
        u.landed = watched.iter().map(|r| (*r, fifo.units_of(units, *r))).filter(|l| l.1 > Decimal::ZERO).collect();
    }
    places.retain(|_, q| !q.is_zero());
    let value: Decimal = pools.values().map(|p| p.val).sum();
    let average = match split {
        false => pools.get(&company).map_or(start_average, |p| p.avg),
        true if qty > Decimal::ZERO => value / qty,
        true => history.last().map_or(start_average, |a| a.average),
    };
    Valuation {
        on_hand: qty,
        average: average.round_dp(4),
        value: round2(value),
        locations,
        history,
        places,
        lot_info,
        pools,
        per_location: split,
        used,
    }
}

/// The receipt units came in with (`None`: any other) and their batch or serial there (`Fifo::lots`; 0: none).
type Tag = (Option<Uuid>, usize);

/// Units by what they came in with, oldest first.
type Layers = VecDeque<(Tag, Decimal)>;

/// Which units of the landed costs' receipts are where, first in, first out, like the remaining valuation layers
/// a landed cost is applied to elsewhere: per place (a location, or a transfer in transit) with what it gave out
/// without having it (one debt per outflow, oldest first); a transfer carries the units it takes. Units given out
/// short carry their debt's id until the next units in fill it, and are those units from then on wherever they
/// went (sold, sent elsewhere): a backorder filled by a receipt and returned brings back that receipt's units.
/// A batch or serial that is named goes out and comes back as a unit of a receipt that brought it, if one is there.
/// Sales and deliveries keep their units, latest last, so a customer return brings back those of its own sale, first
/// sold first, else the units sold last; the day's returns come back after its sales. Write-offs, assemblies and
/// transfers never come back; the units an assembly made carry its order's id, for the receipts in them (`made`).
#[derive(Default)]
struct Fifo<'a> {
    places: BTreeMap<Uuid, (Layers, Layers)>,
    /// By document.
    sold: Vec<(Uuid, Layers)>,
    returns: Vec<Back>,
    debts: u128,
    /// The number of each batch and serial, from 1.
    lots: HashMap<String, usize>,
    /// Per assembly order: the units of each receipt in one unit it made, and the units it took of this item.
    made: HashMap<Uuid, &'a BTreeMap<Uuid, Decimal>>,
    used: BTreeMap<Uuid, Layers>,
}

/// Units of batches and serials (`Fifo::lots`).
type Named = Vec<(usize, Decimal)>;

/// A customer return waiting for the end of its day.
struct Back {
    date: Date,
    place: Uuid,
    units: Decimal,
    /// The documents they were sold with.
    from: Vec<Uuid>,
    named: Named,
}

fn push(list: &mut Layers, tag: Tag, n: Decimal) {
    match list.back_mut() {
        Some((t, m)) if *t == tag => *m += n,
        _ => list.push_back((tag, n)),
    }
}

/// Up to `q` units off `list`, oldest first (`newest`: the other end), and how many it lacked.
fn pop(list: &mut Layers, mut q: Decimal, newest: bool) -> (Vec<(Tag, Decimal)>, Decimal) {
    let mut out = Vec::new();
    while q > Decimal::ZERO {
        let Some((tag, n)) = (if newest { list.back_mut() } else { list.front_mut() }) else { break };
        let t = q.min(*n);
        out.push((*tag, t));
        (*n, q) = (*n - t, q - t);
        if n.is_zero() {
            if newest {
                list.pop_back()
            } else {
                list.pop_front()
            };
        }
    }
    (out, q)
}

/// The units of `named` in `list`, taken off both.
fn pick(list: &mut Layers, named: &mut Named) -> Vec<(Tag, Decimal)> {
    let mut out = Vec::new();
    for (lot, q) in named {
        for (tag, n) in list.iter_mut().filter(|l| l.0.1 == *lot) {
            let t = (*q).min(*n);
            if t > Decimal::ZERO {
                (*n, *q) = (*n - t, *q - t);
                out.push((*tag, t));
            }
        }
    }
    list.retain(|l| !l.1.is_zero());
    out
}

fn count(units: &[(Tag, Decimal)]) -> Decimal {
    units.iter().map(|u| u.1).sum()
}

impl Fifo<'_> {
    /// Units of receipt `r` in one unit of the layer `tag`.
    fn part(&self, tag: Option<Uuid>, r: Uuid) -> Decimal {
        match tag {
            Some(id) if id == r => Decimal::ONE,
            Some(id) => self.made.get(&id).and_then(|m| m.get(&r)).copied().unwrap_or_default(),
            None => Decimal::ZERO,
        }
    }

    /// The units of receipt `r` in `layers`.
    fn units_of(&self, layers: &Layers, r: Uuid) -> Decimal {
        layers.iter().map(|((tag, _), n)| self.part(*tag, r) * n).sum()
    }

    fn named(&self, lots: &[LotLine]) -> Named {
        lots.iter().filter_map(|l| Some((*self.lots.get(l.lot.as_ref()?)?, l.quantity))).collect()
    }

    fn take(&mut self, place: Uuid, q: Decimal, mut named: Named) -> Layers {
        let (units, short) = self.places.entry(place).or_default();
        let mut out = pick(units, &mut named);
        let (oldest, missing) = pop(units, q - count(&out), false);
        out.extend(oldest);
        if missing > Decimal::ZERO {
            self.debts += 1;
            let debt = (Some(Uuid::from_u128(self.debts)), 0); // never a receipt's id (those are v7)
            short.push_back((debt, missing));
            out.push((debt, missing));
        }
        out.into()
    }

    fn put(&mut self, place: Uuid, mut units: Layers) {
        let (list, short) = self.places.entry(place).or_default();
        // Its own units given out short coming back (a return, a transfer back) cancel their debt.
        for (tag, n) in &mut units {
            if let Some(d) = short.iter_mut().find(|d| d.0 == *tag) {
                let c = d.1.min(*n);
                (d.1, *n) = (d.1 - c, *n - c);
            }
        }
        short.retain(|d| d.1 > Decimal::ZERO);
        let mut filled = Vec::new();
        for (tag, n) in units {
            let (debts, rest) = pop(short, n, false);
            filled.extend(debts.into_iter().map(|(debt, k)| (debt, tag, k)));
            if rest > Decimal::ZERO {
                push(list, tag, rest);
            }
        }
        for (debt, tag, k) in filled {
            self.retag(debt, tag, k);
        }
    }

    /// `k` units given out short under `debt` are `tag`'s units, wherever they are now.
    fn retag(&mut self, debt: Tag, tag: Tag, mut k: Decimal) {
        for list in self.sold.iter_mut().map(|(_, l)| l).chain(self.places.values_mut().map(|(l, _)| l)) {
            let mut i = 0;
            while i < list.len() && k > Decimal::ZERO {
                if list[i].0 == debt {
                    let t = k.min(list[i].1);
                    if t < list[i].1 {
                        list[i].1 -= t;
                        list.insert(i, (tag, t));
                        i += 1;
                    } else {
                        list[i].0 = tag;
                    }
                    k -= t;
                }
                i += 1;
            }
        }
    }

    /// Returns of an earlier day: of their own sale the batches and serials named, then the units sold first, else those
    /// sold last, come back in the order they were sold.
    fn settle(&mut self, date: Date) {
        if self.returns.first().is_some_and(|r| r.date < date) {
            for Back { place, units: mut q, from, mut named, .. } in std::mem::take(&mut self.returns) {
                let mut units = Layers::new();
                for own in [true, false] {
                    let sale = |s: &(Uuid, Layers)| own == from.contains(&s.0);
                    for (_, list) in self.sold.iter_mut().rev().filter(|s| sale(s)) {
                        let back = pick(list, &mut named);
                        q -= count(&back);
                        units.extend(back);
                    }
                    if own {
                        for (_, list) in self.sold.iter_mut().filter(|s| sale(s)) {
                            let (back, missing) = pop(list, q, false);
                            units.extend(back);
                            q = missing;
                        }
                    } else {
                        for (_, list) in self.sold.iter_mut().rev().filter(|s| sale(s)) {
                            let (back, missing) = pop(list, q, true);
                            back.into_iter().for_each(|u| units.push_front(u));
                            q = missing;
                        }
                    }
                }
                self.sold.retain(|s| !s.1.is_empty());
                units.push_front(((None, 0), q));
                self.put(place, units);
            }
        }
    }

    /// After `e`'s quantities are applied.
    fn apply(&mut self, e: &Event, watched: &BTreeSet<Uuid>, from: &[(Uuid, Decimal)], lots: &[LotLine]) {
        self.settle(e.date);
        let named = self.named(lots);
        let (q, inflow) = (e.quantity.abs(), e.quantity > Decimal::ZERO);
        match e.kind {
            _ if q.is_zero() => {}
            EventKind::Move => {}
            EventKind::Transfer => {
                let (from, to) = if inflow { (e.source_id, e.location) } else { (e.location, e.source_id) };
                let units = self.take(from, q, named);
                self.put(to, units);
            }
            EventKind::Return | EventKind::Sale | EventKind::Delivery if inflow => {
                let from = from.iter().map(|o| o.0).collect();
                self.returns.push(Back { date: e.date, place: e.location, units: q, from, named });
            }
            EventKind::Return | EventKind::Sale | EventKind::Delivery => {
                let units = self.take(e.location, q, named);
                if self.sold.last().is_none_or(|s| s.0 != e.source_id) {
                    self.sold.push((e.source_id, Layers::new()));
                }
                let list = &mut self.sold.last_mut().expect("pushed above").1;
                units.into_iter().for_each(|(tag, n)| push(list, tag, n));
            }
            _ if inflow => {
                let receipt = e.kind == EventKind::Receipt && watched.contains(&e.source_id);
                let tag = (receipt || self.made.contains_key(&e.source_id)).then_some(e.source_id);
                let (mut units, mut rest) = (Layers::new(), q);
                for l in &e.lots {
                    let Some(lot) = &l.lot else { continue };
                    let next = self.lots.len() + 1;
                    let lot = *self.lots.entry(lot.clone()).or_insert(next);
                    let n = l.quantity.min(rest);
                    push(&mut units, (tag, lot), n);
                    rest -= n;
                }
                push(&mut units, (tag, 0), rest);
                self.put(e.location, units);
            }
            _ => {
                let units = self.take(e.location, q, named);
                if e.kind == EventKind::Assembly {
                    self.used.insert(e.source_id, units);
                }
            }
        }
    }

    /// The units of receipt `r` held on `date`, per place.
    fn held(&mut self, r: Uuid, date: Date) -> Vec<(Uuid, Decimal)> {
        self.settle(date);
        self.places
            .iter()
            .map(|(p, (units, _))| (*p, self.units_of(units, r)))
            .filter(|(_, n)| *n > Decimal::ZERO)
            .collect()
    }
}

/// The company pool split into one per location and per transfer in transit when averages start being kept
/// per location. Keep the company value unchanged, spreading any rounding over the locations.
fn split_pool(
    c: Pool,
    locations: &BTreeMap<Uuid, Decimal>,
    transit: &BTreeMap<Uuid, Decimal>,
    largest_remainder: bool,
) -> BTreeMap<Uuid, Pool> {
    let mut out: BTreeMap<Uuid, Pool> = locations
        .iter()
        .chain(transit.iter())
        .filter(|(_, q)| !q.is_zero())
        .map(|(k, q)| {
            let short = if *q < Decimal::ZERO { c.short.clone() } else { Vec::new() };
            (*k, Pool { qty: *q, val: round2(*q * c.avg), written_down: Decimal::ZERO, short, ..c.clone() })
        })
        .collect();
    let weights: Vec<_> = out.values().map(|p| p.qty.max(Decimal::ZERO)).collect();
    for (p, loss) in out.values_mut().zip(crate::assembly::pool_shares(c.written_down, &weights, largest_remainder)) {
        p.written_down = loss;
    }
    if largest_remainder && !out.is_empty() && out.values().all(|p| p.qty > Decimal::ZERO) {
        for (pool, value) in out.values_mut().zip(crate::assembly::shares(c.val, &weights)) {
            pool.val = value;
        }
        return out;
    }
    // A shortage is valued at the company's average, even if it offsets stock at another location.
    let rest = c.val - out.values().map(|p| p.val).sum::<Decimal>();
    if !rest.is_zero() {
        match out.values_mut().max_by_key(|p| p.qty.abs()) {
            Some(p) => p.val += rest,
            None => {
                out.insert(Uuid::nil(), Pool { val: rest, ..c });
            }
        }
    }
    out
}

#[derive(Clone)]
pub struct StoredMovement {
    pub id: Uuid,
    pub item_id: Uuid,
    pub data: MovementData,
}

impl StoredMovement {
    fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Self> {
        let id: Uuid = r.get("id");
        let data = open_doc(&ctx.dek, "stock_movements", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        Ok(Self { id, item_id: r.get("item_id"), data })
    }

    /// One taken back as the item's history and the reversal of its entry show it.
    fn gone(&self, main: Uuid) -> Option<Applied> {
        let (m, back) = (&self.data, self.data.taken_back.as_ref()?);
        Some(Applied {
            date: v::parse_date(&m.date)?,
            kind: m.event_kind(),
            quantity: m.quantity,
            unit_cost: m.unit_worth().unwrap_or_default().round_dp(4),
            value: back.value,
            on_hand: Decimal::ZERO,
            average: Decimal::ZERO,
            location_id: m.location_id.unwrap_or(main),
            location_on_hand: Decimal::ZERO,
            source_id: self.id,
            reference: m.reason.clone().unwrap_or_default(),
            lots: m.lots.clone(),
            expense_linked: m.in_journal,
            produced: m.produced(),
            variance: Decimal::ZERO,
            written_down: Decimal::ZERO,
            pool: Uuid::nil(),
            priced: Vec::new(),
            receipt: None,
            back: Vec::new(),
            dims: m.dims.clone(),
        })
    }
}

pub(crate) async fn load_movements(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<StoredMovement>> {
    movements_on(&mut *st.db.acquire().await?, ctx).await
}

pub(crate) async fn movements_on(db: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Vec<StoredMovement>> {
    let mut list = every_movement(db, ctx).await?;
    list.retain(|m| m.data.taken_back.is_none());
    Ok(list)
}

/// With those taken back, which nothing but the item's history, their reversal and kept evidence may count.
pub(crate) async fn every_movement(db: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Vec<StoredMovement>> {
    let rows = sqlx::query("SELECT id, item_id, data FROM stock_movements WHERE company_id = $1 ORDER BY id")
        .bind(ctx.id)
        .fetch_all(db)
        .await?;
    rows.iter().map(|r| StoredMovement::decode(ctx, r)).collect()
}

/// Valuation of every stock-tracked item, from stored movements, issued documents and transfers.
pub async fn valuations(st: &AppState, ctx: &CompanyCtx, items: &[Item]) -> AppResult<HashMap<Uuid, Valuation>> {
    valuations_at(st, ctx, items, None).await
}

/// The same as at the end of `until` (every event when `None`).
// shortcut: decrypts every movement and invoice per request (like invoices::load_all); fine for SME
// volumes, cache per-item balances when a tenant has tens of thousands of stock lines.
pub async fn valuations_at(
    st: &AppState,
    ctx: &CompanyCtx,
    items: &[Item],
    until: Option<Date>,
) -> AppResult<HashMap<Uuid, Valuation>> {
    valuations_with(st, ctx, items, until, &[]).await
}

/// `valuations_at` as it will be once `edits` are stored: each takes the place of the movement with its id, or is new.
pub(crate) async fn valuations_with(
    st: &AppState,
    ctx: &CompanyCtx,
    items: &[Item],
    until: Option<Date>,
    edits: &[StoredMovement],
) -> AppResult<HashMap<Uuid, Valuation>> {
    // Per stock item, its catalogue cost: the average before its first receipt.
    let stock = |i: &Item| i.data.track_stock.then(|| (i.id, i.data.cost.unwrap_or_default()));
    let mut tracked: HashMap<Uuid, Decimal> = items.iter().filter_map(stock).collect();
    if tracked.is_empty() {
        return Ok(HashMap::new());
    }
    let wanted: HashSet<Uuid> = tracked.keys().copied().collect();
    let (assembled, assemblies) = crate::assembly::events(st, ctx).await?;
    // Finished goods carry what their components cost, so those are valued first, whoever asked for them.
    let mut needed = wanted.clone();
    loop {
        let before = needed.len();
        for a in &assemblies {
            if needed.contains(&a.doc.item_id) {
                needed.extend(a.doc.components.iter().map(|c| c.item_id));
            }
        }
        if needed.len() == before {
            break;
        }
    }
    if needed.len() > wanted.len() {
        for (id, cost) in load_items(st, ctx).await?.iter().filter(|i| needed.contains(&i.id)).filter_map(stock) {
            tracked.entry(id).or_insert(cost);
        }
    }
    let mut events: HashMap<Uuid, Vec<Event>> = tracked.keys().map(|id| (*id, Vec::new())).collect();
    // Everything recorded before locations existed is at the main location.
    let main = inventory::main_location(&inventory::load_locations(st, ctx).await?);
    let options = inventory::settings(st, ctx).await?;
    let per_location_from = options.location_costing_from.as_deref().and_then(v::parse_date);
    let mut push = |item: Uuid, e: Event| {
        if let Some(list) = events.get_mut(&item).filter(|_| until.is_none_or(|u| e.date <= u)) {
            list.push(e);
        }
    };
    let mut priced = Vec::new();
    let mut stored = load_movements(st, ctx).await?;
    stored.retain(|m| edits.iter().all(|e| e.id != m.id));
    stored.extend(edits.iter().filter(|e| e.data.taken_back.is_none()).cloned());
    for m in stored {
        let Some(date) = v::parse_date(&m.data.date) else { continue };
        let kind = m.data.event_kind();
        let location = m.data.location_id.unwrap_or(main);
        let event = |quantity: Decimal, lots: Vec<LotLine>| Event {
            date,
            kind,
            quantity,
            unit_cost: if kind == EventKind::Value { m.data.value } else { m.data.unit_worth() },
            written_to: m.data.written_to,
            location,
            source_id: m.id,
            reference: m.data.reason.clone().unwrap_or_default(),
            expense_linked: m.data.expense_id.is_some() || !m.data.receipt_bills.is_empty() || m.data.in_journal,
            produced: m.data.produced(),
            transfer_order: None,
            receipt: None,
            lots,
            dims: m.data.dims.clone(),
        };
        if kind == EventKind::Move {
            // Out of the bins it names (or no bin), into `to_bin`: the same units, the same lots.
            let into = LotLine::into_bin(&m.data.lots, m.data.quantity, &m.data.to_bin);
            push(m.item_id, event(-m.data.quantity, m.data.lots.clone()));
            push(m.item_id, event(m.data.quantity, into));
        } else {
            push(m.item_id, event(m.data.quantity, m.data.lots.clone()));
            for b in m.data.shares().into_iter().filter(|_| tracked.contains_key(&m.item_id)) {
                let price = Event { kind: EventKind::Price, produced: false, ..event(Decimal::ZERO, Vec::new()) };
                priced.push((m.item_id, price, b));
            }
        }
    }
    // What the bills charge for the receipts they cover, from the day both are in the books.
    let ids: BTreeSet<Uuid> = priced.iter().map(|(_, _, b)| b.expense_id).collect();
    let bills = expenses::load_ids(st, ctx, &Vec::from_iter(ids)).await?;
    let bills: HashMap<Uuid, StoredExpense> = bills.into_iter().map(|b| (b.id, b)).collect();
    for (item, e, b) in priced {
        for (date, difference) in bills.get(&b.expense_id).map(|bill| b.prices(bill, e.date)).unwrap_or_default() {
            let receipt = Some(LandedReceipt { id: e.source_id, largest_remainder: true });
            push(item, Event { date, unit_cost: Some(difference), receipt, ..e.clone() });
        }
    }
    let invoices = invoices::load_all(st, ctx).await?;
    let mut returns = taken_back(st, ctx, &invoices).await?;
    for s in invoices.iter().filter(|s| s.issued()) {
        let (Some(date), Some((kind, sign))) = (v::parse_date(invoices::stock_day(s)), stock_effect(s)) else {
            continue;
        };
        let event = |quantity: Decimal, lots: Vec<LotLine>, dims: &crate::dimensions::Dims| Event {
            date,
            kind,
            quantity,
            unit_cost: None,
            written_to: None,
            location: s.doc.input.location_id.unwrap_or(main),
            source_id: s.id,
            reference: s.number.clone().unwrap_or_default(),
            expense_linked: false,
            produced: false,
            transfer_order: None,
            receipt: None,
            lots,
            dims: dims.clone(),
        };
        for l in &s.doc.input.lines {
            let Some(item) = l.item_id else { continue };
            // Billed from an order or a delivery note: the delivery note took the goods out.
            if kind == EventKind::Sale && l.order_line.is_some() {
                continue;
            }
            // A kit issues (or takes back) its components as they were when the document was issued.
            for (quantity, components) in l.kit_units() {
                for c in components {
                    push(c.item_id, event(sign * quantity * c.quantity, Vec::new(), &l.dims));
                }
            }
            push(item, event(sign * l.quantity, l.lots.clone(), &l.dims));
        }
    }
    for (item, e) in inventory::transfer_events(st, ctx).await? {
        push(item, e);
    }
    for (item, e) in crate::orders::delivery_events(st, ctx).await? {
        push(item, e);
    }
    for (item, e) in crate::excise::cost_events(st, ctx).await? {
        push(item, e);
    }
    for (item, e) in assembled {
        push(item, e);
    }
    let rules_from = ledger::rules(st, ctx).await?.credited;
    let (mut parts, mut orders) = (HashMap::<Uuid, HashSet<Uuid>>::new(), HashMap::<Uuid, Vec<_>>::new());
    for a in assemblies.iter().filter(|a| tracked.contains_key(&a.doc.item_id)) {
        parts.entry(a.doc.item_id).or_default().extend(a.doc.components.iter().map(|c| c.item_id));
        orders.entry(a.doc.item_id).or_default().push(a);
    }
    // Components first; no item is made of itself (`assembly::events`).
    let mut order: Vec<Uuid> = tracked.keys().filter(|id| !parts.contains_key(id)).copied().collect();
    while !parts.is_empty() {
        let ready = |c: &HashSet<Uuid>| !c.iter().any(|c| parts.contains_key(c));
        let next: Vec<Uuid> = parts.iter().filter(|(_, c)| ready(c)).map(|(id, _)| *id).collect();
        next.iter().for_each(|id| _ = parts.remove(id));
        order.extend(next);
    }
    let mut out: HashMap<Uuid, Valuation> = HashMap::new();
    for id in order {
        let mut list = events.remove(&id).unwrap_or_default();
        let returns = returns.remove(&id).unwrap_or_default();
        let mut links = Links { rules_from, returns, ..Default::default() };
        // A later cost reaches the item once, through however many components and orders.
        let mut later: BTreeMap<_, Event> = BTreeMap::new();
        for a in orders.remove(&id).unwrap_or_default() {
            let (mut made, mut cost) = (Made::default(), a.doc.total_cost);
            for c in &a.doc.components {
                let Some(u) = out.get(&c.item_id).and_then(|v| v.used.get(&a.id)) else { continue };
                cost += u.value - c.value;
                for e in u.later.iter().filter(|e| links.current(e.date)) {
                    match later.entry((e.date, e.kind as u8, e.source_id, e.receipt.map(|r| r.id))) {
                        Entry::Vacant(new) => _ = new.insert(e.clone()),
                        Entry::Occupied(mut same) => {
                            let amount = &mut same.get_mut().unit_cost;
                            *amount = Some(amount.unwrap_or_default() + e.unit_cost.unwrap_or_default());
                        }
                    }
                }
                for (list, carried) in [(&u.priced, &mut made.priced), (&u.landed, &mut made.landed)] {
                    for (r, units) in list {
                        *carried.entry(*r).or_default() += units / a.doc.quantity;
                    }
                }
            }
            let day = v::parse_date(&a.doc.date);
            made.cost = day.is_some_and(|d| links.current(d)).then_some(cost.max(Decimal::ZERO));
            links.made.insert(a.id, made);
        }
        list.extend(later.into_values());
        let v = value_pools(list, tracked[&id], per_location_from, options.largest_remainder, &links);
        out.insert(id, v);
    }
    out.retain(|id, _| wanted.contains(id));
    Ok(out)
}

/// Per item and credit note: the documents the goods it takes back left with (an invoice, or the delivery notes that
/// invoice billed) and their units on each.
async fn taken_back(
    st: &AppState,
    ctx: &CompanyCtx,
    invoices: &[invoices::Stored],
) -> AppResult<HashMap<Uuid, HashMap<Uuid, Vec<(Uuid, Decimal)>>>> {
    let by_id: HashMap<Uuid, &invoices::Stored> = invoices.iter().map(|s| (s.id, s)).collect();
    let sent = invoices::dispatches(invoices);
    let mut credits = Vec::new();
    for s in invoices.iter().filter(|s| s.issued() && stock_effect(s).is_some_and(|e| e.0 == EventKind::Return)) {
        let Some(note) = &s.doc.input.credit_note else { continue };
        let ids = note.original_invoice_id.into_iter().chain(note.references.iter().filter_map(|r| r.invoice_id));
        let sales: Vec<&invoices::Stored> = ids.filter_map(|id| by_id.get(&id).copied()).collect();
        credits.push((s, sales));
    }
    let mut delivered: HashMap<(Uuid, Uuid), Vec<(Uuid, Decimal)>> = HashMap::new();
    if credits.iter().flat_map(|(_, sales)| sales).any(|s| s.doc.input.lines.iter().any(|l| l.order_line.is_some())) {
        for (sale, note, item, units) in crate::orders::billed_deliveries(st, ctx, invoices).await? {
            delivered.entry((sale, item)).or_default().push((note, units));
        }
    }
    let mut out: HashMap<Uuid, HashMap<Uuid, Vec<(Uuid, Decimal)>>> = HashMap::new();
    for (s, sales) in credits {
        for l in &s.doc.input.lines {
            let Some(item) = l.item_id else { continue };
            let mut from = Vec::new();
            for sale in &sales {
                let own = sale.doc.input.lines.iter().filter(|x| x.item_id == Some(item) && x.order_line.is_none());
                let own: Decimal = own.map(|x| x.quantity).sum();
                if own > Decimal::ZERO {
                    from.push((sent.get(&sale.id).copied().unwrap_or(sale.id), own));
                }
                from.extend(delivered.get(&(sale.id, item)).into_iter().flatten().copied());
            }
            if from.is_empty() {
                continue;
            }
            // A kit brings back its components, each from the same documents.
            let components = l.kit_units().flat_map(|(_, components)| components).map(|c| c.item_id);
            for id in components.chain([item]) {
                out.entry(id).or_default().entry(s.id).or_default().extend(from.iter().copied());
            }
        }
    }
    Ok(out)
}

/// What an issued document does to stock: an invoice sells, a credit note for a cancelled supply or
/// returned goods takes them back. Debit notes and price or tax corrections move no goods; the rule is
/// the excise module's, so stock and excise always agree.
fn stock_effect(s: &invoices::Stored) -> Option<(EventKind, Decimal)> {
    match s.kind.as_str() {
        _ if !crate::excise::moves_goods(s) => None,
        "credit_note" => Some((EventKind::Return, Decimal::ONE)),
        _ => Some((EventKind::Sale, -Decimal::ONE)),
    }
}

/// Ledger postings for one item's valued history. The sign of each change decides the side of 1200.
fn item_postings(item: &Item, val: &Valuation) -> Vec<Posting> {
    let mut out: Vec<Posting> = Vec::new();
    for a in &val.history {
        let (other, source, memo) = match a.kind {
            // Bin moves change nothing; assemblies post one entry per order (`assembly::postings`).
            EventKind::Move | EventKind::Assembly => continue,
            // No value changes, except a transfer settling units sold short at its destination (`variance`).
            EventKind::Transfer => (acct::COST_OF_SALES, "stock", "Stock transfer"),
            // Owed until the purchase that charged it reaches the books (`assembly::postings`). What no units
            // on hand carry is the cost of goods already sold (IAS 2.34).
            EventKind::Landed | EventKind::Price => {
                let what = if a.kind == EventKind::Price { "Supplier's price" } else { "Landed cost" };
                // A component's cost that its finished units carry: its own entry booked it as sold.
                let (owed, sold) = match a.produced {
                    true => (acct::COST_OF_SALES, Decimal::ZERO),
                    false => (acct::PAYABLES, a.unit_cost.round_dp(2) - a.value - a.written_down),
                };
                for (amount, account, goods) in [
                    (sold, acct::COST_OF_SALES, "goods sold"),
                    (a.written_down, acct::STOCK_ADJUSTMENTS, "goods written down"),
                ] {
                    if amount.is_zero() {
                        continue;
                    }
                    out.push(Posting {
                        date: a.date,
                        source: "stock",
                        source_id: Some(a.source_id),
                        reference: a.reference.clone(),
                        memo: format!("{what} of {goods}: {}", item.data.name),
                        lines: vec![ledger::signed(account, amount), ledger::signed(owed, -amount)],
                    });
                }
                if a.value.is_zero() {
                    continue;
                }
                (owed, "stock", what)
            }
            EventKind::Excise if !a.written_down.is_zero() => {
                let lines = [(acct::STOCK_ADJUSTMENTS, a.written_down), (acct::EXCISE_TAX, -a.written_down - a.value)];
                let stock = (acct::INVENTORY, a.value);
                out.push(Posting {
                    date: a.date,
                    source: "excise",
                    source_id: Some(a.source_id),
                    reference: a.reference.clone(),
                    memo: format!("Excise deducted from goods written down: {}", item.data.name),
                    lines: lines
                        .into_iter()
                        .chain([stock])
                        .filter(|l| !l.1.is_zero())
                        .map(|(account, x)| ledger::signed(account, x))
                        .collect(),
                });
                continue;
            }
            EventKind::Excise if a.value > Decimal::ZERO => (acct::EXCISE_TAX, "excise", "Excise capitalised"),
            // Duty-paid goods moved into a designated zone: the deducted excise leaves their cost.
            EventKind::Excise => (acct::EXCISE_TAX, "excise", "Excise deducted from cost"),
            EventKind::Stamps => (acct::TAX_STAMPS, "stock", "Tax stamps capitalised"),
            EventKind::Opening => (acct::RETAINED_EARNINGS, "stock", "Opening stock"),
            EventKind::Receipt if a.produced => (acct::PRODUCTION_ABSORBED, "stock", "Goods produced"),
            // Owed to the supplier until the purchase that bills it reaches the books (`clearings`).
            EventKind::Receipt => (acct::PAYABLES, "stock", "Stock received"),
            EventKind::Value => (acct::STOCK_ADJUSTMENTS, "stock", "Inventory write-down or reversal"),
            EventKind::Adjustment => (acct::STOCK_ADJUSTMENTS, "stock", "Stock adjustment"),
            EventKind::Sale => (acct::COST_OF_SALES, "invoice", "Cost of goods sold"),
            EventKind::Delivery => (acct::COST_OF_SALES, "delivery", "Cost of goods delivered"),
            EventKind::Return => (acct::COST_OF_SALES, "credit_note", "Goods returned"),
        };
        // Sales and returns of one document become one posting per item and side.
        let merge = matches!(a.kind, EventKind::Sale | EventKind::Return | EventKind::Delivery);
        let in_journal = a.kind == EventKind::Opening && a.expense_linked;
        let parts = [
            (if in_journal { Decimal::ZERO } else { a.value - a.variance }, other, source, memo, merge),
            (a.variance, acct::COST_OF_SALES, "stock", "Cost of goods sold before receipt settled", false),
        ];
        for (value, other, source, memo, merge) in parts.into_iter().filter(|p| !p.0.is_zero()) {
            let amount = value.abs();
            // The cost side carries the dimensions of the line or movement (B115); stock, and what a receipt owes,
            // stay unassigned (balance-sheet lines).
            let pl = |code: &str| {
                matches!(ledger::kind_by_code(code), ledger::AccountType::Income | ledger::AccountType::Expense)
            };
            let cost = |l: PostLine| if pl(&l.account) { l.with_dims(&a.dims) } else { l };
            let lines = if value > Decimal::ZERO {
                vec![PostLine::debit(acct::INVENTORY, amount), cost(PostLine::credit(other, amount))]
            } else {
                vec![cost(PostLine::debit(other, amount)), PostLine::credit(acct::INVENTORY, amount)]
            };
            let same = |p: &&mut Posting| {
                (0..2).all(|i| p.lines[i].account == lines[i].account && p.lines[i].dims == lines[i].dims)
            };
            if let Some(p) = out.iter_mut().filter(|p| merge && p.source_id == Some(a.source_id)).find(same) {
                p.lines[0].debit += amount;
                p.lines[1].credit += amount;
                continue;
            }
            out.push(Posting {
                date: a.date,
                source,
                source_id: Some(a.source_id),
                reference: a.reference.clone(),
                memo: format!("{memo}: {}", item.data.name),
                lines,
            });
        }
    }
    out
}

/// A receipt or freight allocation whose cost is also on a purchase.
pub(crate) struct LinkedCost {
    pub id: Uuid,
    pub bill: Uuid,
    pub date: Date,
    pub amount: Decimal,
    pub advances: Vec<(Date, Decimal)>,
    pub part: usize,
    pub legacy: bool,
    pub landed_number: Option<String>,
    pub memo: String,
}

#[derive(Default)]
struct Transit {
    billed: Decimal,
    awaited: Decimal,
    closed: Option<Date>,
    advances: BTreeMap<Date, Decimal>,
}

impl Transit {
    /// Only units still outstanding on the application day carry the adjustment through 1250.
    fn adjust(&mut self, advances: &[(Date, Decimal)], until: Option<Date>) -> Decimal {
        let mut total = Decimal::ZERO;
        for &(day, added) in advances {
            if until.is_none_or(|end| day < end) {
                *self.advances.entry(day).or_default() += added;
                total += added;
            }
        }
        total
    }
}

/// Clear each cost against the account that booked it, never before the
/// goods arrived. Earlier dates take their shares first, so adding a later
/// receipt cannot move an earlier period's rounding.
/// `rules_from`: `ledger::Credits`.
fn clearings(
    mut costs: Vec<LinkedCost>,
    bills: &HashMap<Uuid, StoredExpense>,
    rules_from: Option<Date>,
    orders: OrderStock,
    custom: &[ledger::CustomAccount],
) -> AppResult<Vec<(Option<Basis>, Posting)>> {
    let credits = ledger::Credits { from: rules_from, purchase: &|id| bills.get(&id) };
    let mut transit = BTreeMap::<_, Transit>::new();
    let booked = |e: &StoredExpense| {
        e.data
            .tax_point()
            .filter(|day| e.booked() && e.imported.is_none() && !e.data.credit_note && credits.current(*day))
    };
    for (link, closed) in orders.pending {
        let Some(e) = bills.get(&link.expense_id).filter(|e| booked(e).is_some()) else { continue };
        let line = transit.entry((e.id, link.part)).or_default();
        let cost = link.cost(e);
        line.billed += cost;
        let added = line.adjust(&link.advances(e), closed);
        line.awaited += cost + added;
        line.closed = closed;
    }
    costs.sort_by_key(|c| (c.date, c.id));
    let mut out = Vec::new();
    let mut cash = HashMap::new();
    for c in costs {
        // A supplier credit note has only landed costs (`assembly::create_landed`).
        let Some(e) = bills.get(&c.bill).filter(|e| e.imported.is_none()) else { continue };
        let Some(part) = e.data.parts().into_iter().nth(c.part) else { continue };
        let account = if c.legacy { e.data.cost_account() } else { part.cost_account() };
        let dims = if c.legacy && c.landed_number.is_some() { Default::default() } else { part.dims };
        let via =
            c.landed_number.is_none() && orders.receipts.contains(&c.id) && booked(e).is_some_and(|day| day < c.date);
        let held = if via {
            let line = transit.entry((e.id, c.part)).or_default();
            line.billed += c.amount;
            line.adjust(&c.advances, Some(c.date));
            Some(ledger::role_code_for(custom, acct::GOODS_IN_TRANSIT)?)
        } else {
            None
        };
        let reference = c.landed_number.or_else(|| e.data.document_number.clone()).unwrap_or_default();
        let mut post = |basis, day: Date, amount: Decimal| {
            let credit = match &held {
                Some(code) if basis == Basis::Accrual && day < c.date => ledger::signed(code, -amount),
                _ => ledger::signed(&account, -amount).with_dims(&dims),
            };
            out.push((
                Some(basis),
                Posting {
                    date: day.max(c.date),
                    source: "stock",
                    source_id: Some(c.id),
                    reference: reference.clone(),
                    memo: c.memo.clone(),
                    lines: vec![ledger::signed(acct::PAYABLES, amount), credit],
                },
            ));
        };
        for basis in [Basis::Accrual, Basis::Cash] {
            // The payment changes the bill's cost on either basis. Clear its share when the units arrive
            // or the advance is applied, whichever comes last (`ledger::on_cost`).
            for &(day, added) in &c.advances {
                post(basis, day, added);
            }
            if c.amount.is_zero() {
                continue;
            }
            if basis == Basis::Cash && e.data.credit_note && e.is_bill() {
                // Its cost is taken back as the supplier pays it. A bill it is applied to has that much less to pay, so what
                // the bill took goes with the bill's own payments (`ledger::cash_steps`); before the rule, on that day.
                let mut paid: Vec<_> =
                    e.data.paid().iter().filter_map(|p| Some((v::parse_date(&p.date)?, p))).collect();
                paid.sort_by_key(|p| p.0);
                let (mut settled, mut booked) = (Decimal::ZERO, Decimal::ZERO);
                for (day, p) in paid {
                    settled += p.amount;
                    let through = ledger::paid_share(c.amount, settled, e.payable_amount());
                    let amount = through - std::mem::replace(&mut booked, through);
                    let bill = p.applied_with.filter(|_| credits.current(day)).and_then(|id| bills.get(&id));
                    let Some(bill) = bill.filter(|b| b.is_bill() && b.imported.is_none()) else {
                        post(basis, day, amount);
                        continue;
                    };
                    let mut taken = Decimal::ZERO;
                    for (on, paid, left) in ledger::cash_steps(bill, &credits).into_iter().filter(|s| s.0 >= day) {
                        let through = ledger::paid_share(amount, paid, left);
                        let share = through - std::mem::replace(&mut taken, through);
                        if !share.is_zero() {
                            post(basis, on, share);
                        }
                    }
                }
                continue;
            }
            // Existing links already cleared in full keep their posting (CD 74/2023 Art. 4).
            if basis == Basis::Cash
                && (!c.legacy || e.data.stock_by_payment)
                && e.is_bill()
                && e.data.totals().total_aed > Decimal::ZERO
            {
                let plan = cash
                    .entry((e.id, account.clone(), dims.clone()))
                    .or_insert_with(|| ledger::CashStock::new(e, &account, &dims, &credits));
                for (day, amount) in plan.take(e, c.amount) {
                    post(basis, day, amount);
                }
            } else if let Some(p) = ledger::expense_postings(e, basis).into_iter().find(|p| p.source == "expense") {
                post(basis, p.date, c.amount);
            }
        }
    }
    // One entry per bill line, independent of how many deliveries follow it. Their cumulative shares
    // and the unfilled tail always add up to the same amount, down to the last fils.
    for ((id, part), line) in transit {
        let e = &bills[&id];
        let Some(day) = booked(e) else { continue };
        let Some(part) = e.data.parts().into_iter().nth(part) else { continue };
        if line.billed.is_zero() && line.advances.is_empty() {
            continue;
        }
        let code = ledger::role_code_for(custom, acct::GOODS_IN_TRANSIT)?;
        let mut post = |date, amount: Decimal, memo: &str| {
            let cost = ledger::signed(&part.cost_account(), -amount).with_dims(&part.dims);
            out.push((
                Some(Basis::Accrual),
                Posting {
                    date,
                    source: "stock",
                    source_id: Some(id),
                    reference: e.data.document_number.clone().unwrap_or_default(),
                    memo: format!("{memo}: {}", part.description),
                    lines: vec![ledger::signed(&code, amount), cost],
                },
            ));
        };
        if !line.billed.is_zero() {
            post(day, line.billed, "Goods in transit");
        }
        for (on, added) in line.advances {
            if !added.is_zero() {
                post(on, added, "Goods paid ahead in transit");
            }
        }
        if let Some(closed) = line.closed.filter(|_| !line.awaited.is_zero()) {
            post(day.max(closed), -line.awaited, "Short delivery");
        }
    }
    Ok(out)
}

/// Check every day on which this purchase could clear a receipt or freight charge.
pub(crate) async fn ensure_clearing_open(
    st: &AppState,
    ctx: &CompanyCtx,
    e: &StoredExpense,
    date: Date,
) -> AppResult<()> {
    let days = [Basis::Accrual, Basis::Cash]
        .into_iter()
        .flat_map(|basis| ledger::expense_postings(e, basis))
        .filter(|p| p.source == "expense")
        .map(|p| p.date.max(date));
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, days).await
}

/// What a purchase in the books does to a receipt it bills: the lines posted on a day, of a clearing entry on its basis or
/// (no basis) of the receipt's price.
pub(crate) type BillEffect = (Option<Basis>, Date, Uuid, Vec<PostLine>);

pub(crate) async fn bill_effects(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    bill: &StoredExpense,
) -> AppResult<Vec<BillEffect>> {
    let (mut out, mut costs) = (Vec::new(), Vec::new());
    if !bill.booked() {
        return Ok(out);
    }
    for m in movements_on(db, ctx).await? {
        let Some(date) = v::parse_date(&m.data.date) else { continue };
        for b in m.data.shares().iter().filter(|b| b.expense_id == bill.id) {
            for (day, difference) in b.prices(bill, date) {
                out.push((None, day, m.id, vec![ledger::signed(acct::INVENTORY, difference)]));
            }
            for (day, exchange) in b.exchanges(bill, date) {
                out.push((Some(Basis::Accrual), day, m.id, vec![ledger::signed(acct::FX_DIFFERENCES, exchange)]));
            }
            costs.extend(b.linked(bill, m.id, date, String::new()));
        }
    }
    let mut orders = OrderStock::default();
    let mut custom = Vec::new();
    if let Some(po) = crate::purchasing::order_for_bill(db, ctx, bill.id, None).await? {
        let tracked = items_on(&mut *db, ctx).await?.into_iter().filter(|i| i.data.track_stock).map(|i| i.id).collect();
        orders.add(&po, &tracked)?;
        custom = ledger::settings_on(&mut *db, ctx).await?.accounts;
    }
    let bills = HashMap::from([(bill.id, ledger::with_role_accounts(bill.clone(), &custom))]);
    let entries = clearings(costs, &bills, bill.rules_from, orders, &custom)?;
    out.extend(entries.into_iter().map(|(basis, p)| (basis, p.date, p.source_id.unwrap_or_default(), p.lines)));
    Ok(out)
}

/// Where a purchase's effects differ (`before`, `after`): the first day a receipt's price does, and the days of entries.
fn effect_days(before: &[BillEffect], after: &[BillEffect]) -> (Option<Date>, Vec<Date>) {
    // Two lines of the same bill can post identical amounts on the same day. Match each only once.
    let mut new: Vec<_> = after.iter().collect();
    let mut gone = Vec::new();
    for entry in before {
        if let Some(i) = new.iter().position(|e| *e == entry) {
            new.swap_remove(i);
        } else {
            gone.push(entry);
        }
    }
    let (prices, entries): (Vec<_>, Vec<_>) = gone.into_iter().chain(new).partition(|e| e.0.is_none());
    (prices.iter().map(|e| e.1).min(), entries.iter().map(|e| e.1).collect())
}

/// `409 period_locked` when a change of a purchase (its `bill_effects` before and after) would move a closed period: a
/// receipt's price changes every later cost of sales, a clearing entry only its own day.
pub(crate) async fn ensure_effects_open(
    st: &AppState,
    ctx: &CompanyCtx,
    before: &[BillEffect],
    after: &[BillEffect],
) -> AppResult<()> {
    let (first, days) = effect_days(before, after);
    if let Some(first) = first {
        ensure_after_locked(st, ctx, first).await?;
    }
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, days).await
}

/// What goods received at their own rate (`MovementData::exchange_rate`) are owed for in their order's currency, on the
/// payables line of the receipt: the balance a revaluation restates until their bill comes (`ledger::open_foreign`).
async fn in_their_currency(
    st: &AppState,
    ctx: &CompanyCtx,
    vals: &HashMap<Uuid, Valuation>,
    out: &mut [(Option<Basis>, Posting)],
) -> AppResult<()> {
    if !vals.values().flat_map(|v| &v.history).any(|a| a.kind == EventKind::Receipt && !a.produced) {
        return Ok(());
    }
    let rates: HashMap<Uuid, Decimal> =
        load_movements(st, ctx).await?.into_iter().filter_map(|m| Some((m.id, m.data.owed_rate()?))).collect();
    if rates.is_empty() {
        return Ok(());
    }
    let mut currencies = HashMap::new();
    for po in crate::purchasing::load_where(st, ctx, |po| po.doc.input.currency != "AED").await? {
        for id in po.doc.receipts.iter().flat_map(|r| &r.movements) {
            currencies.insert(*id, po.doc.input.currency.clone());
        }
    }
    for (_, p) in out.iter_mut().filter(|(_, p)| p.source == "stock") {
        let Some((id, rate)) = p.source_id.and_then(|id| Some((id, rates.get(&id)?))) else { continue };
        let Some(currency) = currencies.get(&id).filter(|_| !rate.is_zero()) else { continue };
        for l in p.lines.iter_mut().filter(|l| l.account == acct::PAYABLES) {
            l.transfer = Some(ledger::Fcy { currency: currency.clone(), amount: (l.debit + l.credit) / rate });
        }
    }
    Ok(())
}

/// Inventory postings for the ledger (see `registry::module_postings`).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Option<Basis>, Posting)>> {
    let items = load_items(st, ctx).await?;
    let vals = valuations(st, ctx, &items).await?;
    let mut out: Vec<(Option<Basis>, Posting)> = items
        .iter()
        .filter_map(|i| vals.get(&i.id).map(|v| item_postings(i, v)))
        .flatten()
        .map(|p| (None, p))
        .collect();
    let mut back = every_movement(&mut *st.db.acquire().await?, ctx).await?;
    back.retain(|m| m.data.taken_back.as_ref().is_some_and(|b| b.reversed));
    if !back.is_empty() {
        let main = inventory::main_location(&inventory::load_locations(st, ctx).await?);
        for m in &back {
            let (Some(item), Some(entry)) = (items.iter().find(|i| i.id == m.item_id), m.gone(main)) else { continue };
            let posted = item_postings(item, &Valuation { history: vec![entry], ..Default::default() });
            out.extend(ledger::with_reversal(posted).into_iter().map(|p| (None, p)));
        }
    }
    in_their_currency(st, ctx, &vals, &mut out).await?;
    let mut costs = Vec::new();
    out.extend(crate::assembly::postings(st, ctx, &vals, &mut costs).await?);
    // A pending or deleted bill leaves its receipts owed.
    let linked = vals.values().flat_map(|v| &v.history).any(|a| a.expense_linked && a.kind == EventKind::Receipt);
    let orders = crate::purchasing::order_stock(st, ctx, &items).await?;
    let mut bills = HashMap::new();
    let mut custom = Vec::new();
    if linked || !costs.is_empty() || !orders.pending.is_empty() {
        custom = ledger::settings(st, ctx).await?.accounts;
        for e in expenses::load_range(st, ctx, None, None).await? {
            bills.insert(e.id, ledger::with_role_accounts(e, &custom));
        }
    }
    if linked {
        let links: HashMap<_, _> = load_movements(st, ctx)
            .await?
            .into_iter()
            .filter(|m| m.data.expense_id.is_some() || !m.data.receipt_bills.is_empty())
            .map(|m| (m.id, m.data.shares()))
            .collect();
        for i in &items {
            let Some(v) = vals.get(&i.id) else { continue };
            for a in v.history.iter().filter(|a| a.kind == EventKind::Receipt) {
                let Some(shares) = links.get(&a.source_id) else { continue };
                for share in shares {
                    let Some(bill) = bills.get(&share.expense_id) else { continue };
                    for (date, exchange) in share.exchanges(bill, a.date) {
                        let mut loss = ledger::signed(acct::FX_DIFFERENCES, exchange);
                        let amount = round2(exchange.abs() / bill.data.fx());
                        loss.transfer = Some(ledger::Fcy { currency: bill.data.currency.clone(), amount });
                        let posting = Posting {
                            date,
                            source: "stock",
                            source_id: Some(a.source_id),
                            reference: a.reference.clone(),
                            memo: format!("Exchange difference on goods received: {}", i.data.name),
                            lines: vec![loss, ledger::signed(acct::PAYABLES, -exchange)],
                        };
                        out.push((None, posting));
                    }
                    let memo = format!("Stock received, billed: {}", i.data.name);
                    costs.extend(share.linked(bill, a.source_id, a.date, memo));
                }
            }
        }
    }
    out.extend(clearings(costs, &bills, ledger::rules(st, ctx).await?.credited, orders, &custom)?);
    Ok(out)
}

/// Reorder points that apply: `(location, level, quantity to order)`. Per-location points replace the
/// overall one, which watches all stock (`None`, transit included).
pub fn rules(item: &Item) -> Vec<(Option<Uuid>, Decimal, Option<Decimal>)> {
    let d = &item.data;
    if !d.track_stock || d.archived {
        return Vec::new();
    }
    if d.reorder.is_empty() {
        return d.reorder_level.map(|l| (None, l, d.reorder_quantity)).into_iter().collect();
    }
    d.reorder.iter().map(|r| (Some(r.location_id), r.level, r.quantity)).collect()
}

pub fn on_hand_at(val: &Valuation, location: Option<Uuid>) -> Decimal {
    location.map_or(val.on_hand, |l| val.at(l))
}

/// Units per (item, location): reserved by orders, or still to arrive.
pub type Units = HashMap<(Uuid, Uuid), Decimal>;

/// Those of one item at `location` (`None`: at all).
pub fn units_at(units: &Units, item: Uuid, location: Option<Uuid>) -> Decimal {
    let here = |(i, l): &(Uuid, Uuid)| *i == item && location.is_none_or(|x| x == *l);
    units.iter().filter(|(k, _)| here(k)).map(|(_, q)| *q).sum()
}

/// At or below a reorder point with what confirmed orders leave (`orders::reserved`).
pub fn is_low(item: &Item, val: &Valuation, reserved: &Units) -> bool {
    rules(item).iter().any(|(loc, level, _)| on_hand_at(val, *loc) - units_at(reserved, item.id, *loc) <= *level)
}

/// `stock`: its valuation, and the units orders reserve.
fn item_json(item: &Item, stock: Option<(&Valuation, &Units)>) -> Value {
    let mut out = serde_json::to_value(item).expect("item serialises");
    out["stock"] = match stock {
        Some((v, reserved)) => {
            let held = units_at(reserved, item.id, None);
            json!({ "on_hand": v.on_hand, "average": v.average, "value": v.value, "low": is_low(item, v, reserved),
                    "locations": v.locations, "in_transit": v.in_transit(), "lots": lot_balances(v),
                    "reserved": held, "available": v.on_hand - held })
        }
        None => Value::Null,
    };
    out
}

/// Units per location, bin and batch or serial, with the batch's expiry (`stock.lots`).
pub fn lot_balances(v: &Valuation) -> Vec<Value> {
    v.places
        .iter()
        .filter(|((_, bin, lot), _)| bin.is_some() || lot.is_some())
        .map(|((loc, bin, lot), q)| {
            let expiry = lot.as_ref().and_then(|l| v.lot_info.get(l)).and_then(|i| i.expiry).map(|d| d.to_string());
            json!({ "location_id": loc, "bin": bin, "lot": lot, "quantity": q, "expiry": expiry })
        })
        .collect()
}

pub async fn record_movement(st: &AppState, ctx: &CompanyCtx, item: &Item, m: MovementData) -> AppResult<Uuid> {
    let m = checked_movement(st, ctx, item, m).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let id = record_in(st, ctx, &mut tx, item, m, None).await?.id;
    tx.commit().await?;
    Ok(id)
}

/// Write-downs of one item are worked out one at a time (`record_in`), and not while one of its movements is taken back.
async fn lock_item(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, item: Uuid) -> AppResult<()> {
    sqlx::query("SELECT id FROM items WHERE company_id=$1 AND id=$2 FOR UPDATE")
        .bind(ctx.id)
        .bind(item)
        .execute(tx)
        .await?;
    Ok(())
}

/// Stores a checked movement in the caller's transaction, `instead` of one that transaction takes back.
async fn record_in(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    item: &Item,
    mut m: MovementData,
    instead: Option<&StoredMovement>,
) -> AppResult<StoredMovement> {
    if m.kind == "value" {
        lock_item(&mut *tx, ctx, item.id).await?;
        let id = Uuid::now_v7();
        let mut edits = Vec::from_iter(instead.cloned());
        edits.push(StoredMovement { id, item_id: item.id, data: m.clone() });
        // Up to its day, whose last movement it is: the pool then holds what it reached.
        let day = v::parse_date(&m.date);
        let vals = valuations_with(st, ctx, std::slice::from_ref(item), day, &edits).await?;
        let val = &vals[&item.id];
        // This entry only: a sale dated back since can have cut what an earlier one restores.
        for a in val.history.iter().filter(|a| a.source_id == id) {
            if a.unit_cost != a.value {
                return Err(AppError::field(
                    "value",
                    if a.unit_cost > Decimal::ZERO { "exceeds_writedown" } else { "out_of_range" },
                ));
            }
            let pool = if val.per_location { a.location_id } else { Uuid::nil() };
            m.written_to = val.pools.get(&pool).filter(|_| a.value < Decimal::ZERO).map(|p| p.avg);
        }
    } else {
        resolve_lots(st, ctx, &mut *tx, item, &mut m, "lots", instead).await?;
    }
    m.first = instead.map(|old| old.data.first.unwrap_or(old.id));
    if let Some(expense) = m.expense_id {
        if let Some(link) = instead.and_then(|old| kept_link(&old.data, &m)) {
            m.receipt_bills = vec![link];
        } else {
            let amount = round2(m.quantity * m.unit_cost.unwrap_or_default());
            crate::assembly::reserve_cost(st, ctx, &mut *tx, expense, amount, "expense_id").await?;
            // Store new manual links the same way as purchase-order allocations.
            m.receipt_bills = m.shares();
        }
        m.expense_id = None;
    }
    let id = insert_movement(&mut *tx, ctx, item.id, &m).await?;
    ctx.audit_tx(tx, "stock.movement_recorded", json!({ "item_id": item.id, "movement_id": id, "kind": m.kind }))
        .await?;
    Ok(StoredMovement { id, item_id: item.id, data: m })
}

/// What pays receipt `old` once `new` takes its place with the same purchase, the same price typed and no more units: they
/// go on costing what that purchase charges for them.
fn kept_link(old: &MovementData, new: &MovementData) -> Option<ReceiptBill> {
    let [link] = &old.receipt_bills[..] else { return None };
    let fewer = old.quantity - new.quantity;
    let same = Some(link.expense_id) == new.expense_id && old.unit_cost == new.unit_cost;
    (same && fewer >= Decimal::ZERO && link.quantity == old.quantity).then(|| ReceiptBill {
        quantity: new.quantity,
        amount: new.worth(),
        billed: link.billed.map(|(through, of)| (through - fewer, of)),
        ..link.clone()
    })
}

/// The documents stored movements belong to: the order whose goods came in, the count that found the difference.
#[derive(Serialize)]
struct Document {
    kind: &'static str,
    id: Uuid,
    number: String,
}

async fn documents_of(st: &AppState, ctx: &CompanyCtx, ids: &HashSet<Uuid>) -> AppResult<HashMap<Uuid, Document>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let of = |po: &crate::purchasing::Po| Vec::from_iter(po.doc.receipts.iter().flat_map(|r| r.movements.clone()));
    for po in crate::purchasing::load_where(st, ctx, |po| of(po).iter().any(|m| ids.contains(m))).await? {
        for m in of(&po) {
            out.insert(m, Document { kind: "purchase_order", id: po.id, number: po.number.clone() });
        }
    }
    for c in inventory::load_all::<inventory::CountDoc>(st, ctx, inventory::COUNTS, None).await? {
        for m in &c.doc.movements {
            out.insert(*m, Document { kind: "stock_count", id: c.id, number: c.number.clone() });
        }
    }
    Ok(out)
}

/// The purchase that pays a receipt, of those `standing` (`expenses::standing`).
fn live_bill(m: &MovementData, standing: &HashSet<Uuid>) -> Option<Uuid> {
    m.shares().into_iter().map(|b| b.expense_id).find(|id| standing.contains(id))
}

/// `409` for an entry that belongs to a document: it is taken back there.
fn on_its_document(number: &str) -> AppError {
    AppError::conflict("stock_document", format!("This entry is changed on its own document: {number}"))
}

/// The item's own stored movement `id`, else why it cannot be changed here.
async fn own_movement(st: &AppState, ctx: &CompanyCtx, item: &Item, id: Uuid) -> AppResult<StoredMovement> {
    let list = every_movement(&mut *st.db.acquire().await?, ctx).await?;
    let Some(m) = list.into_iter().find(|m| m.id == id && m.item_id == item.id) else {
        // A sale, transfer, assembly, delivery, cost or return: worked out from its document.
        let vals = valuations(st, ctx, std::slice::from_ref(item)).await?;
        let derived = vals.get(&item.id).and_then(|v| v.history.iter().find(|a| a.source_id == id));
        return Err(derived.map_or_else(AppError::not_found, |a| on_its_document(&a.reference)));
    };
    if m.data.taken_back.is_some() {
        return Err(already_taken_back());
    }
    match documents_of(st, ctx, &HashSet::from([id])).await?.get(&id) {
        Some(d) => Err(on_its_document(&d.number)),
        None => Ok(m),
    }
}

fn already_taken_back() -> AppError {
    AppError::conflict("already_taken_back", "This stock entry was taken back meanwhile; reload the item")
}

/// `ids` as stored now, locked until the transaction ends: of two that take one back at once, the second is refused.
pub(crate) async fn lock_movements(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
) -> AppResult<Vec<StoredMovement>> {
    let rows = sqlx::query(
        "SELECT id, item_id, data FROM stock_movements WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(ids)
    .fetch_all(tx)
    .await?;
    let list = rows.iter().map(|r| StoredMovement::decode(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    if list.len() < ids.len() || list.iter().any(|m| m.data.taken_back.is_some()) {
        return Err(already_taken_back());
    }
    Ok(list)
}

/// Takes movement `id` of the item back, as if it had never been entered, and records `replacement` in the same step. The
/// valuation follows by itself, as it does for one entered late; the item's history keeps who took back what and why.
pub async fn take_back(
    st: &AppState,
    ctx: &CompanyCtx,
    item: &Item,
    id: Uuid,
    reason: &str,
    replacement: Option<MovementData>,
) -> AppResult<()> {
    ctx.require(Role::Accountant)?;
    let reason = taken_back_reason(reason)?;
    let old = own_movement(st, ctx, item, id).await?;
    ensure_takeable(st, ctx, std::slice::from_ref(&old)).await?;
    let replacement = match replacement {
        Some(m) => {
            let m = checked_movement(st, ctx, item, m).await?;
            ensure_takeable(st, ctx, &[StoredMovement { id, item_id: item.id, data: m.clone() }]).await?;
            Some(m)
        }
        None => None,
    };
    let mut tx = ctx.begin(&st.db).await?;
    crate::lots::lock(&mut tx, ctx).await?;
    // The purchases before the movements, as saving a purchase takes them.
    let bills = old.data.shares().into_iter().map(|b| b.expense_id);
    for bill in bills.chain(replacement.as_ref().and_then(|m| m.expense_id)).collect::<BTreeSet<_>>() {
        crate::assembly::lock_purchase(&mut tx, bill).await?;
    }
    let old = lock_movements(&mut tx, ctx, &[id]).await?;
    let mut gone = old[0].clone();
    gone.data.taken_back = Some(TakenBack::now(st, ctx, reason).await?);
    let mut edits = vec![gone];
    if let Some(m) = replacement {
        // Its purchase pays the right entry now.
        save_movement(&mut tx, ctx, id, &edits[0].data).await?;
        let new = record_in(st, ctx, &mut tx, item, m, Some(&edits[0])).await?;
        edits.push(new);
    }
    store_taken_back(st, ctx, &mut tx, &old, &mut edits).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) fn taken_back_reason(reason: &str) -> AppResult<String> {
    let mut e = Errors::default();
    e.text("reason", reason.trim(), 1, 500);
    e.finish()?;
    Ok(reason.trim().to_string())
}

impl TakenBack {
    /// By this member, now. Its value is set when it is stored (`store_taken_back`).
    pub(crate) async fn now(st: &AppState, ctx: &CompanyCtx, reason: String) -> AppResult<Self> {
        let reversed = crate::filings::adjusting_only(&st.db, ctx.id).await?;
        let at = rfc3339(OffsetDateTime::now_utc());
        Ok(Self { at, by: ctx.auth.name.clone(), reason, value: Decimal::ZERO, reversed })
    }
}

/// The periods `list` is dated in are open: it changes the average cost of every later sale.
pub(crate) async fn ensure_takeable(st: &AppState, ctx: &CompanyCtx, list: &[StoredMovement]) -> AppResult<()> {
    for m in list {
        let Some(day) = v::parse_date(&m.data.date) else { continue };
        ensure_after_locked(st, ctx, day).await.map_err(|e| match e {
            AppError::Api { code: "period_locked", .. } => AppError::conflict(
                "period_locked",
                "This stock entry is dated in or before a closed period: correct the stock with an adjustment today",
            ),
            e => e,
        })?;
        crate::excise::ensure_open(st, ctx, day, &[m.item_id]).await?;
        // Every later sale costs something else then.
        crate::filings::ensure_ct_open(st, ctx, &[(day, Date::MAX)]).await?;
    }
    Ok(())
}

/// Stores movements taken back in the caller's transaction, which holds the lot lock (`lots::lock`) and `old`, the
/// movements as they were. `edits`: what is stored from now on, by id, or new; those with `taken_back` get their value
/// here. `409` when a landed cost, a write-down, tax stamps or a batch or serial number used since hangs on one.
pub(crate) async fn store_taken_back(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    old: &[StoredMovement],
    edits: &mut [StoredMovement],
) -> AppResult<()> {
    let of: BTreeSet<Uuid> = old.iter().map(|m| m.item_id).collect();
    for item in &of {
        lock_item(&mut *tx, ctx, *item).await?;
    }
    let ids: Vec<Uuid> = old.iter().map(|m| m.id).collect();
    if let Some(number) = crate::assembly::landed_on(st, ctx, &ids).await? {
        let message = format!("Cancel the landed cost on this receipt first: {number}");
        return Err(AppError::conflict("stock_landed", message));
    }
    if crate::excise::load_ranges(st, ctx).await?.iter().any(|(_, r)| r.movement_id.is_some_and(|m| ids.contains(&m))) {
        return Err(AppError::conflict("stock_stamps", "Digital tax stamps are recorded for this batch"));
    }
    let stored = load_movements(st, ctx).await?;
    for m in old {
        // A write-down is the last of its day and was worked out on the units it found.
        let order = |x: &StoredMovement| (x.data.date.clone(), x.data.kind == "value", x.id);
        let later = |v: &&StoredMovement| v.item_id == m.item_id && v.data.kind == "value" && order(v) > order(m);
        if let Some(v) = stored.iter().filter(later).max_by_key(|v| order(v)) {
            let message = format!("Take the later write-down or its reversal back first: {}", v.data.date);
            return Err(AppError::conflict("stock_written_down", message));
        }
    }
    let mut items = load_items(st, ctx).await?;
    items.retain(|i| of.contains(&i.id));
    let was = valuations_with(st, ctx, &items, None, &[]).await?;
    for m in edits.iter_mut() {
        let (kind, worth) = (m.data.event_kind(), m.data.worth());
        let Some(back) = &mut m.data.taken_back else { continue };
        let mut history = was.get(&m.item_id).into_iter().flat_map(|v| &v.history);
        // The part of a receipt that never came is worth its quantity at the receipt's price.
        back.value = history.find(|a| a.source_id == m.id && a.kind == kind).map_or(worth, |a| a.value - a.variance);
    }
    let will = valuations_with(st, ctx, &items, None, edits).await?;
    ensure_uncounted(st, ctx, old, &was, &will).await?;
    if old.iter().any(|m| m.data.lots.iter().any(|l| l.lot.is_some())) {
        let none = Valuation::default();
        for m in old {
            let serial = items.iter().any(|i| i.id == m.item_id && i.data.tracking == "serial");
            let (was, will) = (was.get(&m.item_id).unwrap_or(&none), will.get(&m.item_id).unwrap_or(&none));
            let day = v::parse_date(&m.data.date).unwrap_or(Date::MIN);
            if let Some(lot) = crate::lots::missing(was, will, &m.data.lots, serial, day) {
                let message = format!("Units of this batch or serial number were sold or moved since: {lot}");
                return Err(AppError::conflict("stock_lot_used", message));
            }
        }
    }
    for m in edits.iter() {
        let mut id = m.id;
        if ids.contains(&id) {
            save_movement(&mut *tx, ctx, id, &m.data).await?;
        } else if m.data.taken_back.is_some() {
            id = insert_movement(&mut *tx, ctx, m.item_id, &m.data).await?;
        }
        if m.data.taken_back.is_some() {
            let details = json!({ "item_id": m.item_id, "movement_id": id, "kind": m.data.kind });
            ctx.audit_tx(&mut *tx, "stock.movement_taken_back", details).await?;
        }
    }
    Ok(())
}

/// `409` when an approved stock count counted units of `old`, entered before it: without them (`will`; `was`: with them) the
/// books held something else at a place it counted, and the difference it booked would be wrong.
async fn ensure_uncounted(
    st: &AppState,
    ctx: &CompanyCtx,
    old: &[StoredMovement],
    was: &HashMap<Uuid, Valuation>,
    will: &HashMap<Uuid, Valuation>,
) -> AppResult<()> {
    let counts = inventory::load_all::<inventory::CountDoc>(st, ctx, inventory::COUNTS, None).await?;
    for c in counts.iter().filter(|c| c.status == "approved") {
        let Some(day) = v::parse_date(&c.doc.date) else { continue };
        let approved = v::version(&c.doc.approved_at)?.map(|at| at.unix_timestamp_nanos() / 1_000_000);
        // An entry has the millisecond it was made in its id (UUID version 7).
        let before = |m: &StoredMovement| {
            let made = m.data.first.unwrap_or(m.id).get_timestamp().map(|t| t.to_unix());
            let made = made.map(|(secs, nanos)| i128::from(secs) * 1000 + i128::from(nanos) / 1_000_000);
            made.zip(approved).is_none_or(|(made, approved)| made <= approved)
        };
        for m in old.iter().filter(|m| before(m)) {
            let held = |of: &HashMap<Uuid, Valuation>| {
                of.get(&m.item_id).map(|v| crate::lots::held_at(v, c.doc.location_id, day)).unwrap_or_default()
            };
            let (was, will) = (held(was), held(will));
            let moved = |l: &inventory::CountLine| {
                let place = (l.bin.clone(), l.lot.clone());
                let at = |of: &BTreeMap<crate::lots::Key, Decimal>| of.get(&place).copied().unwrap_or_default();
                l.item_id == m.item_id && l.counted.is_some() && at(&was) != at(&will)
            };
            if c.doc.lines.iter().any(moved) {
                let message = format!(
                    "A stock count approved since has counted these units, so only their price can change; correct the \
                     quantity with an adjustment today: {}",
                    c.number
                );
                return Err(AppError::conflict("stock_counted", message));
            }
        }
    }
    Ok(())
}

/// Links purchase `expense` to receipt `id`, which no purchase pays (the one that did was deleted or reversed, or none came
/// yet). It takes the receipt's cost of it; a purchase of one line for less than that says what the goods cost.
pub async fn link_bill(st: &AppState, ctx: &CompanyCtx, item: &Item, id: Uuid, expense: Uuid) -> AppResult<()> {
    ctx.require(Role::Accountant)?;
    let m = own_movement(st, ctx, item, id).await?;
    if m.data.kind != "receipt" || m.data.excise.as_deref() == Some("production") {
        return Err(AppError::field("expense_id", "invalid"));
    }
    expenses::load_one(st, ctx, expense).await.map_err(|_| AppError::field("expense_id", "invalid"))?;
    let mut tx = ctx.begin(&st.db).await?;
    let left = crate::assembly::cost_left(st, ctx, &mut tx, expense).await?.unwrap_or_default();
    let bill = expenses::load_locked(&mut tx, ctx, expense, false).await?;
    let mut m = lock_movements(&mut tx, ctx, &[id]).await?.remove(0).data;
    let linked: Vec<Uuid> = m.shares().iter().map(|b| b.expense_id).collect();
    if live_bill(&m, &expenses::standing(&mut *tx, ctx, &linked).await?).is_some() {
        return Err(AppError::conflict("receipt_billed", "A purchase pays for this receipt already"));
    }
    let worth = m.worth();
    let whole = bill.data.parts().len() == 1 && left > Decimal::ZERO && left == ledger::part_cost(&bill.data, 0);
    if left < worth && !whole {
        return Err(AppError::field("expense_id", "out_of_range"));
    }
    let before = bill_effects(&mut tx, ctx, &bill).await?;
    m.expense_id = None;
    m.receipt_bills = vec![ReceiptBill {
        expense_id: expense,
        quantity: m.quantity,
        amount: worth,
        part: 0,
        billed: (left < worth).then_some((m.quantity, m.quantity)),
        rate: None,
        foreign: None,
        legacy_cash: false,
    }];
    save_movement(&mut tx, ctx, id, &m).await?;
    let after = bill_effects(&mut tx, ctx, &bill).await?;
    ensure_effects_open(st, ctx, &before, &after).await?;
    let (first, days) = effect_days(&before, &after);
    let days = days.into_iter().map(|d| (d, d)).chain(first.map(|d| (d, Date::MAX)));
    crate::filings::ensure_ct_open(st, ctx, &Vec::from_iter(days)).await?;
    let details = json!({ "item_id": item.id, "movement_id": id, "expense_id": expense });
    ctx.audit_tx(&mut tx, "stock.movement_billed", details).await?;
    tx.commit().await?;
    Ok(())
}

/// Goods lines without an HS code take the one their item has now.
pub(crate) async fn take_hs_codes(st: &AppState, ctx: &CompanyCtx, lines: &mut [invoices::Line]) -> AppResult<()> {
    for l in lines.iter_mut().filter(|l| l.item_type != "S" && l.hs_code.is_none()) {
        let Some(id) = l.item_id else { continue };
        match load_item(st, ctx, id).await {
            Ok(item) => l.hs_code = item.data.hs_code,
            Err(AppError::Api { code: "not_found", .. }) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// A movement changes the average cost of every later sale of the item, so it may not be dated in or
/// before a closed period (a filed VAT period or closed books): the cost of sales filed there would move.
pub(crate) async fn ensure_after_locked(st: &AppState, ctx: &CompanyCtx, date: Date) -> AppResult<()> {
    if let Some(until) = crate::filings::locked_until(&st.db, ctx.id).await?.filter(|until| date <= *until) {
        return Err(AppError::conflict(
            "period_locked",
            format!(
                "This changes stock from {date} on, and with it the cost of sales of the period closed until {until}"
            ),
        ));
    }
    Ok(())
}

/// Whether what moved `items` on `day` may still change: the books are open from then on, no excise return of theirs is filed
/// and no Corporate Tax return with those days is approved.
pub(crate) async fn may_change(st: &AppState, ctx: &CompanyCtx, day: &str, items: &[Uuid]) -> AppResult<bool> {
    let Some(day) = v::parse_date(day) else { return Ok(false) };
    let open = async {
        ensure_after_locked(st, ctx, day).await?;
        crate::excise::ensure_open(st, ctx, day, items).await?;
        crate::filings::ensure_ct_open(st, ctx, &[(day, Date::MAX)]).await
    };
    match open.await {
        Err(AppError::Api { code: "period_locked" | "ct_return_approved", .. }) => Ok(false),
        done => done.map(|()| true),
    }
}

/// The checks of `record_movement`, for a caller that inserts on its own transaction (`insert_movement`).
pub async fn checked_movement(
    st: &AppState,
    ctx: &CompanyCtx,
    item: &Item,
    mut m: MovementData,
) -> AppResult<MovementData> {
    ctx.require(Role::Accountant)?;
    m.receipt_bills.clear();
    m.written_to = None;
    (m.exchange_rate, m.foreign, m.taken_back, m.first) = (None, None, None, None);
    if !item.data.track_stock {
        return Err(AppError::conflict("stock_not_tracked", "Turn on stock tracking for this item first"));
    }
    m.validate()?;
    m.excise_by_units = matches!(m.excise.as_deref(), Some("import" | "production"));
    m.tax_paid_per_unit = match (&item.data.excise, m.excise.as_deref(), v::parse_date(&m.date)) {
        (Some(x), Some("import" | "production"), Some(day)) => Some(crate::excise::unit_tax(x, day, true)),
        _ => None,
    };
    if let Some(mut d) = m.supplier_excise_declaration.take() {
        d.version_id = Some(d.validate(st, ctx, item, &m).await?);
        m.supplier_excise_declaration = Some(d);
    }
    if m.excise.is_some() && item.data.excise.is_none() {
        return Err(AppError::field("excise", "invalid")); // excise events are for excise goods
    }
    if let Some(d) = v::parse_date(&m.date) {
        ensure_after_locked(st, ctx, d).await?; // stock postings land on this date
        crate::excise::ensure_open(st, ctx, d, &[item.id]).await?;
    }
    m.location_id = Some(inventory::location_for(st, ctx, m.location_id).await?);
    let all = crate::dimensions::load(st, ctx).await?;
    if !all.is_empty() {
        let locations = inventory::load_locations(st, ctx).await?;
        let here = locations.iter().find(|l| Some(l.id) == m.location_id).map(|l| l.data.dims.clone());
        crate::dimensions::fill(&all, &mut m.dims, &[&here.unwrap_or_default()]);
        let mut e = Errors::default();
        crate::dimensions::check(&all, &m.dims, "dims", None, &mut e);
        e.finish()?;
    }
    if let Some(eid) = m.expense_id {
        let bill = expenses::load_one(st, ctx, eid).await.map_err(|_| AppError::field("expense_id", "invalid"))?;
        // The link adds the clearing entry; it must not land in a filed period either.
        if let Some(d) = v::parse_date(&m.date) {
            ensure_clearing_open(st, ctx, &bill, d).await?;
        }
    }
    Ok(m)
}

/// The batches, serials and bins of a checked movement, on the transaction that stores it (`lots::resolve`):
/// opening stock and receipts bring theirs, adjustments bring or take them, a move takes them from where
/// they are into `to_bin` of the same location.
pub async fn resolve_lots(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    item: &Item,
    m: &mut MovementData,
    field: &str,
    instead: Option<&StoredMovement>,
) -> AppResult<()> {
    let (Some(location), Some(date)) = (m.location_id, v::parse_date(&m.date)) else { return Ok(()) };
    if let Some(bin) = &m.to_bin {
        let bins =
            inventory::load_locations(st, ctx).await?.into_iter().find(|l| l.id == location).map(|l| l.data.bins);
        if !bins.unwrap_or_default().contains(bin) {
            return Err(AppError::field("to_bin", "invalid"));
        }
    }
    let quantity = if m.kind == "move" { -m.quantity } else { m.quantity };
    let want = crate::lots::Want { item_id: item.id, quantity, lots: &mut m.lots, field: field.into() };
    crate::lots::resolve_with(st, ctx, conn, location, date, vec![want], false, instead).await
}

/// Moves the receipts bill `old` covers to `new`, its corrected copy (or the same bill), each to where `lines` says its
/// line is now (`ReceiptBill::moved`).
pub(crate) async fn relink_bill(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    old: Uuid,
    new: Uuid,
    lines: &[Option<usize>],
) -> AppResult<()> {
    for StoredMovement { id, data: mut m, .. } in movements_on(db, ctx).await? {
        if m.expense_id != Some(old) && !m.receipt_bills.iter().any(|b| b.expense_id == old) {
            continue;
        }
        m.expense_id = m.expense_id.map(|e| if e == old { new } else { e });
        for b in m.receipt_bills.iter_mut().filter(|b| b.expense_id == old) {
            *b = ReceiptBill { expense_id: new, ..b.clone().moved(lines) };
        }
        save_movement(&mut *db, ctx, id, &m).await?;
    }
    Ok(())
}

pub(crate) async fn save_movement(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    m: &MovementData,
) -> AppResult<()> {
    sqlx::query("UPDATE stock_movements SET data = $3 WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "stock_movements", id, m))
        .execute(db)
        .await?;
    Ok(())
}

/// A receipt typed on the item keeps its own price, whatever the purchase linked to it says. Once that purchase is
/// corrected (`now` to `next`), one that took a line of it whole costs what the line says, as an order's receipt does
/// (`ReceiptBill::billed`). Where the purchase's lines leave open which one is the receipt's, it keeps its price.
pub(crate) async fn follow_bill(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    now: &StoredExpense,
    next: &StoredExpense,
) -> AppResult<()> {
    let (parts, after) = (now.data.parts(), next.data.parts());
    let kept = crate::purchasing::kept_lines(&parts, &after);
    let costs: Vec<Decimal> = (0..parts.len()).map(|i| ledger::part_cost(&now.data, i)).collect();
    // A line of another cost account or other dimensions is no other line of the receipt's goods.
    let alike = |a: usize, b: usize| {
        let of = |i: usize| parts.get(i).map(|p| (p.cost_account(), &p.dims));
        of(a) == of(b)
    };
    let changed = |i: usize| kept[i].is_some_and(|to| ledger::part_cost(&next.data, to) != costs[i]);
    if !(0..parts.len()).any(changed) {
        return Ok(());
    }
    let mut links = movements_on(&mut *db, ctx).await?;
    links.retain(|m| m.data.receipt_bills.iter().any(|b| b.expense_id == now.id));
    // An order's bill says itself what each receipt costs, or no longer does.
    if links.is_empty() || crate::purchasing::order_for_bill(&mut *db, ctx, now.id, None).await?.is_some() {
        return Ok(());
    }
    for (receipts, part) in whole_lines(&links, now.id, &costs, &alike) {
        if !changed(part) {
            continue;
        }
        let of: Decimal = receipts.iter().map(|i| links[*i].data.quantity).sum();
        let mut through = Decimal::ZERO;
        for i in receipts {
            let m = &mut links[i];
            through += m.data.quantity;
            for b in m.data.receipt_bills.iter_mut().filter(|b| b.expense_id == now.id) {
                (b.billed, b.part) = (Some((through, of)), part);
            }
            save_movement(&mut *db, ctx, m.id, &m.data).await?;
        }
    }
    Ok(())
}

/// The receipts (their places in `links`) of one item at one price that together cost what exactly one line of `bill`
/// does (`costs`), with that line: one of the cost account and dimensions they are cleared from (`alike`). A price typed to
/// four decimals can miss it by its rounding.
#[allow(clippy::type_complexity)]
fn whole_lines(
    links: &[StoredMovement],
    bill: Uuid,
    costs: &[Decimal],
    alike: &dyn Fn(usize, usize) -> bool,
) -> Vec<(Vec<usize>, usize)> {
    let mut taken = BTreeSet::new();
    let mut groups: BTreeMap<(Uuid, Option<Decimal>, usize), (Vec<usize>, Decimal, Decimal)> = BTreeMap::new();
    for (i, m) in links.iter().enumerate() {
        let share = m.data.receipt_bills.iter().find(|b| b.expense_id == bill);
        match share {
            Some(b) if b.billed.is_some() => _ = taken.insert(b.part),
            Some(b) => {
                let g = groups.entry((m.item_id, m.data.unit_cost, b.part)).or_default();
                g.0.push(i);
                (g.1, g.2) = (g.1 + b.amount, g.2 + m.data.quantity);
            }
            None => {}
        }
    }
    let fits = |part: usize, (_, amount, units): &(Vec<usize>, Decimal, Decimal), line: usize| {
        let cost = costs[line];
        cost > Decimal::ZERO && alike(part, line) && (*amount - cost).abs() <= *units * Decimal::new(5, 5)
    };
    let mut out = Vec::new();
    for (k, g) in &groups {
        let lines: Vec<usize> = (0..costs.len()).filter(|i| fits(k.2, g, *i)).collect();
        if let [line] = lines[..]
            && !taken.contains(&line)
            && !groups.iter().any(|(other, x)| other != k && fits(other.2, x, line))
        {
            out.push((g.0.clone(), line));
        }
    }
    out
}

/// Stores a checked movement on the caller's transaction (stock counts record theirs with the approval).
pub async fn insert_movement(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    item_id: Uuid,
    m: &MovementData,
) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    if let Some(proof) = &m.supplier_excise_declaration {
        proof.retain(db, ctx).await?;
    }
    sqlx::query("INSERT INTO stock_movements (id, company_id, item_id, data) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(item_id)
        .bind(seal_doc(&ctx.dek, "stock_movements", id, m))
        .execute(db)
        .await?;
    Ok(id)
}

// ---------------------------------------------------------------------------
// AI-assisted entry
// ---------------------------------------------------------------------------

fn suggest_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["items", "notes"],
        "properties": {
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "description", "sku", "item_type", "unit_code", "price", "currency", "tax_category",
                                 "hs_code", "cost", "confidence"],
                    "properties": {
                        "name": { "type": "string", "description": "Short product or service name, max 200 characters" },
                        "description": nullable("Text for invoice lines, or null"),
                        "sku": nullable("Article code or SKU if shown"),
                        "item_type": { "type": "string", "enum": ITEM_TYPES, "description": "G goods, S services, B both" },
                        "unit_code": { "type": "string", "enum": UNIT_CODES,
                                       "description": "H87 piece, C62 unit, HUR hour, DAY day, MON month, KGM kg, MTR metre, LTR litre, E48 service unit, MIN minute, WEE week, ANN year, GRM gram, TNE tonne, CMT cm, MMT mm, KMT km, MTK m², MTQ m³, MLT ml, KWH kWh, SET set, PR pair, DZN dozen, XBX box, XCT carton, XPK package, XBG bag, XPX pallet, LS lump sum" },
                        "price": nullable("Selling price per unit excluding VAT as a plain decimal like 1499.00"),
                        "currency": nullable("ISO 4217 code of the prices"),
                        "tax_category": { "type": "string", "enum": calc::CATEGORIES },
                        "hs_code": nullable("Customs tariff (HS) code digits for goods (6 to 12 digits); null when unsure"),
                        "cost": nullable("Purchase cost per unit excluding VAT, when the source shows what the business pays"),
                        "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
                    }
                }
            },
            "notes": nullable("Anything the user should double-check"),
        }
    })
}

const SUGGEST_SYSTEM: &str = "You turn product lists, price lists, catalogues, menus and supplier invoices into catalogue items \
for a UAE business. One item per distinct product or service; skip totals, taxes, shipping and discount lines. \
Prices exclude VAT; when a price is shown including 5% VAT, divide by 1.05. When the source is a supplier invoice or a cost \
list, put what the business pays in 'cost' and leave 'price' null unless a selling price is given. \
tax_category: S (standard 5%) for almost all goods and services in the UAE; Z (zero-rated) only for exports, international \
transport, certain education, healthcare and investment precious metals. From 1 October 2026, for standalone medical products \
use Z only with an Emirates Drug Establishment import permit or marketing approval (including conditional, emergency use \
or exclusive approval). Use S for cosmetics, nutritional supplements and products with no medical effect. \
If evidence is missing, flag for review in notes. E (exempt) only for bare land, residential leases, \
local passenger transport and certain financial services; O (out of scope) for things outside UAE VAT; AE (domestic reverse \
charge) only for gold, diamonds, mobile phones, tablets, computers, crude oil and electronic devices sold to a VAT-registered \
reseller. Never invent an HS code or a price you cannot read: use null and lower the confidence.";

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SuggestIn {
    pub text: Option<String>,
    /// A data URL: photo or PDF of a price list, menu or supplier invoice.
    pub file: Option<String>,
}

/// Asks the company's AI provider for catalogue items. Nothing is saved: every suggestion passes the
/// same normalisation and validation as manual input and comes back with its field errors.
pub async fn suggest(st: &AppState, ctx: &CompanyCtx, req: SuggestIn) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let text = req.text.unwrap_or_default();
    if text.is_empty() && req.file.is_none() {
        return Err(AppError::field("text", "required"));
    }
    if text.chars().count() > 20_000 {
        return Err(AppError::field("text", "too_long"));
    }
    let mut parts = Vec::new();
    if let Some(file) = &req.file {
        let (bytes, mime) = expenses::parse_file(file)?;
        parts.push(if mime == "application/pdf" {
            Part::Pdf(bytes)
        } else {
            Part::Image { mime: mime.into(), data: bytes }
        });
    }
    let vat = ctx.profile(&st.db).await?.vat_registered;
    parts.push(Part::Text(format!(
        "The business is {}VAT registered. Extract the catalogue items.\n\n{text}",
        if vat { "" } else { "not " }
    )));
    let settings = ai::load(st, ctx).await?;
    let raw = ai::json_call(st, ctx, &settings, "items_suggest", SUGGEST_SYSTEM, parts, suggest_schema()).await?;
    Ok(sanitize(&raw, vat))
}

/// Keeps what passes our own rules; the AI output is a suggestion, never trusted input.
pub fn sanitize(raw: &Value, vat_registered: bool) -> Value {
    let list: Vec<Value> = raw["items"]
        .as_array()
        .into_iter()
        .flatten()
        .take(100)
        .filter_map(|r| {
            let s = |k: &str| r[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
            let cut = |k: &str, n: usize| s(k).map(|x| x.chars().take(n).collect::<String>());
            let dec = |k: &str| {
                s(k).and_then(|x| x.replace([',', ' '], "").parse::<Decimal>().ok())
                    .filter(|d| *d >= Decimal::ZERO)
                    .map(|d| d.round_dp(4))
            };
            let pick = |k: &str, allowed: &[&str], fallback: &str| {
                s(k).map(|x| x.to_ascii_uppercase())
                    .filter(|x| allowed.contains(&x.as_str()))
                    .unwrap_or_else(|| fallback.into())
            };
            let mut d = ItemData {
                name: cut("name", 200)?,
                description: cut("description", 1000),
                sku: cut("sku", 64),
                item_type: pick("item_type", &ITEM_TYPES, "S"),
                unit_code: pick("unit_code", &UNIT_CODES, "C62"),
                price: dec("price").unwrap_or_default(),
                currency: s("currency")
                    .map(|c| c.to_ascii_uppercase())
                    .filter(|c| v::is_currency(c))
                    .unwrap_or_else(|| "AED".into()),
                tax_category: if vat_registered { pick("tax_category", &calc::CATEGORIES, "S") } else { "O".into() },
                hs_code: s("hs_code"),
                cost: dec("cost"),
                ..Default::default()
            };
            d.normalize();
            if d.hs_code
                .as_deref()
                .is_some_and(|h| !(4..=12).contains(&h.len()) || !h.bytes().all(|b| b.is_ascii_digit()))
            {
                d.hs_code = None; // an unusable guess is worse than none
            }
            let confidence = s("confidence").filter(|c| ["high", "medium", "low"].contains(&c.as_str()));
            let errors: serde_json::Map<String, Value> = d.errors().into_iter().map(|(k, c)| (k, json!(c))).collect();
            Some(json!({ "item": d, "confidence": confidence.unwrap_or_else(|| "low".into()), "errors": errors }))
        })
        .collect();
    json!({
        "suggestions": list,
        "notes": raw["notes"].as_str().map(|n| n.chars().take(1000).collect::<String>()),
    })
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "items.data",
        aad: "items",
        select: "SELECT id, data FROM items WHERE company_id = $1",
        update: "UPDATE items SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "stock_movements.data",
        aad: "stock_movements",
        select: "SELECT id, data FROM stock_movements WHERE company_id = $1",
        update: "UPDATE stock_movements SET data = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/items", get(list).post(create))
        .route("/api/companies/{cid}/items/bulk", post(bulk))
        .route("/api/companies/{cid}/items/suggest", post(suggest_route))
        .route("/api/companies/{cid}/items/{id}", get(read).put(update))
        .route("/api/companies/{cid}/items/{id}/movements", get(history).post(add_movement))
        .route("/api/companies/{cid}/items/{id}/movements/{mid}", delete(remove_movement))
        .route("/api/companies/{cid}/items/{id}/movements/{mid}/bill", post(bill_movement))
        .route("/api/companies/{cid}/stock", get(stock))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListQuery {
    q: Option<String>,
    archived: bool,
}

fn matches(i: &Item, q: &str) -> bool {
    let q = q.trim().to_lowercase();
    q.is_empty()
        || [Some(&i.data.name), i.data.sku.as_ref(), i.data.description.as_ref(), i.data.barcode.as_ref()]
            .into_iter()
            .flatten()
            .any(|f| f.to_lowercase().contains(&q))
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<Value>>> {
    let items = load_items(&st, &ctx).await?;
    let vals = valuations(&st, &ctx, &items).await?;
    let reserved = crate::orders::reserved(&st, &ctx).await?;
    Ok(Json(
        items
            .iter()
            .filter(|i| i.data.archived == q.archived && matches(i, q.q.as_deref().unwrap_or("")))
            .map(|i| item_json(i, vals.get(&i.id).map(|v| (v, &reserved))))
            .collect(),
    ))
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(data): Input<ItemData>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let item = insert_items(&st, &ctx, vec![data]).await?.remove(0);
    Ok((StatusCode::CREATED, Json(item_json(&item, None))))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BulkIn {
    items: Vec<ItemData>,
}

async fn bulk(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<BulkIn>) -> AppResult<Json<Vec<Value>>> {
    if req.items.is_empty() || req.items.len() > 200 {
        return Err(AppError::field("items", if req.items.is_empty() { "required" } else { "too_long" }));
    }
    let saved = insert_items(&st, &ctx, req.items).await?;
    Ok(Json(saved.iter().map(|i| item_json(i, None)).collect()))
}

async fn suggest_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SuggestIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(suggest(&st, &ctx, req).await?))
}

/// Item with stock and its movement history (newest first).
async fn detail(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let item = load_item(st, ctx, id).await?;
    let vals = valuations(st, ctx, std::slice::from_ref(&item)).await?;
    let reserved = crate::orders::reserved(st, ctx).await?;
    let mut out = item_json(&item, vals.get(&id).map(|v| (v, &reserved)));
    let history: Vec<&Applied> = vals.get(&id).map(|v| v.history.iter().rev().collect()).unwrap_or_default();
    out["movements"] = json!(history);
    entries(st, ctx, id, &mut out).await?;
    Ok(out)
}

/// Beside the movements: `entries`, the stored ones by id with the document each belongs to, else the purchase that
/// pays it and what its correction starts from; and `taken_back`, newest first, with who, when and why.
async fn entries(st: &AppState, ctx: &CompanyCtx, item: Uuid, out: &mut Value) -> AppResult<()> {
    let mut list = every_movement(&mut *st.db.acquire().await?, ctx).await?;
    list.retain(|m| m.item_id == item);
    let (gone, live): (Vec<_>, Vec<_>) = list.into_iter().partition(|m| m.data.taken_back.is_some());
    let documents = documents_of(st, ctx, &live.iter().map(|m| m.id).collect()).await?;
    let ids = Vec::from_iter(live.iter().flat_map(|m| m.data.shares()).map(|b| b.expense_id));
    let bills = expenses::standing(&st.db, ctx, &ids).await?;
    let entry = |m: &StoredMovement| {
        let d = &m.data;
        json!({ "document": documents.get(&m.id), "bill": live_bill(d, &bills), "excise": d.excise,
                "permit_no": d.permit_no, "supplier_excise_declaration": d.supplier_excise_declaration, "dims": d.dims,
                "in_journal": d.in_journal })
    };
    out["entries"] = live.iter().map(|m| (m.id.to_string(), entry(m))).collect::<serde_json::Map<_, _>>().into();
    let main = inventory::main_location(&inventory::load_locations(st, ctx).await?);
    let mut rows: Vec<(Date, Value)> = Vec::new();
    for m in gone.iter().rev() {
        let (Some(a), Some(b)) = (m.gone(main), &m.data.taken_back) else { continue };
        let mut row = json!(a);
        row["taken_back"] = json!({ "at": b.at, "by": b.by, "reason": b.reason });
        rows.push((a.date, row));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    out["taken_back"] = rows.into_iter().map(|r| r.1).collect();
    Ok(())
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(detail(&st, &ctx, id).await?))
}

/// Stock tracking and the catalogue cost (which values sales before the first receipt) shape the item's
/// stock postings back to its first movement. Turning tracking off would drop its history from the books
/// (`409 stock_history`); turning it on or changing the cost may not change a closed period (`409 period_locked`).
async fn ensure_stock_kept(st: &AppState, ctx: &CompanyCtx, old: &Item, new: &ItemData) -> AppResult<()> {
    let (was, is) = (old.data.track_stock, new.track_stock);
    // Units already in stock carry no batch or serial: an item may start tracking batches at any time (those
    // units are taken last), anything else needs it to hold no units anywhere.
    if was && is && old.data.tracking != new.tracking && !(old.data.tracking == "none" && new.tracking == "batch") {
        let vals = valuations(st, ctx, std::slice::from_ref(old)).await?;
        if vals.get(&old.id).is_some_and(|v| !v.on_hand.is_zero() || !v.places.is_empty()) {
            return Err(AppError::conflict(
                "stock_on_hand",
                "This item has units in stock: count them out (or sell them) before changing how they are told apart",
            ));
        }
    }
    if (!was && !is) || (was == is && old.data.cost == new.cost) {
        return Ok(());
    }
    let entries = async |i: &Item| -> AppResult<(bool, std::collections::BTreeSet<(Date, String)>)> {
        let vals = valuations(st, ctx, std::slice::from_ref(i)).await?;
        let Some(v) = vals.get(&i.id) else { return Ok((false, Default::default())) };
        // An assembly posts one entry for all its items (`assembly::postings`): here what it took of this one.
        let used = v.history.iter().filter(|a| a.kind == EventKind::Assembly).map(|a| (a.date, a.value.to_string()));
        let posted = item_postings(i, v).into_iter().map(|p| (p.date, format!("{:?}", p.lines)));
        Ok((!v.history.is_empty(), posted.chain(used).collect()))
    };
    let (history, before) = entries(old).await?;
    if !is {
        return match history {
            true => Err(AppError::conflict(
                "stock_history",
                "This item has stock history: stock tracking stays on (archive the item instead)",
            )),
            false => Ok(()),
        };
    }
    let (_, after) = entries(&Item { data: new.clone(), ..old.clone() }).await?;
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, before.symmetric_difference(&after).map(|e| e.0)).await
}

/// An item as an edit sends it: with `updated_at` of the version the edit started from, the save is
/// refused (`409 item_changed`) if someone changed the item since; without it, the last write wins.
#[derive(Deserialize)]
struct ItemIn {
    #[serde(flatten)]
    data: ItemData,
    #[serde(default)]
    updated_at: Option<String>,
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(body): Input<ItemIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut data = body.data;
    data.normalize();
    data.validate()?;
    if let Some(x) = &data.excise {
        x.check_report(&st, &ctx).await?
    }
    let changed = crate::custom_fields::check(&st, &ctx, "item", Some(id), &mut data.custom_fields).await?;
    let version = v::version(&body.updated_at)?;
    check_rule_locations(&st, &ctx, std::slice::from_ref(&data)).await?;
    let old = load_item(&st, &ctx, id).await?.data;
    check_ledger_fields(&st, &ctx, std::slice::from_ref(&data), Some(&old)).await?;
    crate::assembly::check_components(&st, &ctx, std::slice::from_ref(&data), &[Some(id)]).await?;
    // An EX203D approval holds the company exclusively while checking these items.
    let mut tx = ctx.begin(&st.db).await?;
    let before = load_item(&st, &ctx, id).await?;
    ensure_stock_kept(&st, &ctx, &before, &data).await?;
    crate::excise::ensure_item_unchanged(&st, &ctx, &before, &data).await?;
    // A bill can put the item in transit before its first movement. Count it as tracked to find
    // the same bills whichever way the switch goes.
    let bills = if before.data.track_stock != data.track_stock {
        let stock = crate::purchasing::stock_for(&mut *tx, &ctx, &BTreeSet::from([id])).await?;
        stock.pending.into_iter().map(|(link, _)| link.expense_id).collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let effects = crate::purchasing::effects(&mut tx, &ctx, &bills).await?;
    crate::revisions::track(&mut tx, &ctx, "items", id, &data).await?;
    sqlx::query(
        "UPDATE items SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND ($4::timestamptz IS NULL OR updated_at = $4) RETURNING id",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "items", id, &data))
    .bind(version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| match version {
        Some(_) => AppError::conflict("item_changed", "This item was changed meanwhile; reload it"),
        None => AppError::not_found(),
    })?;
    if !bills.is_empty() {
        let after = crate::purchasing::effects(&mut tx, &ctx, &bills).await?;
        ensure_effects_open(&st, &ctx, &effects, &after).await?;
    }
    ctx.audit_tx(&mut tx, "item.updated", json!({ "item_id": id })).await?;
    tx.commit().await?;
    crate::rules::emit(&st, ctx.id, "item", id, "updated", &changed, &[]).await;
    Ok(Json(detail(&st, &ctx, id).await?))
}

async fn add_movement(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(m): Input<MovementData>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let item = load_item(&st, &ctx, id).await?;
    record_movement(&st, &ctx, &item, m).await?;
    Ok((StatusCode::CREATED, Json(detail(&st, &ctx, id).await?)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TakeBackIn {
    reason: String,
    /// The right entry, recorded in the same step.
    replacement: Option<MovementData>,
}

async fn remove_movement(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, movement)): Path<(Uuid, Uuid, Uuid)>,
    Input(req): Input<TakeBackIn>,
) -> AppResult<Json<Value>> {
    let item = load_item(&st, &ctx, id).await?;
    take_back(&st, &ctx, &item, movement, &req.reason, req.replacement).await?;
    Ok(Json(detail(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BillMovementIn {
    expense_id: Uuid,
}

async fn bill_movement(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, movement)): Path<(Uuid, Uuid, Uuid)>,
    Input(req): Input<BillMovementIn>,
) -> AppResult<Json<Value>> {
    let item = load_item(&st, &ctx, id).await?;
    link_bill(&st, &ctx, &item, movement, req.expense_id).await?;
    Ok(Json(detail(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HistoryQuery {
    location: Option<Uuid>,
    /// csv, xlsx or pdf: a download instead of JSON.
    format: Option<String>,
}

/// An item's movements, newest first, optionally at one location (with that location's balance).
async fn history(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<HistoryQuery>,
) -> AppResult<axum::response::Response> {
    use axum::response::IntoResponse;
    let item = load_item(&st, &ctx, id).await?;
    let val = valuations(&st, &ctx, std::slice::from_ref(&item)).await?.remove(&id).unwrap_or_default();
    let rows: Vec<&Applied> =
        val.history.iter().rev().filter(|a| q.location.is_none_or(|l| a.location_id == l)).collect();
    let Some(format) = q.format else { return Ok(Json(json!(rows)).into_response()) };
    let locations = inventory::load_locations(&st, &ctx).await?;
    let name = |l: Uuid| locations.iter().find(|x| x.id == l).map(inventory::Location::label).unwrap_or_default();
    let header = ["Date", "Movement", "Reference", "Location", "Quantity", "Unit cost (AED)", "Value (AED)", "On hand"];
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|a| {
            let on_hand = if q.location.is_some() { a.location_on_hand } else { a.on_hand };
            vec![
                a.date.to_string(),
                serde_json::to_value(a.kind).ok().and_then(|k| k.as_str().map(str::to_string)).unwrap_or_default(),
                a.reference.clone(),
                name(a.location_id),
                a.quantity.normalize().to_string(),
                a.unit_cost.to_string(),
                a.value.to_string(),
                on_hand.normalize().to_string(),
            ]
        })
        .collect();
    let mut notes = vec![format!("{} {}", item.data.name, item.data.sku.as_deref().unwrap_or("")).trim().to_string()];
    if let Some(l) = q.location {
        notes.push(format!("Location: {}", name(l)));
    }
    ctx.audit(&st.db, "stock.history_exported", json!({ "item_id": id, "format": format })).await;
    crate::io::table(
        &format,
        &format!("stock-movements-{}", invoices::today()),
        "Stock movements",
        notes,
        header.map(String::from).to_vec(),
        table,
    )
    .await
}

async fn stock_data(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let items = load_items(st, ctx).await?;
    let vals = valuations(st, ctx, &items).await?;
    let tracked: Vec<(&Item, &Valuation)> = items.iter().filter_map(|i| vals.get(&i.id).map(|v| (i, v))).collect();
    let reserved = crate::orders::reserved(st, ctx).await?;
    let summary = |(i, v): &(&Item, &Valuation)| {
        let held = units_at(&reserved, i.id, None);
        json!({ "id": i.id, "name": i.data.name, "sku": i.data.sku, "unit_code": i.data.unit_code, "on_hand": v.on_hand,
                "average": v.average, "value": v.value, "reorder_level": i.data.reorder_level, "low": is_low(i, v, &reserved),
                "locations": v.locations, "in_transit": v.in_transit(), "reserved": held, "available": v.on_hand - held })
    };
    Ok(json!({
        "items": tracked.iter().map(summary).collect::<Vec<_>>(),
        "low_stock": tracked.iter().filter(|(i, v)| is_low(i, v, &reserved)).map(summary).collect::<Vec<_>>(),
        "total_value": round2(tracked.iter().map(|(_, v)| v.value).sum()),
    }))
}

async fn stock(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(stock_data(&st, &ctx).await?))
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

fn item_props() -> Value {
    json!({
        "name": { "type": "string" },
        "description": { "type": "string", "description": "text for invoice lines" },
        "sku": { "type": "string" },
        "item_type": { "type": "string", "enum": ITEM_TYPES, "description": "G goods, S services, B both" },
        "unit_code": { "type": "string", "enum": UNIT_CODES },
        "price": { "type": "string", "description": "selling price per unit excluding VAT, e.g. 1499.00" },
        "currency": { "type": "string", "description": "ISO 4217, default AED" },
        "tax_category": { "type": "string", "enum": calc::CATEGORIES, "description": "S 5% (default), Z zero, E exempt, O out of scope, AE reverse charge" },
        "exemption_code": { "type": "string", "enum": invoices::EXEMPTION_CODES, "description": "exempt items only: DL8.46.1 financial services, .2 residential property, .3 bare land, .4 local passenger transport" },
        "hs_code": { "type": "string", "description": "customs tariff code for goods" },
        "cost": { "type": "string", "description": "purchase cost per unit in AED" },
        "track_stock": { "type": "boolean", "description": "keep inventory for this goods item" },
        "reorder_level": { "type": "string" },
        "category": { "type": "string", "description": "group shown as a tile at the point of sale" },
        "barcode": { "type": "string", "description": "EAN/UPC or shop code a scanner reads" }
    })
}

const LOCATION_HINT: &str = "stock location id or name; default: the member's default location";

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "search_items",
        description: "Search the product and service catalogue by name, SKU or description. Returns prices, VAT category and stock on hand.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "query": { "type": "string" }, "include_archived": { "type": "boolean" } }), &[]),
    },
    Tool {
        name: "create_item",
        description: "Add a product or service to the catalogue. Goods need an HS code before they can be invoiced.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || obj(item_props(), &["name"]),
    },
    Tool {
        name: "suggest_items",
        description: "Turn free text (a product list, price list or description) into catalogue item suggestions with the company AI. Nothing is saved: show them to the user, then call create_item for the ones they want.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || obj(json!({ "text": { "type": "string" } }), &["text"]),
    },
    Tool {
        name: "get_stock",
        description: "Stock on hand (company-wide and per location id, plus units in transit), average cost and value of tracked items, and items at or below a reorder point. Pass an item id, name or SKU for one item with its movements.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "item": { "type": "string" } }), &[]),
    },
    Tool {
        name: "record_stock_receipt",
        description: "Record goods received into stock at a unit cost in AED (optionally linked to the purchase expense id).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "item": { "type": "string", "description": "item id, name or SKU" }, "quantity": { "type": "string" },
                        "unit_cost": { "type": "string", "description": "AED per unit excluding VAT" },
                        "date": { "type": "string", "description": "YYYY-MM-DD, default today" }, "expense_id": { "type": "string" },
                        "location": { "type": "string", "description": LOCATION_HINT },
                        "lot": { "type": "string", "description": "batch number, for items tracked by batch" },
                        "expiry": { "type": "string", "description": "the batch's expiry date, YYYY-MM-DD" },
                        "serials": { "type": "array", "items": { "type": "string" }, "description": "one serial number per unit, for items tracked by serial" } }),
                &["item", "quantity", "unit_cost"],
            )
        },
    },
    Tool {
        name: "adjust_stock",
        description: "Correct stock after a count or write-off: a signed quantity (negative removes units) with a reason.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "item": { "type": "string", "description": "item id, name or SKU" }, "quantity": { "type": "string" },
                        "reason": { "type": "string" }, "date": { "type": "string" },
                        "location": { "type": "string", "description": LOCATION_HINT },
                        "lot": { "type": "string", "description": "batch number (batch-tracked items)" },
                        "serials": { "type": "array", "items": { "type": "string" }, "description": "serial numbers (serial-tracked items)" } }),
                &["item", "quantity", "reason"],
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

/// An item by id, or by exact (case-insensitive) name or SKU.
pub async fn find_item(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Item> {
    if let Ok(id) = key.trim().parse::<Uuid>() {
        return load_item(st, ctx, id).await;
    }
    let key = key.trim().to_lowercase();
    load_items(st, ctx)
        .await?
        .into_iter()
        .find(|i| i.data.name.to_lowercase() == key || i.data.sku.as_deref().is_some_and(|s| s.to_lowercase() == key))
        .ok_or_else(AppError::not_found)
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let mut input = input.clone();
    stringify_numbers(&mut input);
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let link = |id: Uuid| Some(format!("/c/{}/items?open={id}", ctx.id));
    let card = |summary: String, id: Uuid| Some(ChatAction { tool: name.into(), ok: true, summary, link: link(id) });
    let today = || invoices::today().to_string();
    let result: AppResult<ToolOutput> = async {
        match name {
            "search_items" => {
                let items = load_items(st, ctx).await?;
                let vals = valuations(st, ctx, &items).await?;
                let reserved = crate::orders::reserved(st, ctx).await?;
                let all = input["include_archived"].as_str() == Some("true") || input["include_archived"] == true;
                let found: Vec<Value> = items
                    .iter()
                    .filter(|i| (all || !i.data.archived) && matches(i, &s("query").unwrap_or_default()))
                    .take(30)
                    .map(|i| item_json(i, vals.get(&i.id).map(|v| (v, &reserved))))
                    .collect();
                Ok((json!({ "items": found }), None))
            }
            "create_item" => {
                let mut fields = input.clone();
                fields.as_object_mut().map(|o| o.remove("track_stock")); // models send "true" as text too
                let mut data: ItemData =
                    serde_json::from_value(fields).map_err(|e| AppError::bad_request(format!("Invalid item: {e}")))?;
                data.track_stock = input["track_stock"] == "true" || input["track_stock"] == true;
                let mut saved = data.clone();
                saved.normalize();
                crate::agent::taken(&input, &saved)?;
                let item = insert_items(st, ctx, vec![data]).await?.remove(0);
                let summary = format!(
                    "Item {}: {} {} per {}",
                    item.data.name, item.data.currency, item.data.price, item.data.unit_code
                );
                Ok((item_json(&item, None), card(summary, item.id)))
            }
            "suggest_items" => Ok((suggest(st, ctx, SuggestIn { text: s("text"), file: None }).await?, None)),
            "get_stock" => match s("item") {
                Some(key) => {
                    let item = find_item(st, ctx, &key).await?;
                    Ok((detail(st, ctx, item.id).await?, None))
                }
                None => Ok((stock_data(st, ctx).await?, None)),
            },
            "record_stock_receipt" | "adjust_stock" => {
                let item = find_item(st, ctx, &s("item").unwrap_or_default()).await?;
                let receipt = name == "record_stock_receipt";
                // A count's correction is signed: "-3" takes three units out.
                let asked = s("quantity").ok_or_else(|| AppError::field("quantity", "required"))?;
                let down = asked.strip_prefix('-').filter(|_| !receipt);
                let units = json!({ "quantity": down.unwrap_or(&asked) });
                let units = crate::agent::tool_decimal(&units, "quantity", "quantity")?.unwrap_or_default();
                if s("expiry").is_some() && s("lot").is_none() {
                    return Err(AppError::field("lot", "required"));
                }
                let mut lots: Vec<LotLine> = input["serials"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str())
                    .map(|x| LotLine { lot: Some(x.to_string()), quantity: Decimal::ONE, ..Default::default() })
                    .collect();
                if let Some(lot) = s("lot") {
                    if !lots.is_empty() {
                        return Err(AppError::field("lot", "not_with_serials"));
                    }
                    lots.push(LotLine { lot: Some(lot), quantity: units, expiry: s("expiry"), ..Default::default() });
                }
                let m = MovementData {
                    lots,
                    kind: if receipt { "receipt" } else { "adjustment" }.into(),
                    date: s("date").unwrap_or_else(today),
                    quantity: if down.is_some() { -units } else { units },
                    unit_cost: crate::agent::tool_decimal(&input, "unit_cost", "unit_cost")?,
                    expense_id: crate::agent::tool_id(&input, "expense_id", "expense_id")?,
                    reason: s("reason"),
                    location_id: match s("location") {
                        Some(key) => Some(inventory::find_location(st, ctx, &key).await?),
                        None => None,
                    },
                    ..Default::default()
                };
                let qty = m.quantity;
                record_movement(st, ctx, &item, m).await?;
                let out = detail(st, ctx, item.id).await?;
                let verb = if receipt { "Received" } else { "Adjusted" };
                Ok((
                    out.clone(),
                    card(
                        format!(
                            "{verb} {qty} × {} (on hand {})",
                            item.data.name,
                            out["stock"]["on_hand"].as_str().unwrap_or("?")
                        ),
                        item.id,
                    ),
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

    fn ev(day: u8, kind: EventKind, qty: &str, cost: Option<&str>) -> Event {
        Event {
            date: Date::from_calendar_date(2026, time::Month::March, day).unwrap(),
            kind,
            quantity: d(qty),
            unit_cost: cost.map(d),
            written_to: None,
            location: Uuid::nil(),
            source_id: Uuid::now_v7(),
            reference: String::new(),
            expense_linked: false,
            produced: false,
            transfer_order: None,
            receipt: None,
            dims: Default::default(),
            lots: Vec::new(),
        }
    }

    #[test]
    fn weighted_average_and_cogs() {
        let v = value(
            vec![
                ev(1, EventKind::Opening, "10", Some("100")),
                ev(2, EventKind::Sale, "-4", None),
                ev(3, EventKind::Receipt, "6", Some("120")),
                ev(4, EventKind::Sale, "-12", None),
            ],
            Decimal::ZERO,
        );
        // 10 @ 100; sell 4 → 400; 6 left @ 100 + 6 @ 120 = 12 @ 110; sell all 12 → 1320 clears the value.
        let values: Vec<Decimal> = v.history.iter().map(|a| a.value).collect();
        assert_eq!(values, vec![d("1000.00"), d("-400.00"), d("720.00"), d("-1320.00")]);
        assert_eq!(v.history[2].average, d("110"));
        assert_eq!((v.on_hand, v.value), (Decimal::ZERO, d("0.00")));
    }

    #[test]
    fn a_receipt_follows_a_line_only_when_no_other_can_be_meant() {
        let (bill, lamp, chair) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let receipt = |item_id: Uuid, quantity: &str, cost: &str| {
            let mut data = MovementData {
                quantity: d(quantity),
                unit_cost: Some(d(cost)),
                expense_id: Some(bill),
                ..Default::default()
            };
            data.receipt_bills = data.shares();
            StoredMovement { id: Uuid::now_v7(), item_id, data }
        };
        let lines = |links: &[StoredMovement], costs: &[&str]| {
            let costs: Vec<Decimal> = costs.iter().map(|c| d(c)).collect();
            let mut found = whole_lines(links, bill, &costs, &|_, _| true);
            found.sort();
            found
        };
        let both = [receipt(lamp, "10", "60"), receipt(chair, "4", "100")];
        assert_eq!(lines(&both, &["400", "600"]), [(vec![0], 1), (vec![1], 0)]);
        assert_eq!(lines(&both, &["1000"]), [], "one line for both");
        assert_eq!(lines(&both, &["600", "600", "400"]), [(vec![1], 2)], "two lines of 600");
        assert_eq!(
            lines(&[receipt(lamp, "10", "60"), receipt(chair, "6", "100")], &["600"]),
            [],
            "two receipts of 600"
        );
        // Delivered twice at one price; and 1,000 screws for 33.33, typed at 0.0333 each.
        assert_eq!(lines(&[receipt(lamp, "4", "60"), receipt(lamp, "6", "60")], &["600"]), [(vec![0, 1], 0)]);
        assert_eq!(lines(&[receipt(lamp, "1000", "0.0333")], &["33.33"]), [(vec![0], 0)]);
        assert_eq!(lines(&[receipt(lamp, "10", "60")], &["650"]), [], "50 of it is something else");
        // One that follows its line already keeps it to itself.
        let mut tied = both.clone();
        tied[0].data.receipt_bills[0].billed = Some((d("10"), d("10")));
        tied[0].data.receipt_bills[0].part = 1;
        assert_eq!(lines(&tied, &["600", "400"]), [], "line 1 is the lamps'");
        // One lamp of ten on a bill of 1,000 for lamps and 100 of office services in another account.
        let one = [receipt(lamp, "1", "100")];
        assert_eq!(lines(&one, &["1000", "100"]), [(vec![0], 1)], "the same account");
        assert_eq!(whole_lines(&one, bill, &[d("1000"), d("100")], &|a, b| a == b), [], "another account");
    }

    #[test]
    fn excise_and_stamps_are_capitalised_into_stock_on_hand() {
        let v = value(
            vec![
                ev(1, EventKind::Excise, "0", Some("30")), // nothing on hand yet: stays an expense
                ev(2, EventKind::Receipt, "10", Some("5")),
                ev(2, EventKind::Excise, "0", Some("20")),
                ev(3, EventKind::Stamps, "0", Some("0.84")),
                ev(4, EventKind::Sale, "-10", None),
            ],
            Decimal::ZERO,
        );
        let values: Vec<Decimal> = v.history.iter().map(|a| a.value).collect();
        assert_eq!(values, vec![d("0"), d("50.00"), d("20.00"), d("0.84"), d("-70.84")]);
        assert_eq!(v.history[2].average, d("7"), "(50 + 20) / 10");
        assert_eq!((v.on_hand, v.value, v.locations[&Uuid::nil()]), (Decimal::ZERO, d("0.00"), Decimal::ZERO));
    }

    #[test]
    fn same_day_receipts_come_before_sales_and_credit_notes_return_at_average() {
        let v = value(
            vec![
                ev(5, EventKind::Sale, "-1", None),
                ev(5, EventKind::Receipt, "3", Some("10.005")),
                ev(6, EventKind::Return, "1", None),
            ],
            d("7"),
        );
        assert_eq!(v.history[0].kind, EventKind::Receipt);
        assert_eq!(v.history[0].value, d("30.02")); // 3 × 10.005 = 30.015 → 30.02
        assert_eq!(v.history[1].value, d("-10.01")); // one unit at the 10.005 average (the first receipt's cost)
        assert_eq!(v.on_hand, d("3"));
    }

    #[test]
    fn notes_keep_the_goods_movement_they_were_issued_with() {
        let note = |status: &str, reason: &str, frozen: Option<bool>| invoices::Stored {
            id: Uuid::now_v7(),
            kind: "credit_note".into(),
            status: status.into(),
            number: None,
            doc: invoices::InvoiceDoc {
                input: invoices::InvoiceInput {
                    kind: "credit_note".into(),
                    credit_note: Some(invoices::CreditNoteRef { reason_code: reason.into(), ..Default::default() }),
                    ..Default::default()
                },
                moves_goods: frozen,
                ..Default::default()
            },
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let legacy = note("issued", "DL8.61.1.C", None);
        let frozen = |n: &invoices::Stored| Some(invoices::goods_move(&n.kind, &n.doc.input));
        let price = note("issued", "DL8.61.1.C", frozen(&legacy));
        let returned = note("issued", "DL8.61.1.D", Some(true));
        assert_eq!(
            stock_effect(&legacy).map(|e| e.0),
            Some(EventKind::Return),
            "issued before the rule: restocks as it did"
        );
        assert_eq!(stock_effect(&price), None, "a price credit note issued now takes nothing back");
        assert_eq!(stock_effect(&returned).map(|e| e.0), Some(EventKind::Return));
        for (n, moves) in [(&legacy, true), (&price, false), (&returned, true)] {
            assert_eq!(crate::excise::moves_goods(n), moves, "excise agrees with stock");
        }
        assert!(!crate::excise::moves_goods(&note("draft", "DL8.61.1.C", None)), "a draft follows the rule");
    }

    #[test]
    fn receipts_settle_units_sold_short_and_the_books_follow_the_valuation() {
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Cable".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let stock = |posts: &[Posting]| -> Decimal {
            posts
                .iter()
                .flat_map(|p| &p.lines)
                .filter(|l| l.account == acct::INVENTORY)
                .map(|l| l.debit - l.credit)
                .sum()
        };
        let cogs = |posts: &[Posting]| -> Decimal {
            posts
                .iter()
                .flat_map(|p| &p.lines)
                .filter(|l| l.account == acct::COST_OF_SALES)
                .map(|l| l.debit - l.credit)
                .sum()
        };
        // Sold 5 at the catalogue cost 20 before any arrived, then 6 received at 10, then the last one sold.
        let v = value(
            vec![
                ev(1, EventKind::Sale, "-5", None),
                ev(2, EventKind::Receipt, "6", Some("10")),
                ev(3, EventKind::Sale, "-1", None),
            ],
            d("20"),
        );
        assert_eq!(v.history[1].value, d("110.00"), "60 received plus 50 of cost of sales settled at 10");
        assert_eq!((v.history[1].on_hand, v.history[1].average), (d("1"), d("10")));
        assert_eq!((v.on_hand, v.value), (Decimal::ZERO, d("0.00")));
        let posts = item_postings(&item, &v);
        assert!(posts.iter().all(Posting::is_balanced));
        assert_eq!(stock(&posts), v.value, "1200 equals the valuation");
        assert_eq!(cogs(&posts), d("60.00"), "6 units at their real cost of 10");
        // Sold 5 at 10, then 5 received at 20: nothing left, nothing valued.
        let v = value(vec![ev(1, EventKind::Sale, "-5", None), ev(2, EventKind::Receipt, "5", Some("20"))], d("10"));
        assert_eq!((v.on_hand, v.value), (Decimal::ZERO, d("0.00")));
        let posts = item_postings(&item, &v);
        assert_eq!((stock(&posts), cogs(&posts)), (Decimal::ZERO, d("100.00")));
        // Partly covered: the 2 units still short keep the average they were sold at.
        let v = value(vec![ev(1, EventKind::Sale, "-5", None), ev(2, EventKind::Receipt, "3", Some("10"))], d("20"));
        assert_eq!((v.on_hand, v.average, v.value), (d("-2"), d("20"), d("-40.00")));
        assert_eq!(stock(&item_postings(&item, &v)), d("-40.00"));
        // Two receipts on one day settling units sold short: the one recorded first settles them,
        // whatever order the database returned them in.
        let (first, second) = (ev(2, EventKind::Receipt, "5", Some("10")), ev(2, EventKind::Receipt, "5", Some("20")));
        let sold = ev(1, EventKind::Sale, "-5", None);
        let a = value(vec![sold.clone(), first.clone(), second.clone()], d("15"));
        let b = value(vec![second, first, sold], d("15"));
        assert_eq!((a.average, a.value), (b.average, b.value));
        assert_eq!((a.average, a.value), (d("20"), d("100.00")));
    }

    #[test]
    fn value_movements_change_only_the_remaining_stock_cost() {
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let mut events = vec![ev(1, EventKind::Receipt, "10", Some("50"))];
        assert_eq!(value(events.clone(), d("0")).value, d("500"));
        events.push(ev(2, EventKind::Value, "0", Some("-120")));
        let written = value(events.clone(), d("0"));
        assert_eq!((written.on_hand, written.average, written.value), (d("10"), d("38"), d("380")));
        let p = item_postings(&item, &written);
        assert!(p.iter().all(Posting::is_balanced));
        assert_eq!(p[1].lines[0], PostLine::debit("5100", d("120")));
        let mut moved = events.clone();
        let send = ev(3, EventKind::Transfer, "-4", None);
        let mut receive = ev(4, EventKind::Transfer, "4", None);
        receive.source_id = send.source_id;
        receive.location = Uuid::now_v7();
        let mut restore = ev(5, EventKind::Value, "0", Some("48.01"));
        restore.location = receive.location;
        moved.extend([send, receive, restore]);
        let at = value_with(moved, Decimal::ZERO, Some(events[0].date));
        assert_eq!((at.history[4].value, at.value), (d("48"), d("428")));
        events.push(ev(3, EventKind::Sale, "-1", None));
        events.push(ev(4, EventKind::Value, "0", Some("120")));
        let v = value(events, d("0"));
        assert_eq!((v.history[2].value, v.history[3].value, v.value), (d("-38"), d("108"), d("450")));
        // A write-down dated the day of a sale values the units left after it.
        let same_day = vec![
            ev(1, EventKind::Receipt, "10", Some("50")),
            ev(2, EventKind::Value, "0", Some("-80")),
            ev(2, EventKind::Sale, "-2", None),
        ];
        let v = value(same_day, d("0"));
        assert_eq!((v.history[1].value, v.history[2].value, v.average), (d("-100"), d("-80"), d("40")));
    }

    #[test]
    fn every_posting_balances_and_sales_merge_per_document() {
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Laptop".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let invoice = Uuid::now_v7();
        let mut sale1 = ev(3, EventKind::Sale, "-1", None);
        let mut sale2 = ev(3, EventKind::Sale, "-2", None);
        sale1.source_id = invoice;
        sale2.source_id = invoice;
        let mut linked = ev(2, EventKind::Receipt, "5", Some("50"));
        linked.expense_linked = true;
        let v = value(
            vec![
                ev(1, EventKind::Opening, "2", Some("40")),
                linked,
                sale1,
                sale2,
                ev(4, EventKind::Adjustment, "-1", None),
                ev(5, EventKind::Adjustment, "2", None),
                ev(6, EventKind::Return, "1", None),
            ],
            Decimal::ZERO,
        );
        let posts = item_postings(&item, &v);
        assert!(posts.iter().all(Posting::is_balanced));
        let accounts: Vec<(&str, &str)> =
            posts.iter().map(|p| (p.lines[0].account.as_str(), p.lines[1].account.as_str())).collect();
        assert_eq!(
            accounts,
            vec![
                (acct::INVENTORY, acct::RETAINED_EARNINGS),
                (acct::INVENTORY, acct::PAYABLES), // owed until its purchase posts (`clearings`)
                (acct::COST_OF_SALES, acct::INVENTORY),
                (acct::STOCK_ADJUSTMENTS, acct::INVENTORY),
                (acct::INVENTORY, acct::STOCK_ADJUSTMENTS),
                (acct::INVENTORY, acct::COST_OF_SALES),
            ]
        );
        // 2 @ 40 + 5 @ 50 = 7 @ 47.142857; the invoice sells 3 → 141.43 in one posting.
        assert_eq!(posts[2].lines[0].debit, d("47.14") + d("94.29"));
        let stock: Decimal = posts
            .iter()
            .flat_map(|p| &p.lines)
            .filter(|l| l.account == acct::INVENTORY)
            .map(|l| l.debit - l.credit)
            .sum();
        assert_eq!(stock, v.value, "the inventory account equals the valuation");
    }

    #[test]
    fn transfers_split_locations_without_changing_value() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let at = |mut e: Event, l: Uuid| {
            e.location = l;
            e
        };
        let v = value(
            vec![
                at(ev(1, EventKind::Opening, "10", Some("100")), a),
                at(ev(2, EventKind::Transfer, "-4", None), a),
                at(ev(3, EventKind::Transfer, "4", None), b),
                at(ev(3, EventKind::Sale, "-1", None), b),
                at(ev(4, EventKind::Transfer, "-2", None), a), // sent, not received yet
            ],
            Decimal::ZERO,
        );
        assert_eq!((v.on_hand, v.value), (d("9"), d("900.00")), "transfers change neither stock nor value");
        assert_eq!((v.at(a), v.at(b), v.in_transit()), (d("4"), d("3"), d("2")));
        assert!(v.history.iter().filter(|h| h.kind == EventKind::Transfer).all(|h| h.value.is_zero()));
        assert_eq!(v.history[2].location_on_hand, d("4"), "the transfer arrives before the same-day sale");
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData {
                name: "Paper".into(),
                item_type: "G".into(),
                track_stock: true,
                reorder_level: Some(d("100")),
                reorder: vec![ReorderRule { location_id: b, level: d("3"), quantity: None }],
                ..Default::default()
            },
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(is_low(&item, &v, &Units::new()), "location b holds 3, at its reorder point");
        let reserved = |l: Uuid, q: &str| Units::from([((item.id, l), d(q))]);
        let two = Item {
            data: ItemData {
                reorder: vec![ReorderRule { location_id: b, level: d("2"), quantity: None }],
                ..item.data.clone()
            },
            ..item.clone()
        };
        assert!(!is_low(&two, &v, &reserved(a, "3")), "3 at b, the orders ship from a");
        assert!(is_low(&two, &v, &reserved(b, "1")), "2 of the 3 at b are left");
        assert_eq!(rules(&item).len(), 1, "per-location points replace the overall one");
        assert!(item_postings(&item, &v).iter().all(|p| p.memo != "Stock adjustment: Paper"));
    }

    #[test]
    fn small_pool_values_stay_nonnegative_when_split_between_locations() {
        let mut events = Vec::new();
        for n in 1..=6 {
            let mut receipt = ev(1, EventKind::Receipt, "1", Some(if n <= 3 { "0.01" } else { "0" }));
            receipt.location = Uuid::from_u128(n);
            events.push(receipt);
        }
        let mut after = ev(2, EventKind::Move, "0", None);
        after.location = events[0].location;
        let switch = after.date;
        events.push(after);
        let v = value_with(events, Decimal::ZERO, Some(switch));
        assert_eq!(v.value, d("0.03"));
        assert!(v.pools.values().all(|p| p.val >= Decimal::ZERO && p.val <= d("0.01")));
    }

    #[test]
    fn per_location_averages_from_their_date_and_landed_costs_join_the_stock_value() {
        let (a, b, empty) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let at = |mut e: Event, l: Uuid| {
            e.location = l;
            e
        };
        let transfer = Uuid::now_v7();
        let mut send = at(ev(5, EventKind::Transfer, "-2", None), a);
        let mut receive = at(ev(6, EventKind::Transfer, "2", None), b);
        (send.source_id, receive.source_id) = (transfer, transfer);
        let events = vec![
            at(ev(1, EventKind::Receipt, "10", Some("10")), a),
            at(ev(2, EventKind::Receipt, "10", Some("20")), b), // one company average: 15
            at(ev(3, EventKind::Receipt, "10", Some("30")), b), // per location from the 3rd: b 20 @ 22.5
            at(ev(4, EventKind::Sale, "-1", None), a),          // a sells at its 15
            send,                                               // 2 @ 15 leave a…
            receive,                                            // …and reach b: 22 @ 21.8182
            at(ev(7, EventKind::Sale, "-1", None), b),
            at(ev(8, EventKind::Landed, "0", Some("7")), a), // freight on a's 7 units: 16 each
            at(ev(8, EventKind::Landed, "0", Some("5")), empty), // nothing there: cost of sales
        ];
        let from = Date::from_calendar_date(2026, time::Month::March, 3).unwrap();
        let v = value_with(events.clone(), Decimal::ZERO, Some(from));
        let values: Vec<Decimal> = v.history.iter().map(|a| a.value).collect();
        assert_eq!(
            values,
            vec![d("100.00"), d("200.00"), d("300.00"), d("-15.00"), d("0"), d("0"), d("-21.82"), d("7.00"), d("0")]
        );
        assert_eq!((v.on_hand, v.value), (d("28"), d("570.18")));
        assert_eq!((v.average_at(a), v.average_at(b)), (d("16"), d("21.8182")));
        assert!(v.per_location && v.pools[&a].qty == d("7") && v.pools[&b].val == d("458.18"));
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Tiles".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let posts = item_postings(&item, &v);
        assert!(posts.iter().all(Posting::is_balanced));
        let sum = |account: &str| -> Decimal {
            posts.iter().flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
        };
        assert_eq!(sum(acct::INVENTORY), v.value, "1200 equals the valuation");
        assert_eq!(sum(acct::COST_OF_SALES), d("15") + d("21.82") + d("5"), "two sales and the freight with no units");
        // The same events with one company average: the 3rd's receipt and the transfer change nothing per place.
        let one = value(events, Decimal::ZERO);
        assert!(!one.per_location && one.average_at(a) == one.average);
        assert_eq!(one.history[3].value, d("-20.00"), "(100 + 200 + 300) / 30 = 20");
    }

    #[test]
    fn duty_and_price_differences_skip_the_units_already_sold() {
        let receipt = ev(2, EventKind::Receipt, "10", Some("10"));
        let on = |kind: EventKind, day: u8, aed: &str| Event {
            receipt: Some(LandedReceipt { id: receipt.source_id, largest_remainder: true }),
            source_id: receipt.source_id,
            ..ev(day, kind, "0", Some(aed))
        };
        // 5 cans sold short, then 10 imported at 10 with 5 of duty each: 5 left at 15, half the duty an expense.
        let short = ev(1, EventKind::Sale, "-5", None);
        let v = value(vec![short, receipt.clone(), on(EventKind::Excise, 2, "50")], d("10"));
        assert_eq!((v.on_hand, v.value, v.average), (d("5"), d("75"), d("15")));
        // Recorded without its receipt (earlier versions): all of it on the 5 left.
        let old = Event { receipt: None, ..on(EventKind::Excise, 2, "50") };
        let v = value(vec![ev(1, EventKind::Sale, "-5", None), receipt.clone(), old], d("10"));
        assert_eq!(v.value, d("100"));
        // 4 of 10 sold at 10, then billed 5 less (6 held take 3), or at nothing after a write-down to 12.
        let sold = [receipt.clone(), ev(3, EventKind::Sale, "-4", None)];
        let mut events = sold.to_vec();
        events.push(on(EventKind::Price, 4, "-5"));
        let v = value(events, Decimal::ZERO);
        assert_eq!((v.value, v.history[2].value), (d("57"), d("-3.00")));
        let mut events = sold.to_vec();
        events.extend([ev(3, EventKind::Value, "0", Some("-48")), on(EventKind::Price, 4, "-100")]);
        assert_eq!(value(events, Decimal::ZERO).value, Decimal::ZERO, "never below nothing");
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Cans".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let mut events = sold.to_vec();
        events.push(on(EventKind::Price, 4, "-5"));
        let posts = item_postings(&item, &value(events, Decimal::ZERO));
        assert!(posts.iter().all(Posting::is_balanced));
        let sum = |account: &str| -> Decimal {
            posts.iter().flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
        };
        // Owed 100 at the receipt less 5 on the bill; 40 sold less their 2.
        assert_eq!((sum(acct::INVENTORY), sum(acct::COST_OF_SALES), sum(acct::PAYABLES)), (d("57"), d("38"), d("-95")));
    }

    /// A bill's price reaches the average cost its receipt went into: the books end as if the units had come in at it.
    #[test]
    fn a_later_bill_values_stock_as_if_the_goods_came_in_at_its_price() {
        let priced = |day: u8, r: &Event, aed: &str| Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            source_id: r.source_id,
            location: r.location,
            ..ev(day, EventKind::Price, "0", Some(aed))
        };
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Cans".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let books = |v: &Valuation| {
            let posts = item_postings(&item, v);
            assert!(posts.iter().all(Posting::is_balanced));
            [acct::INVENTORY, acct::COST_OF_SALES, acct::STOCK_ADJUSTMENTS, acct::PAYABLES].map(|account| -> Decimal {
                posts.iter().flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
            })
        };
        let aed = |a: [&str; 4]| a.map(d);

        // Two batches of 100 at 10, 100 sold, then either bill at 12: 2,200 for 200 units, 11 each.
        let (first, second) =
            (ev(1, EventKind::Receipt, "100", Some("10")), ev(2, EventKind::Receipt, "100", Some("10")));
        let sale = ev(3, EventKind::Sale, "-100", None);
        let known = ev(1, EventKind::Receipt, "100", Some("12"));
        let right = value(vec![known, second.clone(), sale.clone()], Decimal::ZERO);
        assert_eq!(books(&right), aed(["1100", "1100", "0", "-2200"]));
        for r in [&first, &second] {
            let v = value(vec![first.clone(), second.clone(), sale.clone(), priced(4, r, "200")], Decimal::ZERO);
            assert_eq!((books(&v), v.average), (books(&right), d("11")));
        }
        // Both in turn: 2,400 for the 200, 12 each.
        let both = [priced(4, &first, "200"), priced(5, &second, "200")];
        let v = value([first, second, sale].into_iter().chain(both).collect(), Decimal::ZERO);
        assert_eq!(books(&v), aed(["1200", "1200", "0", "-2400"]));

        // All 10 sold before the bill at 12: the 5 a customer returns are worth 12 each.
        let r = ev(1, EventKind::Receipt, "10", Some("10"));
        let v = value(
            vec![
                r.clone(),
                ev(2, EventKind::Sale, "-10", None),
                priced(3, &r, "20"),
                ev(4, EventKind::Return, "5", None),
            ],
            Decimal::ZERO,
        );
        assert_eq!(books(&v), aed(["60", "60", "0", "-120"]));

        // Costs per location: 100 at 10 in a, 50 of them moved to b beside 50 at 20, 25 sold there at 15. The bill at 12
        // makes a 50 x 12 and b (600 + 1,000) / 100 = 16, 75 of them left; the 25 sold cost 25 more.
        let (a, b, transfer) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let at = |e: Event, location: Uuid| Event { location, ..e };
        let leg =
            |day: u8, q: &str, l: Uuid| Event { source_id: transfer, ..at(ev(day, EventKind::Transfer, q, None), l) };
        let r = at(ev(1, EventKind::Receipt, "100", Some("10")), a);
        let events = vec![
            r.clone(),
            at(ev(1, EventKind::Receipt, "50", Some("20")), b),
            leg(2, "-50", a),
            leg(3, "50", b),
            at(ev(4, EventKind::Sale, "-25", None), b),
            priced(5, &r, "200"),
        ];
        let v = value_with(events, Decimal::ZERO, Some(r.date));
        assert_eq!((v.pools[&a].val, v.pools[&b].val), (d("600"), d("1200")));
        assert_eq!(books(&v), aed(["1800", "400", "0", "-2200"]));
    }

    /// Goods written down are held at what they will sell for: another price changes their loss (IAS 2.9, 2.33), and only
    /// what is left of it can be reversed.
    #[test]
    fn a_bill_after_a_write_down_changes_the_loss_first() {
        let r = ev(1, EventKind::Receipt, "10", Some("10"));
        let priced = |r: &Event, aed: &str| Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            source_id: r.source_id,
            ..ev(4, EventKind::Price, "0", Some(aed))
        };
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Cans".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        // 1200, 5000 and 5100, and the most a later reversal restores.
        let end = |events: Vec<Event>| {
            let v = value(events.clone(), Decimal::ZERO);
            let posts = item_postings(&item, &v);
            assert!(posts.iter().all(Posting::is_balanced));
            let sum = |account: &str| -> Decimal {
                posts.iter().flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
            };
            let all = events.into_iter().chain([ev(9, EventKind::Value, "0", Some("1000"))]).collect();
            let reversal = value(all, Decimal::ZERO).history.last().unwrap().value;
            assert_eq!(sum(acct::INVENTORY), v.value);
            [v.value, sum(acct::COST_OF_SALES), sum(acct::STOCK_ADJUSTMENTS), reversal]
        };
        let aed = |a: [&str; 4]| a.map(d);
        // 100 written down by 80 to 20.
        let down = [r.clone(), ev(2, EventKind::Value, "0", Some("-80"))];
        let billed = |aed: &str| end(down.iter().cloned().chain([priced(&r, aed)]).collect());
        assert_eq!(billed("-50"), aed(["20", "0", "30", "30"]), "cost 50, still worth 20");
        assert_eq!(billed("-90"), aed(["10", "0", "0", "0"]), "cost 10, below what it is worth");
        assert_eq!(billed("20"), aed(["20", "0", "100", "100"]), "cost 120, worth 20");
        // Half sold at 2 each first: their 25 is cost of sales, the 5 held cost 25 and stay at 10.
        let sale = ev(3, EventKind::Sale, "-5", None);
        let v = end(down.iter().cloned().chain([sale, priced(&r, "-50")]).collect());
        assert_eq!(v, aed(["10", "-15", "55", "15"]));
        // A batch that came after the write-down has no loss to change: its 10 units go from 100 to 50.
        let later = ev(3, EventKind::Receipt, "10", Some("10"));
        let v = end(down.iter().cloned().chain([later.clone(), priced(&later, "-50")]).collect());
        assert_eq!(v, aed(["70", "0", "80", "80"]));
        let v = end(down.iter().cloned().chain([later, priced(&r, "-50")]).collect());
        assert_eq!(v, aed(["120", "0", "30", "30"]));
        // Units mix at one average: 100 at 10 worth 9 each, 10 of them billed at 5, cost 950. 5100 takes the 50.
        let beside = |q: &str, loss: &str| {
            let events = [ev(1, EventKind::Receipt, q, Some("10")), ev(2, EventKind::Value, "0", Some(loss))];
            end([r.clone()].into_iter().chain(events).chain([priced(&r, "-50")]).collect())
        };
        assert_eq!(beside("90", "-100"), aed(["900", "0", "50", "50"]));
        // 20 worth 8 each: cost 150 is below the 160, so nothing is written down any more.
        assert_eq!(beside("10", "-40"), aed(["150", "0", "0", "0"]));

        // The bill entered later but dated before, on or after the day of the write-down to 2 a unit: 20 in all six.
        let worth = |unit: Option<&str>| Event { written_to: unit.map(d), ..down[1].clone() };
        for day in [1, 2, 4] {
            let billed = |aed: &str| {
                end(vec![
                    r.clone(),
                    worth(Some("2")),
                    Event { date: ev(day, EventKind::Price, "0", None).date, ..priced(&r, aed) },
                ])
            };
            assert_eq!(billed("-50"), aed(["20", "0", "30", "30"]), "{day}");
            assert_eq!(billed("20"), aed(["20", "0", "100", "100"]), "{day}");
            assert_eq!(billed("-90"), aed(["10", "0", "0", "0"]), "{day}: cost 10, less than it is worth");
        }
        // 5 sold at 10 before it, entered later: the 5 left are worth 10.
        let sale = ev(1, EventKind::Sale, "-5", None);
        assert_eq!(end(vec![r.clone(), sale, worth(Some("2"))]), aed(["10", "50", "40", "40"]));
        // 20 sold at 4 each after it, 10 of them short: billed at 8, their cost of 80 falls by the 20 with the loss of 60
        // as it was, and the 10 short stay owed at 4. Ten more at 8 settle them: 160 paid in all.
        let mut short = vec![
            r.clone(),
            ev(2, EventKind::Value, "0", Some("-60")),
            ev(3, EventKind::Sale, "-20", None),
            priced(&r, "-20"),
        ];
        assert_eq!(end(short.clone()), aed(["-40", "60", "60", "0"]));
        short.push(ev(5, EventKind::Receipt, "10", Some("8")));
        assert_eq!(end(short), aed(["0", "100", "60", "0"]));
        // One stored without the value it reached keeps its amount, as far as the cost goes.
        let before = Event { date: r.date, ..priced(&r, "-50") };
        assert_eq!(end(vec![r.clone(), worth(None), before]), aed(["0", "0", "50", "50"]));
    }

    #[test]
    fn a_landed_cost_belongs_to_its_receipts_units_wherever_they_are() {
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Tiles".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let sum = |posts: &[Posting], account: &str| -> Decimal {
            posts.iter().flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
        };
        let landed = |day: u8, amount: &str, r: &Event| Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            ..ev(day, EventKind::Landed, "0", Some(amount))
        };
        // 10 received at 10, 9 sold, 100 more received, then 100 of freight on the first 10: the unit still held
        // carries 10, the 9 sold cost 90 more (IAS 2.34); the later receipt carries none of it.
        let first = ev(1, EventKind::Receipt, "10", Some("10"));
        let v = value(
            vec![
                first.clone(),
                ev(2, EventKind::Sale, "-9", None),
                ev(3, EventKind::Receipt, "100", Some("10")),
                landed(4, "100", &first),
            ],
            Decimal::ZERO,
        );
        assert_eq!((v.history[3].value, v.value), (d("10.00"), d("1020.00")));
        let posts = item_postings(&item, &v);
        assert!(posts.iter().all(Posting::is_balanced));
        assert_eq!((sum(&posts, acct::INVENTORY), sum(&posts, acct::COST_OF_SALES)), (v.value, d("180.00")));
        assert_eq!(sum(&posts, acct::PAYABLES), d("-1200.00"), "both receipts and the whole freight owed");
        // Per location: every unit moved from a to b before the freight came: b's units carry it.
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let at = |mut e: Event, l: Uuid| {
            e.location = l;
            e
        };
        let first = at(ev(1, EventKind::Receipt, "10", Some("10")), a);
        let mut send = at(ev(2, EventKind::Transfer, "-10", None), a);
        let mut arrive = at(ev(2, EventKind::Transfer, "10", None), b);
        let transfer = Uuid::now_v7();
        (send.source_id, arrive.source_id) = (transfer, transfer);
        let events =
            vec![first.clone(), send, arrive, landed(3, "100", &first), at(ev(4, EventKind::Sale, "-5", None), b)];
        let from = Date::from_calendar_date(2026, time::Month::March, 1).unwrap();
        let v = value_with(events, Decimal::ZERO, Some(from));
        assert_eq!((v.history[3].value, v.average_at(b), v.value), (d("100.00"), d("20"), d("100.00")));
        assert_eq!(sum(&item_postings(&item, &v), acct::COST_OF_SALES), d("100.00"), "5 units at 20, nothing expensed");
        // Returned units are the receipt's again: all 10 sold and returned before the freight, all of it is stock.
        let first = ev(1, EventKind::Receipt, "10", Some("10"));
        let returned = [first.clone(), ev(2, EventKind::Sale, "-10", None), ev(3, EventKind::Return, "10", None)];
        let v = value(returned.into_iter().chain([landed(4, "100", &first)]).collect(), Decimal::ZERO);
        let posts = item_postings(&item, &v);
        assert_eq!((v.history[3].value, v.value), (d("100.00"), d("200.00")));
        assert_eq!((sum(&posts, acct::INVENTORY), sum(&posts, acct::COST_OF_SALES)), (v.value, Decimal::ZERO));
        // Units sent to a location 9 short: 1 is left there, so 10% of the freight is stock and 90% cost of sales.
        let first = at(ev(1, EventKind::Receipt, "10", Some("10")), a);
        let mut send = at(ev(3, EventKind::Transfer, "-10", None), a);
        let mut arrive = at(ev(3, EventKind::Transfer, "10", None), b);
        (send.source_id, arrive.source_id) = (transfer, transfer);
        let short = at(ev(2, EventKind::Sale, "-9", None), b);
        let v =
            value_with(vec![first.clone(), short, send, arrive, landed(4, "100", &first)], Decimal::ZERO, Some(from));
        let posts = item_postings(&item, &v);
        assert_eq!((v.history[4].value, v.value), (d("10.00"), d("20.00")));
        assert_eq!((sum(&posts, acct::INVENTORY), sum(&posts, acct::COST_OF_SALES)), (v.value, d("180.00")));
    }

    /// IAS 2.10–11, 2.34: split once on its date between the receipt's units still held (first in, first out per
    /// location) and those gone; whatever happens later moves it with the average only.
    #[test]
    fn a_landed_cost_is_split_once_on_its_date() {
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Tiles".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let landed = |day: u8, r: &Event| Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            ..ev(day, EventKind::Landed, "0", Some("100"))
        };
        // (part of the freight in stock, 1200 = valuation, total cost of sales)
        let split = |events: Vec<Event>, from: Option<u8>| {
            let from = from.map(|d| Date::from_calendar_date(2026, time::Month::March, d).unwrap());
            let v = value_with(events, Decimal::ZERO, from);
            let posts = item_postings(&item, &v);
            assert!(posts.iter().all(Posting::is_balanced));
            let sum = |account: &str| -> Decimal {
                posts.iter().flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
            };
            assert_eq!(sum(acct::INVENTORY), v.value, "1200 is the stock register");
            let part = v.history.iter().filter(|a| a.kind == EventKind::Landed).map(|a| a.value).sum::<Decimal>();
            (part, v, sum(acct::COST_OF_SALES))
        };
        let r = ev(1, EventKind::Receipt, "10", Some("10"));
        // Oversold by 5, then 10 returned: the 5 on hand are the receipt's, half of it.
        let (part, v, cogs) = split(
            vec![r.clone(), ev(2, EventKind::Sale, "-15", None), ev(3, EventKind::Return, "10", None), landed(4, &r)],
            None,
        );
        assert_eq!((part, v.value, cogs), (d("50.00"), d("100.00"), d("100.00")));
        // Sold and returned the same day (returns sort first): all 10 are back, all of it is stock.
        let day2 = [ev(2, EventKind::Return, "10", None), ev(2, EventKind::Sale, "-10", None)];
        let (part, v, cogs) = split([r.clone()].into_iter().chain(day2).chain([landed(3, &r)]).collect(), None);
        assert_eq!((part, v.value, cogs), (d("100.00"), d("200.00"), Decimal::ZERO));
        // A write-off before it: 7 of the 10 left.
        let (part, _, cogs) = split(vec![r.clone(), ev(2, EventKind::Adjustment, "-3", None), landed(3, &r)], None);
        assert_eq!((part, cogs), (d("70.00"), d("30.00")));
        // Two receipts: a write-off takes the older one's units, a sale the newer's, and the return brings back
        // what was sold, never what was written off; the other way round, the other receipt's.
        let s = ev(2, EventKind::Receipt, "10", Some("10"));
        let (out, sale) = (ev(3, EventKind::Adjustment, "-10", None), ev(4, EventKind::Sale, "-10", None));
        let back = ev(5, EventKind::Return, "10", None);
        let base = vec![r.clone(), s.clone(), out.clone(), sale.clone(), back.clone()];
        assert_eq!(split(base.iter().cloned().chain([landed(6, &r)]).collect(), None).0, Decimal::ZERO);
        assert_eq!(split(base.into_iter().chain([landed(6, &s)]).collect(), None).0, d("100.00"));
        let (out, sale) = (Event { date: sale.date, ..out }, Event { date: out.date, ..sale });
        let base = vec![r.clone(), s.clone(), out, sale, back];
        assert_eq!(split(base.iter().cloned().chain([landed(6, &r)]).collect(), None).0, d("100.00"));
        assert_eq!(split(base.into_iter().chain([landed(6, &s)]).collect(), None).0, Decimal::ZERO);
        // Returned after it: the units come back at the average that carries the freight; its split stays.
        let after =
            vec![r.clone(), ev(2, EventKind::Sale, "-4", None), landed(3, &r), ev(4, EventKind::Return, "4", None)];
        let (part, v, cogs) = split(after, None);
        assert_eq!((part, v.value, v.average, cogs), (d("60.00"), d("200.00"), d("20"), Decimal::ZERO));
        // Dated while all were sold: cost of sales, also once they come back (at the cost they left with).
        let sold =
            vec![r.clone(), ev(2, EventKind::Sale, "-10", None), landed(3, &r), ev(4, EventKind::Return, "10", None)];
        let (part, v, cogs) = split(sold, None);
        assert_eq!((part, v.value, cogs), (Decimal::ZERO, d("100.00"), d("100.00")));
        // Per location: 4 of the 10 moved to b before it, 2 more after it: a and b each carry their share and
        // the later transfer takes a's average along.
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let at = |mut e: Event, l: Uuid| {
            e.location = l;
            e
        };
        let transfer = |day: u8, q: &str| {
            let id = Uuid::now_v7();
            let mut send = at(ev(day, EventKind::Transfer, &format!("-{q}"), None), a);
            let mut arrive = at(ev(day, EventKind::Transfer, q, None), b);
            (send.source_id, arrive.source_id) = (id, id);
            [send, arrive]
        };
        let r = at(r, a);
        let events: Vec<Event> =
            [r.clone()].into_iter().chain(transfer(2, "4")).chain([landed(3, &r)]).chain(transfer(4, "2")).collect();
        let (part, v, cogs) = split(events, Some(1));
        assert_eq!((part, cogs), (d("100.00"), Decimal::ZERO));
        assert_eq!(
            (v.pools[&a].qty, v.pools[&a].val, v.pools[&b].qty, v.pools[&b].val),
            (d("4"), d("80"), d("6"), d("120"))
        );
    }

    /// The balance of each account in an item's own entries.
    fn balances<const N: usize>(v: &Valuation, accounts: [&str; N]) -> [Decimal; N] {
        let item = Item {
            id: Uuid::now_v7(),
            data: ItemData { name: "Goods".into(), item_type: "G".into(), track_stock: true, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let posts = item_postings(&item, v);
        assert!(posts.iter().all(Posting::is_balanced));
        accounts.map(|account| {
            posts.iter().flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
        })
    }

    /// What stays is worth its units at the average, so the last unit leaves nothing and no stock is worth less than nothing.
    #[test]
    fn issues_never_add_up_their_roundings() {
        let receipt = ev(1, EventKind::Receipt, "100", Some("0.015"));
        let sales = |day: u8, n: usize| (0..n).map(|_| ev(day, EventKind::Sale, "-1", None)).collect::<Vec<_>>();
        let v = value([vec![receipt.clone()], sales(2, 100)].concat(), Decimal::ZERO);
        let (mut stock, mut cost) = (d("1.50"), Decimal::ZERO);
        for (n, a) in v.history.iter().skip(1).enumerate() {
            (stock, cost) = (stock + a.value, cost - a.value);
            let left = Decimal::from(99 - n);
            assert_eq!((a.on_hand, stock, cost), (left, round2(left * d("0.015")), d("1.50") - stock), "{n}");
            assert!(a.value <= Decimal::ZERO && stock >= Decimal::ZERO);
            // 99 x 0.015 = 1.485; 98 = 1.47; 10 = 0.15; 1 = 0.015.
            let known = [(0, "1.49"), (1, "1.47"), (89, "0.15"), (98, "0.02"), (99, "0")];
            if let Some((_, worth)) = known.iter().find(|k| k.0 == n) {
                assert_eq!(stock, d(worth));
            }
        }
        // Before the rule started 90 issues took 0.02 each. From its first day the 9 left are worth 9 x 0.015.
        let day = |n: u8| Date::from_calendar_date(2026, time::Month::March, n).unwrap();
        let old = Links { rules_from: Some(day(5)), ..Default::default() };
        let closed = [vec![receipt], sales(2, 90)].concat();
        let v = value_pools(closed.clone(), Decimal::ZERO, None, true, &old);
        assert_eq!((v.on_hand, v.value), (d("10"), d("-0.30")));
        let v = value_pools([closed, sales(5, 1)].concat(), Decimal::ZERO, None, true, &old);
        assert_eq!((v.history[90].value, v.history[91].value, v.value), (d("-0.02"), d("0.44"), d("0.14")));
        // Costs per location: 5 of 10 sent one by one. 5 x 0.015 = 0.075 stay, and what left arrives.
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let mut events = vec![Event { location: a, ..ev(1, EventKind::Receipt, "10", Some("0.015")) }];
        for _ in 0..5 {
            let send = Event { location: a, ..ev(2, EventKind::Transfer, "-1", None) };
            let arrive = Event { location: b, source_id: send.source_id, ..ev(2, EventKind::Transfer, "1", None) };
            events.extend([send, arrive]);
        }
        let v = value_with(events, Decimal::ZERO, Some(day(1)));
        assert_eq!((v.pools[&a].val, v.pools[&b].val, v.value), (d("0.08"), d("0.07"), d("0.15")));
    }

    /// Goods of a sale come back at the cost they left at, with what corrected it since: a sale credited in full leaves
    /// no cost of sales, a part in proportion.
    #[test]
    fn goods_returned_come_back_at_the_cost_of_their_sale() {
        let linked = |back: &[(&Event, &[&Event])]| Links {
            returns: back
                .iter()
                .map(|(b, sales)| (b.source_id, sales.iter().map(|s| (s.source_id, -s.quantity)).collect()))
                .collect(),
            ..Default::default()
        };
        // Stock, cost of sales.
        let books = |events: &[Event], start: &str, links: &Links| {
            let v = value_pools(events.to_vec(), d(start), None, true, links);
            let [stock, cost] = balances(&v, [acct::INVENTORY, acct::COST_OF_SALES]);
            assert_eq!(stock, v.value);
            (v.value, cost)
        };
        let on = |kind: EventKind, day: u8, r: &Event, aed: &str| Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            ..ev(day, kind, "0", Some(aed))
        };

        // One bought at 100 and sold, one bought at 300, then the first comes back.
        let sale = ev(2, EventKind::Sale, "-1", None);
        let back = ev(4, EventKind::Return, "1", None);
        let events = [
            ev(1, EventKind::Receipt, "1", Some("100")),
            sale.clone(),
            ev(3, EventKind::Receipt, "1", Some("300")),
            back.clone(),
        ];
        let links = linked(&[(&back, &[&sale])]);
        assert_eq!(books(&events, "0", &links), (d("400"), d("0")));
        assert_eq!(books(&events, "0", &Links::default()), (d("600"), d("-200")), "without its sale: at the average");
        let later = Date::from_calendar_date(2026, time::Month::March, 5).unwrap();
        let old = Links { rules_from: Some(later), ..linked(&[(&back, &[&sale])]) };
        assert_eq!(books(&events, "0", &old), (d("600"), d("-200")), "before the rule started");

        // Three for 10.00, returned one by one beside one at 50: 3.33, 3.33 and 3.34.
        let sale = ev(2, EventKind::Sale, "-3", None);
        let backs = [4, 5, 6].map(|day| ev(day, EventKind::Return, "1", None));
        let of: &[&Event] = &[&sale];
        let links = linked(&[(&backs[0], of), (&backs[1], of), (&backs[2], of)]);
        let mut events = vec![
            ev(1, EventKind::Receipt, "3", Some("3.3333")),
            sale.clone(),
            ev(3, EventKind::Receipt, "1", Some("50")),
        ];
        for (back, (stock, cost)) in backs.iter().zip([("53.33", "6.67"), ("56.66", "3.34"), ("60", "0")]) {
            events.push(back.clone());
            assert_eq!(books(&events, "0", &links), (d(stock), d(cost)));
        }

        // Ten sold at 10, billed at 12 later; five come back at 12, beside ten at 30, then the rest.
        let r = ev(1, EventKind::Receipt, "10", Some("10"));
        let sale = ev(2, EventKind::Sale, "-10", None);
        let backs = [5, 6].map(|day| ev(day, EventKind::Return, "5", None));
        let of: &[&Event] = &[&sale];
        let links = linked(&[(&backs[0], of), (&backs[1], of)]);
        let bill = Event { source_id: r.source_id, ..on(EventKind::Price, 3, &r, "20") };
        let more = ev(4, EventKind::Receipt, "10", Some("30"));
        let mut events = vec![r.clone(), sale.clone(), bill, more, backs[0].clone()];
        assert_eq!(books(&events, "0", &links), (d("360"), d("60")));
        events.push(backs[1].clone());
        assert_eq!(books(&events, "0", &links), (d("420"), d("0")));

        // Freight of 100 after all of them were sold is their cost too.
        let back = ev(4, EventKind::Return, "10", None);
        let links = linked(&[(&back, &[&sale])]);
        let events = [r.clone(), sale.clone(), on(EventKind::Landed, 3, &r, "100"), back.clone()];
        assert_eq!(books(&events[..3], "0", &links), (d("0"), d("200")));
        assert_eq!(books(&events, "0", &links), (d("200"), d("0")));

        // Sold short at the catalogue's 20, received at 10: the five cost 50. Then four at 40, and the five come back.
        let sale = ev(1, EventKind::Sale, "-5", None);
        let links = linked(&[(&back, &[&sale])]);
        let back = Event { quantity: d("5"), ..back };
        let events = [
            sale.clone(),
            ev(2, EventKind::Receipt, "6", Some("10")),
            ev(3, EventKind::Receipt, "4", Some("40")),
            back.clone(),
        ];
        assert_eq!(books(&events[..3], "20", &links), (d("170"), d("50")));
        assert_eq!(books(&events, "20", &links), (d("220"), d("0")));

        // Delivered in two parts, 6 at 10 and 4 at 20: half of each comes back at 70, then the other half.
        let notes = [(2, "-6"), (4, "-4")].map(|(day, q)| ev(day, EventKind::Delivery, q, None));
        let backs = [5, 6].map(|day| ev(day, EventKind::Return, "5", None));
        let of: &[&Event] = &[&notes[0], &notes[1]];
        let links = linked(&[(&backs[0], of), (&backs[1], of)]);
        let mut events = vec![
            ev(1, EventKind::Receipt, "6", Some("10")),
            notes[0].clone(),
            ev(3, EventKind::Receipt, "4", Some("20")),
            notes[1].clone(),
            backs[0].clone(),
        ];
        assert_eq!(books(&events, "0", &links), (d("70"), d("70")));
        events.push(backs[1].clone());
        assert_eq!(books(&events, "0", &links), (d("140"), d("0")));

        // Sold and returned on one day: the return comes after its sale. One unit more than it sold comes at the average.
        let sale = ev(2, EventKind::Sale, "-4", None);
        let back = ev(2, EventKind::Return, "5", None);
        let links = linked(&[(&back, &[&sale])]);
        let v = value_pools(vec![r, back, sale], Decimal::ZERO, None, true, &links);
        assert_eq!(v.history.iter().map(|a| a.kind).collect::<Vec<_>>()[1..], [EventKind::Sale, EventKind::Return]);
        assert_eq!((v.on_hand, v.value), (d("11"), d("110")));
    }

    /// Ten cans that came in at 4 with 5 of duty each, 90, are written down to 30. Duty taken back lowers the write-down
    /// first, then the value, never below nothing; what is left of it stays on the excise account.
    #[test]
    fn duty_taken_back_lowers_the_write_down_first() {
        let books = |duty: &str, rules_from: Option<Date>| {
            let events = vec![
                ev(1, EventKind::Receipt, "10", Some("4")),
                ev(1, EventKind::Excise, "0", Some("50")),
                ev(2, EventKind::Value, "0", Some("-60")),
                ev(3, EventKind::Excise, "0", Some(duty)),
            ];
            let links = Links { rules_from, ..Default::default() };
            let v = value_pools(events, Decimal::ZERO, None, true, &links);
            let books = balances(&v, [acct::INVENTORY, acct::STOCK_ADJUSTMENTS, acct::EXCISE_TAX]);
            assert_eq!(books[0], v.value);
            books
        };
        assert_eq!(books("-50", None), ["30", "10", "0"].map(d));
        assert_eq!(books("-70", None), ["20", "0", "20"].map(d));
        assert_eq!(books("-100", None), ["0", "0", "40"].map(d));
        let later = Date::from_calendar_date(2026, time::Month::March, 4).unwrap();
        assert_eq!(books("-50", Some(later)), ["-20", "60", "0"].map(d), "days closed before the rule keep theirs");
    }

    /// A supplier credits 200 of its price on 100 units at 10, half of them sold: 100 off the stock, 100 off the cost of
    /// sales. On the cash basis the credit note's own account gets it back as the supplier pays: 105 of 210, then the rest.
    #[test]
    fn a_price_credited_later_comes_off_the_goods() {
        let r = ev(1, EventKind::Receipt, "100", Some("10"));
        let credit = Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            ..ev(3, EventKind::Landed, "0", Some("-200"))
        };
        let v = value(vec![r, ev(2, EventKind::Sale, "-50", None), credit], Decimal::ZERO);
        let books = balances(&v, [acct::INVENTORY, acct::COST_OF_SALES, acct::PAYABLES]);
        assert_eq!(books, ["400", "400", "-800"].map(d));

        let paid = |date: &str| expenses::BillPayment { date: date.into(), amount: d("105"), ..Default::default() };
        let note = StoredExpense {
            id: Uuid::now_v7(),
            data: expenses::ExpenseData {
                date: "2026-03-03".into(),
                due_date: Some("2026-04-30".into()),
                category: "cost_of_sales".into(),
                credit_note: true,
                net_amount: d("200"),
                vat_amount: d("10"),
                payments: Some(vec![paid("2026-03-10"), paid("2026-04-10")]),
                ..Default::default()
            },
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: time::OffsetDateTime::now_utc(),
            updated_at: time::OffsetDateTime::now_utc(),
            deferral: None,
            rules_from: None,
        };
        let cost = LinkedCost {
            id: Uuid::now_v7(),
            bill: note.id,
            date: Date::from_calendar_date(2026, time::Month::March, 3).unwrap(),
            amount: d("-200"),
            part: 0,
            advances: Vec::new(),
            legacy: false,
            landed_number: Some("LC-1".into()),
            memo: String::new(),
        };
        let entries =
            clearings(vec![cost], &HashMap::from([(note.id, note)]), None, OrderStock::default(), &[]).unwrap();
        let of = |basis: Basis| -> Vec<(String, Decimal)> {
            let cost = |p: &Posting| -> Decimal {
                p.lines.iter().filter(|l| l.account == acct::COST_OF_SALES).map(|l| l.debit - l.credit).sum()
            };
            entries.iter().filter(|e| e.0 == Some(basis)).map(|(_, p)| (p.date.to_string(), cost(p))).collect()
        };
        assert_eq!(of(Basis::Accrual), [("2026-03-03".to_string(), d("200"))]);
        assert_eq!(of(Basis::Cash), [("2026-03-10".to_string(), d("100")), ("2026-04-10".to_string(), d("100"))]);
    }

    fn purchase(date: &str, net: &str, f: impl FnOnce(&mut expenses::ExpenseData)) -> StoredExpense {
        let mut data = expenses::ExpenseData {
            date: date.into(),
            due_date: Some("2026-04-30".into()),
            category: "cost_of_sales".into(),
            treatment: "out_of_scope".into(),
            net_amount: d(net),
            ..Default::default()
        };
        f(&mut data);
        StoredExpense {
            id: Uuid::now_v7(),
            data,
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: time::OffsetDateTime::now_utc(),
            updated_at: time::OffsetDateTime::now_utc(),
            deferral: None,
            rules_from: None,
        }
    }

    #[test]
    fn goods_in_transit_follow_the_bills_booking_day() {
        let day = |s: &str| v::parse_date(s).unwrap();
        let bill = purchase("2026-03-01", "1000", |e| {
            e.received_on = Some("2026-03-04".into());
            e.dims.insert(Uuid::now_v7(), d("1"));
        });
        let custom =
            ledger::CustomAccount { code: "1250".into(), name: "Deposits".into(), kind: ledger::AccountType::Asset };
        let (id, receipt) = (bill.id, Uuid::now_v7());
        let bills = HashMap::from([(id, bill)]);
        let run = |from: &str, received: &str| {
            let cost = LinkedCost {
                id: receipt,
                bill: id,
                date: day(received),
                amount: d("1000"),
                part: 0,
                advances: Vec::new(),
                legacy: false,
                landed_number: None,
                memo: String::new(),
            };
            let orders = OrderStock { receipts: BTreeSet::from([receipt]), ..Default::default() };
            let entries =
                clearings(vec![cost], &bills, Some(day(from)), orders, std::slice::from_ref(&custom)).unwrap();
            let mut lines = Vec::new();
            for (basis, p) in entries {
                assert_eq!(basis, Some(Basis::Accrual));
                assert_eq!(p.lines[0].debit, d("1000"));
                assert_eq!(p.lines[1].credit, d("1000"));
                assert_eq!(p.lines[1].dims.is_empty(), p.lines[1].account != "5000");
                lines.push((p.date, p.lines[0].account.clone(), p.lines[1].account.clone()));
            }
            lines.sort();
            lines
        };
        let booked = day("2026-03-04");
        let later = day("2026-03-05");
        assert_eq!(
            run("2026-03-04", "2026-03-05"),
            [(booked, "1251".into(), "5000".into()), (later, "2000".into(), "1251".into())]
        );
        assert_eq!(run("2026-03-05", "2026-03-05"), [(later, "2000".into(), "5000".into())]);
        assert_eq!(run("2026-03-04", "2026-03-04"), [(booked, "2000".into(), "5000".into())]);
    }

    #[test]
    fn later_deliveries_leave_the_bills_entry_intact() {
        let bill = purchase("2026-03-02", "100", |e| e.due_date = None);
        let id = bill.id;
        let bills = HashMap::from([(id, bill)]);
        let share = |through: i64, quantity: i64| ReceiptBill {
            expense_id: id,
            quantity: quantity.into(),
            amount: Decimal::ZERO,
            part: 0,
            billed: Some((through.into(), d("3"))),
            rate: None,
            foreign: None,
            legacy_cash: false,
        };
        let day = |n| Date::from_calendar_date(2026, time::Month::March, n).unwrap();
        let run = |arrived: i64, closed| {
            let mut orders = OrderStock::default();
            orders.pending.push((share(3, 3 - arrived), closed));
            let mut costs = Vec::new();
            for unit in 1..=arrived {
                let receipt = Uuid::now_v7();
                orders.receipts.insert(receipt);
                let on = if unit == 1 { day(1) } else { day(3) };
                costs.extend(share(unit, 1).linked(&bills[&id], receipt, on, String::new()));
            }
            let mut held = Vec::new();
            for (basis, p) in clearings(costs, &bills, None, orders, &[]).unwrap() {
                assert!(p.is_balanced());
                for l in p.lines.iter().filter(|l| l.account == "1250") {
                    assert_eq!(basis, Some(Basis::Accrual));
                    held.push((p.date, l.debit - l.credit));
                }
            }
            held.sort();
            held
        };
        let booked = (day(2), d("66.67"));
        let received = (day(3), d("-33.34"));
        assert_eq!(run(1, None), [booked]);
        assert_eq!(run(2, None), [booked, received]);
        assert_eq!(run(2, Some(day(4))), [booked, received, (day(4), d("-33.33"))]);
    }

    #[test]
    fn advances_follow_the_units_still_in_transit() {
        let bill = purchase("2026-12-01", "10000", |e| {
            (e.currency, e.exchange_rate) = ("EUR".into(), Some(d("4.1")));
            e.payments = Some(vec![expenses::BillPayment {
                id: Uuid::now_v7(),
                date: "2026-12-10".into(),
                amount: d("4000"),
                method: "advance".into(),
                rate: Some(d("3.9")),
                paid_on: Some("2026-11-01".into()),
                ..Default::default()
            }]);
        });
        let id = bill.id;
        let bills = HashMap::from([(id, bill)]);
        let day = |n| Date::from_calendar_date(2026, time::Month::December, n).unwrap();
        let share = |through: i64, units: i64| ReceiptBill {
            expense_id: id,
            quantity: units.into(),
            amount: Decimal::ZERO,
            part: 0,
            billed: Some((through.into(), d("3"))),
            rate: None,
            foreign: None,
            legacy_cash: false,
        };
        let books = |deliveries: &[u8], closed, through| {
            let bill = &bills[&id];
            let mut orders = OrderStock::default();
            let mut costs = Vec::new();
            for (i, &on) in deliveries.iter().enumerate() {
                let receipt = Uuid::now_v7();
                orders.receipts.insert(receipt);
                costs.extend(share(i as i64 + 1, 1).linked(bill, receipt, day(on), String::new()));
            }
            orders.pending.push((share(3, 3 - deliveries.len() as i64), closed));
            let mut entries = ledger::expense_postings(bill, Basis::Accrual);
            for (basis, p) in clearings(costs, &bills, None, orders, &[]).unwrap() {
                assert!(p.is_balanced());
                if basis == Some(Basis::Accrual) {
                    entries.push(p);
                } else {
                    assert!(p.lines.iter().all(|l| l.account != "1250"));
                }
            }
            ["1250", "5000", "7300"].map(|account| {
                entries
                    .iter()
                    .filter(|p| p.date <= day(through))
                    .flat_map(|p| &p.lines)
                    .filter(|l| l.account == account)
                    .map(|l| l.debit - l.credit)
                    .sum::<Decimal>()
            })
        };
        let held = |aed| [d(aed), Decimal::ZERO, Decimal::ZERO];
        assert_eq!(books(&[], None, 9), held("41000"));
        assert_eq!(books(&[], None, 10), held("40200"));
        assert_eq!(books(&[15, 16, 17], None, 10), held("40200"));
        assert_eq!(books(&[15, 16, 17], None, 17), held("0"));
        assert_eq!(books(&[5], None, 10), held("26800"));
        assert_eq!(books(&[5, 15], None, 10), held("26800"));
        assert_eq!(books(&[5, 15], None, 15), held("13400"));
        assert_eq!(books(&[5, 15], Some(day(20)), 20), ["0", "13400", "0"].map(d));
        assert_eq!(books(&[5], Some(day(8)), 10), ["0", "26800", "0"].map(d));
    }

    /// A credit note of 200 applied on 5 March to a bill of 1,000 is no cost on the cash basis while the bill is not paid: its
    /// own account gets the 200 back with the bill's payments, 400 of the 800 left and then the rest. On days closed before
    /// the rule it did so when applied.
    #[test]
    fn a_credit_applied_to_a_bill_is_no_expense_until_it_is_paid() {
        let run = |payments: &[&str], rules_from: Option<Date>| {
            let mut bill = purchase("2026-03-01", "1000", |_| {});
            let mut note = purchase("2026-03-03", "200", |e| e.credit_note = true);
            let applied = |method: &str, with: Uuid| expenses::BillPayment {
                date: "2026-03-05".into(),
                amount: d("200"),
                method: method.into(),
                applied_with: Some(with),
                ..Default::default()
            };
            let paid = |day: &&str| expenses::BillPayment {
                id: Uuid::now_v7(),
                date: (*day).into(),
                amount: d("400"),
                ..Default::default()
            };
            note.data.payments = Some(vec![applied("applied", bill.id)]);
            let mut list = vec![applied("credit_note", note.id)];
            list.extend(payments.iter().map(paid));
            bill.data.payments = Some(list);
            let cost = LinkedCost {
                id: Uuid::now_v7(),
                bill: note.id,
                date: Date::from_calendar_date(2026, time::Month::March, 3).unwrap(),
                amount: d("-200"),
                part: 0,
                advances: Vec::new(),
                legacy: false,
                landed_number: Some("LC-1".into()),
                memo: String::new(),
            };
            let bills = HashMap::from([(note.id, note), (bill.id, bill)]);
            let entries = clearings(vec![cost], &bills, rules_from, OrderStock::default(), &[]).unwrap();
            let cash = entries.iter().filter(|e| e.0 == Some(Basis::Cash));
            let cost = |p: &Posting| -> Decimal {
                p.lines.iter().filter(|l| l.account == acct::COST_OF_SALES).map(|l| l.debit - l.credit).sum()
            };
            cash.map(|(_, p)| (p.date.to_string(), cost(p))).collect::<Vec<_>>()
        };
        let on = |day: &str, x: &str| (day.to_string(), d(x));
        assert!(run(&[], None).is_empty());
        assert_eq!(run(&["2026-03-10"], None), [on("2026-03-10", "100")]);
        assert_eq!(run(&["2026-03-10", "2026-04-10"], None), [on("2026-03-10", "100"), on("2026-04-10", "100")]);
        // Half of what is left had been paid before.
        assert_eq!(run(&["2026-03-04"], None), [on("2026-03-05", "100")]);
        let from = Date::from_calendar_date(2026, time::Month::March, 6).unwrap();
        assert_eq!(run(&["2026-03-10"], Some(from)), [on("2026-03-05", "200")]);
    }

    #[test]
    fn exchange_keeps_the_receipts_own_rounding() {
        let received = v::parse_date("2026-03-01").unwrap();
        for (net, fx, price) in [("1000", "-24.28", "0"), ("1050", "-25.50", "205.79")] {
            let bill = purchase("2026-03-03", net, |e| {
                (e.currency, e.exchange_rate) = ("EUR".into(), Some(d("4.091429")));
            });
            let link = ReceiptBill {
                expense_id: bill.id,
                quantity: d("50"),
                amount: d("4115.71"),
                part: 0,
                billed: Some((d("50"), d("50"))),
                rate: Some(d("4.115714")),
                foreign: Some(d("1000")),
                legacy_cash: false,
            };
            let exchange = link.exchange(&bill, received).unwrap().1;
            let difference = link.price(&bill, received).map_or(Decimal::ZERO, |p| p.1);
            assert_eq!((exchange, difference), (d(fx), d(price)));
            assert_eq!(link.amount + exchange + difference, link.cost(&bill));
        }
    }

    #[test]
    fn exchange_keeps_each_share_of_a_split_receipt() {
        let bill = purchase("2026-03-03", "3.33", |e| {
            (e.currency, e.exchange_rate) = ("EUR".into(), Some(d("4.1")));
        });
        let receipt = MovementData {
            quantity: d("3"),
            foreign: Some(d("10")),
            receipt_bills: vec![ReceiptBill {
                expense_id: bill.id,
                quantity: d("1"),
                amount: d("13.33"),
                part: 0,
                billed: Some((d("1"), d("1"))),
                rate: Some(d("4")),
                foreign: None,
                legacy_cash: false,
            }],
            ..Default::default()
        };
        let received = v::parse_date("2026-03-01").unwrap();
        let link = &receipt.shares()[0];
        assert_eq!(link.price(&bill, received), None);
        assert_eq!(link.exchange(&bill, received).unwrap().1, d("0.32"));
    }

    /// EUR 10,000 of goods billed at 4.10, received at 4.00, and an advance of EUR 4,000 at 3.90 applied on 20 March, in every
    /// order of the three. What was paid before the goods and their bill costs what was paid, 15,600; the rest the rate of the
    /// day the goods were first in the books, 4.00 at the receipt or 4.10 at the bill, and the rate's move since is on 7300:
    /// paid the day after the receipt, 4,000 owed at 4.00 cost 3.90 and 6,000 are owed at 4.10, a loss of 200. The goods and
    /// 7300 always come to the 15,600 paid and the 24,600 still owed.
    #[test]
    fn goods_cost_what_was_paid_ahead_in_any_order() {
        let day = |n: u8| Date::from_calendar_date(2026, time::Month::March, n).unwrap();
        let run = |[paid, received, billed]: [u8; 3], rate: Option<&str>, linked_by_hand: bool| {
            let bill = purchase(&day(billed).to_string(), "10000", |e| {
                (e.currency, e.exchange_rate) = ("EUR".into(), Some(d("4.1")));
                e.payments = Some(vec![expenses::BillPayment {
                    id: Uuid::now_v7(),
                    date: "2026-03-20".into(),
                    amount: d("4000"),
                    method: "advance".into(),
                    account: Some("1450".into()),
                    rate: rate.map(d),
                    paid_on: Some(day(paid).to_string()),
                    ..Default::default()
                }]);
            });
            let link = ReceiptBill {
                expense_id: bill.id,
                quantity: d("100"),
                amount: if linked_by_hand { d("41000") } else { d("40000") },
                part: 0,
                billed: (!linked_by_hand).then(|| (d("100"), d("100"))),
                rate: (!linked_by_hand).then(|| d("4")),
                foreign: None,
                legacy_cash: linked_by_hand,
            };
            let sum = |list: Vec<(Date, Decimal)>| list.iter().map(|x| x.1).sum::<Decimal>();
            let goods = link.amount + sum(link.prices(&bill, day(received)));
            let settled = ledger::expense_postings(&bill, Basis::Accrual);
            let lines = settled.iter().flat_map(|p| &p.lines).filter(|l| l.account == acct::FX_DIFFERENCES);
            let exchange =
                sum(link.exchanges(&bill, day(received))) + lines.map(|l| l.debit - l.credit).sum::<Decimal>();
            [goods, exchange]
        };
        // The days of the advance, the receipt and the bill.
        for (days, books) in [
            ([1, 2, 3], ["39600", "600"]),
            ([2, 2, 3], ["39600", "600"]),
            ([2, 1, 3], ["40000", "200"]),
            ([1, 3, 2], ["40200", "0"]),
            ([2, 3, 1], ["41000", "-800"]),
            ([3, 2, 1], ["41000", "-800"]),
            ([3, 1, 2], ["40000", "200"]),
            ([1, 25, 2], ["40200", "0"]),
        ] {
            let got = run(days, Some("3.9"), false);
            assert_eq!(got, books.map(d), "{days:?}");
            assert_eq!(got[0] + got[1], d("40200"));
        }
        // Entered by hand at the bill's price, there is no other rate.
        for days in [[1, 2, 3], [1, 3, 2]] {
            assert_eq!(run(days, Some("3.9"), true), ["40200", "0"].map(d), "{days:?}");
        }
        for days in [[3, 2, 1], [2, 1, 3]] {
            assert_eq!(run(days, Some("3.9"), true), ["41000", "-800"].map(d), "{days:?}");
        }
        // Paid at the bill's own rate: 4,000 x 4.10 + 6,000 x 4.00.
        assert_eq!(run([1, 2, 3], None, false), ["40400", "600"].map(d));
    }

    /// Goods written down bring their loss back with them: it can be reversed, and a dearer bill raises it (IAS 2.9, 2.33).
    #[test]
    fn goods_returned_bring_the_write_down_they_left_with() {
        let r = ev(1, EventKind::Receipt, "10", Some("10"));
        let down = ev(2, EventKind::Value, "0", Some("-60"));
        let sale = ev(3, EventKind::Sale, "-10", None);
        let back = |day: u8, q: &str| ev(day, EventKind::Return, q, None);
        let billed = |day: u8, aed: &str| Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            source_id: r.source_id,
            ..ev(day, EventKind::Price, "0", Some(aed))
        };
        // 1200, 5000 and 5100, and the most a later reversal restores.
        let end = |later: &[Event], rules_from: Option<Date>| {
            let events = [vec![r.clone(), down.clone(), sale.clone()], later.to_vec()].concat();
            let returns = later.iter().filter(|e| e.kind == EventKind::Return);
            let returns = returns.map(|b| (b.source_id, vec![(sale.source_id, d("10"))])).collect();
            let links = Links { returns, rules_from, ..Default::default() };
            let v = value_pools(events.clone(), Decimal::ZERO, None, true, &links);
            let all = [events, vec![ev(9, EventKind::Value, "0", Some("1000"))]].concat();
            let reversal = value_pools(all, Decimal::ZERO, None, true, &links).history.last().unwrap().value;
            let [stock, cost, loss] = balances(&v, [acct::INVENTORY, acct::COST_OF_SALES, acct::STOCK_ADJUSTMENTS]);
            assert_eq!(stock, v.value);
            [stock, cost, loss, reversal]
        };
        let aed = |a: [&str; 4]| a.map(d);
        assert_eq!(end(&[back(4, "10")], None), aed(["40", "0", "60", "60"]));
        assert_eq!(end(&[back(4, "10"), billed(5, "20")], None), aed(["40", "0", "80", "80"]), "cost 120, worth 40");
        // Half of them: 5 worth 20 with 30 of the loss, and 10 of the 20 on the bill.
        assert_eq!(end(&[back(4, "5")], None), aed(["20", "20", "60", "30"]));
        assert_eq!(end(&[back(4, "5"), billed(5, "20")], None), aed(["20", "30", "70", "40"]));
        // Billed while they were sold: what changed is cost of sales, and they are held against their cost by then.
        assert_eq!(end(&[billed(4, "20"), back(5, "10")], None), aed(["40", "20", "60", "80"]));
        assert_eq!(end(&[billed(4, "-90"), back(5, "10")], None), aed(["10", "-60", "60", "0"]), "cost 10");
        // 20 of a rebate or of freight given back lowers the loss, before or after they came back: 80 of cost, worth 40.
        let rebate = |day: u8| Event {
            receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
            ..ev(day, EventKind::Landed, "0", Some("-20"))
        };
        assert_eq!(end(&[back(4, "10"), rebate(5)], None), aed(["40", "0", "40", "40"]));
        assert_eq!(end(&[rebate(4), back(5, "10")], None), aed(["40", "-20", "60", "40"]));
        // On days closed before the rule started they came back without it.
        let from = Date::from_calendar_date(2026, time::Month::March, 6).unwrap();
        assert_eq!(end(&[back(4, "10")], Some(from)), aed(["40", "0", "60", "0"]));

        // Twenty sold with ten there: the ten short come back first and carry no loss, the ten that were here all of it.
        for (returned, stock, reversal) in
            [(&["20"][..], "40", "60"), (&["10"], "0", "0"), (&["10", "10"], "40", "60"), (&["15"], "20", "30")]
        {
            let twenty = Event { quantity: d("-20"), ..sale.clone() };
            let backs: Vec<Event> = returned.iter().zip(4..).map(|(q, day)| back(day, q)).collect();
            let returns = backs.iter().map(|b| (b.source_id, vec![(sale.source_id, d("20"))])).collect();
            let links = Links { returns, ..Default::default() };
            let events = [vec![r.clone(), down.clone(), twenty], backs].concat();
            assert_eq!(value_pools(events.clone(), Decimal::ZERO, None, true, &links).value, d(stock), "{returned:?}");
            let all = [events, vec![ev(9, EventKind::Value, "0", Some("1000"))]].concat();
            let v = value_pools(all, Decimal::ZERO, None, true, &links);
            assert_eq!(v.history.last().unwrap().value, d(reversal), "{returned:?}");
        }

        // Twenty sold at 4, ten of them short, then the bill at 12: 40 + 40 + the 20. Days closed before the rule keep the
        // ten short at the 6 the bill made them: 80 + 40, and 60 owed to 1200.
        let short = vec![r.clone(), down.clone(), Event { quantity: d("-20"), ..sale.clone() }, billed(4, "20")];
        for (rules_from, books) in [(None, ["-40", "100", "60"]), (Some(from), ["-60", "120", "60"])] {
            let links = Links { rules_from, ..Default::default() };
            let v = value_pools(short.clone(), Decimal::ZERO, None, true, &links);
            let accounts = [acct::INVENTORY, acct::COST_OF_SALES, acct::STOCK_ADJUSTMENTS];
            assert_eq!(balances(&v, accounts), books.map(d));
        }
    }

    /// The batch or serial named on a sale and on its credit note is the unit whose freight comes later; without one the
    /// unit sold first comes back.
    #[test]
    fn freight_follows_the_unit_that_came_back() {
        let of = |lots: &[&str], e: Event| Event {
            lots: lots
                .iter()
                .map(|l| LotLine { lot: Some((*l).into()), quantity: d("1"), ..Default::default() })
                .collect(),
            ..e
        };
        let x = of(&["X"], ev(1, EventKind::Receipt, "1", Some("100")));
        let y = of(&["Y"], ev(2, EventKind::Receipt, "1", Some("100")));
        let run = |sales: &[Event], back: Event, rules_from: Option<Date>| {
            let origin = sales.last().unwrap();
            let freight = Event {
                receipt: Some(LandedReceipt { id: x.source_id, largest_remainder: true }),
                ..ev(5, EventKind::Landed, "0", Some("40"))
            };
            let returns = HashMap::from([(back.source_id, vec![(origin.source_id, -origin.quantity)])]);
            let links = Links { returns, rules_from, ..Default::default() };
            let events = [vec![x.clone(), y.clone()], sales.to_vec(), vec![back, freight]].concat();
            let v = value_pools(events, Decimal::ZERO, None, true, &links);
            balances(&v, [acct::INVENTORY, acct::COST_OF_SALES])
        };
        let both = [of(&["X", "Y"], ev(3, EventKind::Sale, "-2", None))];
        let back = |lots: &[&str]| of(lots, ev(4, EventKind::Return, "1", None));
        assert_eq!(run(&both, back(&["X"]), None), [d("140"), d("100")]);
        assert_eq!(run(&both, back(&[]), None), [d("140"), d("100")], "sold first");
        assert_eq!(run(&both, back(&["Y"]), None), [d("100"), d("140")]);
        // Sold one by one, the newer first.
        let apart = [of(&["Y"], ev(3, EventKind::Sale, "-1", None)), of(&["X"], ev(3, EventKind::Sale, "-1", None))];
        assert_eq!(run(&apart, back(&["X"]), None), [d("140"), d("100")]);
        let from = Date::from_calendar_date(2026, time::Month::March, 6).unwrap();
        assert_eq!(run(&both, back(&["X"]), Some(from)), [d("100"), d("140")], "closed before the rule started");

        // X came with Y and once more by itself: of two X sold one is of the first receipt, whose freight of 40 is 20 for it
        // and 20 for the Y still here. One X back is that one.
        let xy = of(&["X", "Y"], ev(1, EventKind::Receipt, "2", Some("100")));
        let again = of(&["X"], ev(2, EventKind::Receipt, "1", Some("100")));
        let sold = of(&["X", "X"], ev(3, EventKind::Sale, "-2", None));
        let one = back(&["X"]);
        let freight = Event {
            receipt: Some(LandedReceipt { id: xy.source_id, largest_remainder: true }),
            ..ev(5, EventKind::Landed, "0", Some("40"))
        };
        for (events, books) in [
            (vec![xy.clone(), again.clone(), sold.clone(), freight.clone()], ["120", "220"]),
            (vec![xy, again, sold.clone(), one.clone(), freight], ["240", "100"]),
        ] {
            let returns = HashMap::from([(one.source_id, vec![(sold.source_id, d("2"))])]);
            let v = value_pools(events, Decimal::ZERO, None, true, &Links { returns, ..Default::default() });
            assert_eq!(balances(&v, [acct::INVENTORY, acct::COST_OF_SALES]), books.map(d));
        }
    }

    /// A cost shared by stock, sales and orders is rounded once: 1.01 for two units is 0.51 and 0.50, whatever is credited
    /// or made of them.
    #[test]
    fn a_shared_cost_is_rounded_once() {
        let r = ev(1, EventKind::Receipt, "2", Some("10"));
        for kind in [EventKind::Landed, EventKind::Price] {
            let later = |aed: &str, r: &Event| Event {
                receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
                source_id: if kind == EventKind::Price { r.source_id } else { Uuid::now_v7() },
                ..ev(3, kind, "0", Some(aed))
            };
            // Two sold one by one. The second comes back in a month that is closed when the first does.
            let (a, b) = (ev(2, EventKind::Sale, "-1", None), ev(2, EventKind::Sale, "-1", None));
            let (back_b, back_a) = (ev(4, EventKind::Return, "1", None), ev(5, EventKind::Return, "1", None));
            let of = |back: &Event, sale: &Event| (back.source_id, vec![(sale.source_id, Decimal::ONE)]);
            let books = |events: &[Event], returns: Vec<(Uuid, Vec<(Uuid, Decimal)>)>| {
                let links = Links { returns: returns.into_iter().collect(), ..Default::default() };
                let v = value_pools(events.to_vec(), Decimal::ZERO, None, true, &links);
                balances(&v, [acct::INVENTORY, acct::COST_OF_SALES])
            };
            let events = [r.clone(), a.clone(), b.clone(), later("1.01", &r), back_b.clone(), back_a.clone()];
            let closed = [d("10.50"), d("10.51")];
            assert_eq!(books(&events[..5], vec![of(&back_b, &b)]), closed);
            assert_eq!(books(&events[..5], vec![of(&back_b, &b), of(&back_a, &a)]), closed);
            assert_eq!(books(&events, vec![of(&back_b, &b), of(&back_a, &a)]), [d("21.01"), d("0")]);

            // One unit stays, one goes into each order: what the item keeps and each order's product takes of `cost`.
            let shares = |units: &str, orders: usize, cost: &str| {
                let r = ev(1, EventKind::Receipt, units, Some("10"));
                let used: Vec<Event> = (0..orders).map(|_| ev(2, EventKind::Assembly, "-1", None)).collect();
                let board = value([vec![r.clone()], used.clone(), vec![later(cost, &r)]].concat(), Decimal::ZERO);
                let mut out = vec![board.history.last().unwrap().value];
                let mut total = balances(&board, [acct::COST_OF_SALES])[0];
                for order in &used {
                    let u = &board.used[&order.source_id];
                    let per_unit = |list: &[(Uuid, Decimal)]| list.iter().copied().collect::<BTreeMap<_, _>>();
                    let made = Made { cost: Some(u.value), priced: per_unit(&u.priced), landed: per_unit(&u.landed) };
                    let links = Links { made: HashMap::from([(order.source_id, made)]), ..Default::default() };
                    let made = Event { quantity: Decimal::ONE, ..order.clone() };
                    let desk = value_pools([vec![made], u.later.clone()].concat(), Decimal::ZERO, None, true, &links);
                    out.push(desk.value - d("10"));
                    total += balances(&desk, [acct::COST_OF_SALES])[0];
                }
                assert_eq!(total, Decimal::ZERO, "nothing was sold");
                out
            };
            assert_eq!(shares("2", 1, "1.01"), ["0.51", "0.50"].map(d));
            assert_eq!(shares("3", 2, "0.05"), ["0.02", "0.01", "0.02"].map(d));
        }
    }

    /// IAS 2.10, 2.12: a component's later price and freight are the finished goods' cost, in stock and sold.
    #[test]
    fn finished_goods_carry_what_their_components_cost_later() {
        let accounts = [acct::INVENTORY, acct::COST_OF_SALES, acct::STOCK_ADJUSTMENTS, acct::PAYABLES];
        let sum = |a: [Decimal; 4], b: [Decimal; 4]| [0, 1, 2, 3].map(|i| a[i] + b[i]);
        // `boards` at `cost` used up for `desks`, `sold` of them, then the bill `price` higher and `freight`.
        let run =
            |boards: &str, cost: &str, desks: &str, sold: &str, price: &str, freight: &str, down: Option<&str>| {
                let r = ev(1, EventKind::Receipt, boards, Some(cost));
                let on = |kind: EventKind, day: u8, aed: &str| Event {
                    receipt: Some(LandedReceipt { id: r.source_id, largest_remainder: true }),
                    ..ev(day, kind, "0", Some(aed))
                };
                let later = [
                    Event { source_id: r.source_id, ..on(EventKind::Price, 4, price) },
                    on(EventKind::Landed, 5, freight),
                ];
                let consume = ev(2, EventKind::Assembly, &format!("-{boards}"), None);
                let order = consume.source_id;
                let board = value([vec![r.clone(), consume], later.to_vec()].concat(), Decimal::ZERO);
                let used = &board.used[&order];
                let per_desk =
                    |list: &[(Uuid, Decimal)]| list.iter().map(|(r, n)| (*r, n / d(desks))).collect::<BTreeMap<_, _>>();
                assert_eq!(used.value, round2(d(boards) * d(cost)));
                assert_eq!(
                    (&used.priced, &used.landed),
                    (&vec![(r.source_id, d(boards))], &vec![(r.source_id, d(boards))])
                );
                let made =
                    Made { cost: Some(used.value), priced: per_desk(&used.priced), landed: per_desk(&used.landed) };
                let links = Links { made: HashMap::from([(order, made)]), ..Default::default() };
                let mut events = vec![
                    Event { source_id: order, ..ev(2, EventKind::Assembly, desks, Some("1")) },
                    ev(3, EventKind::Sale, &format!("-{sold}"), None),
                ];
                events.extend(down.map(|aed| ev(3, EventKind::Value, "0", Some(aed))));
                events.extend(used.later.iter().cloned());
                let desk = value_pools(events, Decimal::ZERO, None, true, &links);
                assert_eq!(board.value, Decimal::ZERO);
                // The assembly's own entry only moves the boards' value to the desks in 1200 (`assembly::postings`).
                let all = sum(balances(&board, accounts), balances(&desk, accounts));
                assert_eq!(all[0], desk.value);
                all
            };
        let aed = |a: [&str; 4]| a.map(d);
        // 100 desks of 1,000 + 200 + 150 in all, 50 sold.
        assert_eq!(run("100", "10", "100", "50", "200", "150", None), aed(["675", "675", "0", "-1350"]));
        // 7 boards for 10.01 in 3 desks, one sold: 2/3 of 10.01, of 0.10 and of 0.05 stay (6.67, 0.07, 0.03).
        assert_eq!(run("7", "1.43", "3", "1", "0.10", "0.05", None), aed(["6.77", "3.39", "0", "-10.16"]));
        // The 50 desks left written down to 400: a cheaper bill lowers their loss (IAS 2.9), freight still joins them.
        assert_eq!(run("100", "10", "100", "50", "-40", "10", Some("-100")), aed(["405", "485", "80", "-970"]));
    }

    #[test]
    fn a_receipt_in_another_currency_is_rounded_once() {
        // A million units at USD 0.01: the unit cost keeps four decimals, the value takes USD 10,000 at the rate.
        let m = MovementData {
            kind: "receipt".into(),
            quantity: d("1000000"),
            unit_cost: Some(d("0.0367")),
            exchange_rate: Some(d("3.6725")),
            foreign: Some(d("10000")),
            ..Default::default()
        };
        assert_eq!((m.worth(), m.unit_worth(), m.owed_rate()), (d("36725"), Some(d("0.036725")), Some(d("3.6725"))));
        let receipt = Event { unit_cost: m.unit_worth(), ..ev(1, EventKind::Receipt, "1000000", None) };
        assert_eq!(value(vec![receipt], d("0")).value, d("36725"));
        // USD 0.03 at 3.6725 is AED 0.11, owed as those USD 0.03.
        let few = MovementData { quantity: d("3"), foreign: Some(d("0.03")), ..m.clone() };
        assert_eq!((few.worth(), round2(few.worth() / few.owed_rate().unwrap())), (d("0.11"), d("0.03")));
        // Received before the amount was kept: as it was valued then.
        let old = MovementData { foreign: None, ..m };
        assert_eq!((old.worth(), old.unit_worth()), (d("36700"), Some(d("0.0367"))));
        assert!(!serde_json::to_string(&old).unwrap().contains("foreign"), "stored as before");
    }

    #[test]
    fn a_refund_brings_back_the_bins_not_yet_returned() {
        let l = |lot: &str, bin: Option<&str>, q: &str| LotLine {
            lot: Some(lot.into()),
            bin: bin.map(Into::into),
            quantity: d(q),
            expiry: None,
        };
        let sold = [l("LOT1", Some("A"), "2"), l("LOT1", Some("B"), "2")];
        assert_eq!(LotLine::minus(&sold, &[l("LOT1", Some("B"), "2")]), vec![l("LOT1", Some("A"), "2")]);
        // A lot named without its bin still counts against what was sold of it.
        assert_eq!(LotLine::minus(&sold, &[l("LOT1", None, "3")]), vec![l("LOT1", Some("B"), "1")]);
    }

    #[test]
    fn validation_and_ai_sanitising() {
        let mut ok = ItemData { name: "Consulting".into(), price: d("500"), ..Default::default() };
        ok.normalize();
        assert!(ok.errors().is_empty());
        let bad = ItemData {
            name: String::new(),
            item_type: "S".into(),
            track_stock: true,
            hs_code: Some("12".into()),
            ..Default::default()
        };
        let fields: Vec<String> = bad.errors().into_iter().map(|e| e.0).collect();
        assert_eq!(fields, vec!["name", "hs_code", "track_stock"]);

        assert!(SUGGEST_SYSTEM.contains("1 October 2026"));
        assert!(
            SUGGEST_SYSTEM.contains("Z only with an Emirates Drug Establishment import permit or marketing approval")
        );
        assert!(SUGGEST_SYSTEM.contains("Use S for cosmetics, nutritional supplements"));
        let raw = json!({ "items": [
            { "name": "MacBook Pro 14", "description": null, "sku": "MBP14", "item_type": "g", "unit_code": "H87", "price": "8,999.00",
              "currency": "aed", "tax_category": "S", "hs_code": "8471.30.00", "cost": null, "confidence": "high" },
            { "name": "  ", "item_type": "S" },
            { "name": "Setup", "item_type": "S", "unit_code": "BOX", "price": "-5", "tax_category": "X", "hs_code": "abc", "confidence": "?" }
        ], "notes": "check prices" });
        let out = sanitize(&raw, true);
        let s = out["suggestions"].as_array().unwrap();
        assert_eq!(s.len(), 2, "nameless rows are dropped");
        assert_eq!(s[0]["item"]["item_type"], "G");
        assert_eq!(s[0]["item"]["price"], "8999.00");
        assert_eq!(s[0]["item"]["hs_code"], "84713000");
        assert_eq!(s[0]["item"]["currency"], "AED");
        assert_eq!(s[1]["item"]["unit_code"], "C62");
        assert_eq!(s[1]["item"]["price"], "0");
        assert_eq!(s[1]["item"]["tax_category"], "S");
        assert!(s[1]["item"]["hs_code"].is_null());
        assert_eq!(s[1]["confidence"], "low");
        assert_eq!(
            sanitize(&raw, false)["suggestions"][0]["item"]["tax_category"],
            "O",
            "unregistered sellers charge no VAT"
        );
    }
}
