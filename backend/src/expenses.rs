//! Expenses (purchases): the input side of the VAT return and the cost side of Corporate Tax.
//! Encrypted documents; only the tax date is plaintext (needed for period queries and locks).

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use base64::Engine;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::Date;
use uuid::Uuid;

use crate::ai::{self, Part, nullable};
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto, filings, purchasing, rfc3339};

/// "employee": paid by an employee out of pocket (an expense claim), owed to them until reimbursed.
/// `marketplace`: a fee a marketplace kept from its payout (docs/MARKETPLACES.md), paid from 1160.
pub const PAYMENT_METHODS: [&str; 7] =
    ["bank_transfer", "card", "credit_card", "cheque", "cash", "employee", "marketplace"];
/// Corporate Tax treatment of a cost (CT Law Art. 28-33). The ledger stays accounting-only; the CT
/// computation adds back what these tags make non-deductible.
pub const DEDUCTIBILITY: [&str; 12] = [
    "normal",
    "client_entertainment",
    "staff_entertainment",
    "fine_penalty",
    "donation_non_qualifying",
    "donation_qualifying",
    "bribe",
    "distribution",
    "corporate_tax",
    "foreign_tax",
    "owner_drawings",
    "pension",
];
/// `margin_goods`: second-hand goods, antiques or collectors' items bought (without VAT) to resell under the profit
/// margin scheme; their price goes in box 9 of the VAT return without VAT (FTA guide VATGPM1 section 6.3).
pub const TREATMENTS: [&str; 7] =
    ["standard", "zero", "exempt", "out_of_scope", "reverse_charge", "import_goods", "margin_goods"];
/// What the input tax of a purchase is used for (Executive Regulation Art. 55, docs/TAX-FILING.md "Partial
/// exemption"): only taxable supplies (recoverable), only exempt supplies (not recoverable), or both
/// (residual: recovered at the period's recovery ratio).
pub const ATTRIBUTIONS: [&str; 3] = ["taxable", "exempt", "residual"];
/// How imported goods meet import VAT (docs/TAX-FILING.md "Imported goods"): a registered importer accounts for
/// it in the return (reverse charge), it was paid at customs, or the goods are under a customs suspension or in a
/// designated zone and no VAT is due until they are released into the UAE.
pub const CUSTOMS: [&str; 3] = ["reverse_charge", "paid_at_customs", "suspended"];
pub const CATEGORIES: [&str; 14] = [
    "cost_of_sales",
    // Digital tax stamps for excise goods: capitalised into stock when a stamp range carries their cost.
    "tax_stamps",
    "rent",
    "utilities",
    "salaries",
    "travel",
    "entertainment",
    "vehicles",
    "professional_fees",
    "software",
    "marketing",
    "office",
    "bank_charges",
    "other",
];
const FILE_MAX: usize = 5 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ExpenseData {
    pub date: String,
    pub supplier_name: String,
    pub supplier_trn: Option<String>,
    pub supplier_country: String,
    pub document_number: Option<String>,
    pub description: String,
    pub category: String,
    pub currency: String,
    pub exchange_rate: Option<Decimal>,
    pub net_amount: Decimal,
    pub vat_amount: Decimal,
    pub treatment: String,
    pub recoverable_percent: Decimal,
    pub notes: Option<String>,
    /// Period the cost covers. On the accrual basis the cost is spread over it by days: paid ahead it
    /// waits in prepaid expenses, incurred before payment it is accrued.
    pub service_start: Option<String>,
    pub service_end: Option<String>,
    /// A capital purchase: booked as a fixed asset and depreciated over `useful_life_months`.
    pub capitalize: bool,
    pub useful_life_months: Option<u32>,
    /// When the money left (cash basis uses it): the transfer date, the day a cheque cleared or the
    /// day the credit card bill was settled. Defaults to `date`.
    pub paid_at: Option<String>,
    pub payment_method: Option<String>,
    /// The ledger code of the bank account a bank line paid it from (a bill settled by a reconciliation, an
    /// expense made from a line); set by the bank module only, else the payment method decides.
    pub paid_account: Option<String>,
    /// Corporate Tax tag; `None` means the default for the category (see `deductibility()`).
    pub deductibility: Option<String>,
    /// Share of private use by the owner (not deductible), 0-100.
    pub private_percent: Decimal,
    /// Paid to a connected person (owner, director, their relatives): deductible only at market value.
    pub connected_person: bool,
    /// A supplier credit note: amounts are entered as printed (positive) and count negative everywhere.
    pub credit_note: bool,
    /// A supplier debit note: the additional tax invoice a supplier issues when the price or tax of an
    /// earlier invoice goes up (Decree-Law 8/2017 Art. 62(1)). Counts like any purchase.
    pub debit_note: bool,
    /// The supplier's invoice a credit or debit note adjusts.
    pub original_document: Option<String>,
    /// Customs declaration (import permit) number of imported goods, for the FAF (`PermitNo`).
    pub permit_no: Option<String>,
    /// `ATTRIBUTIONS`: "taxable" unless the company makes exempt supplies.
    pub attribution: String,
    /// Imported goods only, `CUSTOMS`.
    pub customs: String,
    /// Imported goods released from a customs suspension or a designated zone: their cost was booked when they
    /// arrived (`customs: suspended`), so this entry books only the import VAT now due.
    pub customs_release: bool,
    /// Project the cost belongs to (project profitability, re-billing).
    pub project_id: Option<Uuid>,
    /// The Central Bank publication its exchange rate is, set when saved (docs/FX-RATES.md); `None`: typed by
    /// hand or AED.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fx_source: Option<crate::fx::Source>,
    /// Custom fields (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// The supplier profile a bill is paid to (docs/SUPPLIERS.md), set when it is saved with a new supplier
    /// (`suppliers::link_to`); profile edits never move it, an admin may (`suppliers::relink`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_id: Option<Uuid>,
    /// Reversed by an adjusting entry (`reverse`): out of the returns and reports, its entries and their reversal
    /// stay in the books. Set by the server only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reversal: Option<crate::ledger::Reversal>,
    /// The reversed purchase this one corrects. Set by the server only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrects: Option<Uuid>,
    /// `updated_at` of the version of `corrects` this correction was made from: approving it later reverses only
    /// that version (`purchasing::decide`). Set by the server only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrects_version: Option<String>,
}

impl Default for ExpenseData {
    fn default() -> Self {
        Self {
            date: String::new(),
            supplier_name: String::new(),
            supplier_trn: None,
            supplier_country: "AE".into(),
            document_number: None,
            description: String::new(),
            category: "other".into(),
            currency: "AED".into(),
            exchange_rate: None,
            net_amount: Decimal::ZERO,
            vat_amount: Decimal::ZERO,
            treatment: "standard".into(),
            recoverable_percent: Decimal::ONE_HUNDRED,
            notes: None,
            service_start: None,
            service_end: None,
            capitalize: false,
            useful_life_months: None,
            paid_at: None,
            payment_method: None,
            paid_account: None,
            deductibility: None,
            private_percent: Decimal::ZERO,
            connected_person: false,
            credit_note: false,
            debit_note: false,
            original_document: None,
            permit_no: None,
            attribution: "taxable".into(),
            customs: "reverse_charge".into(),
            customs_release: false,
            project_id: None,
            fx_source: None,
            custom_fields: Default::default(),
            supplier_id: None,
            reversal: None,
            corrects: None,
            corrects_version: None,
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ExpenseTotals {
    pub net_aed: Decimal,
    pub vat_aed: Decimal,
    /// Input tax recovered from this document alone (used only for taxable supplies).
    pub recoverable_vat_aed: Decimal,
    /// Residual input tax: recovered at the VAT period's recovery ratio, in the return (`recovery.rs`).
    pub residual_vat_aed: Decimal,
    pub total_aed: Decimal,
}

impl ExpenseData {
    pub fn fx(&self) -> Decimal {
        if self.currency == "AED" { Decimal::ONE } else { self.exchange_rate.unwrap_or(Decimal::ONE) }
    }

    /// Input VAT that can be claimed: only on taxable purchases, scaled by the recoverable share. Goods under a
    /// customs suspension carry no VAT yet.
    pub fn claims_vat(&self) -> bool {
        match self.treatment.as_str() {
            "standard" | "reverse_charge" => true,
            "import_goods" => self.customs != "suspended",
            _ => false,
        }
    }

    /// Import VAT the company itself accounts for in the return (reverse charge): owed to the FTA, not paid.
    pub fn self_assessed(&self) -> bool {
        self.treatment == "reverse_charge" || (self.treatment == "import_goods" && self.customs == "reverse_charge")
    }

    /// Input VAT in AED before it is attributed: blocked input tax (Executive Regulation Art. 53) is the share
    /// `recoverable_percent` leaves out.
    pub fn claimable_vat_aed(&self) -> Decimal {
        let sign = if self.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        if self.claims_vat() {
            round2(sign * round2(self.vat_amount * self.fx()) * self.recoverable_percent / Decimal::ONE_HUNDRED)
        } else {
            round2(Decimal::ZERO)
        }
    }

    pub fn totals(&self) -> ExpenseTotals {
        let sign = if self.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let net_aed = sign * round2(self.net_amount * self.fx());
        let vat_aed = sign * round2(self.vat_amount * self.fx());
        let claimable = self.claimable_vat_aed();
        let (recoverable_vat_aed, residual_vat_aed) = match self.attribution.as_str() {
            "exempt" => (round2(Decimal::ZERO), round2(Decimal::ZERO)),
            "residual" => (round2(Decimal::ZERO), claimable),
            _ => (claimable, round2(Decimal::ZERO)),
        };
        // Self-assessed VAT is not paid to the supplier; VAT paid at customs is paid with the goods. A release
        // from a customs suspension pays no goods again, only VAT paid at customs.
        let paid_vat = if self.self_assessed() || !self.claims_vat() { round2(Decimal::ZERO) } else { vat_aed };
        let total_aed = if self.customs_release { paid_vat } else { net_aed + paid_vat };
        ExpenseTotals { net_aed, vat_aed, recoverable_vat_aed, residual_vat_aed, total_aed }
    }

    pub fn normalize(&mut self) {
        self.supplier_trn = self.supplier_trn.take().map(|t| v::compact_upper(&t)).filter(|t| !t.is_empty());
        self.supplier_country = self.supplier_country.to_ascii_uppercase();
        self.currency = self.currency.to_ascii_uppercase();
        if self.currency == "AED" {
            self.exchange_rate = None;
        }
        if !self.capitalize {
            self.useful_life_months = None;
        }
        if !self.credit_note && !self.debit_note {
            self.original_document = None;
        }
        if self.treatment != "import_goods" {
            self.permit_no = None;
            self.customs = "reverse_charge".into();
        }
        if self.treatment != "import_goods" || self.customs == "suspended" {
            self.customs_release = false;
        }
        for s in [&mut self.original_document, &mut self.permit_no] {
            *s = s.take().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        }
    }

    /// The purchase as posted, which "corrections by adjusting entries only" keeps (docs/LEDGER.md "Corrections by
    /// adjusting entries"): everything but what never reaches the books or the VAT return (notes, project, custom
    /// fields, the Corporate Tax tags), the payment (paid date, method and bank account: the settlement, which bank
    /// matching and payment batches record as well) and the link to a supplier profile.
    pub fn posted(&self) -> Value {
        let mut d = ExpenseData { custom_fields: Default::default(), ..self.clone() };
        (d.notes, d.project_id, d.deductibility, d.private_percent, d.connected_person) =
            (None, None, None, Decimal::ZERO, false);
        (d.paid_at, d.payment_method, d.paid_account, d.supplier_id, d.fx_source) = (None, None, None, None, None);
        (d.reversal, d.corrects, d.corrects_version) = (None, None, None);
        // "1000" and "1000.00" are the same amount.
        for x in [&mut d.net_amount, &mut d.vat_amount, &mut d.recoverable_percent] {
            *x = x.normalize();
        }
        d.exchange_rate = d.exchange_rate.map(|r| r.normalize());
        serde_json::to_value(d).expect("expense serialises")
    }

    /// The day the expense was paid: `paid_at`, else its date.
    pub fn paid_date(&self) -> Option<Date> {
        self.paid_at.as_deref().and_then(v::parse_date).or_else(|| v::parse_date(&self.date))
    }

    /// The Corporate Tax tag in force: client entertainment is the default for entertainment.
    pub fn deductibility(&self) -> &str {
        match self.deductibility.as_deref() {
            Some(d) => d,
            None if self.category == "entertainment" => "client_entertainment",
            None => "normal",
        }
    }

    /// The service period, when both ends are valid dates.
    pub fn service_period(&self) -> Option<(Date, Date)> {
        Some((v::parse_date(self.service_start.as_deref()?)?, v::parse_date(self.service_end.as_deref()?)?))
    }

    pub fn validate(&self) -> AppResult<Date> {
        let mut e = Errors::default();
        let date = v::parse_date(&self.date);
        if date.is_none() {
            e.add("date", if self.date.is_empty() { "required" } else { "invalid_date" });
        }
        e.text("supplier_name", &self.supplier_name, 1, 200);
        e.opt("supplier_trn", &self.supplier_trn, v::is_trn, "invalid_trn");
        if !v::is_country(&self.supplier_country) {
            e.add("supplier_country", "invalid");
        }
        e.opt_text("document_number", &self.document_number, 100);
        e.text("description", &self.description, 1, 500);
        if !CATEGORIES.contains(&self.category.as_str()) {
            e.add("category", "invalid");
        }
        if !TREATMENTS.contains(&self.treatment.as_str()) {
            e.add("treatment", "invalid");
        }
        if !ATTRIBUTIONS.contains(&self.attribution.as_str()) {
            e.add("attribution", "invalid");
        }
        if !CUSTOMS.contains(&self.customs.as_str()) {
            e.add("customs", "invalid");
        }
        if self.customs_release && (self.capitalize || self.service_start.is_some()) {
            e.add("customs_release", "invalid"); // only VAT is booked: there is no cost to capitalise or spread
        }
        if !v::is_currency(&self.currency) {
            e.add("currency", "invalid");
        }
        match self.exchange_rate {
            None if self.currency != "AED" => e.add("exchange_rate", "required"),
            Some(r) => e.decimal("exchange_rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
            None => {}
        }
        let max = Decimal::from(1_000_000_000);
        e.decimal("net_amount", self.net_amount, Decimal::ZERO, max, 2);
        e.decimal("vat_amount", self.vat_amount, Decimal::ZERO, max, 2);
        if !self.claims_vat() && !self.vat_amount.is_zero() {
            e.add("vat_amount", "out_of_range"); // zero-rated, exempt and out-of-scope purchases carry no VAT
        }
        e.decimal("recoverable_percent", self.recoverable_percent, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
        e.opt_text("notes", &self.notes, 2000);
        let (start, end) = (self.service_start.as_deref(), self.service_end.as_deref());
        match (start.map(v::parse_date), end.map(v::parse_date)) {
            (None, None) => {}
            (Some(Some(s)), Some(Some(en))) if en < s || (en - s).whole_days() > 366 * 5 => {
                e.add("service_end", "out_of_range")
            }
            (Some(Some(_)), Some(Some(_))) => {}
            (s, en) => {
                if !matches!(s, Some(Some(_))) {
                    e.add("service_start", if s.is_none() { "required" } else { "invalid_date" });
                }
                if !matches!(en, Some(Some(_))) {
                    e.add("service_end", if en.is_none() { "required" } else { "invalid_date" });
                }
            }
        }
        if let Some(p) = &self.paid_at {
            match (v::parse_date(p), date) {
                (None, _) => e.add("paid_at", "invalid_date"),
                (Some(p), Some(d)) if (p - d).whole_days().abs() > 366 * 5 => e.add("paid_at", "out_of_range"),
                _ => {}
            }
        }
        if self.payment_method.as_deref().is_some_and(|m| !PAYMENT_METHODS.contains(&m)) {
            e.add("payment_method", "invalid");
        }
        if self.deductibility.as_deref().is_some_and(|d| !DEDUCTIBILITY.contains(&d)) {
            e.add("deductibility", "invalid");
        }
        e.decimal("private_percent", self.private_percent, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
        if self.capitalize && self.credit_note {
            e.add("capitalize", "invalid"); // a supplier credit note reduces costs; it is never an asset
        }
        if self.credit_note && self.debit_note {
            e.add("debit_note", "invalid");
        }
        e.opt_text("original_document", &self.original_document, 100);
        e.opt_text("permit_no", &self.permit_no, 20); // FAF String[20]
        if self.capitalize {
            match self.useful_life_months {
                None => e.add("useful_life_months", "required"),
                Some(m) if !(1..=600).contains(&m) => e.add("useful_life_months", "out_of_range"),
                _ => {}
            }
            if start.is_some() {
                e.add("service_start", "invalid"); // an asset is depreciated, not spread as a prepayment
            }
        }
        e.finish()?;
        Ok(date.expect("validated"))
    }
}

#[derive(Clone)]
pub struct StoredExpense {
    pub id: Uuid,
    pub data: ExpenseData,
    pub attachment_type: Option<String>,
    /// `None` when approved (or approvals are off); "pending" or "rejected" keep it out of the books.
    pub approval: Option<String>,
    /// Booked at some point (`expenses.ever_booked`, kept by the database): deleting it voids it and the
    /// trash keeps it (record retention) instead of purging it after 30 days.
    pub ever_booked: bool,
    /// Who submitted it and the last decision (see `purchasing::Decision`), when approvals apply.
    pub submitted_by: Option<Uuid>,
    pub decision: Option<Value>,
    /// An open bill brought over from another app at this cut-over date (docs/MIGRATION.md): the
    /// opening journal holds it, so only its payment after the cut-over posts, and VAT skips it.
    pub imported: Option<time::Date>,
    pub created_at: time::OffsetDateTime,
    pub updated_at: time::OffsetDateTime,
}

impl StoredExpense {
    /// In the books: approved (or approvals off) and not reversed.
    pub fn booked(&self) -> bool {
        self.approval.is_none() && self.data.reversal.is_none()
    }
}

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<StoredExpense> {
    let id: Uuid = r.get("id");
    Ok(StoredExpense {
        id,
        data: open_doc(&ctx.dek, "expenses", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        attachment_type: r.get("attachment_type"),
        approval: r.get("approval"),
        ever_booked: r.get("ever_booked"),
        submitted_by: r.get("submitted_by"),
        decision: r
            .get::<Option<Vec<u8>>, _>("approval_enc")
            .map(|b| open_doc(&ctx.dek, "expenses-approval", id, &b))
            .transpose()?,
        imported: r.get("imported_cutover"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

/// Booked expenses (approved, or approvals off) whose tax date falls inside `[from, to]` (both
/// optional): what the VAT return, the ledger, Corporate Tax and reports use.
pub async fn load_range(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Option<Date>,
    to: Option<Date>,
) -> AppResult<Vec<StoredExpense>> {
    load(&st.db, ctx, from, to, false, None).await
}

/// Booked expenses with these ids, whatever their date (the purchases behind fixed assets).
pub async fn load_ids(st: &AppState, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<Vec<StoredExpense>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    load(&st.db, ctx, None, None, false, Some(ids)).await
}

/// Reversed purchases: their entries and the reversal stay in the books (`ledger::derive`).
pub async fn load_reversed(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<StoredExpense>> {
    Ok(load(&st.db, ctx, None, None, true, None).await?.into_iter().filter(|e| e.data.reversal.is_some()).collect())
}

/// Every expense, including those pending approval, rejected or reversed (lists, backups).
pub async fn load_range_all(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Option<Date>,
    to: Option<Date>,
) -> AppResult<Vec<StoredExpense>> {
    load(&st.db, ctx, from, to, true, None).await
}

async fn load(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    from: Option<Date>,
    to: Option<Date>,
    all: bool,
    ids: Option<&[Uuid]>,
) -> AppResult<Vec<StoredExpense>> {
    let rows = sqlx::query(
        "SELECT id, data, attachment_type, approval, ever_booked, submitted_by, approval_enc, imported_cutover, created_at, updated_at FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND ($4 OR approval IS NULL) \
         AND ($2::date IS NULL OR date >= $2) AND ($3::date IS NULL OR date <= $3) AND ($5::uuid[] IS NULL OR id = ANY($5)) ORDER BY date DESC, created_at DESC"
    )
    .bind(ctx.id)
    .bind(from)
    .bind(to)
    .bind(all)
    .bind(ids)
    .fetch_all(db)
    .await?;
    let decoded = rows.iter().map(|r| decode(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    // The reversal is in the sealed document, so reversed purchases leave the books here.
    Ok(decoded.into_iter().filter(|e| all || e.data.reversal.is_none()).collect())
}

/// Expenses waiting for approval or rejected, newest first (the approval queue).
pub async fn awaiting(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<StoredExpense>> {
    let rows = sqlx::query(
        "SELECT id, data, attachment_type, approval, ever_booked, submitted_by, approval_enc, imported_cutover, created_at, updated_at FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval IS NOT NULL \
         ORDER BY date DESC, created_at DESC LIMIT 500"
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

/// Ids of expenses dated in `[from, to]` that wait for approval (a filing check).
pub async fn pending_ids(st: &AppState, ctx: &CompanyCtx, from: Date, to: Date) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval = 'pending' \
         AND date >= $2 AND date <= $3 ORDER BY date",
    )
    .bind(ctx.id)
    .bind(from)
    .bind(to)
    .fetch_all(&st.db)
    .await?)
}

/// The same supplier document: the same number (case and surrounding spaces aside) from the same supplier,
/// by TRN when both have one, else by name. `(trn, name, number)`; shared by manual entry and received
/// e-invoices (FTA checklist 2.17).
pub fn same_document(a: (Option<&str>, &str, Option<&str>), b: (Option<&str>, &str, Option<&str>)) -> bool {
    // Folded: the same bill typed with a decomposed accent or a zero-width space is still the same bill.
    let norm = v::fold;
    matches!((a.2, b.2), (Some(x), Some(y)) if !x.trim().is_empty() && norm(x) == norm(y))
        && match (a.0, b.0) {
            (Some(x), Some(y)) => x == y,
            _ => norm(a.1) == norm(b.1),
        }
}

fn document_of(d: &ExpenseData) -> (Option<&str>, &str, Option<&str>) {
    (d.supplier_trn.as_deref(), &d.supplier_name, d.document_number.as_deref())
}

/// `409 duplicate` when a purchase not in the trash (pending and rejected ones too) already records the
/// same supplier document as `d`; `except` is the expense being edited. A supplier that restarts its
/// numbering every year repeats a number: the user confirms such a purchase (`allow_duplicate`). Run in the
/// transaction that saves `d`: numbered purchases are saved one at a time, so two saves of one document
/// cannot both pass.
// shortcut: decrypts every purchase per check, as the received e-invoice check does; add a keyed hash of
// supplier and number per row when a company keeps hundreds of thousands of purchases.
async fn ensure_not_recorded(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    d: &ExpenseData,
    except: Option<Uuid>,
) -> AppResult<()> {
    if d.document_number.is_none() {
        return Ok(());
    }
    let all = documents_locked(tx, ctx).await?;
    let recorded = |e: &&StoredExpense| Some(e.id) != except && e.data.reversal.is_none();
    if all.iter().filter(recorded).any(|e| same_document(document_of(d), document_of(&e.data))) {
        return Err(AppError::conflict(
            "duplicate",
            "A purchase with this supplier and document number is already recorded",
        ));
    }
    Ok(())
}

/// Takes the per-company lock every save of a numbered purchase takes (manual entry and imports) and reads every
/// expense on the lock's own connection: saves waiting for the lock may hold every other one of the pool. The lock
/// ends with the transaction, committed or rolled back.
pub(crate) async fn documents_locked(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Vec<StoredExpense>> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("expense_documents:{}", ctx.id))
        .execute(&mut *tx)
        .await?;
    load(tx, ctx, None, None, true, None).await
}

/// An expense as the API takes it: the document, `updated_at` of the version an edit started from, and
/// `allow_duplicate` to record a supplier document number that is already recorded.
#[derive(Deserialize, Default)]
pub struct ExpenseIn {
    #[serde(flatten)]
    pub data: ExpenseData,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub allow_duplicate: bool,
}

/// `frozen`: corrections by adjusting entries only applies to it (posted, the setting on): only the fields
/// `ExpenseData::posted` leaves out can change.
fn out(e: &StoredExpense, locked: bool, frozen: bool) -> Value {
    let mut v = serde_json::to_value(&e.data).expect("expense serialises");
    let o = v.as_object_mut().expect("object");
    o.insert("id".into(), json!(e.id));
    o.insert("has_attachment".into(), json!(e.attachment_type.is_some()));
    o.insert("attachment_type".into(), json!(e.attachment_type));
    o.insert("totals".into(), json!(e.data.totals()));
    o.insert("locked".into(), json!(locked));
    o.insert("adjusting_only".into(), json!(frozen && e.booked()));
    o.insert("imported_cutover".into(), json!(e.imported.map(|d| d.to_string())));
    o.insert("approval".into(), json!(e.approval));
    o.insert("ever_booked".into(), json!(e.ever_booked || e.approval.is_none())); // also right after an approval
    o.insert("submitted_by".into(), json!(e.submitted_by));
    o.insert("decision".into(), json!(e.decision));
    o.insert("created_at".into(), json!(rfc3339(e.created_at)));
    o.insert("updated_at".into(), json!(rfc3339(e.updated_at)));
    v
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/expenses", get(list).post(create))
        .route("/api/companies/{cid}/expenses/extract", post(extract))
        .route("/api/companies/{cid}/expenses/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/expenses/{id}/reverse", post(reverse))
        .route("/api/companies/{cid}/expenses/{id}/attachment", put(put_attachment).get(get_attachment))
        .route("/api/companies/{cid}/expenses/{id}/attachments", get(list_versions))
        .route("/api/companies/{cid}/expenses/{id}/attachments/{version}", get(get_version))
}

#[derive(Deserialize)]
struct Range {
    from: Option<String>,
    to: Option<String>,
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<Range>) -> AppResult<Json<Vec<Value>>> {
    let parse = |s: &Option<String>, f: &'static str| {
        s.as_deref().map(|d| v::parse_date(d).ok_or_else(|| AppError::field(f, "invalid_date"))).transpose()
    };
    let (from, to) = (parse(&q.from, "from")?, parse(&q.to, "to")?);
    let locked_until = filings::locked_until(&st.db, ctx.id).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    let all = load_range_all(&st, &ctx, from, to).await?;
    let locked = |e: &StoredExpense| locked_until.is_some_and(|l| v::parse_date(&e.data.date).is_some_and(|d| d <= l));
    Ok(Json(all.iter().map(|e| out(e, locked(e), frozen)).collect()))
}

pub async fn load_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<StoredExpense> {
    let r = sqlx::query(
        "SELECT id, data, attachment_type, approval, ever_booked, submitted_by, approval_enc, imported_cutover, created_at, updated_at FROM expenses WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL"
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let e = load_one(&st, &ctx, id).await?;
    let locked = filings::is_locked(&st.db, ctx.id, v::parse_date(&e.data.date)).await?;
    Ok(Json(out(&e, locked, filings::adjusting_only(&st.db, ctx.id).await?)))
}

/// Stores a validated expense, optionally with its source file (receipt photo or PDF) as attachment;
/// `409 duplicate` for a supplier document already recorded unless `allow_duplicate`.
pub async fn insert(
    st: &AppState,
    ctx: &CompanyCtx,
    data: ExpenseData,
    date: Date,
    file: Option<(&[u8], &str)>,
    allow_duplicate: bool,
) -> AppResult<StoredExpense> {
    let (e, tx) = insert_tx(st, ctx, data, date, file, allow_duplicate).await?;
    tx.commit().await?;
    inserted(st, ctx, &e).await;
    Ok(e)
}

/// `insert` with its transaction left open, so a conversion commits the expense together with marking
/// its source; call `inserted` once committed.
pub async fn insert_tx(
    st: &AppState,
    ctx: &CompanyCtx,
    mut data: ExpenseData,
    date: Date,
    file: Option<(&[u8], &str)>,
    allow_duplicate: bool,
) -> AppResult<(StoredExpense, sqlx::Transaction<'static, sqlx::Postgres>)> {
    ensure_open(st, ctx, &data, None).await?;
    (data.corrects, data.corrects_version) = (None, None); // only `reverse` enters a corrected copy
    let approval = purchasing::approval_needed(st, ctx, &data).await?.then(|| "pending".to_string());
    let mut tx = ctx.begin(&st.db).await?;
    if !allow_duplicate {
        ensure_not_recorded(&mut tx, ctx, &data, None).await?;
    }
    let e = insert_row(&mut tx, ctx, data, date, file, approval, Some(ctx.auth.user_id)).await?;
    Ok((e, tx))
}

/// The row itself, inside the caller's transaction (an approved expense claim books its receipts so).
pub(crate) async fn insert_row(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    mut data: ExpenseData,
    date: Date,
    file: Option<(&[u8], &str)>,
    approval: Option<String>,
    submitted_by: Option<Uuid>,
) -> AppResult<StoredExpense> {
    data.reversal = None; // a new purchase is in the books until `reverse` takes it out
    crate::suppliers::link_new(&mut *conn, ctx, &mut data).await?;
    let id = Uuid::now_v7();
    let r = sqlx::query(
        "INSERT INTO expenses (id, company_id, date, data, attachment_enc, attachment_type, approval, submitted_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(date)
    .bind(seal_doc(&ctx.dek, "expenses", id, &data))
    .bind(file.map(|(b, _)| crypto::encrypt(&ctx.dek, format!("expenses-file:{id}").as_bytes(), b)))
    .bind(file.map(|(_, m)| m.to_string()))
    .bind(&approval)
    .bind(submitted_by)
    .fetch_one(conn)
    .await?;
    Ok(StoredExpense {
        id,
        data,
        attachment_type: file.map(|(_, m)| m.to_string()),
        ever_booked: approval.is_none(),
        approval,
        submitted_by,
        decision: None,
        imported: None,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

/// Audit entry, webhook and approvers' notice for a committed new expense.
pub async fn inserted(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) {
    ctx.audit(&st.db, "expense.created", json!({ "expense_id": e.id, "approval": e.approval })).await;
    let event = json!({ "object": "expense", "id": e.id, "status": e.approval.as_deref().unwrap_or("recorded") });
    crate::webhooks::emit(st, ctx.id, "expense.created", event).await;
    if e.approval.is_some() {
        purchasing::notify_submitted(st, ctx, e).await;
    }
}

pub fn to_json(e: &StoredExpense) -> Value {
    out(e, false, false)
}

/// `to_json` with the company's "corrections by adjusting entries only" setting, for a purchase that may be posted.
pub async fn to_json_for(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<Value> {
    Ok(out(e, false, filings::adjusting_only(&st.db, ctx.id).await?))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(body): Input<ExpenseIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut data = body.data;
    data.normalize();
    data.paid_account = None;
    data.fx_source = crate::fx::vat_rate(&st, &ctx, &data.currency, &data.date, &mut data.exchange_rate).await?;
    let date = data.validate()?;
    crate::custom_fields::check(&st, &ctx, "expense", None, &mut data.custom_fields).await?;
    let e = insert(&st, &ctx, data, date, None, body.allow_duplicate).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    Ok((StatusCode::CREATED, Json(out(&e, false, frozen))).into_response())
}

pub async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(body): Input<ExpenseIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut data = body.data;
    data.normalize();
    data.fx_source = crate::fx::vat_rate(&st, &ctx, &data.currency, &data.date, &mut data.exchange_rate).await?;
    let date = data.validate()?;
    let fields_changed = crate::custom_fields::check(&st, &ctx, "expense", Some(id), &mut data.custom_fields).await?;
    let mut e = load_one(&st, &ctx, id).await?;
    if e.data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    (data.reversal, data.corrects, data.corrects_version) = (None, e.data.corrects, e.data.corrects_version.clone());
    // Without the client's version, at least nothing written since this request read the expense is lost.
    // Checked by the UPDATE itself, so a locked period is reported as such first.
    let version = v::version(&body.updated_at)?.unwrap_or(e.updated_at);
    let claimed = crate::claims::ensure_owed_kept(&st, &ctx, id, &e.data, Some(&mut data)).await?;
    // A bill brought over at a cut-over can only be paid after it (the opening journal holds the rest).
    if let Some(c) = e.imported
        && data.paid_at.as_deref().and_then(v::parse_date).is_some_and(|p| p <= c)
    {
        return Err(AppError::field("paid_at", "before_cutover"));
    }
    // The bank account a reconciliation paid it from stays while the payment does.
    data.paid_account = e.data.paid_account.clone().filter(|_| data.paid_at == e.data.paid_at);
    // Its supplier profile stays with its supplier; another supplier is linked as a new bill's would be.
    let same_supplier =
        data.supplier_trn == e.data.supplier_trn && v::fold(&data.supplier_name) == v::fold(&e.data.supplier_name);
    data.supplier_id = e.data.supplier_id.filter(|_| same_supplier);
    if !same_supplier {
        crate::suppliers::link_to(&crate::suppliers::load_all(&st, &ctx).await?, &mut data)?;
    }
    // A posted purchase is then corrected by reversing it (FTA checklist 2.23); the rest of it stays editable.
    let frozen = e.approval.is_none() && filings::adjusting_only(&st.db, ctx.id).await?;
    if frozen && data.posted() != e.data.posted() {
        return Err(filings::adjusting_entries_only("purchase"));
    }
    // Neither the old nor the new version may post into a filed period.
    ensure_open(&st, &ctx, &e.data, e.imported).await?;
    ensure_open(&st, &ctx, &data, e.imported).await?;
    // An asset an invoice sold stays an asset while that sale stands.
    if e.data.capitalize && !data.capitalize {
        crate::ledger::ensure_not_sold_id(&st, &ctx, id).await?;
    }
    // A change that would need approval sends the expense (back) to the approvers; a rejected one is resubmitted.
    // Not one booked from an approved claim: out of the books, 2210 would no longer clear.
    // Nor one kept as posted: what approvers decide on did not change.
    let resubmit = !claimed && !frozen && purchasing::approval_needed(&st, &ctx, &data).await?;
    let approval = if resubmit { Some("pending".to_string()) } else { e.approval.clone() };
    let mut tx = ctx.begin(&st.db).await?;
    // Also a kept link: a bill reopened (unpaid again) must not keep, or race the delete of, a profile.
    crate::suppliers::hold(&mut tx, &ctx, std::slice::from_mut(&mut data)).await?;
    if !body.allow_duplicate && document_of(&data) != document_of(&e.data) {
        ensure_not_recorded(&mut tx, &ctx, &data, Some(id)).await?;
    }
    // Landed costs moved part of its cost into stock: it keeps at least that cost once approved.
    let next = StoredExpense { data: data.clone(), approval: None, ..e.clone() };
    crate::assembly::ensure_cost_kept(&st, &ctx, &mut tx, &next).await?;
    crate::revisions::track(&mut tx, &ctx, "expenses", id, &data).await?;
    let updated: time::OffsetDateTime = sqlx::query_scalar(
        "UPDATE expenses SET date = $3, data = $4, approval = $5, \
         submitted_by = CASE WHEN $6 THEN $7 ELSE submitted_by END, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $8 AND deleted_at IS NULL RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(date)
    .bind(seal_doc(&ctx.dek, "expenses", id, &data))
    .bind(&approval)
    .bind(resubmit)
    .bind(ctx.auth.user_id)
    .bind(version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(changed)?;
    tx.commit().await?;
    ctx.audit(&st.db, "expense.updated", json!({ "expense_id": id, "approval": approval })).await;
    crate::rules::emit(&st, ctx.id, "expense", id, "updated", &fields_changed, &[]).await;
    let was_pending = e.approval.as_deref() == Some("pending");
    e.data = data;
    e.updated_at = updated;
    e.approval = approval;
    if resubmit {
        e.submitted_by = Some(ctx.auth.user_id);
        if !was_pending {
            purchasing::notify_submitted(&st, &ctx, &e).await;
            crate::rules::emit(&st, ctx.id, "expense", id, "submitted", &[], &[]).await;
        }
    }
    Ok(Json(out(&e, false, frozen)))
}

/// The expense changed after the edit started: saving would undo that change (FTA checklist 2.20).
fn changed() -> AppError {
    AppError::conflict("expense_changed", "This purchase was changed meanwhile; reload it")
}

/// `409 period_locked` unless every date `data` posts on is open: its date and, on either basis, its payment and
/// the months its cost is spread over (`ledger::expense_postings`). `imported`: the cut-over of a bill brought over.
pub(crate) async fn ensure_open(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &ExpenseData,
    imported: Option<Date>,
) -> AppResult<()> {
    filings::ensure_unlocked_all(&st.db, ctx.id, posting_dates(data, imported)).await
}

/// All dates a purchase reaches, shared by manual entry and imports.
pub(crate) fn posting_dates(data: &ExpenseData, imported: Option<Date>) -> Vec<Date> {
    let now = time::OffsetDateTime::now_utc();
    let e = StoredExpense {
        id: Uuid::nil(),
        data: data.clone(),
        attachment_type: None,
        approval: None,
        ever_booked: true,
        submitted_by: None,
        decision: None,
        imported,
        created_at: now,
        updated_at: now,
    };
    let posted = [crate::ledger::Basis::Accrual, crate::ledger::Basis::Cash]
        .into_iter()
        .flat_map(|b| crate::ledger::expense_postings(&e, b))
        .map(|p| p.date);
    posted.chain(v::parse_date(&data.date)).collect()
}

/// An expense's payment fields: when it was paid, how, and from which bank account (its ledger code).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Paid {
    pub at: Option<String>,
    pub method: Option<String>,
    pub account: Option<String>,
}

impl Paid {
    pub fn of(d: &ExpenseData) -> Self {
        Self { at: d.paid_at.clone(), method: d.payment_method.clone(), account: d.paid_account.clone() }
    }
}

/// Records (or with an empty `Paid` clears) when an expense was paid and from which bank account, e.g. when a
/// bank line is matched to an imported bill whose payment only posts once it has a paid date, or to a bill of a
/// supplier payment batch.
/// `undo` (a match undone) reaches a bill in the trash too, or restoring it would bring the payment back.
pub(crate) async fn set_paid(st: &AppState, ctx: &CompanyCtx, id: Uuid, paid: Paid, undo: bool) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    // Read under the row lock: an edit saved meanwhile is kept, and an edit that read the bill before this
    // write fails its version check (`expense_changed`) instead of dropping the paid date.
    let sealed: Vec<u8> = sqlx::query_scalar(
        "SELECT data FROM expenses WHERE id = $1 AND company_id = $2 AND (deleted_at IS NULL OR $3) FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(undo)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut data: ExpenseData = open_doc(&ctx.dek, "expenses", id, &sealed)?;
    (data.paid_at, data.payment_method, data.paid_account) = (paid.at, paid.method, paid.account);
    crate::revisions::track(&mut tx, ctx, "expenses", id, &data).await?;
    sqlx::query(
        "UPDATE expenses SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "expenses", id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Links the expense to supplier profile `supplier` if it is still the version read at `version`; returns whether
/// it did (`suppliers`: the first link of an older bill, or an admin's change).
pub(crate) async fn set_supplier(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    supplier: Option<Uuid>,
    version: time::OffsetDateTime,
) -> AppResult<bool> {
    let mut tx = ctx.begin(&st.db).await?;
    let sealed: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM expenses WHERE id = $1 AND company_id = $2 AND updated_at = $3 AND deleted_at IS NULL \
         FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(version)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(sealed) = sealed else { return Ok(false) };
    let mut data: ExpenseData = open_doc(&ctx.dek, "expenses", id, &sealed)?;
    if data.reversal.is_some() {
        return Ok(false); // a reversed purchase is kept as it is
    }
    data.supplier_id = supplier;
    crate::revisions::track(&mut tx, ctx, "expenses", id, &data).await?;
    sqlx::query(
        "UPDATE expenses SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "expenses", id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let e = load_one(&st, &ctx, id).await?;
    if e.data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    if e.approval.is_none() && filings::adjusting_only(&st.db, ctx.id).await? {
        return Err(filings::adjusting_entries_only("purchase"));
    }
    crate::claims::ensure_owed_kept(&st, &ctx, id, &e.data, None).await?;
    ensure_open(&st, &ctx, &e.data, e.imported).await?;
    if e.data.capitalize {
        crate::ledger::ensure_not_sold_id(&st, &ctx, id).await?;
    }
    crate::trash::move_to_trash(&st, &ctx, "expense", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReverseIn {
    /// `updated_at` of the version the reversal started from.
    updated_at: Option<String>,
    /// The corrected purchase, entered with the reversal.
    replacement: Option<ExpenseIn>,
}

/// Reverses a posted purchase (docs/LEDGER.md "Corrections by adjusting entries"): it leaves the returns and reports,
/// and the books keep its entries with their reversal, on the same dates. With a `replacement`, the corrected
/// purchase is entered in the same transaction; each links to the other (`reversal.replaced_by`, `corrects`). A
/// replacement that needs approval waits, and the purchase is reversed when it is approved.
async fn reverse(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(body): Input<ReverseIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let e = load_one(&st, &ctx, id).await?;
    ensure_reversible(&st, &ctx, &e).await?;
    let version = v::version(&body.updated_at)?.unwrap_or(e.updated_at);
    if version != e.updated_at {
        return Err(changed());
    }
    let replacement = match body.replacement {
        Some(r) => Some(corrected(&st, &ctx, &e, r).await?),
        None => None,
    };
    let file = match &replacement {
        Some(_) => attachment(&st, &ctx, id).await?,
        None => None,
    };
    let mut tx = ctx.begin(&st.db).await?;
    if replacement.is_some() {
        // The duplicate check's lock before the row's, in the order an edit takes them: the other order deadlocks.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("expense_documents:{}", ctx.id))
            .execute(&mut *tx)
            .await?;
    }
    // Under the purchase's row lock, which a correction's submission and approval also take (`reverse_tx`), read
    // again: a reversal or an edit committed since the read above is not overtaken by a copy waiting for approval.
    let now: Option<(Vec<u8>, time::OffsetDateTime)> = sqlx::query_as(
        "SELECT data, updated_at FROM expenses WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL \
         AND approval IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    let (sealed, at) = now.ok_or_else(changed)?;
    if open_doc::<ExpenseData>(&ctx.dek, "expenses", id, &sealed)?.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    if at != version {
        return Err(changed());
    }
    ensure_no_pending_correction(&mut tx, &ctx, id).await?;
    let copy = match replacement {
        Some((data, date, approval, allow_duplicate)) => {
            if !allow_duplicate {
                ensure_not_recorded(&mut tx, &ctx, &data, Some(id)).await?;
            }
            let file = file.as_ref().map(|(b, m)| (b.as_slice(), m.as_str()));
            Some(insert_row(&mut tx, &ctx, data, date, file, approval, Some(ctx.auth.user_id)).await?)
        }
        None => None,
    };
    // A copy that waits for approval leaves the purchase in the books until an approver approves it, which reverses
    // the purchase then (`purchasing::decide`): neither is ever out of the books together, and approvals still apply.
    let reversed = match &copy {
        Some(c) if c.approval.is_some() => None,
        _ => Some(reverse_tx(&st, &ctx, &mut tx, &e, version, copy.as_ref().map(|c| c.id)).await?),
    };
    if reversed.is_some() {
        let replaced_by = copy.as_ref().map(|c| c.id);
        ctx.audit_tx(&mut tx, "expense.reversed", json!({ "expense_id": id, "replaced_by": replaced_by })).await?;
    }
    tx.commit().await?;
    if let Some(c) = &copy {
        inserted(&st, &ctx, c).await;
    }
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    let body = json!({ "reversed": out(reversed.as_ref().unwrap_or(&e), false, frozen),
                       "replacement": copy.as_ref().map(|c| out(c, false, frozen)) });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

/// `409 correction_pending` while a corrected copy of purchase `id` waits for approval: another reversal would leave
/// it nothing to reverse, the purchase out of the books and the copy waiting for good. Call with `id` locked.
async fn ensure_no_pending_correction(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let waiting: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id, data FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval = 'pending'",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    for (eid, sealed) in waiting {
        if open_doc::<ExpenseData>(&ctx.dek, "expenses", eid, &sealed)?.corrects == Some(id) {
            return Err(AppError::conflict(
                "correction_pending",
                "A correction of this purchase waits for approval: approve or reject it first",
            ));
        }
    }
    Ok(())
}

/// `409` unless posted purchase `e` can be reversed now; checked again when an approver approves its corrected copy.
pub(crate) async fn ensure_reversible(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<()> {
    if e.data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    if e.approval.is_some() {
        return Err(AppError::conflict("not_posted", "This purchase is not in the books: edit or delete it instead"));
    }
    if e.imported.is_some() {
        return Err(AppError::conflict(
            "opening_balance",
            "This bill was brought over with the opening balances: correct it with a journal",
        ));
    }
    crate::claims::ensure_owed_kept(st, ctx, e.id, &e.data, None).await?;
    // shortcut: the bank line would stay matched to the reversed purchase; moving the match to the copy is left to
    // the user (reset, then match the copy).
    if crate::bank::linked_expenses(st, ctx).await?.contains(&e.id) {
        return Err(AppError::conflict("reconciled", "A bank line is matched to this purchase: reset that line first"));
    }
    // The reversal is dated as the entries it reverses, a capital purchase's register entries included.
    ensure_open(st, ctx, &e.data, None).await?;
    if e.data.capitalize {
        filings::ensure_unlocked_all(&st.db, ctx.id, crate::ledger::register_dates(st, ctx, e).await?).await?;
        crate::ledger::ensure_scheme_kept(st, ctx, e.id, None).await?;
        crate::ledger::ensure_not_sold_id(st, ctx, e.id).await?;
    }
    Ok(())
}

/// Reverses `e`, still the version read at `version`, inside the caller's transaction; `replaced_by` is its
/// corrected copy. Call `ensure_reversible` first.
pub(crate) async fn reverse_tx(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    e: &StoredExpense,
    version: time::OffsetDateTime,
    replaced_by: Option<Uuid>,
) -> AppResult<StoredExpense> {
    // Landed costs took part of its cost into stock: they are cancelled first.
    let out_of_books = StoredExpense { approval: Some("reversed".into()), ..e.clone() };
    crate::assembly::ensure_cost_kept(st, ctx, &mut *tx, &out_of_books).await?;
    let mut reversed = e.clone();
    reversed.data.reversal = Some(crate::ledger::Reversal::now(ctx, replaced_by));
    crate::revisions::track(&mut *tx, ctx, "expenses", e.id, &reversed.data).await?;
    reversed.updated_at = sqlx::query_scalar(
        "UPDATE expenses SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $4 AND deleted_at IS NULL AND approval IS NULL \
         RETURNING updated_at",
    )
    .bind(e.id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "expenses", e.id, &reversed.data))
    .bind(version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(changed)?;
    Ok(reversed)
}

/// The corrected copy of `e` as a new purchase, checked as `create` checks one: `(data, date, approval,
/// allow_duplicate)`. It keeps the bank account that paid `e` while the payment stays, and the supplier profile
/// while the supplier does.
async fn corrected(
    st: &AppState,
    ctx: &CompanyCtx,
    e: &StoredExpense,
    body: ExpenseIn,
) -> AppResult<(ExpenseData, Date, Option<String>, bool)> {
    let mut data = body.data;
    data.normalize();
    data.fx_source = crate::fx::vat_rate(st, ctx, &data.currency, &data.date, &mut data.exchange_rate).await?;
    let date = data.validate()?;
    crate::custom_fields::check(st, ctx, "expense", None, &mut data.custom_fields).await?;
    data.paid_account = e.data.paid_account.clone().filter(|_| data.paid_at == e.data.paid_at);
    let same_supplier =
        data.supplier_trn == e.data.supplier_trn && v::fold(&data.supplier_name) == v::fold(&e.data.supplier_name);
    data.supplier_id = e.data.supplier_id.filter(|_| same_supplier);
    (data.reversal, data.corrects, data.corrects_version) = (None, Some(e.id), Some(rfc3339(e.updated_at)));
    ensure_open(st, ctx, &data, None).await?;
    let approval = purchasing::approval_needed(st, ctx, &data).await?.then(|| "pending".to_string());
    Ok((data, date, approval, body.allow_duplicate))
}

/// The purchase's file and its type, decrypted.
async fn attachment(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Option<(Vec<u8>, String)>> {
    let r = sqlx::query(
        "SELECT attachment_enc, attachment_type FROM expenses WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let (Some(enc), Some(mime)) =
        (r.get::<Option<Vec<u8>>, _>("attachment_enc"), r.get::<Option<String>, _>("attachment_type"))
    else {
        return Ok(None);
    };
    Ok(Some((crypto::decrypt(&ctx.dek, format!("expenses-file:{id}").as_bytes(), &enc)?.to_vec(), mime)))
}

/// Sniffs PNG/JPEG/WebP/PDF from magic bytes; anything else (including SVG) is refused.
pub fn file_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub fn parse_file(data_url: &str) -> AppResult<(Vec<u8>, &'static str)> {
    let bytes = data_url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("file", "invalid"))?;
    if bytes.len() > FILE_MAX {
        return Err(AppError::field("file", "image_too_large"));
    }
    let mime = file_type(&bytes).ok_or_else(|| AppError::field("file", "invalid_image"))?;
    Ok((bytes, mime))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileIn {
    file: Option<String>,
}

/// Replaces (`file`) or removes (`null`) a purchase's source file. The file it had is kept as a version (`expense_files`,
/// FTA RD 3.2.2: no entry edited or deleted without the previous one), its SHA-256 and the new one's go into the
/// purchase's history and the audit trail, and under "corrections by adjusting entries only" a booked purchase can
/// gain a file but never lose one (`409 adjusting_entries_only`).
async fn put_attachment(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<FileIn>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let e = load_one(&st, &ctx, id).await?;
    if let Some(d) = v::parse_date(&e.data.date) {
        filings::ensure_unlocked(&st.db, ctx.id, d).await?;
    }
    let file = req.file.as_deref().map(parse_file).transpose()?;
    if file.is_none() && e.approval.is_none() && filings::adjusting_only(&st.db, ctx.id).await? {
        return Err(AppError::conflict(
            "adjusting_entries_only",
            "Corrections by adjusting entries only is on: a booked purchase keeps its file; add a new version instead",
        ));
    }
    let mut tx = ctx.begin(&st.db).await?;
    // Read under the row lock: a reversal committed since `load_one` is seen here, one after it waits.
    let row = sqlx::query(
        "SELECT data, attachment_enc, attachment_type FROM expenses WHERE id = $1 AND company_id = $2 \
         AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let (sealed, old_enc, old_type): (Vec<u8>, Option<Vec<u8>>, Option<String>) =
        (row.get("data"), row.get("attachment_enc"), row.get("attachment_type"));
    if open_doc::<ExpenseData>(&ctx.dek, "expenses", id, &sealed)?.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    let old = match (old_enc, old_type) {
        (Some(enc), Some(mime)) => {
            Some((crypto::decrypt(&ctx.dek, format!("expenses-file:{id}").as_bytes(), &enc)?, mime))
        }
        _ => None,
    };
    let hash = |b: &[u8]| crypto::hex(&crypto::sha256(b));
    let (old_hash, new_hash) = (old.as_ref().map(|(b, _)| hash(b)), file.as_ref().map(|(b, _)| hash(b)));
    if old_hash == new_hash {
        return Ok(StatusCode::NO_CONTENT); // the same file again: nothing to keep
    }
    if let Some((bytes, mime)) = &old {
        retire_version(&mut tx, &ctx, &e, bytes, mime).await?;
    }
    if let Some((bytes, mime)) = &file {
        add_version(&mut tx, &ctx, id, bytes, mime, None).await?;
    }
    sqlx::query("UPDATE expenses SET attachment_enc = $3, attachment_type = $4, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(file.as_ref().map(|(b, _)| crypto::encrypt(&ctx.dek, format!("expenses-file:{id}").as_bytes(), b)))
        .bind(file.as_ref().map(|(_, m)| *m))
        .execute(&mut *tx)
        .await?;
    let side = |h: &Option<String>, m: Option<&str>| h.as_ref().map(|h| json!({ "sha256": h, "type": m }));
    let before = json!({ "attachment": side(&old_hash, old.as_ref().map(|(_, m)| m.as_str())) });
    let after = json!({ "attachment": side(&new_hash, file.as_ref().map(|(_, m)| *m)) });
    crate::revisions::record(&mut tx, &ctx, "expenses", id, Some(&before), &after).await?;
    let details = json!({ "expense_id": id, "old_sha256": old_hash, "new_sha256": new_hash });
    ctx.audit_tx(&mut tx, "expense.attachment_updated", details).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The next version number of purchase `id`'s files.
async fn next_version(tx: &mut sqlx::PgConnection, id: Uuid) -> AppResult<i32> {
    let max: Option<i32> = sqlx::query_scalar("SELECT max(version) FROM expense_files WHERE expense_id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    Ok(max.unwrap_or(0) + 1)
}

/// Records the file purchase `id` now has as its current version (its bytes stay on the purchase); `pages` when known.
pub(crate) async fn add_version(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    bytes: &[u8],
    mime: &str,
    pages: Option<i32>,
) -> AppResult<()> {
    let version = next_version(tx, id).await?;
    sqlx::query(
        "INSERT INTO expense_files (id, company_id, expense_id, version, sha256, mime, size, pages, added_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(Uuid::now_v7())
    .bind(ctx.id)
    .bind(id)
    .bind(version)
    .bind(crypto::hex(&crypto::sha256(bytes)))
    .bind(mime)
    .bind(bytes.len() as i32)
    .bind(pages)
    .bind(ctx.auth.user_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// Moves purchase `e`'s current file (`bytes`) into its version row, marked replaced or removed by this member now. A
/// file from before versions existed gets its row here, added when the purchase was.
async fn retire_version(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    e: &StoredExpense,
    bytes: &[u8],
    mime: &str,
) -> AppResult<()> {
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM expense_files WHERE expense_id = $1 AND file_enc IS NULL AND removed_at IS NULL",
    )
    .bind(e.id)
    .fetch_optional(&mut *tx)
    .await?;
    let row = match current {
        Some(row) => row,
        None => {
            let (row, version) = (Uuid::now_v7(), next_version(tx, e.id).await?);
            sqlx::query(
                "INSERT INTO expense_files (id, company_id, expense_id, version, sha256, mime, size, added_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(row)
            .bind(ctx.id)
            .bind(e.id)
            .bind(version)
            .bind(crypto::hex(&crypto::sha256(bytes)))
            .bind(mime)
            .bind(bytes.len() as i32)
            .bind(e.created_at)
            .execute(&mut *tx)
            .await?;
            row
        }
    };
    sqlx::query("UPDATE expense_files SET file_enc = $2, removed_by = $3, removed_at = now() WHERE id = $1")
        .bind(row)
        .bind(crypto::encrypt(&ctx.dek, format!("expense-files:{row}").as_bytes(), bytes))
        .bind(ctx.auth.user_id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Every version of a purchase's source file, oldest first: number, SHA-256, type, size, pages, who added it and when,
/// who replaced or removed it and when, and which one is current.
async fn list_versions(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Vec<Value>>> {
    let e = load_one(&st, &ctx, id).await?;
    let rows = sqlx::query(
        "SELECT f.version, f.sha256, f.mime, f.size, f.pages, f.added_at, f.removed_at, \
                f.file_enc IS NULL AND f.removed_at IS NULL AS current, a.name AS added_by, r.name AS removed_by \
         FROM expense_files f LEFT JOIN users a ON a.id = f.added_by LEFT JOIN users r ON r.id = f.removed_by \
         WHERE f.expense_id = $1 AND f.company_id = $2 ORDER BY f.version",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({ "version": r.get::<i32, _>("version"), "sha256": r.get::<String, _>("sha256"),
                    "type": r.get::<String, _>("mime"), "size": r.get::<i32, _>("size"), "pages": r.get::<Option<i32>, _>("pages"),
                    "added_by": r.get::<Option<String>, _>("added_by"), "added_at": rfc3339(r.get("added_at")),
                    "removed_by": r.get::<Option<String>, _>("removed_by"),
                    "removed_at": r.get::<Option<time::OffsetDateTime>, _>("removed_at").map(rfc3339),
                    "current": r.get::<bool, _>("current") })
        })
        .collect();
    // A file from before versions existed has no row until it is first replaced: listed from the purchase itself.
    if !out.iter().any(|v| v["current"] == true) {
        if let Some((bytes, mime)) = attachment(&st, &ctx, id).await? {
            out.push(json!({ "version": out.len() + 1, "sha256": crypto::hex(&crypto::sha256(&bytes)), "type": mime,
                             "size": bytes.len(), "pages": null, "added_by": null, "added_at": rfc3339(e.created_at),
                             "removed_by": null, "removed_at": null, "current": true }));
        }
    }
    Ok(Json(out))
}

/// One version of a purchase's source file, as it was.
async fn get_version(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, version)): Path<(Uuid, Uuid, i32)>,
) -> AppResult<Response> {
    load_one(&st, &ctx, id).await?;
    let row: Option<(Uuid, String, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT id, mime, file_enc FROM expense_files WHERE expense_id = $1 AND company_id = $2 AND version = $3",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(version)
    .fetch_optional(&st.db)
    .await?;
    let (bytes, mime) = match row {
        Some((row, mime, Some(enc))) => {
            (crypto::decrypt(&ctx.dek, format!("expense-files:{row}").as_bytes(), &enc)?.to_vec(), mime)
        }
        // The current version: its bytes are the purchase's file.
        _ => {
            let listed = list_versions(State(st.clone()), ctx.clone(), Path((ctx.id, id))).await?.0;
            if !listed.iter().any(|v| v["version"] == version && v["current"] == true) {
                return Err(AppError::not_found());
            }
            attachment(&st, &ctx, id).await?.ok_or_else(AppError::not_found)?
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
        ],
        bytes,
    )
        .into_response())
}

async fn get_attachment(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let (bytes, mime) = attachment(&st, &ctx, id).await?.ok_or_else(AppError::not_found)?;
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
        ],
        bytes,
    )
        .into_response())
}

/// JSON schema for the AI receipt reader; every field is required (null when not on the document).
fn extract_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["supplier_name", "supplier_trn", "supplier_country", "document_number", "date", "description",
                     "currency", "net_amount", "vat_amount", "total_amount", "treatment", "category", "confidence", "notes"],
        "properties": {
            "supplier_name": nullable("Seller's legal or trade name as printed"),
            "supplier_trn": nullable("Seller's UAE TRN: 15 digits, starts with 1, ends with 03. Null if absent"),
            "supplier_country": nullable("Seller country, ISO 3166 alpha-2"),
            "document_number": nullable("Invoice or receipt number"),
            "date": nullable("Invoice date as YYYY-MM-DD"),
            "description": nullable("Short description of what was bought (max 120 characters)"),
            "currency": nullable("ISO 4217 code"),
            "net_amount": nullable("Total excluding VAT as a plain decimal like 1234.50"),
            "vat_amount": nullable("VAT amount shown on the document as a plain decimal; 0.00 if none"),
            "total_amount": nullable("Total including VAT as a plain decimal"),
            "treatment": { "type": "string", "enum": TREATMENTS },
            "category": { "type": "string", "enum": CATEGORIES },
            "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
            "notes": nullable("Anything the accountant should double-check (unreadable fields, not a tax invoice, etc.)"),
        }
    })
}

const EXTRACT_SYSTEM: &str = "You read purchase invoices and receipts for a UAE business so an accountant can record them for VAT. \
Copy values exactly as printed; never guess a TRN or an amount you cannot read (use null). \
Treatment: 'standard' when a UAE supplier charges 5% VAT on a tax invoice; 'zero', 'exempt' or 'out_of_scope' when no VAT applies; \
'reverse_charge' for services bought from a supplier outside the UAE (or domestic reverse-charge goods such as gold or mobile phones \
sold to a VAT-registered buyer); 'import_goods' for goods cleared through UAE customs. \
Category 'entertainment' covers hospitality for clients or staff (meals, events), whose input VAT is usually blocked. \
Set confidence low if the image is blurry, partial, or not an invoice.";

async fn extract(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<FileIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let (bytes, mime) = parse_file(req.file.as_deref().ok_or_else(|| AppError::field("file", "required"))?)?;
    Ok(Json(suggest(&st, &ctx, bytes, mime).await?))
}

/// Reads a purchase document with the company's AI provider and returns a validated suggestion.
pub async fn suggest(st: &AppState, ctx: &CompanyCtx, bytes: Vec<u8>, mime: &str) -> AppResult<Value> {
    let settings = ai::load(st, ctx).await?;
    let part =
        if mime == "application/pdf" { Part::Pdf(bytes) } else { Part::Image { mime: mime.into(), data: bytes } };
    let prompt = Part::Text("Extract the purchase document fields.".into());
    let raw =
        ai::json_call(st, ctx, &settings, "expense_extract", EXTRACT_SYSTEM, vec![part, prompt], extract_schema())
            .await?;
    Ok(sanitize(&raw))
}

/// Keeps only values that pass our own validators. AI and on-device readers produce suggestions,
/// never trusted input; this is the shared trust boundary for both.
pub fn sanitize(raw: &Value) -> Value {
    let s = |k: &str| raw[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let dec = |k: &str| {
        s(k).and_then(|x| x.replace(',', "").parse::<Decimal>().ok()).filter(|d| *d >= Decimal::ZERO).map(round2)
    };
    let mut suggestion = serde_json::Map::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            suggestion.insert(k.into(), v);
        }
    };
    put("supplier_name", s("supplier_name").map(|x| json!(x.chars().take(200).collect::<String>())));
    put("supplier_trn", s("supplier_trn").map(|x| v::compact_upper(&x)).filter(|x| v::is_trn(x)).map(|x| json!(x)));
    put(
        "supplier_country",
        s("supplier_country").map(|x| x.to_ascii_uppercase()).filter(|x| v::is_country(x)).map(|x| json!(x)),
    );
    put("document_number", s("document_number").map(|x| json!(x.chars().take(100).collect::<String>())));
    put("date", s("date").filter(|x| v::parse_date(x).is_some()).map(|x| json!(x)));
    put("description", s("description").map(|x| json!(x.chars().take(500).collect::<String>())));
    put("currency", s("currency").map(|x| x.to_ascii_uppercase()).filter(|x| v::is_currency(x)).map(|x| json!(x)));
    let (net, vat, total) = (dec("net_amount"), dec("vat_amount"), dec("total_amount"));
    let net = net.or_else(|| total.zip(vat).map(|(t, v)| t - v));
    put("net_amount", net.map(|x| json!(x)));
    put("vat_amount", vat.map(|x| json!(x)));
    put("treatment", s("treatment").filter(|x| TREATMENTS.contains(&x.as_str())).map(|x| json!(x)));
    let category = s("category").filter(|x| CATEGORIES.contains(&x.as_str()));
    if matches!(category.as_deref(), Some("entertainment" | "vehicles")) {
        put("recoverable_percent", Some(json!("0"))); // blocked input tax by default; the accountant can change it
    }
    put("category", category.map(|x| json!(x)));
    let confidence = s("confidence").filter(|c| ["high", "medium", "low"].contains(&c.as_str()));
    json!({
        "suggestion": suggestion,
        "confidence": confidence.unwrap_or_else(|| "low".into()),
        "notes": s("notes").map(|n| n.chars().take(1000).collect::<String>()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn totals_by_treatment() {
        let mut e = ExpenseData { net_amount: d("1000"), vat_amount: d("50"), ..Default::default() };
        assert_eq!(
            e.totals(),
            ExpenseTotals {
                net_aed: d("1000.00"),
                vat_aed: d("50.00"),
                recoverable_vat_aed: d("50.00"),
                residual_vat_aed: d("0.00"),
                total_aed: d("1050.00")
            }
        );
        e.recoverable_percent = d("0");
        assert_eq!(e.totals().recoverable_vat_aed, d("0.00"));
        e.recoverable_percent = d("100");
        e.treatment = "reverse_charge".into();
        e.currency = "USD".into();
        e.exchange_rate = Some(d("3.6725"));
        let t = e.totals();
        assert_eq!((t.net_aed, t.vat_aed, t.total_aed), (d("3672.50"), d("183.63"), d("3672.50")));
    }

    #[test]
    fn attribution_splits_input_tax_after_the_blocked_share() {
        let mut e = ExpenseData {
            net_amount: d("1000"),
            vat_amount: d("50"),
            recoverable_percent: d("60"),
            ..Default::default()
        };
        let split =
            |e: &ExpenseData| (e.totals().recoverable_vat_aed, e.totals().residual_vat_aed, e.claimable_vat_aed());
        assert_eq!(split(&e), (d("30.00"), d("0.00"), d("30.00")));
        e.attribution = "residual".into();
        assert_eq!(split(&e), (d("0.00"), d("30.00"), d("30.00")));
        e.attribution = "exempt".into();
        assert_eq!(split(&e), (d("0.00"), d("0.00"), d("30.00")));
        e.credit_note = true;
        assert_eq!(e.claimable_vat_aed(), d("-30.00"));
    }

    #[test]
    fn imported_goods_by_customs_treatment() {
        let import = |customs: &str, release: bool| ExpenseData {
            treatment: "import_goods".into(),
            customs: customs.into(),
            customs_release: release,
            net_amount: d("1000"),
            vat_amount: if customs == "suspended" { d("0") } else { d("50") },
            ..Default::default()
        };
        let money = |e: &ExpenseData| (e.self_assessed(), e.claims_vat(), e.totals().total_aed);
        assert_eq!(
            money(&import("reverse_charge", false)),
            (true, true, d("1000.00")),
            "VAT owed to the FTA, not paid"
        );
        assert_eq!(money(&import("paid_at_customs", false)), (false, true, d("1050.00")), "VAT paid with the goods");
        assert_eq!(money(&import("suspended", false)), (false, false, d("1000.00")));
        assert_eq!(money(&import("reverse_charge", true)), (true, true, d("0.00")), "a release pays nothing");
        assert_eq!(money(&import("paid_at_customs", true)), (false, true, d("50.00")), "a release pays the VAT only");
        let with_vat = ExpenseData {
            vat_amount: d("50"),
            date: "2026-11-02".into(),
            supplier_name: "Shanghai Co".into(),
            description: "Goods".into(),
            ..import("suspended", false)
        };
        assert!(with_vat.validate().is_err(), "goods under suspension carry no VAT yet");
        let mut other = ExpenseData { customs: "suspended".into(), customs_release: true, ..Default::default() };
        other.normalize();
        assert_eq!((other.customs.as_str(), other.customs_release), ("reverse_charge", false), "only imported goods");
    }

    #[test]
    fn posted_leaves_out_what_does_not_post() {
        let base = ExpenseData {
            date: "2026-11-02".into(),
            supplier_name: "DEWA".into(),
            description: "Electricity".into(),
            net_amount: d("100"),
            vat_amount: d("5"),
            ..Default::default()
        };
        let notes = ExpenseData {
            notes: Some("Meter 42".into()),
            private_percent: d("10"),
            paid_at: Some("2026-11-05".into()),
            net_amount: d("100.00"),
            ..base.clone()
        };
        assert_eq!(base.posted(), notes.posted(), "notes, tags, payment; the same amount written otherwise");
        for changed in [
            ExpenseData { vat_amount: d("6"), ..base.clone() },
            ExpenseData { category: "rent".into(), ..base.clone() },
            ExpenseData { description: "Water".into(), ..base.clone() },
            ExpenseData { supplier_trn: Some("100111222333003".into()), ..base.clone() },
        ] {
            assert_ne!(base.posted(), changed.posted());
        }
    }

    #[test]
    fn validation() {
        let base = ExpenseData {
            date: "2026-11-02".into(),
            supplier_name: "DEWA".into(),
            description: "Electricity".into(),
            net_amount: d("100"),
            vat_amount: d("5"),
            ..Default::default()
        };
        assert!(base.validate().is_ok());
        let exempt = ExpenseData { treatment: "exempt".into(), ..base.clone() };
        assert!(exempt.validate().is_err(), "exempt purchases cannot carry VAT");
        let fx = ExpenseData { currency: "USD".into(), ..base };
        assert!(fx.validate().is_err(), "foreign currency needs a rate");
    }

    #[test]
    fn sniffing() {
        assert_eq!(file_type(b"%PDF-1.7 ..."), Some("application/pdf"));
        assert_eq!(file_type(b"<svg/>"), None);
    }
}
