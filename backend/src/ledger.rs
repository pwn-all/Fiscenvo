//! Double-entry ledger. Postings are derived from the source documents (invoices, payments, credit
//! notes, expenses, fixed assets, stock, bank lines, payroll) plus manual journals, so the books always
//! agree with the documents. Amounts are AED.
//!
//! Accrual basis (default): revenue and costs that cover a service period are recognised by days
//! over that period. Paid or invoiced ahead, they wait in deferred revenue (2400) or prepaid
//! expenses (1400); earned or incurred before the document, they sit in accrued income (1150) or
//! accrued expenses (2500). Capital purchases become fixed assets and are depreciated monthly.
//! Cash basis (Ministerial Decision No. 114 of 2023, revenue measured on the cash basis up to AED 3
//! million): revenue when received, costs when paid, capital purchases included (no depreciation).
//!
//! Contract for other modules: return balanced `Posting`s from `postings()` (see `registry`), using
//! the account codes in `acct` (bank accounts may use their own codes from 1010 up).
use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, Month};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::dimensions::Dims;
use crate::error::{AppError, AppResult};
use crate::expenses::{self, StoredExpense};
use crate::invoices::{self, Stored};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::transfer_pricing::{Gap, Gaps};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, registry};

mod assets;
mod leases;
pub(crate) use leases::hold_lease;
pub mod statements;
pub use assets::Class;
pub use statements::{Statement, default_subtype, subtypes};
/// Standard account codes (UAE SME chart of accounts).
pub mod acct {
    pub const CASH: &str = "1000";
    pub const BANK: &str = "1010";
    pub const RECEIVABLES: &str = "1100";
    pub const ACCRUED_INCOME: &str = "1150";
    /// Money a marketplace collected for the company and has not paid out yet (docs/MARKETPLACES.md).
    pub const MARKETPLACE: &str = "1160";
    /// Retention customers hold back on progress invoices until released (a role, `ROLE_ACCOUNTS`; B151, docs/SALES-ORDERS.md
    /// "Retention"); its company code is frozen on each document (`InvoiceDoc::retention_account`).
    pub const RETENTION_RECEIVABLE: &str = "1105";
    /// Retention we hold back on subcontractors' bills until released (a role; `expenses` payment method `retention`).
    pub const RETENTION_PAYABLE: &str = "2010";
    /// Cheques received and held until they clear, post-dated ones included (a role, `ROLE_ACCOUNTS`; docs/BANK.md
    /// "Cheques"): a cheque's payment on its invoice moves the receivable here, its clearing moves it to the bank.
    pub const PDC_RECEIVABLE: &str = "1120";
    /// Cheques and cash received and not yet deposited in a bank account (a role, `ROLE_ACCOUNTS`; docs/BANK.md
    /// "Recorded receipts").
    pub const UNDEPOSITED_FUNDS: &str = "1170";
    /// Cash a bank holds as margin for a letter of credit or a guarantee: restricted, not available (a role,
    /// `ROLE_ACCOUNTS`; docs/FACILITIES.md).
    pub const MARGIN_DEPOSITS: &str = "1190";
    pub const INVENTORY: &str = "1200";
    pub const GOODS_IN_TRANSIT: &str = "1250";
    pub const VAT_INPUT: &str = "1300";
    /// Input VAT a bill recovered and took back while unpaid (Executive Regulation Art. 54(2), Decree-Law Art. 64(2)):
    /// recovered again when paid (`input_vat_postings`).
    pub const VAT_SUSPENDED: &str = "1310";
    pub const PREPAID: &str = "1400";
    /// Money paid to suppliers ahead of their bills (`expenses` category `supplier_advance`).
    pub const SUPPLIER_ADVANCES: &str = "1450";
    /// Loans and salary advances to employees, recovered through payroll (docs/PAYROLL.md "Loans and advances").
    pub const EMPLOYEE_ADVANCES: &str = "1460";
    pub const FIXED_ASSETS: &str = "1500";
    pub const ACCUMULATED_DEPRECIATION: &str = "1590";
    pub const PAYABLES: &str = "2000";
    /// What a disclosed agent billed and collects for its principals (docs/LEDGER.md "Disclosed agent billing").
    pub const DUE_TO_PRINCIPALS: &str = "2050";
    /// Cheques issued and not yet paid by the bank (a role; docs/BANK.md "Cheques"): a cheque's payment on its bill
    /// moves the payable here, the bank's debit clears it.
    pub const PDC_PAYABLE: &str = "2060";
    pub const VAT_OUTPUT: &str = "2100";
    pub const EXCISE_PAYABLE: &str = "2150";
    pub const SALARIES_PAYABLE: &str = "2200";
    pub const EMPLOYEE_CLAIMS: &str = "2210";
    pub const GRATUITY_PROVISION: &str = "2300";
    /// Pension contributions withheld and owed to the fund (docs/PAYROLL.md "Pensions").
    pub const PENSION_PAYABLE: &str = "2310";
    /// Contributions owed to a savings scheme that replaces gratuity (DIFC DEWS, Cabinet Resolution 96/2023).
    pub const SCHEME_PAYABLE: &str = "2320";
    /// Unused annual leave and contractual air tickets owed to employees (docs/PAYROLL.md "Leave salary and air tickets").
    pub const LEAVE_PROVISION: &str = "2330";
    pub const TICKET_PROVISION: &str = "2340";
    pub const DEFERRED_REVENUE: &str = "2400";
    pub const ACCRUED_EXPENSES: &str = "2500";
    pub const CORPORATE_TAX_PAYABLE: &str = "2600";
    /// Loans and trust receipts owed to banks, and their interest accrued and not paid (roles, `ROLE_ACCOUNTS`;
    /// docs/FACILITIES.md).
    pub const BORROWINGS: &str = "2610";
    pub const ACCRUED_INTEREST: &str = "2620";
    pub const SHARE_CAPITAL: &str = "3000";
    pub const RETAINED_EARNINGS: &str = "3100";
    pub const OWNER_DRAWINGS: &str = "3200";
    pub const SALES: &str = "4000";
    pub const OTHER_INCOME: &str = "4100";
    /// Interest earned; with 7150 what Corporate Tax reads net interest from (`corporate_tax::interest`).
    pub const INTEREST_INCOME: &str = "4150";
    pub const COST_OF_SALES: &str = "5000";
    pub const STOCK_ADJUSTMENTS: &str = "5100";
    pub const EXCISE_TAX: &str = "5150";
    pub const TAX_STAMPS: &str = "5160";
    /// Labour and production overhead added to the cost of assembled goods (IAS 2.12): a credit against the
    /// costs booked where they were incurred, until the goods are sold.
    pub const PRODUCTION_ABSORBED: &str = "5180";
    pub const RENT: &str = "6100";
    pub const UTILITIES: &str = "6200";
    pub const SALARIES: &str = "6300";
    pub const PENSION_EMPLOYER: &str = "6305";
    pub const GRATUITY: &str = "6310";
    /// Goods and services employees use for their own benefit (`expenses` category `employee_benefits`).
    pub const STAFF_BENEFITS: &str = "6320";
    /// The cost of the leave-salary and air-ticket provisions, and of leave and tickets paid outside them.
    pub const LEAVE_SALARY: &str = "6330";
    pub const AIR_TICKETS: &str = "6340";
    pub const TRAVEL: &str = "6400";
    pub const ENTERTAINMENT: &str = "6500";
    pub const VEHICLES: &str = "6600";
    pub const PROFESSIONAL_FEES: &str = "6700";
    pub const SOFTWARE: &str = "6800";
    pub const MARKETING: &str = "6900";
    /// Receivables written off as bad debts (`ledger::write_off_postings`, docs/LEDGER.md "Bad debts").
    pub const BAD_DEBTS: &str = "6950";
    pub const OFFICE: &str = "7000";
    pub const BANK_CHARGES: &str = "7100";
    /// Interest paid on loans and facilities.
    pub const INTEREST_EXPENSE: &str = "7150";
    pub const DEPRECIATION: &str = "7200";
    pub const CAPITAL_PURCHASES: &str = "7250";
    /// Residual input VAT the partial exemption percentage does not recover (`recovery.rs`).
    pub const VAT_NOT_RECOVERED: &str = "7260";
    pub const FX_DIFFERENCES: &str = "7300";
    /// Exchange differences of a revaluation run (IAS 21.23), reversed the next day; realised ones stay on 7300 (a role,
    /// `ROLE_ACCOUNTS`; docs/FX-RATES.md "Revaluation").
    pub const FX_UNREALISED: &str = "7310";
    /// Differences between counted and expected cash when a register session closes (docs/POS.md).
    pub const CASH_OVER_SHORT: &str = "7350";
    /// Penalties the FTA charges (a role, `ROLE_ACCOUNTS`): voluntary disclosures book theirs here, and Corporate Tax adds
    /// what is booked here back as fines (CT Law Art. 33(2); `tax_summary`).
    pub const TAX_PENALTIES: &str = "7370";
    pub const OTHER_EXPENSES: &str = "7900";
    pub const CORPORATE_TAX: &str = "8000";
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum AccountType {
    Asset,
    Liability,
    Equity,
    Income,
    Expense,
}

/// The default chart of accounts every company starts with.
pub const DEFAULT_ACCOUNTS: &[(&str, &str, AccountType)] = &[
    (acct::CASH, "Cash", AccountType::Asset),
    (acct::BANK, "Bank", AccountType::Asset),
    (acct::RECEIVABLES, "Accounts receivable", AccountType::Asset),
    (acct::ACCRUED_INCOME, "Accrued income", AccountType::Asset),
    (acct::MARKETPLACE, "Marketplace clearing", AccountType::Asset),
    (acct::INVENTORY, "Inventory", AccountType::Asset),
    (acct::VAT_INPUT, "VAT recoverable (input)", AccountType::Asset),
    (acct::PREPAID, "Prepaid expenses", AccountType::Asset),
    (acct::FIXED_ASSETS, "Property, plant and equipment", AccountType::Asset),
    (acct::ACCUMULATED_DEPRECIATION, "Accumulated depreciation", AccountType::Asset),
    (acct::PAYABLES, "Accounts payable", AccountType::Liability),
    (acct::DUE_TO_PRINCIPALS, "Due to principals (agent billing)", AccountType::Liability),
    (acct::VAT_OUTPUT, "VAT payable (output)", AccountType::Liability),
    (acct::EXCISE_PAYABLE, "Excise tax payable", AccountType::Liability),
    (acct::SALARIES_PAYABLE, "Salaries payable", AccountType::Liability),
    (acct::EMPLOYEE_CLAIMS, "Employee reimbursements payable", AccountType::Liability),
    (acct::GRATUITY_PROVISION, "End-of-service gratuity provision", AccountType::Liability),
    (acct::DEFERRED_REVENUE, "Deferred revenue and customer advances", AccountType::Liability),
    (acct::ACCRUED_EXPENSES, "Accrued expenses", AccountType::Liability),
    (acct::CORPORATE_TAX_PAYABLE, "Corporate Tax payable", AccountType::Liability),
    (acct::SHARE_CAPITAL, "Share capital", AccountType::Equity),
    (acct::RETAINED_EARNINGS, "Retained earnings", AccountType::Equity),
    (acct::OWNER_DRAWINGS, "Owner drawings", AccountType::Equity),
    (acct::SALES, "Sales", AccountType::Income),
    (acct::OTHER_INCOME, "Other income", AccountType::Income),
    (acct::COST_OF_SALES, "Cost of sales", AccountType::Expense),
    (acct::STOCK_ADJUSTMENTS, "Stock adjustments", AccountType::Expense),
    (acct::EXCISE_TAX, "Excise tax", AccountType::Expense),
    (acct::TAX_STAMPS, "Digital tax stamps", AccountType::Expense),
    (acct::PRODUCTION_ABSORBED, "Production costs absorbed into stock", AccountType::Expense),
    (acct::RENT, "Rent", AccountType::Expense),
    (acct::UTILITIES, "Utilities", AccountType::Expense),
    (acct::SALARIES, "Salaries and wages", AccountType::Expense),
    (acct::GRATUITY, "End-of-service gratuity", AccountType::Expense),
    (acct::TRAVEL, "Travel", AccountType::Expense),
    (acct::ENTERTAINMENT, "Entertainment", AccountType::Expense),
    (acct::VEHICLES, "Vehicles", AccountType::Expense),
    (acct::PROFESSIONAL_FEES, "Professional fees", AccountType::Expense),
    (acct::SOFTWARE, "Software and subscriptions", AccountType::Expense),
    (acct::MARKETING, "Marketing", AccountType::Expense),
    (acct::OFFICE, "Office and supplies", AccountType::Expense),
    (acct::BANK_CHARGES, "Bank charges", AccountType::Expense),
    (acct::DEPRECIATION, "Depreciation", AccountType::Expense),
    (acct::CAPITAL_PURCHASES, "Capital purchases expensed (cash basis)", AccountType::Expense),
    (acct::VAT_NOT_RECOVERED, "Input VAT not recovered (partial exemption)", AccountType::Expense),
    (acct::FX_DIFFERENCES, "Exchange differences", AccountType::Expense),
    (acct::CASH_OVER_SHORT, "Cash over and short", AccountType::Expense),
    (acct::OTHER_EXPENSES, "Other expenses", AccountType::Expense),
    (acct::CORPORATE_TAX, "Corporate Tax", AccountType::Expense),
];

/// Accounts reserved for a role, `(reserved code, name, type)`: default accounts whose code an account of a company's
/// own may hold already (made before the code was reserved). That account keeps its code and meaning; the role then
/// sits at the next free code (`role_code`), so postings meant for it never land on the unrelated account. Postings
/// and checks reach a role through `role_code`, never through the literal code. A new default account is one more row
/// here (not in `DEFAULT_ACCOUNTS`), its code at least ten from every other row's (`role_codes_stay_apart`): the ten
/// codes a role may take are its own, so adding a row never moves another role's account.
pub const ROLE_ACCOUNTS: &[(&str, &str, AccountType)] = &[
    ("1520", "Right-of-use assets", AccountType::Asset),
    ("1592", "Accumulated depreciation of right-of-use assets", AccountType::Asset),
    ("2630", "Current lease liabilities", AccountType::Liability),
    ("2640", "Non-current lease liabilities", AccountType::Liability),
    ("7160", "Lease interest", AccountType::Expense),
    ("7210", "Right-of-use depreciation", AccountType::Expense),
    (acct::RETENTION_RECEIVABLE, "Retention receivable", AccountType::Asset),
    (acct::RETENTION_PAYABLE, "Retention payable", AccountType::Liability),
    (acct::PDC_RECEIVABLE, "PDC receivable (cheques in hand)", AccountType::Asset),
    (acct::UNDEPOSITED_FUNDS, "Undeposited funds", AccountType::Asset),
    (acct::MARGIN_DEPOSITS, "Margin deposits (restricted cash)", AccountType::Asset),
    (acct::GOODS_IN_TRANSIT, "Goods in transit", AccountType::Asset),
    (acct::VAT_SUSPENDED, "Input VAT suspended", AccountType::Asset),
    (acct::SUPPLIER_ADVANCES, "Advances to suppliers", AccountType::Asset),
    (acct::EMPLOYEE_ADVANCES, "Employee advances and loans", AccountType::Asset),
    (acct::PDC_PAYABLE, "PDC payable (cheques issued)", AccountType::Liability),
    (acct::PENSION_PAYABLE, "Pension contributions payable", AccountType::Liability),
    (acct::SCHEME_PAYABLE, "End-of-service scheme contributions payable", AccountType::Liability),
    (acct::LEAVE_PROVISION, "Leave salary provision", AccountType::Liability),
    (acct::TICKET_PROVISION, "Air ticket provision", AccountType::Liability),
    (acct::BORROWINGS, "Bank borrowings", AccountType::Liability),
    (acct::ACCRUED_INTEREST, "Accrued interest payable", AccountType::Liability),
    (acct::INTEREST_INCOME, "Interest income", AccountType::Income),
    (acct::PENSION_EMPLOYER, "Employer pension contributions", AccountType::Expense),
    (acct::STAFF_BENEFITS, "Staff benefits", AccountType::Expense),
    (acct::LEAVE_SALARY, "Leave salary", AccountType::Expense),
    (acct::AIR_TICKETS, "Air tickets", AccountType::Expense),
    (acct::BAD_DEBTS, "Bad debts", AccountType::Expense),
    (acct::INTEREST_EXPENSE, "Interest expense", AccountType::Expense),
    (acct::FX_UNREALISED, "Unrealised exchange differences", AccountType::Expense),
    (acct::TAX_PENALTIES, "Tax penalties", AccountType::Expense),
];

/// The company's code of the role account reserved at `code` (`ROLE_ACCOUNTS`): `code` itself unless an account of
/// its own (`custom`) holds it, else the first of the nine codes after it, of the same first digit (type), that is no
/// default, role, bank-range (`bank::bank_code_ok`) or own account's code. Own accounts are only ever added, never on
/// a code the chart shows, so a company's answer never changes. `None` when all ten are taken, or for a code that is no
/// role's: every write that books to the role refuses then (`role_code_for`), so a posting builder falling back to
/// `code` books nothing there.
pub fn role_code(custom: &[CustomAccount], code: &str) -> Option<String> {
    ROLE_ACCOUNTS.iter().find(|r| r.0 == code)?;
    let first: u32 = code.parse().ok()?;
    let reserved = |c: &str| {
        DEFAULT_ACCOUNTS.iter().any(|d| d.0 == c)
            || ROLE_ACCOUNTS.iter().any(|r| r.0 == c)
            || crate::bank::bank_code_ok(c)
    };
    std::iter::once(code.to_string())
        .chain((first + 1..first + 10).map(|n| n.to_string()).filter(|c| c[..1] == code[..1] && !reserved(c)))
        .find(|c| !custom.iter().any(|a| a.code == *c))
}

/// `role_code` for a write that books to the role: `409 no_free_code` when the company's own accounts hold all ten.
pub(crate) fn role_code_for(custom: &[CustomAccount], code: &str) -> AppResult<String> {
    role_code(custom, code).ok_or_else(|| {
        let msg =
            format!("Accounts of your own hold {code} and the nine codes after it: none is free for this account");
        AppError::conflict("no_free_code", msg)
    })
}

/// Ledger account for an expense category (`expenses::CATEGORIES`).
pub fn expense_account(category: &str) -> &'static str {
    match category {
        "cost_of_sales" => acct::COST_OF_SALES,
        "tax_stamps" => acct::TAX_STAMPS,
        "rent" => acct::RENT,
        "utilities" => acct::UTILITIES,
        "salaries" => acct::SALARIES,
        "travel" => acct::TRAVEL,
        "entertainment" => acct::ENTERTAINMENT,
        "vehicles" => acct::VEHICLES,
        "professional_fees" => acct::PROFESSIONAL_FEES,
        "software" => acct::SOFTWARE,
        "marketing" => acct::MARKETING,
        "office" => acct::OFFICE,
        "bank_charges" => acct::BANK_CHARGES,
        "employee_benefits" => acct::STAFF_BENEFITS,
        "supplier_advance" => acct::SUPPLIER_ADVANCES,
        _ => acct::OTHER_EXPENSES,
    }
}

/// Dates in API output are `YYYY-MM-DD` (the `time` default would be `[year, ordinal]`).
fn ymd<S: serde::Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(d)
}

fn ymd_opt<S: serde::Serializer>(d: &Option<Date>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => s.collect_str(d),
        None => s.serialize_none(),
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PostLine {
    /// Statement line of this deposit or cheque clearing. A manual clearing has a nil id.
    /// Keep the posting's source document intact for reports and exports.
    #[serde(skip)]
    pub(crate) bank_line: Option<Uuid>,
    /// Native leg behind a realised transfer spread, behind goods received before their bill (what they are owed for in
    /// their order's currency) or behind the exchange difference on them.
    /// The posting itself is entirely in AED.
    #[serde(skip)]
    pub(crate) transfer: Option<Fcy>,
    pub account: String,
    pub debit: Decimal,
    pub credit: Decimal,
    /// The amount in the document's currency when that is not AED (FTA Audit File guide, Appendix 1: the general
    /// ledger in the transaction's currency and in AED), on the receivable, payable and payment lines; the general ledger
    /// report shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fcy: Option<Fcy>,
    /// The tracking dimension values of an income or expense line (B115, `dimensions`): the reports filter or split by
    /// them; balances never depend on them.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: Dims,
    #[serde(skip)]
    deductibility: Option<String>,
    /// The bill that takes back this cost of an advance (`advance_applied`).
    #[serde(skip)]
    taken_by: Option<Uuid>,
}

/// An amount in another currency than AED, unsigned like the line's debit or credit.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Fcy {
    pub currency: String,
    pub amount: Decimal,
}

impl PostLine {
    pub fn debit(account: &str, amount: Decimal) -> Self {
        Self {
            bank_line: None,
            transfer: None,
            account: account.into(),
            debit: amount,
            credit: Decimal::ZERO,
            fcy: None,
            dims: Dims::new(),
            deductibility: None,
            taken_by: None,
        }
    }
    pub fn credit(account: &str, amount: Decimal) -> Self {
        Self {
            bank_line: None,
            transfer: None,
            account: account.into(),
            debit: Decimal::ZERO,
            credit: amount,
            fcy: None,
            dims: Dims::new(),
            deductibility: None,
            taken_by: None,
        }
    }
    fn cleared_by(mut self, line: Uuid) -> Self {
        self.bank_line = Some(line);
        self
    }
    /// The Corporate Tax tag (`expenses::DEDUCTIBILITY`) of this line.
    pub(crate) fn tagged(mut self, tag: &str) -> Self {
        self.deductibility = Some(tag.into());
        self
    }
    /// The same line in these dimension values.
    pub fn with_dims(mut self, dims: &Dims) -> Self {
        self.dims.clone_from(dims);
        self
    }
    /// The same line with its amount in `currency` (nothing for AED).
    fn fcy(mut self, currency: &str, amount: Decimal) -> Self {
        if currency != "AED" {
            self.fcy = Some(Fcy { currency: currency.into(), amount: amount.abs() });
        }
        self
    }
}

/// One balanced journal entry.
#[derive(Serialize, Clone, Debug)]
pub struct Posting {
    #[serde(serialize_with = "ymd")]
    pub date: Date,
    /// Source kind, e.g. "invoice", "payment", "expense", "stock", "bank", "payroll", "journal".
    pub source: &'static str,
    pub source_id: Option<Uuid>,
    /// Document number or other human reference.
    pub reference: String,
    pub memo: String,
    pub lines: Vec<PostLine>,
}

impl Posting {
    pub fn is_balanced(&self) -> bool {
        let (d, c) = self.lines.iter().fold((Decimal::ZERO, Decimal::ZERO), |(d, c), l| (d + l.debit, c + l.credit));
        d == c
    }

    /// A journal called the opening balances: the opening entry whatever its day, a move's (`migrate`) or a member's.
    pub(crate) fn opening_by_name(&self) -> bool {
        const NAMES: [&str; 5] =
            ["opening balance", "الأرصدة الافتتاحية", "أرصدة افتتاحية", "الرصيد الافتتاحي", "رصيد افتتاحي"];
        let memo = self.memo.trim().to_lowercase();
        self.source == "journal" && NAMES.iter().any(|n| memo.starts_with(n))
    }
}

// ---------------------------------------------------------------------------
// Settings and chart of accounts
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    #[default]
    Accrual,
    Cash,
}

/// The cash basis is only available up to this revenue (Ministerial Decision No. 114 of 2023).
pub const CASH_BASIS_REVENUE_LIMIT: i64 = 3_000_000;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CustomAccount {
    pub code: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: AccountType,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct LedgerSettings {
    // A close within an open VAT period freezes the cost already depreciated.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    closed_capital_vat: BTreeMap<Uuid, Decimal>,
    pub framework: Option<String>,
    pub basis: Basis,
    pub accounts: Vec<CustomAccount>,
    /// Sub-types the company chose (code → sub-type; B114): where it differs from `default_subtype`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub subtypes: BTreeMap<String, String>,
    /// Tracking dimensions (B115, `dimensions`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<crate::dimensions::Dimension>,
    /// The financial years in force when the books were closed to each day, where the tax settings changed them since
    /// (`Years`), in date order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    closed_years: Vec<(Date, crate::filings::CtCalendar)>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Account {
    pub code: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: AccountType,
    pub custom: bool,
    /// The role it is kept for: its reserved code in `ROLE_ACCOUNTS` (where it sits unless the company's own account
    /// holds that code).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<&'static str>,
    /// Where the statements show it (`subtypes`; B114): its default unless the company chose another.
    pub subtype: &'static str,
}

pub async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<LedgerSettings> {
    settings_on(&st.db, ctx).await
}

pub(crate) async fn settings_on(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<LedgerSettings> {
    let row: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM ledger_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(db)
        .await?;
    row.map(|d| open_doc(&ctx.dek, "ledger_settings", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

pub(crate) async fn save_settings(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &LedgerSettings) -> AppResult<()> {
    crate::revisions::track(&mut *db, ctx, "ledger_settings", ctx.id, s).await?;
    sqlx::query(
        "INSERT INTO ledger_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "ledger_settings", ctx.id, s))
    .execute(db)
    .await?;
    Ok(())
}

pub fn chart(s: &LedgerSettings) -> Vec<Account> {
    // A custom account keeps a code the default chart took later (2150, 5150, 5160 came with excise, 7350 with the
    // point of sale; moving them would move postings of closed periods); defaults added since are `ROLE_ACCOUNTS`.
    let mut all: Vec<Account> = DEFAULT_ACCOUNTS
        .iter()
        .filter(|(code, _, _)| !s.accounts.iter().any(|a| a.code == *code))
        .map(|(code, name, kind)| Account::new(code.to_string(), name.to_string(), *kind, false, None))
        .chain(s.accounts.iter().map(|a| Account::new(a.code.clone(), a.name.clone(), a.kind, true, None)))
        .chain(ROLE_ACCOUNTS.iter().filter_map(|(code, name, kind)| {
            Some(Account::new(role_code(&s.accounts, code)?, name.to_string(), *kind, false, Some(code)))
        }))
        .collect();
    all.sort_by(|a, b| a.code.cmp(&b.code));
    statements::chosen(all, s)
}

impl Account {
    pub(crate) fn is_cash(&self) -> bool {
        self.kind == AccountType::Asset && self.subtype == "cash"
    }
    /// An account with its default sub-type.
    pub fn new(code: String, name: String, kind: AccountType, custom: bool, role: Option<&'static str>) -> Self {
        let subtype = default_subtype(&code, role, kind);
        Self { code, name, kind, custom, role, subtype }
    }
}

/// The chart of a company with these accounts of its own (`chart` without the other settings).
pub fn chart_of(custom: &[CustomAccount]) -> Vec<Account> {
    chart(&LedgerSettings { accounts: custom.to_vec(), ..Default::default() })
}

/// Holds the company's chart until the transaction ends: custom accounts and bank-module codes are allocated, and the
/// ledger settings rewritten, one at a time (the codes sit in sealed data, where no unique index can guard them).
pub(crate) async fn lock_chart(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("bank_accounts:{}", ctx.id))
        .execute(tx)
        .await?;
    Ok(())
}

/// The chart with the company's own bank accounts (1011… from the bank module) and credit cards (2020…) in it.
pub(crate) async fn full_chart(st: &AppState, ctx: &CompanyCtx, s: &LedgerSettings) -> AppResult<Vec<Account>> {
    let mut all = chart(s);
    for (code, name) in crate::bank::ledger_codes(st, ctx).await? {
        if !all.iter().any(|a| a.code == code) {
            // A credit card's code (2020–2049) is a liability.
            all.push(Account::new(code.clone(), name, kind_by_code(&code), false, None));
        }
    }
    all.sort_by(|a, b| a.code.cmp(&b.code));
    Ok(statements::chosen(all, s))
}

/// The tracking dimensions of a purchase (B115): a document naming none takes its supplier's (its lines naming none
/// take the document's, `ExpenseData::parts`); every value active, and with `member` (a member enters it) each line
/// of a cost names the dimensions required on purchases (`422 lines.N.dims: required`, or `dims` for one line). `old`: the
/// purchase an edit changes, whose values stay.
pub async fn purchase_dims(
    st: &AppState,
    ctx: &CompanyCtx,
    d: &mut expenses::ExpenseData,
    member: bool,
    old: Option<&expenses::ExpenseData>,
) -> AppResult<()> {
    let all = crate::dimensions::load(st, ctx).await?;
    if all.is_empty() && d.dims.is_empty() && d.lines.iter().all(|l| l.dims.is_empty()) {
        return Ok(());
    }
    if d.dims.is_empty() && !all.is_empty() {
        let suppliers = crate::suppliers::load_all(st, ctx).await?;
        let p = match d.supplier_id {
            Some(id) => suppliers.iter().find(|p| p.id == id),
            None => crate::suppliers::payee(&suppliers, d.supplier_trn.as_deref(), &d.supplier_name),
        };
        if let Some(p) = p {
            crate::dimensions::fill(&all, &mut d.dims, &[&p.data.dims]);
        }
    }
    let held = old.iter().flat_map(|o| std::iter::once(&o.dims).chain(o.lines.iter().map(|l| &l.dims)));
    let all = crate::dimensions::keeping(&all, held);
    // An advance is money held, no cost: nothing to require of it.
    let required = (member && d.category != "supplier_advance").then_some("purchases");
    let mut e = Errors::default();
    if d.lines.is_empty() {
        crate::dimensions::check(&all, &d.dims, "dims", required, &mut e);
    } else {
        crate::dimensions::check(&all, &d.dims, "dims", None, &mut e);
        for (i, l) in d.lines.iter().enumerate() {
            let dims = if l.dims.is_empty() { &d.dims } else { &l.dims };
            crate::dimensions::check(&all, dims, &format!("lines.{i}.dims"), required, &mut e);
        }
    }
    e.finish()
}

/// Checks the accounts a purchase names (each an expense account of the chart). A line of a role category without one
/// books to the company's account of that role (`with_role_accounts`), which needs a code (`role_code_for`). `old`: the
/// purchase an edit changes.
pub async fn check_accounts(
    st: &AppState,
    ctx: &CompanyCtx,
    d: &mut expenses::ExpenseData,
    old: Option<&expenses::ExpenseData>,
) -> AppResult<()> {
    purchase_dims(st, ctx, d, false, old).await?;
    if let Some(id) = d.lease_id {
        leases::check_bill(st, ctx, d, id).await?;
    }
    d.asset_class = assets::class(st, ctx, d.class_id.filter(|_| d.capitalize)).await?;
    if !d.capitalize {
        d.class_id = None;
    }
    if d.useful_life_months.is_none() {
        d.useful_life_months = d.asset_class.as_ref().map(|c| c.useful_life_months);
    }
    // An advance is held on the role's account only (a code stored with it, an asset, would fail the check below).
    if d.category == "supplier_advance" {
        d.account = None;
    }
    let mut wanted: Vec<(Option<usize>, Option<String>, &str)> =
        d.lines.iter().enumerate().map(|(i, l)| (Some(i), l.account.clone(), l.category.as_str())).collect();
    if d.lines.is_empty() {
        wanted.push((None, d.account.clone(), d.category.as_str()));
    }
    let role = |category: &str| Some(expense_account(category)).filter(|c| ROLE_ACCOUNTS.iter().any(|r| r.0 == *c));
    if d.due_date.is_none() && wanted.iter().all(|(_, a, c)| a.is_none() && role(c).is_none()) {
        return Ok(());
    }
    let s = settings(st, ctx).await?;
    // A bill unpaid six months after its due date moves input VAT to the company's 1310 (`input_vat_postings`).
    if d.due_date.is_some() {
        role_code_for(&s.accounts, acct::VAT_SUSPENDED)?;
    }
    let chart = full_chart(st, ctx, &s).await?;
    let mut e = Errors::default();
    for (i, account, category) in &wanted {
        let field = i.map_or_else(|| "account".to_string(), |i| format!("lines.{i}.account"));
        match (account, role(category)) {
            (Some(a), _) if !chart.iter().any(|x| x.code == *a && x.kind == AccountType::Expense) => {
                e.add(field, "invalid")
            }
            (None, Some(code)) => {
                role_code_for(&s.accounts, code)?;
            }
            _ => {}
        }
    }
    e.finish()
}

/// A purchase as the books read it: each line of a role category (`expense_account` a `ROLE_ACCOUNTS` code) without an
/// account of its own on the company's code of that role (`role_code`).
pub(crate) fn with_role_accounts(mut e: StoredExpense, custom: &[CustomAccount]) -> StoredExpense {
    let set = |category: &str, account: &mut Option<String>| {
        let code = expense_account(category);
        if account.is_none() && ROLE_ACCOUNTS.iter().any(|r| r.0 == code) {
            *account = role_code(custom, code);
        }
    };
    if e.data.lease_id.is_some() {
        e.data.account = role_code(custom, "2630");
    }
    set(&e.data.category, &mut e.data.account);
    for l in &mut e.data.lines {
        set(&l.category, &mut l.account);
    }
    e
}

/// Account type for a code outside the chart (e.g. a bank module account), by its first digit.
pub(crate) fn kind_by_code(code: &str) -> AccountType {
    match code.as_bytes().first() {
        // The group's balancing line is no cost, or an entry that eliminates one would add tax adjustments of its own.
        _ if code == crate::consolidation::DIFFERENCES => AccountType::Asset,
        Some(b'1') => AccountType::Asset,
        Some(b'2') => AccountType::Liability,
        Some(b'3') => AccountType::Equity,
        Some(b'4') => AccountType::Income,
        _ => AccountType::Expense,
    }
}

pub(crate) struct Chart(pub(crate) HashMap<String, Account>);

impl Chart {
    fn of(all: Vec<Account>) -> Self {
        Self(all.into_iter().map(|a| (a.code.clone(), a)).collect())
    }
    pub(crate) async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        Ok(Self::of(full_chart(st, ctx, &settings(st, ctx).await?).await?))
    }
    pub(crate) fn get(&self, code: &str) -> Account {
        self.0
            .get(code)
            .cloned()
            .unwrap_or_else(|| Account::new(code.into(), code.into(), kind_by_code(code), false, None))
    }
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

fn month_end(d: Date) -> Date {
    Date::from_calendar_date(d.year(), d.month(), d.month().length(d.year())).expect("last day of month")
}

fn same_month(a: Date, b: Date) -> bool {
    (a.year(), a.month()) == (b.year(), b.month())
}

/// `amount` split over `[start, end]` by days, one share per calendar month, dated at the last day
/// of the period inside that month. Rounding goes to the last share so the shares add up exactly.
pub fn spread(amount: Decimal, start: Date, end: Date) -> Vec<(Date, Decimal)> {
    let total = Decimal::from((end - start).whole_days() + 1);
    let (mut out, mut left, mut cursor) = (Vec::new(), amount, start);
    while cursor <= end {
        let seg_end = month_end(cursor).min(end);
        let share = if seg_end == end {
            left
        } else {
            // Never past what is left: rounding up small shares must not leave a negative last one.
            let share = round2(amount * Decimal::from((seg_end - cursor).whole_days() + 1) / total);
            if amount.is_sign_negative() { share.max(left) } else { share.min(left) }
        };
        left -= share;
        out.push((seg_end, share));
        cursor = seg_end + Duration::days(1);
    }
    out
}

/// A company's financial years, from its tax settings (docs/LEDGER.md "Financial years"): the first Tax Period as entered,
/// of 6 to 18 months, a recorded change of the year end, else twelve months to the year-end month
/// (`filings::ct_bounds`). The days of closed books keep the years they were closed with.
#[derive(Clone, Debug)]
pub struct Years {
    calendar: crate::filings::CtCalendar,
    /// `LedgerSettings::closed_years`.
    closed: Vec<(Date, crate::filings::CtCalendar)>,
    /// `Rules::credited`: before it the books read the year-end month without the first Tax Period.
    first_from: Option<Date>,
}

impl Years {
    /// Years of twelve months ending in `month`.
    #[cfg(test)]
    pub fn ending(month: u8) -> Self {
        Self::with(month.into(), None, &[])
    }

    #[cfg(test)]
    pub(crate) fn with(month: i32, first: Option<(Date, Date)>, changes: &[(Date, Date)]) -> Self {
        let changes = changes.iter().map(|&(start, end)| crate::filings::CtTransition { start, end }).collect();
        Self { calendar: (month, first, changes), closed: Vec::new(), first_from: None }
    }

    /// Closed to `until` with years ending in `was`, which end in `month` since.
    #[cfg(test)]
    pub(crate) fn closed_to(until: Date, was: i32, month: i32) -> Self {
        Self { closed: vec![(until, (was, None, Vec::new()))], ..Self::with(month, None, &[]) }
    }

    /// First and last day of the financial year containing `d`. The year before the first Tax Period ends the day before it.
    pub fn of(&self, d: Date) -> (Date, Date) {
        let (month, first, changes) =
            self.closed.iter().find(|(until, _)| d <= *until).map_or(&self.calendar, |(_, kept)| kept);
        let first = first.filter(|_| self.first_from.is_none_or(|from| d >= from));
        let (start, end) = crate::filings::ct_bounds(*month, first, changes, d);
        match first.and_then(|(begins, _)| begins.previous_day()).filter(|before| d <= *before) {
            Some(before) => (start, end.min(before)),
            None => (start, end),
        }
    }

    /// The financial year before the one containing `d`. It ends the day before that one starts, also when its days were
    /// closed as part of a longer year.
    pub fn before(&self, d: Date) -> (Date, Date) {
        let last = self.start(d) - Duration::days(1);
        (self.start(last), last)
    }

    /// The first day after `d` a financial year starts on.
    pub fn next(&self, d: Date) -> Date {
        let mut next = self.of(d).1 + Duration::days(1);
        // Closed days keep a year that a later change of the year end cut short, or made longer.
        while self.start(next - Duration::days(1)) > d {
            next = self.start(next - Duration::days(1));
        }
        while self.start(next) <= d {
            next = self.of(next).1 + Duration::days(1);
        }
        next
    }

    pub fn start(&self, d: Date) -> Date {
        self.of(d).0
    }

    /// Whether `d` starts a financial year, or in one longer than twelve months its last twelve.
    pub fn starts_on(&self, d: Date) -> bool {
        let (start, end) = self.of(d);
        d == start || d == Self::last_twelve(end)
    }

    fn last_twelve(end: Date) -> Date {
        crate::budgets::add_months(end + Duration::days(1), -12)
    }

    /// The days a budget of twelve months may start on around `d`: the financial year before, this one, its last twelve
    /// months when it is longer, and the next one.
    pub fn budget_starts(&self, d: Date) -> Vec<Date> {
        let (start, end) = self.of(d);
        let within = Some(Self::last_twelve(end)).filter(|x| *x > start);
        [Some(self.before(d).0), Some(start), within, Some(end + Duration::days(1))].into_iter().flatten().collect()
    }
}

pub async fn years(st: &AppState, ctx: &CompanyCtx) -> AppResult<Years> {
    let row = sqlx::query(
        "SELECT ct_year_end_month, ct_first_period_start, ct_first_period_end, ct_transitions FROM companies \
         WHERE id = $1",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    Ok(Years {
        calendar: crate::filings::ct_calendar(&row)?,
        closed: settings(st, ctx).await?.closed_years,
        first_from: rules(st, ctx).await?.credited,
    })
}

/// Before the tax settings change the financial years (`old`): the days closed already keep them (`Years`).
pub(crate) async fn keep_closed_years(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    old: crate::filings::CtCalendar,
) -> AppResult<()> {
    let Some(until) = crate::filings::books_closed_until(&mut *tx, ctx.id).await? else { return Ok(()) };
    // Not over an account `add_account` saves meanwhile: the settings hold both.
    lock_chart(tx, ctx).await?;
    let mut s = settings(st, ctx).await?;
    if s.closed_years.last().is_none_or(|(kept, _)| *kept < until) {
        s.closed_years.push((until, old));
        save_settings(tx, ctx, &s).await?;
    }
    Ok(())
}

/// First day of the financial year containing `d`, for a year ending in `end_month` (`Years` is a company's own).
pub fn year_start(d: Date, end_month: u8) -> Date {
    let start_month = end_month % 12 + 1;
    let year = if u8::from(d.month()) >= start_month { d.year() } else { d.year() - 1 };
    Date::from_calendar_date(year, Month::try_from(start_month).expect("1..=12"), 1).expect("valid date")
}

// ---------------------------------------------------------------------------
// Derived postings (pure)
// ---------------------------------------------------------------------------

fn entry(date: Date, source: &'static str, id: Uuid, reference: &str, memo: &str, lines: Vec<PostLine>) -> Posting {
    let lines = lines.into_iter().filter(|l| !l.debit.is_zero() || !l.credit.is_zero()).collect();
    Posting { date, source, source_id: Some(id), reference: reference.into(), memo: memo.into(), lines }
}

pub(crate) fn flipped(mut p: Posting) -> Posting {
    for l in &mut p.lines {
        std::mem::swap(&mut l.debit, &mut l.credit);
    }
    p
}

/// A posted record reversed by an adjusting entry (docs/LEDGER.md "Corrections by adjusting entries"): it leaves
/// the register, the returns and the reports, and the books keep its entries with their reversal.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Reversal {
    /// When, RFC 3339.
    pub at: String,
    pub by: Uuid,
    /// The corrected copy entered with the reversal.
    pub replaced_by: Option<Uuid>,
}

impl Reversal {
    pub fn now(ctx: &CompanyCtx, replaced_by: Option<Uuid>) -> Self {
        Self { at: crate::rfc3339(time::OffsetDateTime::now_utc()), by: ctx.auth.user_id, replaced_by }
    }

    /// The day it was reversed, in the UAE.
    fn on(&self) -> Option<Date> {
        let at = time::OffsetDateTime::parse(&self.at, &time::format_description::well_known::Rfc3339).ok()?;
        Some(at.to_offset(time::macros::offset!(+4)).date())
    }
}

/// `409 already_reversed`.
pub fn already_reversed(what: &str) -> AppError {
    AppError::conflict("already_reversed", format!("This {what} is reversed: it is kept as it is"))
}

/// A reversed record's entries followed by their reversal, dated as they were: a purchase stays in the VAT period of
/// its tax invoice (an adjustment dated today would move it into another).
pub(crate) fn with_reversal(posted: Vec<Posting>) -> Vec<Posting> {
    let reversal: Vec<Posting> =
        posted.iter().cloned().map(|p| Posting { memo: format!("Reversal: {}", p.memo), ..flipped(p) }).collect();
    posted.into_iter().chain(reversal).collect()
}

/// The account a payment went to (or left): the one recorded with it (a bank reconciliation's line account, a payment
/// provider's clearing account, or the deposit account a member chose: a bank account, 1000 cash, undeposited funds);
/// else cash for payment means code 10 (or "cash"), 1160 for money a marketplace collected, the bank for every other.
pub(crate) fn payment_account(p: &crate::invoices::Payment) -> &str {
    // 1120 only for a cheque of the register (as `BillPayment::ledger_account` takes 2060): no other payment waits there.
    let held = |c: &str| held_cheque(c) && p.cheque.is_some();
    if let Some(code) = p.account.as_deref().filter(|c| crate::bank::bank_code_ok(c) || in_hand(c) || held(c)) {
        return code;
    }
    match p.method.as_str() {
        "10" => acct::CASH,
        m if m.eq_ignore_ascii_case("cash") => acct::CASH,
        "marketplace" => acct::MARKETPLACE,
        // Loyalty points redeemed at the till (B155): paid out of the points' liability, deferred revenue.
        "loyalty" => acct::DEFERRED_REVENUE,
        _ => acct::BANK,
    }
}

/// When the net revenue of an invoice is earned, if not simply on the day its entry is booked (`booked_on`): over its
/// service period, or on an earlier date of supply, unless that falls in the entry's month anyway.
fn revenue_schedule(s: &Stored, booked: Date, net: Decimal) -> Option<Vec<(Date, Decimal)>> {
    // IFRS 15.88: the change in price belongs to the adjustment period.
    if s.doc.period_is_reference {
        return None;
    }
    let i = &s.doc.input;
    let date = |x: &Option<String>| x.as_deref().and_then(v::parse_date);
    if let (Some(start), Some(end)) = (date(&i.period_start), date(&i.period_end)) {
        return (!(same_month(start, booked) && same_month(end, booked))).then(|| spread(net, start, end));
    }
    let supply = date(&i.supply_date)?;
    (!same_month(supply, booked)).then(|| vec![(supply, net)])
}

/// Money waiting to be deposited in a bank account: 1000 cash, or the undeposited funds account (its role code is one of
/// the ten from 1170, `role_code`; a payment stores the company's, checked when recorded).
pub(crate) fn in_hand(code: &str) -> bool {
    code == acct::CASH || (code.len() == 4 && ("1170".."1180").contains(&code))
}

/// The company's code of cheques received and held (one of the ten from 1120, `role_code`), or of cheques issued and
/// not yet paid (from 2060): a cheque's payment stores the company's, set by the cheque register.
pub(crate) fn held_cheque(code: &str) -> bool {
    code.len() == 4 && ("1120".."1130").contains(&code)
}

pub(crate) fn issued_cheque(code: &str) -> bool {
    code.len() == 4 && ("2060".."2070").contains(&code)
}

/// A payment's entry with each negative amount moved to the other side: a returned cheque (a negative payment of the
/// cheque register) reverses its receipt or its payment on its own day.
fn normal(mut p: Posting) -> Posting {
    for l in &mut p.lines {
        let net = l.debit - l.credit;
        (l.debit, l.credit) = if net.is_sign_negative() { (Decimal::ZERO, -net) } else { (net, Decimal::ZERO) };
    }
    p
}

/// A payment that moved money: `aed` what it settles at the document's rate, `money` what reached or left `account` at
/// its own rate (`Payment::rate`; the difference is a realised exchange difference, IAS 21.28), `amount` in the
/// document's currency, and the bank line that deposited it when it was money in hand.
struct Money<'a> {
    id: Uuid,
    date: Date,
    aed: Decimal,
    money: Decimal,
    account: &'a str,
    amount: Decimal,
    deposit: Option<&'a crate::invoices::Deposit>,
    /// A cheque of the register (B085): its money reaches the bank when the cheque clears (`deposit`).
    cheque: bool,
}

impl Money<'_> {
    /// The exchange difference of a payment received (`receipt`) or paid out, as a debit (a loss) or a credit.
    fn fx_line(&self, receipt: bool) -> PostLine {
        signed(acct::FX_DIFFERENCES, if receipt { self.aed - self.money } else { self.money - self.aed })
    }
}

type Settlement = (Decimal, bool, Option<Uuid>, bool, Option<Decimal>);
type AmountsAed = (Decimal, Decimal);

/// The document value settled and the money moved, in AED. Freeze each exact settlement
/// before a later transaction reopens the debt or overpays it. Reverse a returned cheque at the
/// actual PDC value, reopen the debt at the document rate and book the difference on the return
/// (IAS 21.28). Older returns keep the previous treatment so closed periods stay put.
fn settlement_values(
    payments: impl Iterator<Item = Settlement>,
    fx: Decimal,
    gross: Decimal,
    gross_aed: Decimal,
    settled: bool,
    legacy: usize,
) -> Vec<(Decimal, Decimal)> {
    let mut out: Vec<(Decimal, Decimal)> = Vec::new();
    let (mut paid, mut booked) = (Decimal::ZERO, Decimal::ZERO);
    let mut cheques = std::collections::HashMap::<Uuid, Decimal>::new();
    let mut last = None;
    let settle = |last: Option<(usize, bool, Option<Uuid>)>,
                  delta: Decimal,
                  out: &mut Vec<(Decimal, Decimal)>,
                  cheques: &mut std::collections::HashMap<Uuid, Decimal>| {
        if let Some((i, own_rate, cheque)) = last {
            out[i].0 += delta;
            if !own_rate {
                out[i].1 += delta;
                if let Some(id) = cheque {
                    *cheques.entry(id).or_default() += delta;
                }
            }
        }
    };
    for (amount, takes_rounding, cheque, returned, rate) in payments {
        let current = out.len() >= legacy;
        if (returned || current) && paid == gross {
            settle(last, gross_aed - booked, &mut out, &mut cheques);
            booked = gross_aed;
        }
        let aed = round2(amount * fx);
        let mut money = rate.map_or(aed, |r| round2(amount * r));
        if let Some(id) = cheque {
            if returned {
                money = -cheques.remove(&id).unwrap_or(-money);
            } else {
                *cheques.entry(id).or_default() += money;
            }
        }
        if current || takes_rounding {
            last = Some((out.len(), rate.is_some(), cheque));
        }
        out.push((aed, money));
        paid += amount;
        booked += aed;
    }
    if settled && paid == gross {
        settle(last, gross_aed - booked, &mut out, &mut cheques);
    }
    out
}

/// Assign rounding to the event that actually clears the debt, including an application of
/// credit. Return values in input order so the cheque, rate and payment stay together.
fn dated_settlements<'a>(
    payments: impl Iterator<Item = (&'a str, Settlement)>,
    fx: Decimal,
    gross: Decimal,
    mut gross_aed: Decimal,
    settled: bool,
    cutover: Option<Date>,
    rules_from: Option<Date>,
) -> Vec<AmountsAed> {
    let mut rows: Vec<_> = payments.enumerate().collect();
    // Existing closed days keep both their original entry order and their rounding rule.
    let prior = |day: &str| rules_from.is_some_and(|from| v::parse_date(day).is_none_or(|d| d < from));
    let legacy = rows.iter().filter(|(_, (day, _))| prior(day)).count();
    if legacy < rows.len() {
        rows.sort_by_key(|(_, (day, _))| (!prior(day)).then_some(*day));
        if let Some(cut) = cutover
            && rows.iter().take(legacy).map(|(_, (_, (amount, ..)))| *amount).sum::<Decimal>() != gross
        {
            // The opening journal holds round(open × rate). The synthetic settlement of the
            // rest never entered the books, including any rounding from splitting the total.
            let mut open = gross;
            gross_aed = Decimal::ZERO;
            for (_, (_, (amount, ..))) in rows.iter().filter(|(_, (d, _))| v::parse_date(d).is_some_and(|d| d <= cut)) {
                open -= amount;
                gross_aed += round2(*amount * fx);
            }
            gross_aed += round2(open * fx);
        }
    }
    let values =
        settlement_values(rows.iter().map(|(_, (_, payment))| *payment), fx, gross, gross_aed, settled, legacy);
    let mut out = vec![AmountsAed::default(); rows.len()];
    for ((i, _), value) in rows.into_iter().zip(values) {
        out[i] = value;
    }
    out
}

pub(crate) fn invoice_values(s: &Stored, rules_from: Option<Date>) -> Vec<AmountsAed> {
    let t = s.doc.totals_on(Date::MAX); // the rounding of what is settled never depends on the day it is read
    dated_settlements(
        s.doc
            .payments
            .iter()
            .map(|p| (p.date.as_str(), (p.amount, p.applied_with.is_none(), p.cheque, p.reverse_settlement, p.rate))),
        s.doc.fx(),
        t.tax_inclusive,
        t.tax_inclusive_aed,
        t.due.is_zero(),
        s.imported,
        rules_from,
    )
}

/// Money received on an invoice, or paid back on a credit note, in AED.
fn payments_aed<'a>(s: &'a Stored, values: &[AmountsAed]) -> Vec<Money<'a>> {
    s.doc
        .payments
        .iter()
        .zip(values.iter().copied())
        // Credit applied between an invoice and a credit note moves no money: the credit note's own
        // entry already reduced the receivable (accrual) and neither side reached cash (cash basis).
        .filter(|(p, _)| p.applied_with.is_none())
        .filter_map(|(p, (aed, money))| {
            Some(Money {
                id: p.id,
                date: v::parse_date(&p.date)?,
                aed,
                money,
                account: payment_account(p),
                amount: p.amount,
                deposit: p.deposit.as_ref(),
                cheque: p.cheque.is_some(),
            })
        })
        .collect()
}

/// A supplier credit note applied to a bill at another exchange rate (B063): the bill's payable is settled at its own
/// rate, the credit at the credit note's (`BillPayment::rate` on the bill's entry), and the difference is an exchange
/// difference on the day it is applied. Posted from the bill's side only; an advance applied leaves its own account at
/// its rate as a payment does (`bill_payments_aed`). Credit moves no money: nothing on the cash basis.
fn applied_bill_fx(e: &StoredExpense, values: &[AmountsAed]) -> Vec<Posting> {
    let (fx, d) = (e.data.fx(), &e.data);
    d.paid()
        .iter()
        .zip(values)
        .filter(|(p, _)| p.applied_with.is_some() && p.ledger_account().is_none())
        .filter_map(|(p, (aed, _))| Some((v::parse_date(&p.date)?, *aed - round2(p.amount * p.rate.unwrap_or(fx)))))
        .filter(|(day, diff)| !diff.is_zero() && e.imported.is_none_or(|c| *day > c))
        .map(|(day, diff)| {
            let lines = vec![signed(acct::PAYABLES, diff), signed(acct::FX_DIFFERENCES, -diff)];
            let memo = format!("Exchange difference, credit applied: {}", d.supplier_name);
            entry(day, "expense_payment", e.id, &d.document_number.clone().unwrap_or_default(), &memo, lines)
        })
        .collect()
}

/// Credit applied to an invoice from a credit note at another exchange rate (B063): the invoice's receivable is
/// settled at its own rate, the credit at the credit note's (`Payment::rate` on the invoice's entry), and the
/// difference is an exchange difference on the application's date. The credit note posts only
/// its own rounding remainder, if any. Neither side changes cash.
fn applied_fx(s: &Stored, values: &[AmountsAed]) -> Vec<Posting> {
    let (fx, reference) = (s.doc.fx(), s.number.clone().unwrap_or_default());
    let who = s.doc.customer.as_ref().map(|c| c.data.name.as_str()).unwrap_or_default();
    s.doc
        .payments
        .iter()
        .zip(values)
        .filter(|(p, _)| p.applied_with.is_some())
        .filter_map(|(p, (aed, _))| {
            let diff = if s.kind == "credit_note" {
                round2(p.amount * fx) - aed
            } else {
                *aed - round2(p.amount * p.rate.unwrap_or(fx))
            };
            Some((v::parse_date(&p.date)?, diff))
        })
        .filter(|(d, diff)| !diff.is_zero() && s.imported.is_none_or(|c| *d > c))
        .map(|(d, diff)| {
            let lines = vec![signed(acct::FX_DIFFERENCES, diff), signed(acct::RECEIVABLES, -diff)];
            entry(d, "payment", s.id, &reference, &format!("Exchange difference, credit applied: {who}"), lines)
        })
        .collect()
}

/// Money in hand (cash, cheques in undeposited funds) a bank line deposited (B064): moved to the line's account on its
/// date, on either basis. A cheque of the register clears the same way (B085); on the cash basis its receipt is booked
/// on that day straight to the bank instead (`cash_receipt`).
fn deposits(s: &Stored, basis: Basis, values: &[AmountsAed]) -> Vec<Posting> {
    let (reference, who) =
        (s.number.clone().unwrap_or_default(), s.doc.customer.as_ref().map(|c| c.data.name.as_str()));
    payments_aed(s, values)
        .into_iter()
        .filter(|m| s.kind == "invoice" && !(m.cheque && basis == Basis::Cash && s.imported.is_none()))
        .filter_map(|m| {
            let d = m.deposit?;
            let lines =
                vec![PostLine::debit(&d.account, m.money).cleared_by(d.line), PostLine::credit(m.account, m.money)];
            let memo = format!("Deposited: {}", who.unwrap_or_default());
            Some(entry(v::parse_date(&d.date)?, "deposit", s.id, &reference, &memo, lines))
        })
        .collect()
}

/// Money paid beyond an invoice's total and refunded to the original payment (docs/API.md "Online
/// payments"): it leaves the bank and clears the customer's credit; sales and VAT never had it. The same
/// on either basis; after the cut-over only for an imported invoice.
fn overpayment_money(s: &Stored, after: Option<Date>) -> impl Iterator<Item = Money<'_>> {
    let fx = s.doc.fx();
    s.doc
        .overpayment_refunds()
        .filter_map(move |r| {
            let date = v::parse_date(r.date.as_deref()?)?;
            let aed = round2(r.amount * fx);
            Some(Money {
                id: r.id,
                date,
                aed,
                money: r.rate.map_or(aed, |rate| round2(r.amount * rate)),
                account: r.account.as_deref().filter(|c| crate::bank::bank_code_ok(c)).unwrap_or(acct::BANK),
                amount: r.amount,
                deposit: None,
                cheque: false,
            })
        })
        .filter(move |m| after.is_none_or(|c| m.date > c))
}

fn overpayment_refunds(s: &Stored, after: Option<Date>) -> Vec<Posting> {
    let reference = s.number.clone().unwrap_or_default();
    let who = s.doc.customer.as_ref().map(|c| c.data.name.as_str()).unwrap_or_default();
    let currency = &s.doc.input.currency;
    overpayment_money(s, after)
        .map(|m| {
            let lines = vec![
                PostLine::debit(acct::RECEIVABLES, m.aed).fcy(currency, m.amount),
                PostLine::credit(m.account, m.money).fcy(currency, m.amount),
                m.fx_line(false),
            ];
            // Negative: a refund the provider sent back (`payments::reverse_refund`).
            let memo = if m.amount.is_sign_negative() { "Refund returned" } else { "Overpayment refunded" };
            normal(entry(m.date, "refund", s.id, &reference, &format!("{memo}: {who}"), lines))
        })
        .collect()
}

/// What a deduction line moves in 2400 in AED, signed as its net: the amount set on issue, else its net at its
/// deposit's rate (in AED, the document's).
pub fn advance_aed(l: &crate::invoices::Line, lt: &crate::calc::LineTotals) -> Decimal {
    l.deposit_aed.unwrap_or_else(|| l.deposit_rate.map_or(lt.net_aed, |r| round2(lt.net * r)))
}

/// What a release line takes out of 1105 in AED, signed as its net: the amount set on issue, else its net at the rate the
/// retention came in at (in AED, the document's).
pub(crate) fn released_aed(l: &crate::invoices::Line, lt: &crate::calc::LineTotals) -> Decimal {
    l.retention_aed.unwrap_or_else(|| l.retention_rate.map_or(lt.net_aed, |r| round2(lt.net * r)))
}

/// What write-offs took out of 1105 of an on-release invoice's retention, in AED (`retention_events`).
pub(crate) fn retention_written_off_aed(s: &Stored) -> Decimal {
    let account = acct::RETENTION_RECEIVABLE;
    let lines = retention_events(s, account, "", "").into_iter().flat_map(|p| p.lines);
    lines.filter(|l| l.account == account).map(|l| l.credit - l.debit).sum()
}

pub fn invoice_postings(s: &Stored, basis: Basis) -> Vec<Posting> {
    invoice_postings_since(s, basis, Rules::default(), &HashMap::new())
}

/// `docs`: the invoices and credit notes by id: credit applied to `s` leaves less of it to receive (`Mix`), or settles it
/// against the opening balance (`opening_credit`).
fn invoice_postings_since(s: &Stored, basis: Basis, rules: Rules, docs: &HashMap<Uuid, &Stored>) -> Vec<Posting> {
    if s.doc.deemed {
        return deemed_postings(s);
    }
    let values = invoice_values(s, rules.settled);
    let mut out = document_postings(s, basis, rules, &values, docs);
    if basis == Basis::Accrual || s.imported.is_some() {
        out.extend(applied_fx(s, &values));
    }
    out.extend(overpayment_refunds(s, s.imported));
    out.extend(write_off_postings(s, basis));
    out.extend(deposits(s, basis, &values));
    out
}

/// A receipt as the cash basis counts it: a cheque of the register when it clears, into the account it cleared to (a
/// post-dated cheque is no money before its date: Decree-Law 50/2022 Art. 648, it is not presented before it);
/// never while held or once returned (its return then counts nothing either).
fn cash_receipt(m: Money<'_>) -> Option<Money<'_>> {
    if !m.cheque {
        return Some(m);
    }
    let d = m.deposit.filter(|_| m.amount > Decimal::ZERO)?;
    Some(Money { date: v::parse_date(&d.date)?, account: &d.account, ..m })
}

/// The credit notes applied to `s`, by day, each with what it settles in AED. An opening journal holds what a note brought
/// over from another app credits.
fn notes_applied<'a>(
    s: &Stored,
    values: &[AmountsAed],
    docs: &HashMap<Uuid, &'a Stored>,
) -> Vec<(Date, Decimal, &'a Stored)> {
    let mut out: Vec<(Date, Decimal, &Stored)> = s
        .doc
        .payments
        .iter()
        .zip(values)
        .filter_map(|(p, x)| Some((v::parse_date(&p.date)?, x.0, *docs.get(&p.applied_with?)?)))
        .filter(|(_, _, n)| {
            n.kind == "credit_note" && n.imported.is_none() && !n.doc.totals().tax_inclusive_aed.is_zero()
        })
        .collect();
    out.sort_by_key(|c| c.0);
    out
}

/// Credit applied across the opening balance. Its journal holds the document brought over in 1100, sold and taxed before the
/// cut-over; the one made here is in the cash books only once settled, so what is applied settles it out of 1100: an invoice
/// received, a credit note paid back. Applied before the rule (`Rules::credited`), it posted nothing.
fn opening_credit<'a>(
    s: &'a Stored,
    values: &[AmountsAed],
    docs: &HashMap<Uuid, &Stored>,
    rules: Rules,
) -> Vec<Money<'a>> {
    if s.imported.is_some() {
        return Vec::new();
    }
    let fx = s.doc.fx();
    // The opening balance is at the other document's rate, which an invoice's entry keeps (`applied_fx`).
    let rate = |p: &crate::invoices::Payment| if s.kind == "invoice" { p.rate.unwrap_or(fx) } else { fx };
    (s.doc.payments.iter().zip(values))
        .filter_map(|(p, (aed, _))| {
            let date = v::parse_date(&p.date)?;
            let cut = docs.get(&p.applied_with?)?.imported?;
            (date > cut && rules.credited.is_none_or(|from| date >= from)).then(|| Money {
                id: p.id,
                date,
                aed: *aed,
                money: round2(p.amount * rate(p)),
                account: acct::RECEIVABLES,
                amount: p.amount,
                deposit: None,
                cheque: false,
            })
        })
        .collect()
}

/// Bad debts (docs/LEDGER.md "Bad debts"): a write-off takes the unpaid part out of receivables, its VAT out of 2100
/// (the relief of Decree-Law Art. 64(1)) and the rest into bad debts; a payment received after it brings the
/// recovered part back the same way, so the VAT is due again and the bad debt falls (with the payment's own entry:
/// Dr bank, Cr bad debts and 2100). Accrual basis only: the cash basis booked neither the receivable nor its VAT, and
/// books a late payment like any receipt.
pub fn write_off_postings(s: &Stored, basis: Basis) -> Vec<Posting> {
    if basis == Basis::Cash || s.doc.write_offs.is_empty() {
        return Vec::new();
    }
    let reference = s.number.clone().unwrap_or_default();
    let who = s.doc.customer.as_ref().map(|c| c.data.name.as_str()).unwrap_or_default();
    let posting = |e: &crate::invoices::BadDebt| {
        let lines = vec![
            PostLine::debit(&e.account, e.aed - e.vat),
            PostLine::debit(acct::VAT_OUTPUT, e.vat),
            PostLine::credit(acct::RECEIVABLES, e.aed),
        ];
        match e.written_off {
            true => entry(e.date, "bad_debt", s.id, &reference, &format!("Bad debt written off: {who}"), lines),
            false => Posting {
                source: "bad_debt_recovered",
                memo: format!("Bad debt recovered: {who}"),
                ..flipped(entry(e.date, "bad_debt", s.id, &reference, "", lines))
            },
        }
    };
    s.doc.bad_debts().events.iter().map(posting).collect()
}

/// A deemed supply (Decree-Law Art. 11, valued at cost by Art. 37: goods given away, put to private use or held when
/// the registration is cancelled) owes output VAT but is no sale: the tax is a cost of ours, or the owner's drawings
/// when the company itself is the recipient; no revenue, no receivable (docs/LEDGER.md "Deemed supplies"). The same
/// on either basis, on the day its entry is booked (`booked_on`); a credit note of one takes it back. Billed for a principal (flag 6), the tax is
/// the principal's (Decree-Law Art. 9(1)): nothing of ours, as `booked_aed` and the VAT return have it.
fn deemed_postings(s: &Stored) -> Vec<Posting> {
    let t = s.doc.totals();
    let vat = if s.doc.input.agent() { Decimal::ZERO } else { t.tax_total_aed + t.margin_vat_aed };
    let Some(day) = booked_on(s).filter(|_| !vat.is_zero()) else { return Vec::new() };
    let ours = s.doc.seller.as_ref().and_then(|p| p.tin.as_deref()).filter(|t| !t.is_empty());
    let own_use = ours.is_some() && s.doc.customer.as_ref().and_then(|c| c.data.tin.as_deref()) == ours;
    let cost = if own_use { acct::OWNER_DRAWINGS } else { acct::OTHER_EXPENSES };
    let who = s.doc.customer.as_ref().map(|c| c.data.name.as_str()).unwrap_or_default();
    let credit_note = s.kind == "credit_note";
    let (source, memo) =
        if credit_note { ("credit_note", "Credit note, deemed supply") } else { ("invoice", "Deemed supply") };
    let lines = vec![PostLine::debit(cost, vat), PostLine::credit(acct::VAT_OUTPUT, vat)];
    let p = entry(day, source, s.id, &s.number.clone().unwrap_or_default(), &format!("{memo}: {who}"), lines);
    vec![if credit_note { flipped(p) } else { p }]
}

/// The day an issued document's entry is booked: its date of supply (`filings::tax_date`, the day its VAT return counts
/// it) when issued since that rule (`booked_on_supply`), else its issue date; a credit note's is its issue date.
pub(crate) fn booked_on(s: &Stored) -> Option<Date> {
    let issue = v::parse_date(&s.doc.input.issue_date)?;
    Some(if s.doc.booked_on_supply { crate::filings::tax_date(s).unwrap_or(issue) } else { issue })
}

/// The first day the books hold a sale's income: on the accrual basis, and on either (money received ahead of it).
pub(crate) fn sale_from(s: &Stored) -> Option<(Date, Date)> {
    let booked = booked_on(s)?;
    // An advance is a liability until its supply is invoiced.
    let earned = revenue_schedule(s, booked, Decimal::ONE_HUNDRED).filter(|_| !s.doc.input.deposit);
    let accrual = earned.and_then(|x| x.first().map(|x| x.0)).unwrap_or(booked);
    let cash = invoice_postings(s, Basis::Cash).into_iter().filter(|p| matches!(p.source, "payment" | "refund"));
    Some((accrual, cash.map(|p| p.date).fold(accrual, Date::min)))
}

/// The same of a purchase's cost, or the asset it bought.
pub(crate) fn purchase_from(e: &StoredExpense) -> Option<(Date, Date)> {
    let date = e.data.tax_point()?;
    let accrual = spread_over(&e.data, date).map_or(date, |(a, b)| spread(Decimal::ONE_HUNDRED, a, b)[0].0.min(date));
    let cash = expense_postings(e, Basis::Cash).into_iter().filter(|p| p.source == "expense");
    Some((accrual, cash.map(|p| p.date).fold(accrual, Date::min)))
}

/// The service period a purchase booked on `date` is a cost of month by month.
fn spread_over(d: &crate::expenses::ExpenseData, date: Date) -> Option<(Date, Date)> {
    d.service_period().filter(|(s, en)| !d.capitalize && !(same_month(*s, date) && same_month(*en, date)))
}

/// What a document's receipts are for on the cash basis, in AED: its total, the net in it, the parts of the net that are an
/// asset's price or charges collected for others, and the rest by income account and dimensions.
struct Mix {
    gross: Decimal,
    net: Decimal,
    asset: Decimal,
    held: Decimal,
    /// Weights until credit is taken off, then amounts.
    groups: Vec<(Group, Decimal)>,
    credited: bool,
}

impl Mix {
    fn of(s: &Stored) -> Self {
        let t = s.doc.totals();
        let agent = s.doc.input.agent();
        let vat = if agent { Decimal::ZERO } else { t.tax_total_aed + t.margin_vat_aed };
        let net = t.tax_inclusive_aed - vat;
        Self {
            gross: t.tax_inclusive_aed,
            net,
            asset: s.doc.asset_net_aed(&t),
            held: if agent { Decimal::ZERO } else { t.on_behalf_aed },
            groups: match agent {
                true => vec![((acct::DUE_TO_PRINCIPALS.into(), Dims::new()), net)],
                false => revenue_groups(s, &t),
            },
            credited: false,
        }
    }

    fn revenue(&self) -> Decimal {
        self.net - self.asset - self.held
    }

    /// Without what `aed` of credit note `note` took back: the customer pays for the rest only.
    fn less(&mut self, note: &Stored, aed: Decimal) {
        let c = Mix::of(note);
        let used = |x: Decimal| round2(x * aed / c.gross);
        if !self.credited {
            self.groups = apportion(self.revenue(), &self.groups);
            self.credited = true;
        }
        self.gross -= aed;
        self.net -= used(c.net);
        self.asset -= used(c.asset);
        self.held -= used(c.held);
        for (key, x) in apportion(c.revenue(), &c.groups) {
            match self.groups.iter_mut().find(|(k, _)| *k == key) {
                Some(g) => g.1 -= used(x),
                None => self.groups.push((key, -used(x))),
            }
        }
    }

    /// The part of `x` earned once `received` is: all of it when credit settled the whole document.
    fn share(&self, x: Decimal, received: Decimal) -> Decimal {
        match (self.gross.is_zero(), self.credited) {
            (false, _) => round2(received * x / self.gross),
            (true, credited) => x * Decimal::from(u8::from(credited)),
        }
    }

    /// `revenue` earned so far by account and dimensions.
    fn shared(&self, revenue: Decimal, received: Decimal) -> Vec<(Group, Decimal)> {
        if !self.credited {
            return apportion(revenue, &self.groups);
        }
        // By each group's own amount: groups credited against each other can add up to nothing.
        let mut out: Vec<_> = self.groups.iter().map(|(k, x)| (k.clone(), self.share(*x, received))).collect();
        let largest = (0..out.len()).max_by_key(|&i| self.groups[i].1.abs()).unwrap_or(0);
        let rest = revenue - out.iter().map(|x| x.1).sum::<Decimal>();
        out[largest].1 += rest;
        out
    }
}

fn document_postings(
    s: &Stored,
    basis: Basis,
    rules: Rules,
    values: &[AmountsAed],
    docs: &HashMap<Uuid, &Stored>,
) -> Vec<Posting> {
    if let Some(cutover) = s.imported {
        return imported_invoice_postings(s, cutover, values, rules.credited);
    }
    let Some(booked) = booked_on(s) else { return Vec::new() };
    let t = s.doc.totals();
    // Billed as a disclosed agent, the sale and its VAT are the principal's (Decree-Law Art. 9(1)): what the
    // buyer owes is collected for the principal, never our revenue or VAT; our commission is invoiced separately.
    // A margin-scheme sale owes VAT on its margins, though the document shows none (Executive Regulation Art. 29).
    let agent = s.doc.input.agent();
    let (revenue, vat) = if agent {
        (acct::DUE_TO_PRINCIPALS, Decimal::ZERO)
    } else {
        (acct::SALES, t.tax_total_aed + t.margin_vat_aed)
    };
    let gross = t.tax_inclusive_aed;
    let net = gross - vat;
    // Accrual basis (IFRS 15.106): an advance invoiced before the supply is a contract liability (2400), not
    // revenue; the invoice that deducts it (negative `deposit_id` lines) takes it back out of 2400 and books the
    // supply's full revenue. On the cash basis an advance is revenue when received, so nothing changes there.
    // In another currency the advance leaves 2400 at its deposit's rate (`advance_aed`; the line that clears it,
    // at what is left there): the revenue takes the difference.
    let advance = s.doc.advance_deducted(&t);
    let accrual_revenue = if s.doc.input.deposit && !agent { acct::DEFERRED_REVENUE } else { revenue };
    // Lines selling a fixed asset: other income, which the disposal clears (`asset_postings`), never sales.
    let asset_net = s.doc.asset_net_aed(&t);
    // Charges collected for others (the Tourism Dirham a hotel collects): owed to them in 2050, never revenue
    // (IFRS 15.47; docs/LEDGER.md "Charges collected for others"). An agent's document owes all of it there already.
    let held = if agent { Decimal::ZERO } else { t.on_behalf_aed };
    let reference = s.number.clone().unwrap_or_default();
    let credit_note = s.kind == "credit_note";
    let who = s.doc.customer.as_ref().map(|c| c.data.name.as_str()).unwrap_or_default();
    let memo = format!("{} {who}", if credit_note { "Credit note" } else { "Invoice" });
    let mut out = Vec::new();
    let source = if credit_note { "credit_note" } else { "invoice" };
    let currency = s.doc.input.currency.as_str();
    let r = Retained::of(s, &t);
    match basis {
        Basis::Accrual => {
            let mut doc = vec![
                PostLine::debit(acct::RECEIVABLES, gross - r.upfront).fcy(currency, t.tax_inclusive - r.upfront_fcy),
                PostLine::debit(r.account, r.upfront + r.left_off),
                PostLine::credit(r.account, r.released_at),
                signed(acct::FX_DIFFERENCES, r.released_at - r.released),
                PostLine::debit(acct::DEFERRED_REVENUE, advance),
                PostLine::credit(acct::VAT_OUTPUT, vat),
            ];
            // An asset sold is other income on the date of supply, the day its disposal takes it out of the register
            // (IAS 16.67-71). An entry booked on the issue date (issued before `booked_on_supply`) in another month
            // has it wait in accrued income or deferred revenue.
            let supplied =
                crate::filings::tax_date(s).filter(|d| s.doc.asset_income_on_supply && !same_month(*d, booked));
            match supplied.filter(|_| !asset_net.is_zero()) {
                Some(d) => {
                    let contra = if d < booked { acct::ACCRUED_INCOME } else { acct::DEFERRED_REVENUE };
                    doc.push(PostLine::credit(contra, asset_net));
                    out.push(entry(
                        d,
                        "revenue_recognition",
                        s.id,
                        &reference,
                        &format!("Asset sold: {memo}"),
                        vec![PostLine::debit(contra, asset_net), PostLine::credit(acct::OTHER_INCOME, asset_net)],
                    ));
                }
                None => doc.push(PostLine::credit(acct::OTHER_INCOME, asset_net)),
            }
            doc.push(PostLine::credit(acct::DUE_TO_PRINCIPALS, held));
            let net = net + advance - asset_net - held + r.left_off - r.released;
            // Revenue by each line's income account and dimensions (B115, B116); an agent's or an advance's is a
            // liability, booked whole as before.
            let ours = !agent && !s.doc.input.deposit;
            match revenue_schedule(s, booked, net).filter(|_| ours) {
                None if ours => doc.extend(revenue_lines(apportion(net, &revenue_groups(s, &t)))),
                None => doc.push(PostLine::credit(accrual_revenue, net)),
                Some(schedule) => {
                    // Each account's and dimension's revenue over the same days, one entry a month.
                    let parts = scheduled_sales(s, &t, booked, net);
                    let before: Decimal =
                        parts.iter().flat_map(|(_, p)| p).filter(|(d, _)| *d < booked).map(|x| x.1).sum();
                    doc.push(PostLine::credit(acct::ACCRUED_INCOME, before));
                    doc.push(PostLine::credit(acct::DEFERRED_REVENUE, net - before));
                    for (k, (d, _)) in schedule.into_iter().enumerate() {
                        let contra = if d < booked { acct::ACCRUED_INCOME } else { acct::DEFERRED_REVENUE };
                        let month: Vec<(Group, Decimal)> = parts.iter().map(|(key, p)| (key.clone(), p[k].1)).collect();
                        let mut lines = vec![PostLine::debit(contra, month.iter().map(|x| x.1).sum())];
                        lines.extend(revenue_lines(month));
                        out.push(entry(
                            d,
                            "revenue_recognition",
                            s.id,
                            &reference,
                            &format!("Revenue earned: {memo}"),
                            lines,
                        ));
                    }
                }
            }
            out.insert(0, entry(booked, source, s.id, &reference, &memo, doc));
            out.extend(retention_events(s, r.account, who, &reference));
            if credit_note {
                let mut out: Vec<Posting> = out.into_iter().map(flipped).collect();
                for m in payments_aed(s, values) {
                    out.push(normal(entry(
                        m.date,
                        "refund",
                        s.id,
                        &reference,
                        &format!("Refund paid: {who}"),
                        vec![
                            PostLine::debit(acct::RECEIVABLES, m.aed).fcy(currency, m.amount),
                            PostLine::credit(m.account, m.money).fcy(currency, m.amount),
                            m.fx_line(false),
                        ],
                    )));
                }
                return out;
            }
            for m in payments_aed(s, values) {
                let memo = match (m.amount < Decimal::ZERO, m.cheque) {
                    (true, true) => "Cheque returned",
                    (true, false) => "Payment reversed", // a card chargeback (`bank::match_chargeback`)
                    _ => "Payment received",
                };
                out.push(normal(entry(
                    m.date,
                    "payment",
                    s.id,
                    &reference,
                    &format!("{memo}: {who}"),
                    vec![
                        PostLine::debit(m.account, m.money).fcy(currency, m.amount),
                        PostLine::credit(acct::RECEIVABLES, m.aed).fcy(currency, m.amount),
                        m.fx_line(true),
                    ],
                )));
            }
        }
        Basis::Cash => {
            // A credit note counts when the money goes back to the customer; credit applied to an
            // unpaid invoice never reaches cash or revenue on either side.
            let (kind, memo) = if credit_note { ("refund", "Refund paid") } else { ("payment", "Payment received") };
            // Money beyond what the document still asks for (e.g. two payment links both paid) is no
            // more sales or VAT: it stays a credit on the customer (receivables), as on the accrual basis.
            let opening = opening_credit(s, values, docs, rules);
            let applied: Decimal =
                s.doc.payments.iter().zip(values).filter(|(p, _)| p.applied_with.is_some()).map(|(_, x)| x.0).sum();
            let applied = applied - opening.iter().map(|m| m.aed).sum::<Decimal>();
            let limit = (gross - applied).max(Decimal::ZERO);
            let mut collected = Decimal::ZERO;
            // The earliest receipt is the sale, whatever order the receipts were recorded in (e.g. a Stripe sync).
            let mut receipts: Vec<Money> = payments_aed(s, values).into_iter().filter_map(cash_receipt).collect();
            receipts.extend(opening);
            receipts.sort_by_key(|r| r.date);
            // Sales follow the running total received, so each receipt's part stays within it and the parts add
            // up to the sales of the whole.
            let (mut received, mut booked, mut other_booked) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
            let mut held_booked = Decimal::ZERO;
            let current = |day: Date| rules.credited.is_none_or(|from| day >= from);
            // A credit note applied took its own lines, accounts and VAT off the invoice: what is received pays for the rest.
            let credits = notes_applied(s, values, docs);
            // Applied after receipts, it moves what they booked on its own day.
            let mut events: Vec<(Date, Option<Money>)> = receipts.into_iter().map(|m| (m.date, Some(m))).collect();
            events.extend(credits.iter().filter(|c| current(c.0)).map(|c| (c.0, None)));
            events.sort_by_key(|e| e.0);
            let mut credits = credits.into_iter().peekable();
            // Revenue so far shared by the lines' accounts and dimensions (B115, B116): each receipt books what its
            // running total adds to each share, so the shares end as the accrual basis has them.
            let mut mix = Mix::of(s);
            let (mut revenue_so_far, mut shared) = (Decimal::ZERO, Vec::<Decimal>::new());
            for (day, m) in events {
                while current(day)
                    && let Some((_, aed, note)) = credits.next_if(|c| c.0 <= day)
                {
                    mix.less(note, aed);
                }
                let aed = m.as_ref().map_or(Decimal::ZERO, |m| m.aed);
                // A chargeback consumes the customer's excess first. Only the change in receipts
                // retained against this sale changes its cash revenue (MD 114/2023 Art. 1).
                collected += aed;
                let earned = if rules.settled.is_some_and(|from| day < from) {
                    aed.min(limit - received)
                } else {
                    collected.clamp(Decimal::ZERO, limit) - received
                };
                received += earned;
                let sales = mix.share(mix.net, received) - booked;
                booked += sales;
                // An asset's sale counts as other income when received, as a disposal recorded in the register did.
                let other = mix.share(mix.asset, received) - other_booked;
                other_booked += other;
                // What it collected for others, in the same share.
                let owed = mix.share(mix.held, received) - held_booked;
                held_booked += owed;
                revenue_so_far += sales - other - owed;
                let now = mix.shared(revenue_so_far, received);
                shared.resize(now.len(), Decimal::ZERO);
                let parts =
                    now.into_iter().zip(&mut shared).map(|((key, x), done)| (key, x - std::mem::replace(done, x)));
                let mut lines = revenue_lines(parts.collect());
                lines.extend([
                    PostLine::credit(acct::OTHER_INCOME, other),
                    PostLine::credit(acct::DUE_TO_PRINCIPALS, owed),
                    PostLine::credit(acct::VAT_OUTPUT, earned - sales),
                    PostLine::credit(acct::RECEIVABLES, aed - earned),
                ]);
                let Some(m) = m else {
                    let p = entry(day, kind, s.id, &reference, &format!("Credit applied: {who}"), lines);
                    out.extend(Some(normal(p)).filter(|p| !p.lines.is_empty()));
                    continue;
                };
                let mut receipt = PostLine::debit(m.account, m.money).fcy(currency, m.amount);
                if m.cheque
                    && let Some(d) = m.deposit
                {
                    receipt = receipt.cleared_by(d.line);
                }
                lines.insert(0, receipt);
                lines.push(m.fx_line(true));
                let memo = if m.account == acct::RECEIVABLES { "Credit applied" } else { memo };
                let p = entry(day, kind, s.id, &reference, &format!("{memo}: {who}"), lines);
                out.push(if credit_note { flipped(p) } else { p });
            }
        }
    }
    out
}

/// An income or expense account with the tracking dimension values of what it books (B115, B116).
type Group = (String, Dims);
/// Amounts by the day they are booked on.
type Schedule = Vec<(Date, Decimal)>;

fn scheduled_sales(s: &Stored, t: &crate::calc::Totals, booked: Date, net: Decimal) -> Vec<(Group, Schedule)> {
    apportion(net, &revenue_groups(s, t))
        .into_iter()
        .map(|(key, x)| (key, revenue_schedule(s, booked, x).unwrap_or_default()))
        .collect()
}

/// The dashboard follows the same dates and per-account rounding as accrual sales.
pub(crate) fn earned_sales(s: &Stored, t: &crate::calc::Totals, booked: Date) -> Schedule {
    let net = s.doc.revenue_aed();
    if net.is_zero() || revenue_schedule(s, booked, net).is_none() {
        return vec![(booked, net)];
    }
    scheduled_sales(s, t, booked, net).into_iter().flat_map(|(_, schedule)| schedule).collect()
}

/// The lines of a document that book revenue (no deposit deducted, asset sold or retention), by income account (sales
/// unless the line names one, B116) and tracking dimensions (B115), each group weighted by its lines' net in AED.
fn revenue_groups(s: &Stored, t: &crate::calc::Totals) -> Vec<(Group, Decimal)> {
    let mut out: Vec<(Group, Decimal)> = Vec::new();
    for (l, value) in s.doc.input.lines.iter().zip(s.doc.line_values_aed(t)) {
        if !l.is_supply() || l.asset_id.is_some() {
            continue;
        }
        let key = (l.account.clone().unwrap_or_else(|| acct::SALES.into()), l.dims.clone());
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(x) => x.1 += value,
            None => out.push((key, value)),
        }
    }
    out
}

/// `total` (a document's revenue, with its allowances and charges) shared over `groups` by their weights, each share
/// rounded and the largest weight taking what is left so they add up to it. One group, or weights cancelling
/// out: all of it in one, sales without dimensions
/// when there is none, so a document of earlier days posts as it always did.
fn apportion(total: Decimal, groups: &[(Group, Decimal)]) -> Vec<(Group, Decimal)> {
    apportion_by(total, groups, || (acct::SALES.into(), Dims::new()))
}

/// Share the same invoice net by account, dimension or project.
pub(crate) fn apportion_by<K: Clone>(
    total: Decimal,
    groups: &[(K, Decimal)],
    unassigned: impl FnOnce() -> K,
) -> Vec<(K, Decimal)> {
    let weight: Decimal = groups.iter().map(|g| g.1).sum();
    if groups.len() < 2 || weight.is_zero() {
        let key = match groups {
            [one] => one.0.clone(),
            _ => unassigned(),
        };
        return vec![(key, total)];
    }
    let mut out: Vec<(K, Decimal)> = groups.iter().map(|(k, w)| (k.clone(), round2(total * w / weight))).collect();
    let largest = (0..groups.len()).max_by_key(|&i| groups[i].1.abs()).unwrap_or(0);
    let rest = total - out.iter().map(|x| x.1).sum::<Decimal>();
    out[largest].1 += rest;
    out
}

/// Revenue credited by account and dimensions; with several, a share below zero (a discount line of its own) is a debit.
fn revenue_lines(shares: Vec<(Group, Decimal)>) -> Vec<PostLine> {
    let one = shares.len() == 1;
    shares
        .into_iter()
        .map(|((account, dims), x)| {
            (if one { PostLine::credit(&account, x) } else { signed(&account, -x) }).with_dims(&dims)
        })
        .collect()
}

/// Retention of a document in AED (B151, accrual basis): withheld upfront (`upfront`, in its currency `upfront_fcy`), a
/// part of the receivable not yet due; left off an on-release tax invoice (`left_off`), work certified and earned all the
/// same (IFRS 15.105-107: a contract asset); released by its lines (`released` at the document's rate, `released_at` at
/// the rate the retention came in at, the difference an exchange difference). All wait in the company's 1105.
struct Retained<'a> {
    account: &'a str,
    upfront: Decimal,
    upfront_fcy: Decimal,
    left_off: Decimal,
    released: Decimal,
    released_at: Decimal,
}

impl<'a> Retained<'a> {
    fn of(s: &'a Stored, t: &crate::calc::Totals) -> Self {
        let (i, fx) = (&s.doc.input, s.doc.fx());
        let upfront_fcy = match i.retention.as_ref().filter(|r| r.vat == "upfront") {
            Some(_) => i.retention_withheld(t),
            None => Decimal::ZERO,
        };
        let lines = || i.lines.iter().zip(&t.lines);
        let left_off: Decimal = -lines().filter(|(l, _)| l.retention).map(|(_, lt)| lt.net_aed).sum::<Decimal>();
        let released: Decimal = lines().filter(|(l, _)| l.retention_of.is_some()).map(|(_, lt)| lt.net_aed).sum();
        let released_at: Decimal =
            lines().filter(|(l, _)| l.retention_of.is_some()).map(|(l, lt)| released_aed(l, lt)).sum();
        Retained {
            account: s.doc.retention_account.as_deref().unwrap_or(acct::RETENTION_RECEIVABLE),
            upfront: round2(upfront_fcy * fx),
            upfront_fcy,
            left_off,
            released,
            released_at,
        }
    }
}

/// Upfront retention released (it becomes due: Dr 1100 / Cr 1105) and retention written off (Dr bad debts / Cr 1105),
/// each on its date at the document's rate; the last one of upfront retention takes what is left of it in AED.
fn retention_events(s: &Stored, account: &str, who: &str, reference: &str) -> Vec<Posting> {
    let fx = s.doc.fx();
    let t = s.doc.totals();
    let mut left = match s.doc.input.retention.as_ref().filter(|r| r.vat == "upfront") {
        Some(_) => round2(s.doc.input.retention_withheld(&t) * fx),
        None => -s
            .doc
            .input
            .lines
            .iter()
            .zip(&t.lines)
            .filter(|(l, _)| l.retention)
            .map(|(_, lt)| lt.net_aed)
            .sum::<Decimal>(),
    };
    let mut events: Vec<&crate::invoices::RetentionEvent> = s.doc.retention_events.iter().collect();
    events.sort_by(|a, b| a.date.cmp(&b.date));
    let settled: Decimal = events.iter().map(|e| e.amount).sum();
    let all_settled = settled == s.doc.input.retention_withheld(&t);
    let n = events.len();
    events
        .into_iter()
        .enumerate()
        .filter_map(|(k, e)| {
            let rest = || if all_settled && k + 1 == n { left } else { round2(e.amount * fx) };
            let aed = e.aed.unwrap_or_else(rest);
            left -= aed;
            let (to, memo) = match e.kind.as_str() {
                "write_off" => (e.account.as_deref().unwrap_or(acct::BAD_DEBTS), "Retention written off"),
                _ => (acct::RECEIVABLES, "Retention released"),
            };
            let lines = vec![PostLine::debit(to, aed), PostLine::credit(account, aed)];
            Some(entry(v::parse_date(&e.date)?, "retention", s.id, reference, &format!("{memo}: {who}"), lines))
        })
        .collect()
}

/// An open document brought over from another app (docs/MIGRATION.md): the opening journal already
/// holds its receivable, so only money moving after the cut-over posts, whatever the basis.
fn imported_invoice_postings(
    s: &Stored,
    cutover: Date,
    values: &[AmountsAed],
    currency_from: Option<Date>,
) -> Vec<Posting> {
    let reference = s.number.clone().unwrap_or_default();
    let who = s.doc.customer.as_ref().map(|c| c.data.name.as_str()).unwrap_or_default();
    let refund = s.kind == "credit_note";
    payments_aed(s, values)
        .into_iter()
        .filter(|m| m.date > cutover)
        .map(|m| {
            let currency =
                if currency_from.is_none_or(|from| m.date >= from) { s.doc.input.currency.as_str() } else { "AED" };
            let (kind, memo, mut lines) = if refund {
                (
                    "refund",
                    "Refund paid",
                    vec![
                        PostLine::debit(acct::RECEIVABLES, m.aed).fcy(currency, m.amount),
                        PostLine::credit(m.account, m.money).fcy(currency, m.amount),
                    ],
                )
            } else {
                (
                    "payment",
                    "Payment received",
                    vec![
                        PostLine::debit(m.account, m.money).fcy(currency, m.amount),
                        PostLine::credit(acct::RECEIVABLES, m.aed).fcy(currency, m.amount),
                    ],
                )
            };
            lines.push(m.fx_line(!refund));
            normal(entry(m.date, kind, s.id, &reference, &format!("{memo}: {who}"), lines))
        })
        .collect()
}

/// The account an expense's payment leaves: the bank account of the bank line that paid it, else cash, 2210 owed
/// to the employee who paid it, 1160 for fees a marketplace kept from its payout, else the bank.
fn paid_from(d: &crate::expenses::ExpenseData) -> &str {
    if let Some(code) = d.paid_account.as_deref().filter(|c| crate::bank::bank_code_ok(c)) {
        return code;
    }
    match d.payment_method.as_deref() {
        Some("cash") => acct::CASH,
        Some("employee") => acct::EMPLOYEE_CLAIMS,
        Some("marketplace") => acct::MARKETPLACE,
        _ => acct::BANK,
    }
}

/// Cost of an expense in AED: net plus the VAT that cannot be recovered. Residual input tax waits in 1300 until
/// the VAT period's apportionment (`recovery::postings`); a release from customs suspension adds no goods again.
pub fn expense_cost(e: &StoredExpense) -> Decimal {
    part_costs(&e.data).iter().map(|c| c.total).sum()
}

/// The cost of one line of the purchase, in AED.
pub(crate) fn part_cost(d: &crate::expenses::ExpenseData, part: usize) -> Decimal {
    d.parts().get(part).map_or(Decimal::ZERO, |p| costs_of(d, std::slice::from_ref(p)).iter().map(|c| c.total).sum())
}

/// What the cash basis reads beside a purchase: the purchases by id (what a credit note applied to a bill took back, the
/// advance that paid it), and the day the rules on both start (`Rules::credited`).
pub(crate) struct Credits<'a> {
    pub from: Option<Date>,
    pub purchase: &'a dyn Fn(Uuid) -> Option<&'a StoredExpense>,
}

impl Credits<'_> {
    const NONE: Credits<'static> = Credits { from: None, purchase: &|_| None };

    pub(crate) fn current(&self, day: Date) -> bool {
        self.from.is_none_or(|from| day >= from)
    }

    /// Whether advance `a` is a cost of the day it is paid (MD 114/2023 Art. 1: expenditure when paid), held in 7900 until
    /// the bill it is applied to says what it bought. One paid before the rule stays in 1450 until then.
    fn expensed(&self, a: &StoredExpense) -> bool {
        a.data.category == "supplier_advance"
            && a.imported.is_none()
            && cash_day(&a.data).is_none_or(|d| self.current(d))
    }
}

/// The day the cash basis counts a purchase paid when bought: one an employee paid when the company reimburses it, none
/// before.
fn cash_day(d: &crate::expenses::ExpenseData) -> Option<Date> {
    match d.payment_method.as_deref() {
        Some("employee") => d.paid_at.as_deref().and_then(v::parse_date),
        _ => d.paid_date(),
    }
}

/// A supplier credit note as the purchase it takes back. The credit already states the recoverable share to reverse. Cash
/// received back from a supplier is not fresh cash consideration paid for a purchase.
fn credited(d: &crate::expenses::ExpenseData) -> crate::expenses::ExpenseData {
    crate::expenses::ExpenseData { credit_note: false, part: true, ..d.clone() }
}

/// A supplier credit note applied to a bill: its day, what it settles in AED at the bill's rate, and what it credits.
struct AppliedNote {
    day: Date,
    aed: Decimal,
    data: crate::expenses::ExpenseData,
    total: Decimal,
}

impl AppliedNote {
    /// The applied part of `x`, an amount of the note.
    fn used(&self, x: Decimal) -> Decimal {
        round2(x * self.aed / self.total)
    }
}

/// A bill's payments as the cash basis counts them and the credit notes applied to it, in order. A note applied since the
/// rule is an event of its own: it moves what earlier payments booked to what it leaves of the bill.
struct CashEvents {
    events: Vec<(Date, Option<BillMoney>)>,
    notes: Vec<AppliedNote>,
}

impl CashEvents {
    fn of(e: &StoredExpense, values: &[AmountsAed], credits: &Credits) -> Self {
        let mut notes: Vec<AppliedNote> = e
            .data
            .paid()
            .iter()
            .zip(values)
            .filter_map(|(p, (aed, _))| {
                // An opening journal holds what a note brought over from another app credits.
                let n = (credits.purchase)(p.applied_with?).filter(|n| n.data.credit_note && n.imported.is_none())?;
                let data = credited(&n.data);
                let total = data.totals().total_aed;
                (!total.is_zero()).then_some(AppliedNote { day: v::parse_date(&p.date)?, aed: *aed, data, total })
            })
            .collect();
        notes.sort_by_key(|n| n.day);
        let mut money = bill_cash_money(e, values);
        money.extend(opening_bill_credit(e, values, credits));
        let mut events: Vec<(Date, Option<BillMoney>)> = money.into_iter().map(|m| (m.day, Some(m))).collect();
        events.extend(notes.iter().filter(|n| credits.current(n.day)).map(|n| (n.day, None)));
        events.sort_by_key(|x| x.0);
        Self { events, notes }
    }

    /// The notes that count on `day`.
    fn taken(&self, day: Date, credits: &Credits) -> impl Iterator<Item = &AppliedNote> {
        let current = credits.current(day);
        self.notes.iter().filter(move |n| current && n.day <= day)
    }
}

/// An advance applied to a bill: what it cost when paid (`Credits::expensed`) comes back, as the bill's own accounts now
/// hold it. Under the advance's id, so its tax tags follow.
fn advance_applied(e: &StoredExpense, m: &BillMoney, credits: &Credits) -> Option<Posting> {
    let p = e.data.paid().iter().find(|p| p.id == m.id && p.method == "advance")?;
    let a = (credits.purchase)(p.applied_with?).filter(|a| credits.expensed(a))?;
    let lines = vec![
        PostLine::debit(&m.account, m.money),
        PostLine { taken_by: Some(e.id), ..PostLine::credit(acct::OTHER_EXPENSES, m.money).with_dims(&a.data.dims) },
    ];
    let reference = a.data.document_number.clone().unwrap_or_default();
    Some(entry(m.day, "expense", a.id, &reference, &format!("Advance applied: {}", a.data.supplier_name), lines))
}

struct Cost {
    account: String,
    /// The tracking dimensions of its lines (B115): lines sharing the account but not the dimensions stay apart.
    dims: Dims,
    total: Decimal,
    tags: Vec<(String, Decimal)>,
}

impl Cost {
    fn new(account: String, dims: Dims, total: Decimal) -> Self {
        Self { account, dims, total, tags: Vec::new() }
    }

    /// Keep the account's original rounding. Allocate the recognised amount by tag on the running
    /// fraction of service or payment, with the largest cost absorbing rounding (CT Law Art. 33).
    fn lines(&self, amount: Decimal, before: Decimal, after: Decimal, whole: Decimal) -> Vec<PostLine> {
        let largest = self.tags.iter().max_by_key(|(_, cost)| cost.abs());
        let Some((main, _)) = largest else { return vec![signed(&self.account, amount).with_dims(&self.dims)] };
        let mut left = amount;
        let mut lines = Vec::new();
        let line = |tag: &str, x| PostLine {
            deductibility: Some(tag.into()),
            ..signed(&self.account, x).with_dims(&self.dims)
        };
        for (tag, cost) in &self.tags {
            if tag != main {
                let share = |x: Decimal| round2(*cost * x.min(whole) / whole);
                let part = share(after) - share(before);
                lines.push(line(tag, part));
                left -= part;
            }
        }
        lines.push(line(main, left));
        lines
    }

    fn full(&self) -> Vec<PostLine> {
        self.lines(self.total, Decimal::ZERO, Decimal::ONE, Decimal::ONE)
    }

    /// Without what `note` took back of `c`, by its tax tags; a cost that names none is all of `own`.
    fn less(&mut self, c: &Cost, note: &AppliedNote, own: &str) {
        if self.tags.is_empty() && !self.total.is_zero() {
            self.tags.push((own.into(), self.total));
        }
        self.total -= note.used(c.total);
        let whole = [(note.data.deductibility().to_string(), c.total)];
        for (tag, cost) in if c.tags.is_empty() { &whole[..] } else { &c.tags } {
            match self.tags.iter_mut().find(|(t, _)| t == tag) {
                Some(x) => x.1 -= note.used(*cost),
                None => self.tags.push((tag.clone(), -note.used(*cost))),
            }
        }
    }
}

/// Keep each account's (and dimension's, B115) total for the ledger schedules and each tag's share for Corporate Tax,
/// in line order.
fn part_costs(d: &crate::expenses::ExpenseData) -> Vec<Cost> {
    costs_of(d, &d.parts())
}

fn costs_of(d: &crate::expenses::ExpenseData, parts: &[crate::expenses::ExpenseData]) -> Vec<Cost> {
    let mut out: Vec<Cost> = Vec::new();
    for p in parts {
        let t = p.totals();
        let goods = if p.customs_release { Decimal::ZERO } else { t.net_aed };
        let cost = goods + t.vat_aed - t.recoverable_vat_aed - t.residual_vat_aed;
        let account = p.cost_account();
        let group = match out.iter_mut().find(|c| c.account == account && c.dims == p.dims) {
            Some(c) => c,
            None => {
                out.push(Cost::new(account, p.dims.clone(), Decimal::ZERO));
                out.last_mut().unwrap()
            }
        };
        group.total += cost;
        if !d.lines.is_empty() {
            let tag = p.deductibility();
            match group.tags.iter_mut().find(|(t, _)| t == tag) {
                Some(x) => x.1 += cost,
                None => group.tags.push((tag.to_string(), cost)),
            }
        }
    }
    out
}

/// A debit, or a credit when negative.
pub(crate) fn signed(account: &str, amount: Decimal) -> PostLine {
    if amount.is_sign_negative() { PostLine::credit(account, -amount) } else { PostLine::debit(account, amount) }
}

/// A bill's payment that moves money: `aed` what it settles at the bill's rate, `money` what left `account` at its own
/// rate, `amount` in the bill's currency; a cheque of the register (B085) with the day and bank account the bank paid
/// it from, once it did.
struct BillMoney {
    id: Uuid,
    day: Date,
    aed: Decimal,
    account: String,
    money: Decimal,
    amount: Decimal,
    cheque: bool,
    cleared: Option<(Date, String, Uuid)>,
    /// Retention held back (B151): no money moves, the cash basis counts none.
    retention: bool,
}

fn bill_values(e: &StoredExpense, total_aed: Decimal, rules_from: Option<Date>) -> Vec<AmountsAed> {
    dated_settlements(
        e.data.paid().iter().map(|p| {
            (p.date.as_str(), (p.amount, p.ledger_account().is_some(), p.cheque, p.reverse_settlement, p.rate))
        }),
        e.data.fx(),
        e.payable_amount(),
        total_aed.abs(),
        e.open_balance().is_zero(),
        None,
        rules_from,
    )
}

/// A bill's payments that move money, in AED at its rate (what each settles), with the account each leaves and what
/// left it at the payment's own rate (`BillPayment::rate`, B063; the difference is a realised exchange difference):
/// once nothing is left to pay the last one takes the exchange rounding, so the payable clears exactly. Credit applied
/// moves none.
fn bill_payments_aed(e: &StoredExpense, values: &[AmountsAed]) -> Vec<BillMoney> {
    let mut out: Vec<BillMoney> = e
        .data
        .paid()
        .iter()
        .zip(values.iter().copied())
        .filter_map(|(p, (a, money))| {
            Some(BillMoney {
                id: p.id,
                day: v::parse_date(&p.date)?,
                aed: a,
                account: p.ledger_account()?.to_string(),
                money,
                amount: p.amount,
                cheque: p.cheque.is_some(),
                cleared: p.cleared.as_ref().and_then(|c| Some((v::parse_date(&c.date)?, c.account.clone(), c.line))),
                retention: p.method == "retention",
            })
        })
        .collect();
    out.sort_by_key(|x| x.day);
    out
}

/// A bill's payments as the cash basis counts them: a cheque of the register on the day the bank paid it, from that
/// account (`BillPayment::money_day`); never while outstanding or once returned.
fn bill_cash_money(e: &StoredExpense, values: &[AmountsAed]) -> Vec<BillMoney> {
    let mut out: Vec<BillMoney> = bill_payments_aed(e, values)
        .into_iter()
        .filter_map(|m| match (m.cheque, m.cleared.clone()) {
            _ if m.retention => None,
            (false, _) => Some(m),
            (true, Some((day, account, _))) if m.amount > Decimal::ZERO => Some(BillMoney { day, account, ..m }),
            _ => None,
        })
        .collect();
    out.sort_by_key(|x| x.day);
    out
}

/// `opening_credit` of a purchase: a supplier's credit applied between a bill and a credit note, one of them in the opening
/// balance (2000).
fn opening_bill_credit(e: &StoredExpense, values: &[AmountsAed], credits: &Credits) -> Vec<BillMoney> {
    if e.imported.is_some() {
        return Vec::new();
    }
    let fx = e.data.fx();
    (e.data.paid().iter().zip(values))
        .filter(|(p, _)| p.ledger_account().is_none())
        .filter_map(|(p, (aed, _))| {
            let day = v::parse_date(&p.date)?;
            let cut = (credits.purchase)(p.applied_with?)?.imported?;
            (day > cut && credits.current(day)).then(|| BillMoney {
                id: p.id,
                day,
                aed: *aed,
                account: acct::PAYABLES.into(),
                // At the other document's rate (`applied_bill_fx`).
                money: round2(p.amount * p.rate.unwrap_or(fx)),
                amount: p.amount,
                cheque: false,
                cleared: None,
                retention: false,
            })
        })
        .collect()
}

/// Cash timing of a purchase's share of a VAT adjustment. Use the same cleared payments,
/// running fractions and final rounding as the original input VAT in `cash_bill`.
pub(crate) fn cash_vat_shares(e: &StoredExpense, amount: Decimal, credits: &Credits) -> Vec<(Date, Decimal)> {
    let t = e.data.totals();
    let gross = t.total_aed.abs();
    if !e.is_bill() || gross.is_zero() {
        return cash_day(&e.data).into_iter().map(|d| (d, amount)).collect();
    }
    let (mut paid, mut booked) = (Decimal::ZERO, Decimal::ZERO);
    let cash = CashEvents::of(e, &bill_values(e, gross, None), credits);
    cash.events
        .iter()
        .map(|(day, m)| {
            paid += m.as_ref().map_or(Decimal::ZERO, |m| m.aed);
            // The adjustment is of the residual input tax: a credit note takes its own part of that tax with it.
            let (mut left, mut due) = (gross, amount);
            for n in cash.taken(*day, credits) {
                left -= n.aed;
                let residual = n.used(n.data.totals().residual_vat_aed);
                due -= amount * residual.checked_div(t.residual_vat_aed).unwrap_or_default();
            }
            let through = paid_share(round2(due), paid, left);
            (*day, through - std::mem::replace(&mut booked, through))
        })
        .collect()
}

/// An advance paid before the bill it is applied to.
#[derive(Debug, PartialEq)]
pub(crate) struct PaidAhead {
    pub payment: Uuid,
    pub day: Date,
    /// When the money was given, where that is known.
    pub paid: Option<Date>,
    /// What it was paid at above or below what it settles, by line of the bill.
    pub added: Vec<Decimal>,
    /// The part of the bill it settles.
    pub part: Decimal,
}

/// The part of a bill paid ahead costs what was paid for it, at the rate of that day (IFRIC 22.8): the difference to the
/// bill's rate is in its cost, shared over its lines by what they cost. Money given after the bill settles a debt, and the
/// difference is an exchange difference (IAS 21.28); so it stays for days before the rule (`Rules::credited`), for a bill
/// brought over (its cost is not here) and for a lease.
pub(crate) fn paid_ahead(e: &StoredExpense) -> Vec<PaidAhead> {
    let d = &e.data;
    let advance = |p: &crate::expenses::BillPayment| p.method == "advance" && d.currency != "AED";
    if !d.paid().iter().any(advance) || !e.is_bill() || d.credit_note || e.imported.is_some() || d.lease_id.is_some() {
        return Vec::new();
    }
    let Some(billed) = d.tax_point() else { return Vec::new() };
    let weights: Vec<Decimal> = (0..d.parts().len()).map(|part| part_cost(d, part)).collect();
    let total = d.totals().total_aed;
    d.paid()
        .iter()
        .zip(bill_values(e, total, None))
        .filter(|(p, _)| advance(p))
        .filter_map(|(p, (aed, money))| {
            let paid = p.paid_on.as_deref().and_then(v::parse_date);
            let day = v::parse_date(&p.date).filter(|day| e.rules_from.is_none_or(|from| *day >= from))?;
            let added = crate::assembly::shares(money - aed, &weights);
            let part = aed.checked_div(total)?;
            paid.is_none_or(|on| on <= billed).then_some(PaidAhead { payment: p.id, day, paid, added, part })
        })
        .collect()
}

/// What payment `id` of the bill adds to its cost, by line (`paid_ahead`); empty when nothing.
fn ahead_of(e: &StoredExpense, id: Uuid) -> Vec<Decimal> {
    let adds = |a: &PaidAhead| a.payment == id && a.added.iter().any(|x| !x.is_zero());
    paid_ahead(e).into_iter().find(adds).map(|a| a.added).unwrap_or_default()
}

/// `amounts` by line on the accounts, dimensions and tax tags of the bill's lines.
fn on_cost(d: &crate::expenses::ExpenseData, amounts: &[Decimal]) -> Vec<PostLine> {
    let line = |(p, x): (crate::expenses::ExpenseData, &Decimal)| PostLine {
        deductibility: (!d.lines.is_empty()).then(|| p.deductibility().to_string()),
        ..signed(&p.cost_account(), *x).with_dims(&p.dims)
    };
    d.parts().into_iter().zip(amounts).map(line).collect()
}

/// The account a capital purchase is kept on.
fn asset_account(d: &crate::expenses::ExpenseData) -> &str {
    d.asset_class.as_ref().map_or(acct::FIXED_ASSETS, |c| &c.cost_account)
}

/// A bill's payment entry (Dr payables, Cr the account it left), a returned cheque's the other way round, and for a
/// cheque the bank paid, its clearing on that day (Dr the issued cheques' account, Cr the bank). What an advance adds to
/// the cost joins it where the bill put it: an asset, or month by month over a service period.
fn bill_payment_entries(e: &StoredExpense, m: &BillMoney, memo: &str, currency: &str) -> Vec<Posting> {
    let reference = e.data.document_number.clone().unwrap_or_default();
    let what = match (m.retention, m.amount < Decimal::ZERO) {
        (true, false) => "Retention held",
        (true, true) => "Retention released",
        (false, true) => "Cheque returned",
        (false, false) => "Paid",
    };
    let d = &e.data;
    let ahead = ahead_of(e, m.id);
    let added: Decimal = ahead.iter().sum();
    let mut lines = vec![
        PostLine::debit(acct::PAYABLES, m.aed).fcy(currency, m.amount),
        PostLine::credit(&m.account, m.money).fcy(currency, m.amount),
        signed(acct::FX_DIFFERENCES, m.money - m.aed - added),
    ];
    let mut months = Vec::new();
    if d.capitalize {
        lines.push(signed(asset_account(d), added));
    } else if let Some((start, end)) = d.tax_point().and_then(|day| spread_over(d, day)).filter(|_| !ahead.is_empty()) {
        lines.push(signed(acct::PREPAID, added));
        let schedules: Vec<_> = ahead.iter().map(|x| spread(*x, start, end)).collect();
        for (k, (when, _)) in schedules[0].iter().enumerate() {
            let month: Vec<Decimal> = schedules.iter().map(|s| s[k].1).collect();
            let mut lines = on_cost(d, &month);
            lines.push(signed(acct::PREPAID, -month.iter().sum::<Decimal>()));
            let memo = format!("Cost incurred: {memo}");
            months.push(entry((*when).max(m.day), "expense_recognition", e.id, &reference, &memo, lines));
        }
        months.retain(|p| !p.lines.is_empty());
    } else {
        lines.extend(on_cost(d, &ahead));
    }
    let mut out = vec![normal(entry(m.day, "expense_payment", e.id, &reference, &format!("{what}: {memo}"), lines))];
    out.extend(months);
    if let Some((day, bank, line)) = m.cleared.as_ref().filter(|_| m.cheque && m.amount > Decimal::ZERO) {
        // A bill's payment leaving the bank (the FAF's "Cash Disbursement", the cash summary's suppliers).
        let lines = vec![PostLine::debit(&m.account, m.money), PostLine::credit(bank, m.money).cleared_by(*line)];
        let memo = format!("Cheque paid by the bank: {memo}");
        out.push(entry(*day, "expense_payment", e.id, &reference, &memo, lines));
    }
    out
}

pub fn expense_postings(e: &StoredExpense, basis: Basis) -> Vec<Posting> {
    expense_with_suspension(e, basis, acct::VAT_SUSPENDED, None, &Credits::NONE)
}

/// `rules_from`: `Rules::settled`.
fn expense_with_suspension(
    e: &StoredExpense,
    basis: Basis,
    suspended: &str,
    rules_from: Option<Date>,
    credits: &Credits,
) -> Vec<Posting> {
    let mut postings = purchase_postings(e, basis, rules_from, credits);
    // Arts. 25, 48, 55. Book the full liability on import and release it from suspense instead
    // of crediting output again when the purchase is recognised (on cash books, as it is paid).
    if e.imported.is_none()
        && let Some(day) = e.data.earlier_liability()
    {
        let amount: Decimal = e.data.parts().iter().filter(|p| p.self_assessed()).map(|p| p.totals().vat_aed).sum();
        if !amount.is_zero() {
            for p in &mut postings {
                for l in p.lines.iter_mut().filter(|l| l.account == acct::VAT_OUTPUT) {
                    l.account = suspended.into();
                }
            }
            postings.push(entry(
                day,
                INPUT_VAT,
                e.id,
                e.data.document_number.as_deref().unwrap_or(""),
                "Reverse charge before input recovery",
                vec![signed(suspended, amount), signed(acct::VAT_OUTPUT, -amount)],
            ));
        }
    }
    postings
}

fn purchase_postings(e: &StoredExpense, basis: Basis, rules_from: Option<Date>, credits: &Credits) -> Vec<Posting> {
    if e.data.credit_note {
        // A supplier credit note: the entries of the same purchase, debits and credits swapped.
        let purchase = StoredExpense {
            id: e.id,
            data: credited(&e.data),
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: e.imported,
            created_at: e.created_at,
            updated_at: e.updated_at,
            deferral: None,
            rules_from: None,
        };
        return purchase_postings(&purchase, basis, rules_from, credits).into_iter().map(flipped).collect();
    }
    let d = &e.data;
    let reference = d.document_number.clone().unwrap_or_default();
    if e.imported.is_some() {
        // An open bill brought over from another app: the opening journal holds the payable, so only its payments
        // after the cut-over post (`add_payment` and bank matches refuse earlier ones).
        let t = d.totals();
        let values = bill_values(e, t.net_aed + t.vat_aed, rules_from);
        return bill_payments_aed(e, &values)
            .iter()
            .filter(|m| e.imported.is_some_and(|c| m.day > c))
            .flat_map(|m| {
                let mut paid = bill_payment_entries(
                    e,
                    m,
                    &d.supplier_name,
                    if credits.current(m.day) { &d.currency } else { "AED" },
                );
                paid.extend(advance_applied(e, m, credits).filter(|_| basis == Basis::Cash));
                paid
            })
            .chain(applied_bill_fx(e, &values))
            .collect();
    }
    let (Some(date), Some(paid)) = (d.tax_point(), d.paid_date()) else { return Vec::new() };
    let t = d.totals();
    let mut costs = part_costs(d);
    if d.lease_id.is_some() {
        // A linked bill is a single rent purchase. The IFRS 16 schedule measures payments
        // excluding VAT, so blocked tax must never settle the lease principal.
        if basis == Basis::Cash {
            costs[0].account = expense_account("rent").into();
        } else if rules_from.is_none_or(|from| date >= from) {
            let blocked = t.vat_aed - t.recoverable_vat_aed - t.residual_vat_aed;
            if !blocked.is_zero() {
                costs[0].total -= blocked;
                costs.push(Cost::new(acct::VAT_NOT_RECOVERED.into(), d.dims.clone(), blocked));
            }
        }
    }
    let cost: Decimal = costs.iter().map(|c| c.total).sum();
    let memo = format!("{}: {}", d.supplier_name, d.description);
    let money = paid_from(d);
    // Self-assessed VAT is owed to the FTA, not paid to the supplier (`total_aed` leaves it out).
    let self_assessed = self_assessed_vat(d);
    let (input, to_pay) = (t.recoverable_vat_aed + t.residual_vat_aed, t.total_aed);
    // A bill is paid by the payments recorded on it; anything else when bought (`paid_at`, else its date).
    let bill = e.is_bill() && !to_pay.is_zero();
    // Paid by an employee (an expense claim): owed to them from its date; the cash basis counts it when
    // the company reimburses them (`paid_at`, set by the reimbursement), not before.
    let paid = match (d.payment_method.as_deref(), basis) {
        (Some("employee"), Basis::Accrual) => date,
        (Some("employee"), Basis::Cash) => match cash_day(d) {
            Some(p) => p,
            None => return Vec::new(),
        },
        _ => paid,
    };
    let mut lines = vec![PostLine::debit(acct::VAT_INPUT, input), PostLine::credit(acct::VAT_OUTPUT, self_assessed)];
    if basis == Basis::Cash {
        if bill {
            return cash_bill(e, self_assessed, to_pay, &bill_values(e, to_pay, rules_from), &memo, credits);
        }
        if credits.expensed(e) {
            costs[0].account = acct::OTHER_EXPENSES.into();
        }
        // Everything, capital purchases and advances included, is a cost of the day it is paid.
        lines.extend(costs.iter().flat_map(Cost::full));
        lines.push(PostLine::credit(money, to_pay));
        return vec![entry(paid, "expense", e.id, &reference, &memo, lines)];
    }
    let mut out = Vec::new();
    if d.capitalize {
        lines.push(PostLine::debit(asset_account(d), cost));
    } else if let Some((start, end)) = spread_over(d, date) {
        // Each account's (and dimension's) cost over the period by days, one entry a month.
        let schedules: Vec<_> = costs.iter().map(|c| (c, spread(c.total, start, end))).collect();
        let whole = Decimal::from((end - start).whole_days() + 1);
        let mut days = Decimal::ZERO;
        let before: Decimal = schedules.iter().flat_map(|(_, s)| s).filter(|(w, _)| *w < date).map(|x| x.1).sum();
        lines.push(PostLine::debit(acct::ACCRUED_EXPENSES, before));
        lines.push(PostLine::debit(acct::PREPAID, cost - before));
        for (k, (when, _)) in schedules[0].1.iter().enumerate() {
            let contra = if *when < date { acct::ACCRUED_EXPENSES } else { acct::PREPAID };
            let through = Decimal::from((*when - start).whole_days() + 1);
            let mut month: Vec<PostLine> =
                schedules.iter().flat_map(|(c, s)| c.lines(s[k].1, days, through, whole)).collect();
            days = through;
            month.push(PostLine::credit(contra, schedules.iter().map(|(_, s)| s[k].1).sum()));
            out.push(entry(*when, "expense_recognition", e.id, &reference, &format!("Cost incurred: {memo}"), month));
        }
    } else {
        lines.extend(costs.iter().flat_map(Cost::full));
    }
    if bill {
        let currency = d.currency.as_str();
        lines.push(PostLine::credit(acct::PAYABLES, to_pay).fcy(currency, e.payable_amount()));
        let values = bill_values(e, to_pay, rules_from);
        for m in bill_payments_aed(e, &values) {
            out.extend(bill_payment_entries(e, &m, &memo, currency));
        }
        out.extend(applied_bill_fx(e, &values));
    } else if paid == date {
        lines.push(PostLine::credit(money, to_pay));
    } else {
        lines.push(PostLine::credit(acct::PAYABLES, to_pay));
        out.push(entry(
            paid,
            "expense_payment",
            e.id,
            &reference,
            &format!("Paid: {memo}"),
            vec![PostLine::debit(acct::PAYABLES, to_pay), PostLine::credit(money, to_pay)],
        ));
    }
    out.insert(0, entry(date, "expense", e.id, &reference, &memo, lines));
    out
}

/// The VAT the company charges itself on the purchase.
fn self_assessed_vat(d: &crate::expenses::ExpenseData) -> Decimal {
    d.parts().iter().filter(|p| p.self_assessed()).map(|p| p.totals().vat_aed).sum()
}

pub(crate) fn paid_share(cost: Decimal, paid: Decimal, total: Decimal) -> Decimal {
    if paid >= total { cost } else { round2(cost * paid / total) }
}

/// The day, what is paid by then and what is left to pay.
pub(crate) type Step = (Date, Decimal, Decimal);

/// After each payment of bill `e` and each credit note applied to it since the rule (`Credits`): what is paid and what the
/// notes leave to pay.
pub(crate) fn cash_steps(e: &StoredExpense, credits: &Credits) -> Vec<Step> {
    let total = e.data.totals().total_aed;
    let cash = CashEvents::of(e, &bill_values(e, total, None), credits);
    let mut paid = Decimal::ZERO;
    let steps = cash.events.iter().map(|(day, m)| {
        paid += m.as_ref().map_or(Decimal::ZERO, |m| m.aed);
        (*day, paid, total - cash.taken(*day, credits).map(|n| n.aed).sum::<Decimal>())
    });
    steps.filter(|s| credits.current(s.0)).collect()
}

/// The cash cost still available to receipts and landed charges in one
/// account and dimension set. The bill has already rounded its VAT and each
/// account's share of the payment, including any residual fils.
#[derive(Default)]
pub(crate) struct CashStock {
    remaining: Decimal,
    payments: Vec<(Date, Decimal)>,
    /// What settles the bill, by day.
    settled: Vec<(Date, Decimal)>,
    /// With a credit note applied to the bill since the rule (`Credits`): the day it starts, then after each payment and
    /// note what is paid and what the notes leave to pay.
    credited: Option<(Option<Date>, Vec<Step>)>,
}

impl CashStock {
    pub fn new(e: &StoredExpense, account: &str, dims: &Dims, credits: &Credits) -> Self {
        // What an advance adds to the cost clears by itself (`items::postings`).
        let mut e = e.clone();
        for p in e.data.payments.iter_mut().flatten().filter(|p| p.method == "advance") {
            p.rate = None;
        }
        let e = &e;
        let remaining = part_costs(&e.data)
            .into_iter()
            .find(|c| c.account == account && &c.dims == dims)
            .map_or(Decimal::ZERO, |c| c.total.max(Decimal::ZERO));
        let payments = expense_with_suspension(e, Basis::Cash, acct::VAT_SUSPENDED, None, credits)
            .into_iter()
            .filter(|p| p.source == "expense" && p.source_id == Some(e.id))
            .map(|p| {
                let amount = p
                    .lines
                    .iter()
                    .filter(|l| l.account == account && &l.dims == dims)
                    .map(|l| l.debit - l.credit)
                    .sum();
                (p.date, amount)
            })
            .collect();
        let cash = CashEvents::of(e, &bill_values(e, e.data.totals().total_aed, None), credits);
        let settled = cash.events.iter().filter_map(|(day, m)| Some((*day, m.as_ref()?.aed))).collect();
        let credited = (!cash.notes.is_empty()).then(|| (credits.from, cash_steps(e, credits)));
        Self { remaining, payments, settled, credited }
    }

    pub fn take(&mut self, e: &StoredExpense, cost: Decimal) -> Vec<(Date, Decimal)> {
        let covered = cost.min(self.remaining);
        let mut out = self.allocate(covered);
        if cost > covered {
            // A supplier price below the order price leaves a purchase price
            // variance. Recognise that difference with the bill's payments.
            let total = e.data.totals().total_aed;
            let payments = self.settled.clone();
            out.extend(Self { remaining: total, payments, ..Default::default() }.allocate(cost - covered));
        }
        if let Some((from, steps)) = &self.credited {
            // What credit settled is never paid: the goods clear by the part of the bill settled.
            out.retain(|(day, _)| from.is_some_and(|from| *day < from));
            let mut booked: Decimal = out.iter().map(|x| x.1).sum();
            for (day, paid, left) in steps {
                let through = paid_share(cost, *paid, *left);
                if through != booked {
                    out.push((*day, through - booked));
                    booked = through;
                }
            }
        }
        out
    }

    /// Round cumulatively over instalments, then pass only the unassigned
    /// part of each instalment to the next receipt (MD 114/2023, Art. 1).
    fn allocate(&mut self, cost: Decimal) -> Vec<(Date, Decimal)> {
        let (mut paid, mut booked) = (Decimal::ZERO, Decimal::ZERO);
        let mut out = Vec::new();
        if cost.is_zero() {
            return out;
        }
        for (day, left) in &mut self.payments {
            paid += *left;
            let through = paid_share(cost, paid, self.remaining);
            let share = through - booked;
            if !share.is_zero() {
                out.push((*day, share));
                *left -= share;
                booked = through;
            }
        }
        self.remaining -= cost;
        out
    }
}

/// A bill on the cash basis: each payment recognises the same share of every line's cost, of the input VAT and of
/// the self-assessed VAT, taken on what has been paid so far so the shares add up to the whole; the cent a share's
/// rounding leaves goes to the largest cost, and the payment that settles the bill takes what is left of each. A credit
/// note applied takes its own lines, accounts and VAT off the bill: the payments are for the rest.
fn cash_bill(
    e: &StoredExpense,
    self_assessed: Decimal,
    to_pay: Decimal,
    values: &[AmountsAed],
    memo: &str,
    credits: &Credits,
) -> Vec<Posting> {
    let d = &e.data;
    let reference = d.document_number.as_deref().unwrap_or_default();
    let mut booked = std::collections::BTreeMap::new();
    let mut paid = Decimal::ZERO;
    let mut out = Vec::new();
    let cash = CashEvents::of(e, values, credits);
    for (day, money) in &cash.events {
        let day = *day;
        paid += money.as_ref().map_or(Decimal::ZERO, |m| m.aed);
        // A payment may take the supply through the cash limit in either direction.
        // Compare cumulative targets by cost group and tax tag so a change catches
        // up the share paid earlier without changing any earlier payment's posting.
        let lines_at = d.parts_at(Some(day));
        let input_of = |parts: &[crate::expenses::ExpenseData]| -> Decimal {
            parts.iter().map(|p| p.totals()).map(|t| t.recoverable_vat_aed + t.residual_vat_aed).sum()
        };
        let mut input = input_of(&lines_at);
        let mut parts = costs_of(d, &lines_at);
        if d.lease_id.is_some() {
            for c in &mut parts {
                c.account = expense_account("rent").into();
            }
        }
        let (mut left, mut self_assessed) = (to_pay, self_assessed);
        // Credited on accounts the bill does not have (a note of another bill): after the bill's own, in their order.
        let mut others: Vec<Cost> = Vec::new();
        for n in cash.taken(day, credits) {
            left -= n.aed;
            input -= n.used(input_of(&n.data.parts()));
            self_assessed -= n.used(self_assessed_vat(&n.data));
            for c in part_costs(&n.data) {
                let same = |x: &&mut Cost| x.account == c.account && x.dims == c.dims;
                if let Some(x) = parts.iter_mut().find(same) {
                    x.less(&c, n, d.deductibility());
                    continue;
                }
                let at = others.iter().position(|x| x.account == c.account && x.dims == c.dims).unwrap_or_else(|| {
                    others.push(Cost::new(c.account.clone(), c.dims.clone(), Decimal::ZERO));
                    others.len() - 1
                });
                others[at].less(&c, n, d.deductibility());
            }
        }
        let largest = (0..parts.len()).max_by_key(|&i| parts[i].total.abs()).unwrap_or(0);
        parts.push(Cost::new(acct::VAT_INPUT.into(), Dims::new(), input));
        parts.push(Cost::new(acct::VAT_OUTPUT.into(), Dims::new(), -self_assessed));
        parts.extend(others);
        // Settled by credit alone, the bill has all of what it leaves.
        let (part, whole) = if left.is_zero() { (Decimal::ONE, Decimal::ONE) } else { (paid, left) };
        let mut shares: Vec<Decimal> = parts.iter().map(|c| paid_share(c.total, part, whole)).collect();
        let rest = paid - shares.iter().sum::<Decimal>();
        shares[largest] += rest;
        let mut lines = Vec::new();
        for (i, (c, share)) in parts.iter().zip(shares).enumerate() {
            for mut line in c.lines(share, Decimal::ZERO, part, whole) {
                // A purchase without lines names no tag on its own cost, so what it books is one line before and after.
                if d.lines.is_empty() && line.deductibility.as_deref() == Some(d.deductibility()) {
                    line.deductibility = None;
                }
                let target = line.debit - line.credit;
                let before = booked.insert((i, line.deductibility.clone()), target).unwrap_or_default();
                let delta = target - before;
                line.debit = delta.max(Decimal::ZERO);
                line.credit = (-delta).max(Decimal::ZERO);
                lines.push(line);
            }
        }
        if let Some(m) = money {
            let mut payment = PostLine::credit(&m.account, m.money);
            payment.bank_line = m.cleared.as_ref().map(|(_, _, line)| *line);
            lines.push(payment);
            let ahead = ahead_of(e, m.id);
            lines.extend(on_cost(d, &ahead));
            lines.push(signed(acct::FX_DIFFERENCES, m.money - m.aed - ahead.iter().sum::<Decimal>()));
        }
        out.extend(Some(entry(day, "expense", e.id, reference, memo, lines)).filter(|p| !p.lines.is_empty()));
        out.extend(money.as_ref().and_then(|m| advance_applied(e, m, credits)));
    }
    out
}

/// The source of `input_vat_postings`: entries of the period they are dated in, like the partial exemption's, not of
/// the purchase's own return (`filings::vat_accounts`).
pub const INPUT_VAT: &str = "input_vat";

/// A bill's input VAT changes after its tax point (`StoredExpense::input_vat_changes`), accrual basis only: VAT taken
/// back while unpaid moves from 1300 to the company's `suspended` account (1310) and back when paid; VAT the cash limit
/// takes or gives back moves between each eligible line’s cost and 1300. On the cash basis the books hold a
/// bill's input VAT only as it is paid, so these book nothing there (the return lists them as entered).
pub fn input_vat_postings(e: &StoredExpense, suspended: &str) -> Vec<Posting> {
    input_vat_postings_with(e, suspended, Default::default(), None)
}

fn input_vat_postings_with(
    e: &StoredExpense,
    suspended: &str,
    residual: (Decimal, Decimal),
    rules_from: Option<Date>,
) -> Vec<Posting> {
    let d = &e.data;
    // A capital purchase's too: the register keeps the cost of its tax point (`expense_asset`), so 1500 stays equal to
    // it and a disposal clears it.
    let reference = d.document_number.clone().unwrap_or_default();
    e.input_vat_changes_with(residual)
        .into_iter()
        .map(|c| {
            let memo = match c.reason {
                "unpaid" => "Input VAT taken back: unpaid six months after the due date",
                "bad_debt" => "Input VAT taken back: the supplier wrote the bill off",
                "paid" => "Input VAT recovered again: bill paid",
                "deferred" => "Input VAT deferred until the supplier and the supply are verified",
                "released" => "Input VAT released: supplier and supply verified",
                "credited" => "Input VAT no longer deferred: the marketplace gave the fee back",
                _ => "Input VAT and the cash payment limit",
            };
            let mut lines = vec![signed(suspended, c.suspended), signed(acct::VAT_INPUT, c.cost - c.suspended)];
            if !c.cost.is_zero() {
                // The cash limit takes or releases the entire eligible amount. Keep even
                // lines on the same account separate for CT (Arts. 32 and 33).
                // A lease's blocked tax is an expense, never its principal (as `expense_postings_since`).
                let lease = d.lease_id.is_some() && rules_from.is_none_or(|from| c.date >= from);
                for (p, vat) in d.input_vat_lines(residual) {
                    let amount = if c.cost.is_sign_positive() { -vat } else { vat };
                    let account = if lease { acct::VAT_NOT_RECOVERED.to_owned() } else { p.cost_account() };
                    lines.push(PostLine {
                        deductibility: Some(p.deductibility().to_owned()),
                        ..signed(&account, amount).with_dims(&p.dims)
                    });
                }
            }
            entry(c.date, INPUT_VAT, e.id, &reference, &format!("{memo}: {}", d.supplier_name), lines)
        })
        .collect()
}

/// Corporate Tax tags of an expense, for the P&L tax summary.
#[derive(Clone, Debug)]
pub struct ExpenseTax {
    pub deductibility: String,
    pub private_percent: Decimal,
    pub connected_person: bool,
    /// The tag of each line's account where it differs (a bill with a client dinner on one line).
    pub by_account: Vec<(String, String)>,
    /// The accounts its cost is booked to, but for a fixed asset's and an advance's: one outside the profit and loss (a
    /// lease liability) never reaches it through the purchase.
    booked_to: Vec<String>,
}

// ---------------------------------------------------------------------------
// Fixed assets
// ---------------------------------------------------------------------------

/// Stored register entry. With `expense_id` it only overlays a capitalised expense (name, residual
/// value, disposal); cost, date and useful life then come from the expense.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AssetData {
    #[serde(flatten)]
    pub terms: assets::Terms,
    pub name: String,
    pub acquired: String,
    pub cost: Decimal,
    pub residual: Decimal,
    pub useful_life_months: u32,
    pub paid_from: String,
    pub disposed: Option<String>,
    pub proceeds: Option<Decimal>,
    pub notes: Option<String>,
    /// Set by the server only (`reverse_asset`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reversal: Option<Reversal>,
    /// The reversed asset this one corrects; set by the server only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrects: Option<Uuid>,
    /// Under the capital assets scheme (docs/TAX-FILING.md "Capital assets scheme").
    pub capital_scheme: Option<crate::recovery::CapitalScheme>,
    /// Sold on an invoice; set by the server only (`sell_assets`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sale: Option<AssetSale>,
    /// Tracking dimension values of its depreciation, impairment and disposal result (B115); a capitalised purchase
    /// takes its purchase's.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: Dims,
}

/// A sale of the asset on an invoice line (docs/LEDGER.md "Selling a fixed asset"): the invoice holds the supply and
/// its VAT, the register the disposal at the invoice's tax date with the line's net as proceeds.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AssetSale {
    pub invoice_id: Uuid,
    /// The invoice's tax date.
    pub date: String,
    /// The line's net in AED.
    pub proceeds: Decimal,
    /// Credited since by credit notes, in AED.
    pub credited: Decimal,
    /// Additional consideration on debit notes. Older sales reconstruct it on their next adjustment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debited: Option<Decimal>,
    /// A credit note took the whole sale back on this day: the asset is in the register again from then.
    pub returned: Option<String>,
    /// Under the capital assets scheme: what the sale made the years left count as ("taxable" or "exempt"), kept when
    /// a credit note takes it back so the years it settled are reversed, not erased (`recovery::CapitalAsset::returned`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposal: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Asset {
    #[serde(flatten)]
    pub terms: assets::Terms,
    pub capital_vat: Decimal,
    pub id: Uuid,
    /// "manual" or "expense" (a capitalised expense; `id` is the expense id).
    pub source: &'static str,
    pub name: String,
    #[serde(serialize_with = "ymd")]
    pub acquired: Date,
    pub cost: Decimal,
    pub residual: Decimal,
    pub useful_life_months: u32,
    pub paid_from: Option<String>,
    #[serde(serialize_with = "ymd_opt")]
    pub disposed: Option<Date>,
    pub proceeds: Decimal,
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reversal: Option<Reversal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrects: Option<Uuid>,
    pub capital_scheme: Option<crate::recovery::CapitalScheme>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sale: Option<AssetSale>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: Dims,
    /// What advances applied to its bill added to its cost since, by day (`paid_ahead`): the bill posts it.
    #[serde(skip)]
    pub ahead: Vec<(Date, Decimal)>,
}

impl Asset {
    /// What `ahead` has added by the end of `day`, while it is in the register.
    fn added(&self, day: Date) -> Decimal {
        let here = |on: Date| on <= day && self.disposed.is_none_or(|end| on <= end);
        self.ahead.iter().filter(|x| here(x.0)).map(|x| x.1).sum()
    }

    /// A sale on an invoice the credit notes took back: `(sold, returned)`.
    fn returned_sale(&self) -> Option<(Date, Date)> {
        let sale = self.sale.as_ref()?;
        Some((v::parse_date(&sale.date)?, v::parse_date(sale.returned.as_deref()?)?))
    }
}

pub fn depreciation(a: &Asset) -> Vec<(Date, Decimal)> {
    a.schedule().monthly
}

/// Its entries with every income and expense line in the asset's dimensions (B115), except a sale's proceeds the
/// disposal takes back out of other income: the invoice booked them without, so a sale's disposal (and its reversal
/// when a credit note takes the sale back) tags only its gain or loss (`asset_entries`).
pub fn asset_postings(a: &Asset, basis: Basis) -> Vec<Posting> {
    let mut out = asset_entries(a, basis);
    if !a.dims.is_empty() {
        for p in out.iter_mut().filter(|p| !(p.source == "disposal" && a.sale.is_some())) {
            let pl = |l: &&mut PostLine| matches!(kind_by_code(&l.account), AccountType::Income | AccountType::Expense);
            for l in p.lines.iter_mut().filter(pl) {
                l.dims.clone_from(&a.dims);
            }
        }
    }
    out
}

fn asset_entries(a: &Asset, basis: Basis) -> Vec<Posting> {
    let mut out = Vec::new();
    let reference = a.name.clone();
    if basis == Basis::Cash {
        // A capitalised expense was already a cost when paid; a register entry is a cost when acquired.
        if let Some(from) = a.paid_from.as_deref() {
            out.push(entry(
                a.acquired,
                "fixed_asset",
                a.id,
                &reference,
                &format!("Asset acquired: {}", a.name),
                vec![PostLine::debit(acct::CAPITAL_PURCHASES, a.cost), PostLine::credit(from, a.cost)],
            ));
        }
        // Sold on an invoice, its receipts book the proceeds (`document_postings`).
        if let Some(d) = a.disposed.filter(|_| a.sale.is_none()) {
            out.push(entry(
                d,
                "disposal",
                a.id,
                &reference,
                &format!("Asset disposed: {}", a.name),
                vec![PostLine::debit(acct::BANK, a.proceeds), PostLine::credit(acct::OTHER_INCOME, a.proceeds)],
            ));
        }
        return out;
    }
    let (cost, acc, expense, _) = a.terms.accounts();
    if let Some(from) = &a.paid_from {
        out.push(entry(
            a.acquired,
            "fixed_asset",
            a.id,
            &reference,
            &format!("Asset acquired: {}", a.name),
            vec![PostLine::debit(cost, a.cost), PostLine::credit(from, a.cost)],
        ));
    }
    let plan = a.schedule();
    let schedule = plan.monthly;
    out.extend(plan.adjustments.iter().cloned());
    for (d, amount) in &schedule {
        out.push(entry(
            *d,
            "depreciation",
            a.id,
            &reference,
            &format!("Depreciation: {}", a.name),
            vec![signed(expense, *amount), signed(acc, -*amount)],
        ));
    }
    // Sold on an invoice: the invoice credited the proceeds to other income and the receivable holds the money,
    // so the disposal takes them back out of other income instead of debiting the bank.
    let sold = a.sale.as_ref().is_some_and(|x| x.returned.is_none());
    let disposal = |d: Date, proceeds: Decimal, proceeds_from: &str| {
        let accumulated: Decimal = schedule.iter().filter(|x| x.0 <= d).map(|x| x.1).sum();
        let delta = |code: &str| {
            plan.adjustments
                .iter()
                .filter(|p| p.date <= d)
                .flat_map(|p| &p.lines)
                .filter(|l| l.account == code)
                .map(|l| l.debit - l.credit)
                .sum::<Decimal>()
        };
        let accumulated = accumulated - delta(acc);
        let gross = a.cost + a.added(d) + delta(cost);
        let gain = proceeds - (gross - accumulated);
        entry(
            d,
            "disposal",
            a.id,
            &reference,
            &format!("Asset disposed: {}", a.name),
            vec![
                PostLine::debit(proceeds_from, proceeds),
                PostLine::debit(acc, accumulated),
                PostLine::credit(cost, gross),
                PostLine::credit(acct::OTHER_INCOME, gain.max(Decimal::ZERO)).with_dims(&a.dims),
                PostLine::debit(acct::OTHER_EXPENSES, (-gain).max(Decimal::ZERO)).with_dims(&a.dims),
            ],
        )
    };
    if let Some(d) = a.disposed {
        out.push(disposal(d, a.proceeds, if sold { acct::OTHER_INCOME } else { acct::BANK }));
    }
    // Taken back by a credit note: the disposal stays on its day, its reversal on the day of the credit note.
    if let (Some((on, back)), Some(sale)) = (a.returned_sale(), &a.sale) {
        let disposed = disposal(on, sale.proceeds, acct::OTHER_INCOME);
        let undo = Posting { date: back, memo: format!("Asset returned: {}", a.name), ..flipped(disposed.clone()) };
        out.extend([disposed, undo]);
    }
    out
}

struct StoredAsset {
    id: Uuid,
    expense_id: Option<Uuid>,
    data: AssetData,
    updated_at: time::OffsetDateTime,
}

async fn load_assets(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<StoredAsset>> {
    let rows = sqlx::query(
        "SELECT id, expense_id, data, updated_at FROM fixed_assets WHERE company_id = $1 ORDER BY created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(StoredAsset {
                id,
                expense_id: r.get("expense_id"),
                data: open_doc(&ctx.dek, "fixed_assets", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                updated_at: r.get("updated_at"),
            })
        })
        .collect()
}

/// The name of fixed asset `id` of the register (a manual one's id, or a capitalised purchase's): a file's link (B081).
pub(crate) async fn asset_name(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    let custom = settings(st, ctx).await?.accounts;
    let expenses: Vec<StoredExpense> =
        expenses::load_range(st, ctx, None, None).await?.into_iter().map(|e| with_role_accounts(e, &custom)).collect();
    let stored = load_assets(st, ctx).await?;
    assets(&stored, &expenses).into_iter().find(|a| a.id == id).map(|a| a.name).ok_or_else(AppError::not_found)
}

/// Capital assets of the register sold, `(date, proceeds)` (the supplies-based recovery percentage leaves them out,
/// `recovery.rs`).
fn disposals(assets: &[Asset]) -> Vec<(Date, Decimal)> {
    // Sold on an invoice, the supply is its line (`recovery::Docs::supplies` leaves it out there).
    assets.iter().filter(|a| a.sale.is_none()).filter_map(|a| Some((a.disposed?, a.proceeds))).collect()
}

/// Only the purchase lines establish use. A header can carry the first line's
/// attribution for display even when the asset has multiple distinct uses.
fn capital_use(d: &crate::expenses::ExpenseData) -> &str {
    let (mut taxable, mut exempt) = (false, false);
    for p in d.parts_at(None) {
        if p.claimable_vat_aed().is_zero() {
            continue;
        }
        match p.attribution.as_str() {
            "residual" => return "residual",
            "exempt" => exempt = true,
            _ => taxable = true,
        }
    }
    match (taxable, exempt) {
        (true, true) => "mixed",
        (true, false) => "taxable",
        (false, true) => "exempt",
        _ => &d.attribution,
    }
}

/// The register's assets under the capital assets scheme, W and Year 1's use taken from their purchase unless entered.
fn capital(assets: &[Asset], expenses: &[StoredExpense]) -> Vec<crate::recovery::CapitalAsset> {
    assets
        .iter()
        .filter_map(|a| {
            let scheme = a.capital_scheme.clone()?;
            let purchase = expenses.iter().find(|e| a.source == "expense" && e.id == a.id);
            let acquired =
                purchase.filter(|_| scheme.supply_acquisition).and_then(|e| e.data.supply_day()).unwrap_or(a.acquired);
            Some(crate::recovery::CapitalAsset {
                id: a.id,
                name: a.name.clone(),
                acquired,
                first_use: opt_day(&scheme.first_use).unwrap_or(acquired),
                input_tax: scheme.input_tax.unwrap_or_default(),
                purchase: purchase.map(|e| Box::new(e.data.clone())),
                attribution: purchase.map(|e| capital_use(&e.data).to_owned()),
                disposed: a.disposed,
                returned: a
                    .returned_sale()
                    .zip(a.sale.as_ref().and_then(|s| s.disposal.clone()))
                    .map(|((d, r), h)| (d, r, h)),
                in_group: None,
                scheme,
            })
        })
        .collect()
}

/// The expenses of `[from, to]`, the assets sold and the assets under the capital assets scheme, for `recovery::Docs`.
pub(crate) type RecoverySources = (Vec<StoredExpense>, Vec<(Date, Decimal)>, Vec<crate::recovery::CapitalAsset>);

pub(crate) async fn recovery_sources(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
) -> AppResult<RecoverySources> {
    let expenses = expenses::load_range(st, ctx, Some(from), Some(to)).await?;
    let stored = load_assets(st, ctx).await?;
    // Only a register entry carries a disposal or the scheme: just the purchases behind those, whatever their date.
    let ids: Vec<Uuid> = stored
        .iter()
        .filter(|s| s.data.disposed.is_some() || s.data.capital_scheme.is_some())
        .filter_map(|s| s.expense_id)
        .collect();
    let purchases = expenses::load_ids(st, ctx, &ids).await?;
    let register = assets(&stored, &purchases);
    let (disposals, capital) = (disposals(&register), capital(&register, &purchases));
    Ok((expenses, disposals, capital))
}

/// `409 period_locked` when replacing the register `before` with `after` would change an input tax entry
/// (`recovery::postings`: the capital assets scheme and asset sales) dated in a closed period.
async fn ensure_recovery_unlocked(
    st: &AppState,
    ctx: &CompanyCtx,
    expenses: &[StoredExpense],
    before: &[Asset],
    after: &[Asset],
) -> AppResult<()> {
    let Some(cal) = crate::filings::settings(&st.db, ctx.id).await? else { return Ok(()) };
    let s = crate::recovery::load(st, ctx).await?;
    let invoices: Vec<Stored> = invoices::load_all(st, ctx).await?.into_iter().filter(|s| s.issued()).collect();
    let income = crate::bank::income(st, ctx).await?;
    // In a VAT group the scheme's years of its days in the group are the group's (`recovery::capital_adjustments`):
    // reported by the group's return, which filing locks here too (`vat_group_periods`); also restored or registered
    // again (`vat_group::Membership`).
    let group = Some(crate::vat_group::Membership::load(st, ctx).await?.year_ends()).filter(|b| !b.is_empty());
    // Counted: two assets' identical adjustments on one day are two entries.
    let entries = |register: &[Asset]| -> BTreeMap<(Date, String), usize> {
        let (disposals, capital) = (disposals(register), capital(register, expenses));
        let docs = |capital| crate::recovery::Docs {
            assigned: None,
            invoices: invoices.iter().collect(),
            expenses,
            disposals: &disposals,
            capital,
            income: &income,
        };
        let mut out = BTreeMap::new();
        for p in crate::recovery::postings(&s, &cal, &docs(&capital), (st.filing_day)()) {
            *out.entry((p.date, format!("{:?}", p.lines))).or_insert(0) += 1;
        }
        // A year used for both is the group's percentage, of every member's purchases: compared by its use, as the
        // group's return worked it out (a change to its use or to the asset changes the group's adjustment).
        if let Some(cuts) = &group {
            let held: Vec<_> = capital
                .iter()
                .map(|a| crate::recovery::CapitalAsset { in_group: Some(cuts.clone()), ..a.clone() })
                .collect();
            for (on, mut c) in crate::recovery::capital_adjustments(&s, &cal, &docs(&held), |_| true) {
                if c.used == "residual" {
                    (c.percent, c.adjustment) = Default::default();
                }
                *out.entry((on, format!("group {c:?}"))).or_insert(0) += 1;
            }
        }
        out
    };
    let (old, new) = (entries(before), entries(after));
    let changed: Vec<Date> = old.keys().chain(new.keys()).filter(|k| old.get(*k) != new.get(*k)).map(|k| k.0).collect();
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, changed).await
}

/// `ensure_recovery_unlocked` for taking the register entry `id` out (a reversal), `replacement` entered in its place.
pub(crate) async fn ensure_scheme_kept(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    replacement: Option<Asset>,
) -> AppResult<()> {
    let expenses = expenses::load_range(st, ctx, None, None).await?;
    let register = assets(&load_assets(st, ctx).await?, &expenses);
    let schemed = |a: &Asset| a.capital_scheme.is_some();
    if !register.iter().any(|a| a.id == id && schemed(a)) && !replacement.as_ref().is_some_and(schemed) {
        return Ok(());
    }
    let after: Vec<Asset> = register.iter().filter(|a| a.id != id).cloned().chain(replacement).collect();
    ensure_recovery_unlocked(st, ctx, &expenses, &register, &after).await
}

/// The register: manual assets plus every capitalised expense (with its overlay, if any).
fn assets(stored: &[StoredAsset], expenses: &[StoredExpense]) -> Vec<Asset> {
    let manual = stored.iter().filter(|s| s.expense_id.is_none() && s.data.reversal.is_none());
    let mut out: Vec<Asset> = manual.filter_map(|s| manual_asset(s.id, &s.data)).collect();
    for e in expenses.iter().filter(|e| e.data.capitalize) {
        let overlay = stored.iter().find(|s| s.expense_id == Some(e.id)).map(|s| &s.data);
        out.extend(expense_asset(e, overlay));
    }
    out.sort_by_key(|a| a.acquired);
    out
}

fn opt_day(s: &Option<String>) -> Option<Date> {
    s.as_deref().and_then(v::parse_date)
}

fn manual_asset(id: Uuid, d: &AssetData) -> Option<Asset> {
    Some(with_sale(Asset {
        id,
        source: "manual",
        terms: d.terms.clone(),
        capital_vat: Decimal::ZERO,
        name: d.name.clone(),
        acquired: v::parse_date(&d.acquired)?,
        cost: d.cost,
        residual: d.residual,
        useful_life_months: d.useful_life_months,
        paid_from: Some(d.paid_from.clone()),
        disposed: opt_day(&d.disposed),
        proceeds: d.proceeds.unwrap_or_default(),
        notes: d.notes.clone(),
        reversal: d.reversal.clone(),
        corrects: d.corrects,
        capital_scheme: d.capital_scheme.clone(),
        sale: d.sale.clone(),
        dims: d.dims.clone(),
        ahead: Vec::new(),
    }))
}

/// An asset sold on an invoice is disposed of at its tax date with the line's net as proceeds, until a credit note
/// takes the sale back.
fn with_sale(mut a: Asset) -> Asset {
    if let Some(sale) = a.sale.as_ref().filter(|x| x.returned.is_none()) {
        (a.disposed, a.proceeds) = (v::parse_date(&sale.date), sale.proceeds);
    }
    a
}

/// Register entries reversed: manual assets, and the assets of reversed capitalised purchases.
fn reversed_assets(stored: &[StoredAsset], reversed: &[StoredExpense]) -> Vec<Asset> {
    let manual = stored.iter().filter(|s| s.expense_id.is_none() && s.data.reversal.is_some());
    let overlay = |e: &StoredExpense| stored.iter().find(|s| s.expense_id == Some(e.id)).map(|s| &s.data);
    let capital = reversed.iter().filter(|e| e.data.capitalize).filter_map(|e| expense_asset(e, overlay(e)));
    manual.filter_map(|s| manual_asset(s.id, &s.data)).chain(capital).collect()
}

/// The dates of a capitalised purchase's register entries (acquisition, depreciation, disposal): its reversal reverses
/// those up to the day it is made and removes the later ones (`derive`), and a return may be filed before its period
/// ends, so every one of them must be open.
pub(crate) async fn register_dates(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<Vec<Date>> {
    let register = if e.data.capitalize_residual && !e.data.totals().residual_vat_aed.is_zero() {
        register(&Box::pin(sources(st, ctx)).await?)
    } else {
        assets(&load_assets(st, ctx).await?, std::slice::from_ref(e))
    };
    Ok(changed_dates(register.iter().find(|a| a.id == e.id), None))
}

/// The dates of the register's entries that differ between two versions of a capitalised purchase.
pub(crate) async fn register_changes(
    st: &AppState,
    ctx: &CompanyCtx,
    before: &StoredExpense,
    after: &StoredExpense,
) -> AppResult<Vec<Date>> {
    let stored = load_assets(st, ctx).await?;
    let of = |e: &StoredExpense| assets(&stored, std::slice::from_ref(e)).into_iter().find(|a| a.id == e.id);
    Ok(changed_dates(of(before).as_ref(), of(after).as_ref()))
}

/// Under "corrections by adjusting entries only" a posted asset keeps its acquisition, depreciation and a recorded
/// disposal: only its notes change, and a disposal is recorded once (docs/LEDGER.md).
fn posted_changed(before: &Asset, after: &Asset) -> bool {
    let recorded = before.disposed.is_some();
    // Under the capital assets scheme a change of use and the first disposal's treatment record what happens next
    // (Executive Regulation Art. 58(6), (12)), not a correction; the period locks still guard them.
    let treated = recorded && before.capital_scheme.as_ref().is_some_and(|c| c.disposal.is_some());
    // So does a first transfer with a business (Art. 58(13)).
    let passed = before.capital_scheme.as_ref().is_some_and(|c| c.transferred.is_some());
    // Tag, location and custodian post nothing (its dimensions do: they stay); the next production month, impairment or partial retirement is a
    // new entry, recorded like a first disposal, while those already there stay as they are.
    let entered = |list: &[assets::Change], n: usize| {
        list.iter().take(n).map(|c| assets::Change { date: c.date.clone(), amount: c.amount.normalize() }).collect()
    };
    let keep = |a: &Asset| Asset {
        notes: None,
        terms: assets::Terms {
            tag: None,
            location: None,
            custodian: None,
            rate: a.terms.rate.map(|r| r.normalize()),
            total_units: a.terms.total_units.map(|u| u.normalize()),
            production: entered(&a.terms.production, before.terms.production.len()),
            impairments: entered(&a.terms.impairments, before.terms.impairments.len()),
            partial_disposals: entered(&a.terms.partial_disposals, before.terms.partial_disposals.len()),
            ..a.terms.clone()
        },
        cost: a.cost.normalize(),
        residual: a.residual.normalize(),
        disposed: a.disposed.filter(|_| recorded),
        proceeds: if recorded { a.proceeds.normalize() } else { Decimal::ZERO },
        capital_scheme: a.capital_scheme.clone().map(|c| crate::recovery::CapitalScheme {
            uses: Vec::new(),
            disposal: c.disposal.filter(|_| treated),
            transferred: c.transferred.filter(|_| passed),
            ..c
        }),
        ..a.clone()
    };
    json!(keep(before)) != json!(keep(after))
}

fn expense_asset(e: &StoredExpense, overlay: Option<&AssetData>) -> Option<Asset> {
    let acquired = e.data.tax_point()?;
    Some(with_sale(Asset {
        id: e.id,
        source: "expense",
        terms: assets::Terms {
            class_id: e.data.class_id,
            class: e.data.asset_class.clone(),
            ..overlay.map(|o| o.terms.clone()).unwrap_or_default()
        },
        capital_vat: Decimal::ZERO,
        name: overlay
            .map(|o| o.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("{}: {}", e.data.supplier_name, e.data.description)),
        acquired,
        cost: expense_cost(e),
        residual: overlay.map(|o| o.residual).unwrap_or_default(),
        useful_life_months: e.data.useful_life_months.unwrap_or(0),
        paid_from: None,
        disposed: overlay.and_then(|o| opt_day(&o.disposed)),
        proceeds: overlay.and_then(|o| o.proceeds).unwrap_or_default(),
        notes: overlay.and_then(|o| o.notes.clone()),
        reversal: e.data.reversal.clone(),
        corrects: None,
        capital_scheme: overlay.and_then(|o| o.capital_scheme.clone()),
        sale: overlay.and_then(|o| o.sale.clone()),
        dims: overlay
            .map(|o| o.dims.clone())
            .filter(|x| !x.is_empty())
            .or_else(|| e.data.parts().into_iter().next().map(|p| p.dims))
            .unwrap_or_default(),
        ahead: paid_ahead(e)
            .iter()
            .map(|a| (a.day.max(acquired), a.added.iter().sum::<Decimal>()))
            .filter(|x| !x.1.is_zero())
            .collect(),
    }))
}

/// Dates whose entries differ between two versions of an asset on either basis (names and notes aside):
/// the acquisition, the depreciation months and the disposal a change reaches, for the period lock.
fn changed_dates(before: Option<&Asset>, after: Option<&Asset>) -> Vec<Date> {
    let entries = |a: Option<&Asset>| -> std::collections::BTreeSet<(Date, &'static str, String)> {
        a.into_iter()
            .flat_map(|a| [Basis::Accrual, Basis::Cash].into_iter().flat_map(move |b| asset_postings(a, b)))
            .map(|p| (p.date, p.source, format!("{:?}", p.lines)))
            .collect()
    };
    let (old, new) = (entries(before), entries(after));
    old.symmetric_difference(&new).map(|e| e.0).collect()
}

// ---------------------------------------------------------------------------
// Manual journals
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct JournalLine {
    pub account: String,
    pub debit: Decimal,
    pub credit: Decimal,
    /// Tracking dimension values (B115): an accrual or a reclassification in a cost centre or branch.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: Dims,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct JournalData {
    pub date: String,
    pub reference: Option<String>,
    pub memo: String,
    pub lines: Vec<JournalLine>,
    /// The journal this one reverses (journals are never deleted, only reversed).
    pub reverses: Option<Uuid>,
    /// Made with `reverses` by a recurring journal (an accrual reversed on the 1st, B090): it posts with that one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_reversal: bool,
}

impl JournalData {
    pub(crate) fn validate(&self, chart: &Chart) -> AppResult<Date> {
        let mut e = Errors::default();
        let date = v::parse_date(&self.date);
        if date.is_none() {
            e.add("date", if self.date.is_empty() { "required" } else { "invalid_date" });
        }
        e.text("memo", &self.memo, 1, 300);
        e.opt_text("reference", &self.reference, 100);
        if self.lines.len() < 2 || self.lines.len() > 100 {
            e.add("lines", "out_of_range");
        }
        let max = Decimal::from(1_000_000_000_000_i64);
        for (i, l) in self.lines.iter().enumerate() {
            if !chart.0.contains_key(&l.account) {
                e.add(format!("lines.{i}.account"), "invalid");
            }

            e.decimal(&format!("lines.{i}.debit"), l.debit, Decimal::ZERO, max, 2);
            e.decimal(&format!("lines.{i}.credit"), l.credit, Decimal::ZERO, max, 2);
            if l.debit.is_zero() == l.credit.is_zero() {
                e.add(format!("lines.{i}.debit"), "one_side");
            }
        }
        // Saturating: an amount beyond the limit is already refused above, and must not overflow the sum first.
        let (dr, cr) = self
            .lines
            .iter()
            .fold((Decimal::ZERO, Decimal::ZERO), |(d, c), l| (d.saturating_add(l.debit), c.saturating_add(l.credit)));
        if dr != cr || dr.is_zero() {
            e.add("lines", "unbalanced");
        }
        e.finish()?;
        Ok(date.expect("validated"))
    }
}

impl JournalData {
    /// Checks the lines' dimension values (`dimensions::check`), each income and expense line naming the dimensions
    /// required on journals.
    pub(crate) async fn check_dims(&self, st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
        if self.lines.is_empty() {
            return Ok(());
        }
        let (all, chart) = (crate::dimensions::load(st, ctx).await?, Chart::load(st, ctx).await?);
        let mut e = Errors::default();
        for (i, l) in self.lines.iter().enumerate() {
            let pl = matches!(chart.get(&l.account).kind, AccountType::Income | AccountType::Expense);
            crate::dimensions::check(&all, &l.dims, &format!("lines.{i}.dims"), pl.then_some("journals"), &mut e);
        }
        e.finish()
    }

    /// A manual journal may not post to the VAT accounts (1300, 2100): the VAT return reads documents, so VAT booked
    /// by a journal would be in the books and in no return (docs/LEDGER.md "Journals"). Reversing an older journal
    /// stays possible, and one opening journal may bring over the VAT of earlier periods (`post_journal`).
    pub(crate) fn refuse_vat_accounts(&self) -> AppResult<()> {
        let mut e = Errors::default();
        for (i, l) in self.lines.iter().enumerate() {
            if [acct::VAT_INPUT, acct::VAT_OUTPUT].contains(&l.account.as_str()) {
                e.add(format!("lines.{i}.account"), "vat_account");
            }
        }
        e.finish()
    }
}

pub struct Journal {
    pub id: Uuid,
    pub data: JournalData,
    pub created_at: time::OffsetDateTime,
}

/// Every journal, posted or not (`posted_journals`).
pub(crate) async fn all_journals(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<Vec<Journal>> {
    let rows = sqlx::query("SELECT id, data, created_at FROM journals WHERE company_id = $1 ORDER BY created_at")
        .bind(ctx.id)
        .fetch_all(db)
        .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Journal {
                id,
                data: open_doc(&ctx.dek, "journals", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                created_at: r.get("created_at"),
            })
        })
        .collect()
}

/// The journals in the books: not those waiting for approval or rejected (`approvals::unposted`), nor the automatic
/// reversal of one of them (a recurring accrual's), which posts with it.
async fn load_journals(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Journal>> {
    // The request and any automatic reversal are inserted with the journal. See all three or none.
    let mut tx = ctx.snapshot(&st.db).await?;
    let unposted = crate::approvals::unposted(&mut tx, ctx.id).await?;
    let mut all = all_journals(&mut *tx, ctx).await?;
    tx.commit().await?;
    if !unposted.is_empty() {
        all.retain(|j| !unposted.contains(&j.id) && !j.data.reverses.is_some_and(|r| unposted.contains(&r)));
    }
    Ok(all)
}

/// `409 period_locked` unless journal `id` and its automatic reversal, which approving it posts, are dated in open days.
pub(crate) async fn ensure_journal_open(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let all = all_journals(&st.db, ctx).await?;
    if !all.iter().any(|j| j.id == id) {
        return Err(AppError::not_found());
    }
    let posted = all.iter().filter(|j| j.id == id || (j.data.reverses == Some(id) && j.data.auto_reversal));
    ensure_journals_open(st, ctx, &posted.map(|j| &j.data).collect::<Vec<_>>()).await
}

/// A journal waits for no VAT return but one its VAT accounts are reconciled with: beside them (depreciation, an accrual,
/// a year-end adjustment) only closed books refuse its day.
async fn ensure_journals_open(st: &AppState, ctx: &CompanyCtx, journals: &[&JournalData]) -> AppResult<()> {
    let suspended = role_code(&settings(st, ctx).await?.accounts, acct::VAT_SUSPENDED);
    let vat = |j: &JournalData| {
        let vat = |c: &str| c == acct::VAT_INPUT || c == acct::VAT_OUTPUT || suspended.as_deref() == Some(c);
        j.lines.iter().any(|l| vat(&l.account))
    };
    let days = |tax: bool| {
        journals.iter().filter(move |j| vat(j) || !tax).filter_map(|j| v::parse_date(&j.date)).collect::<Vec<_>>()
    };
    crate::filings::ensure_books_open(&st.db, ctx.id, days(false)).await?;
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, days(true)).await
}

/// Manual journals (a member's, the assistant's or MCP's) dated in `[from, to]` that credit an income account: income
/// no VAT return box reads, since the return reads documents (`filings` check `income_outside_documents`). Opening
/// balances, accruals and reclassifications credit income legitimately, so they are flagged for review, not refused.
pub(crate) async fn income_journals(st: &AppState, ctx: &CompanyCtx, from: Date, to: Date) -> AppResult<Vec<Uuid>> {
    let chart = Chart::load(st, ctx).await?;
    Ok(load_journals(st, ctx)
        .await?
        .into_iter()
        .filter(|j| v::parse_date(&j.data.date).is_some_and(|d| from <= d && d <= to))
        .filter(|j| {
            j.data.lines.iter().any(|l| l.credit > Decimal::ZERO && chart.get(&l.account).kind == AccountType::Income)
        })
        .map(|j| j.id)
        .collect())
}

/// Moves the opening of a company from day `from` to `to` (`opening::change_cutover`): each journal in the books dated on
/// that cut-over, where nothing else was yet, is reversed on its day and entered again on the right one. How many.
pub(crate) async fn move_openings(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
) -> AppResult<usize> {
    let all = load_journals(st, ctx).await?;
    let reversed: std::collections::HashSet<Uuid> = all.iter().filter_map(|j| j.data.reverses).collect();
    let requests = crate::approvals::latest(st, ctx, &["journal"]).await?;
    let mut waiting = all_journals(&mut *tx, ctx).await?;
    waiting.retain(|j| requests.get(&j.id).is_some_and(|r| r.status == "pending"));
    let day = from.to_string();
    let openings = all.iter().filter(|j| j.data.date == day && j.data.reverses.is_none() && !reversed.contains(&j.id));
    let mut n = 0;
    for j in openings {
        // Approved later, it would reverse this journal a second time.
        if waiting.iter().any(|w| w.data.reverses == Some(j.id)) {
            let name = j.data.reference.as_deref().filter(|r| !r.trim().is_empty()).unwrap_or(&j.data.memo);
            return Err(AppError::conflict(
                "cutover_reversal",
                format!("A reversal of this opening journal waits for approval; approve or reject it first: {name}"),
            ));
        }
        let copy = JournalData { date: to.to_string(), ..j.data.clone() };
        for data in [reversal_of(j, day.clone()), copy] {
            let id = Uuid::now_v7();
            let sealed = crate::chain::seal(&mut *tx, ctx, "journals", id, &data).await?;
            sqlx::query("INSERT INTO journals (id, company_id, data) VALUES ($1, $2, $3)")
                .bind(id)
                .bind(ctx.id)
                .bind(sealed)
                .execute(&mut *tx)
                .await?;
            crate::review::consider_in(&mut *tx, ctx, "journal", id, Some("import")).await?;
            ctx.audit_tx(&mut *tx, "ledger.journal_created", json!({ "journal_id": id, "date": data.date })).await?;
        }
        n += 1;
    }
    Ok(n)
}

/// The day of the company's first opening journal typed by hand and not reversed: equity with receivables, payables, VAT
/// or earnings of earlier years (3100 in credit), which a new business has none of. `filings::cut_over` asks that nothing of
/// the company's own comes before it.
pub(crate) async fn opening_journal(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Date>> {
    let all = load_journals(st, ctx).await?;
    let reversed: std::collections::HashSet<Uuid> = all.iter().filter_map(|j| j.data.reverses).collect();
    let opening = |j: &&Journal| {
        let carried = |l: &JournalLine| match l.account.as_str() {
            acct::RECEIVABLES | acct::PAYABLES | acct::VAT_INPUT | acct::VAT_OUTPUT => true,
            acct::RETAINED_EARNINGS => l.credit > Decimal::ZERO,
            _ => false,
        };
        j.data.lines.iter().any(|l| l.account.starts_with('3')) && j.data.lines.iter().any(carried)
    };
    Ok(all
        .iter()
        .filter(|j| j.data.reverses.is_none() && !reversed.contains(&j.id))
        .filter(opening)
        .filter_map(|j| v::parse_date(&j.data.date))
        .min())
}

fn journal_posting(j: &Journal) -> Option<Posting> {
    Some(Posting {
        date: v::parse_date(&j.data.date)?,
        source: "journal",
        source_id: Some(j.id),
        reference: j.data.reference.clone().unwrap_or_default(),
        memo: j.data.memo.clone(),
        lines: j
            .data
            .lines
            .iter()
            .map(|l| PostLine {
                bank_line: None,
                transfer: None,
                account: l.account.clone(),
                debit: l.debit,
                credit: l.credit,
                fcy: None,
                dims: l.dims.clone(),
                deductibility: None,
                taken_by: None,
            })
            .collect(),
    })
}

/// A member's journal, checked and inserted. The VAT accounts are refused but in the company's opening journal: dated on
/// the cut-over, before any document, booked bank line or return of its own, and once (until that one is reversed).
async fn post_journal(st: &AppState, ctx: &CompanyCtx, data: &JournalData) -> AppResult<(Uuid, bool)> {
    let date = data.validate(&Chart::load(st, ctx).await?)?;
    let vat = data.refuse_vat_accounts();
    data.check_dims(st, ctx).await?;
    let Err(refused) = vat else { return insert_journal(st, ctx, data, None).await };
    // Held through the insert: a second one at once would pass the check too.
    let lease = crate::try_lock(&st.db, &format!("opening-vat:{}", ctx.id))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "Another opening journal is being posted"))?;
    let done = match may_bring_vat(st, ctx, date).await {
        Ok(true) => insert_journal(st, ctx, data, None).await,
        Ok(false) => Err(refused),
        Err(e) => Err(e),
    };
    lease.release().await;
    done
}

/// Whether an opening journal dated `date` may still bring over VAT (`post_journal`).
async fn may_bring_vat(st: &AppState, ctx: &CompanyCtx, date: Date) -> AppResult<bool> {
    let banked = crate::bank::postings(st, ctx).await?.iter().any(|p| p.date <= date);
    Ok(!banked && crate::opening::refused(st, ctx, date).await.is_ok() && !vat_journal(st, ctx).await?)
}

/// Whether a journal holds VAT on 1300 or 2100: one in the books or waiting for approval, and not reversed.
async fn vat_journal(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    let requests = crate::approvals::latest(st, ctx, &["journal"]).await?;
    let mut all = all_journals(&st.db, ctx).await?;
    all.retain(|j| requests.get(&j.id).is_none_or(|r| r.status != "rejected"));
    let reversed: std::collections::HashSet<Uuid> = all
        .iter()
        .filter(|j| requests.get(&j.id).is_none_or(|r| r.status == "approved"))
        .filter_map(|j| j.data.reverses)
        .collect();
    let holds = |j: &Journal| j.data.reverses.is_none() && j.data.refuse_vat_accounts().is_err();
    Ok(all.iter().any(|j| holds(j) && !reversed.contains(&j.id)))
}

/// Inserts a journal (with its automatic reversal, a recurring accrual's). `(id, true)`: it waits for approval
/// (`approvals`) and does not post until approved.
pub(crate) async fn insert_journal(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &JournalData,
    reversal: Option<&JournalData>,
) -> AppResult<(Uuid, bool)> {
    let mut tx = ctx.begin(&st.db).await?;
    let (id, pending) = insert_journal_in(st, ctx, &mut tx, data, reversal).await?;
    tx.commit().await?;
    if pending {
        let amount: Decimal = data.lines.iter().map(|l| l.debit).sum();
        crate::approvals::notify_submitted(st, ctx, "journal", &data.memo, amount).await;
    }
    Ok((id, pending))
}

/// `insert_journal` in the caller's transaction (a recurring journal's run claims its date in it); the caller emails
/// the approvers once committed.
pub(crate) async fn insert_journal_in(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    data: &JournalData,
    reversal: Option<&JournalData>,
) -> AppResult<(Uuid, bool)> {
    // A bank account might have been removed between validation and this transaction's company lock.
    if data.lines.iter().any(|l| crate::bank::bank_code_ok(&l.account)) {
        data.validate(&Chart::load(st, ctx).await?)?;
    }
    // A closed period stays: corrections are dated in an open one (docs/LEDGER.md "Amendments").
    ensure_journals_open(st, ctx, &[Some(data), reversal].into_iter().flatten().collect::<Vec<_>>()).await?;
    let amount: Decimal = data.lines.iter().map(|l| l.debit).sum();
    let pending = crate::approvals::needed(st, ctx, "journal", amount).await?;
    let id = Uuid::now_v7();
    // A journal is posted once and never changed: its content goes into the posting chain (B159).
    let sealed = crate::chain::seal(&mut *tx, ctx, "journals", id, data).await?;
    sqlx::query("INSERT INTO journals (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(sealed)
        .execute(&mut *tx)
        .await?;
    crate::review::consider_in(tx, ctx, "journal", id, None).await?;
    ctx.audit_tx(tx, "ledger.journal_created", json!({ "journal_id": id, "date": data.date })).await?;
    if let Some(r) = reversal {
        let rid = Uuid::now_v7();
        let r = JournalData { reverses: Some(id), auto_reversal: true, ..r.clone() };
        let sealed = crate::chain::seal(&mut *tx, ctx, "journals", rid, &r).await?;
        sqlx::query("INSERT INTO journals (id, company_id, data) VALUES ($1, $2, $3)")
            .bind(rid)
            .bind(ctx.id)
            .bind(sealed)
            .execute(&mut *tx)
            .await?;
        crate::review::consider_in(tx, ctx, "journal", rid, Some("rule")).await?;
        ctx.audit_tx(tx, "ledger.journal_created", json!({ "journal_id": rid, "date": r.date })).await?;
    }
    if pending {
        let doc = crate::approvals::Submitted { label: data.memo.clone(), amount_aed: amount, ..Default::default() };
        crate::approvals::submit(tx, ctx, "journal", id, &doc).await?;
    }
    Ok((id, pending))
}

// ---------------------------------------------------------------------------
// All postings
// ---------------------------------------------------------------------------

/// From which day each set of posting rules holds: entries are derived again on each read, so those before it keep the
/// rules in force when their books were closed or their returns approved. `None`: always.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Rules {
    /// Migration 0540: settlements, chargebacks, provisions paid and leases.
    pub settled: Option<Date>,
    /// Migration 0990: credit notes and advances on the cash basis, credit applied to or from a document brought over and
    /// asset sales in the cash flows with it, the currency of documents brought over, purchases paid on a later day, loan
    /// interest accrued beyond what the bank charged (cash basis), input
    /// VAT deferred by a VAT group's periods, and what stock is worth (`items::Links`).
    pub credited: Option<Date>,
}

pub(crate) async fn rules(st: &AppState, ctx: &CompanyCtx) -> AppResult<Rules> {
    let (settled, mut credited): (Option<Date>, Option<Date>) =
        sqlx::query_as("SELECT ledger_rules_from, ledger_rules2_from FROM companies WHERE id = $1")
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    // The column knows the company's own returns and closed books; a year its Tax Group filed is in the group's sealed
    // record, and comes into the column with the first look at the books. A row somebody holds now is left to the next one.
    let filed = crate::tax_group::filed_before_credited(st, ctx).await?;
    if filed > credited {
        credited = filed;
        sqlx::query(
            "UPDATE companies SET ledger_rules2_from = $2 WHERE id = \
             (SELECT id FROM companies WHERE id = $1 FOR NO KEY UPDATE SKIP LOCKED)",
        )
        .bind(ctx.id)
        .bind(filed)
        .execute(&st.db)
        .await?;
    }
    Ok(Rules { settled, credited })
}

/// The source data the books are derived from, loaded once for any number of bases.
pub struct Sources {
    rules: Rules,
    filing_day: Date,
    residual: crate::recovery::Residual,
    /// `residual` is a VAT group return's (`InGroup`).
    group: bool,
    closed_capital_vat: BTreeMap<Uuid, Decimal>,
    invoices: Vec<Stored>,
    expenses: Vec<StoredExpense>,
    /// Reversed purchases: out of `expenses`, their entries and the reversal stay in the books.
    reversed: Vec<StoredExpense>,
    assets: Vec<StoredAsset>,
    journals: Vec<Journal>,
    /// Module postings with the only basis each belongs to (`None`: both).
    module: Vec<(Option<Basis>, Posting)>,
    /// The company's own accounts: where its role accounts are (`role_code`).
    custom: Vec<CustomAccount>,
    /// The VAT calendar and input tax apportionment settings, when the calendar is set, with the income booked from
    /// bank lines (`recovery::postings`).
    recovery: Option<Box<(crate::filings::Settings, crate::recovery::Settings, Vec<crate::bank::Income>)>>,
    /// Revaluation runs (B063) and, when there are any, the foreign-currency accounts they revalue.
    runs: Vec<crate::fx::Run>,
    fx_accounts: Vec<crate::bank::FxAccount>,
    /// What the statements split 2610 by (`facilities::Loans::principal`).
    loans: crate::facilities::Loans,
}

pub async fn sources(st: &AppState, ctx: &CompanyCtx) -> AppResult<Sources> {
    sources_in_group(st, ctx, None).await
}

/// A VAT group member's books as its group's return reads them (`Books::load_in_group`): the representative filing it,
/// the member's membership and the return's allocation of residual input tax (`filings::group_inputs`).
pub(crate) type InGroup<'a> = (&'a CompanyCtx, &'a crate::vat_group::Member, &'a crate::recovery::Residual);

/// `sources` for a VAT group member when loaded by its representative (`group`): deferred input VAT uses the group's
/// setting and filed returns (`filings::deferrals`), and residual input tax the group's allocation, not the member's own
/// percentage: later changes, the period-end move to 7260 and the share capitalised
/// (`recovery::postings_net_of_assets`, `register`).
pub(crate) async fn sources_in_group(
    st: &AppState,
    ctx: &CompanyCtx,
    group: Option<InGroup<'_>>,
) -> AppResult<Sources> {
    let rules = rules(st, ctx).await?; // first: what is loaded below reads its day from the company
    let LedgerSettings { accounts: custom, closed_capital_vat, .. } = settings(st, ctx).await?;
    // Input VAT deferred until verified sits in 1310 until released (B177; `filings::deferrals`). The representative's
    // own periods in the group are its own.
    let filer = group.map(|(rep, m, r)| (rep, m, &r.group_supplies[..]));
    let windows = Box::pin(crate::filings::deferrals(st, ctx, filer)).await?;
    let booked = |list: Vec<StoredExpense>| {
        list.into_iter()
            .map(|mut e| {
                e.deferral = windows.get(&e.id).cloned();
                with_role_accounts(e, &custom)
            })
            .collect()
    };
    let runs = crate::fx::runs(st, ctx).await?;
    let mut module = registry::module_postings(st, ctx).await?;
    module.extend(leases::postings(st, ctx, &custom).await?.into_iter().map(|p| (Some(Basis::Accrual), p)));
    let mut src = Sources {
        rules,
        filing_day: (st.filing_day)(),
        residual: Default::default(),
        group: false,
        closed_capital_vat,
        runs,
        fx_accounts: Vec::new(),
        loans: Box::pin(crate::facilities::Loans::load(st, ctx)).await?,
        invoices: invoices::load_all(st, ctx).await?.into_iter().filter(|s| s.issued()).collect(),
        expenses: booked(expenses::load_range(st, ctx, None, None).await?),
        reversed: booked(expenses::load_reversed(st, ctx).await?),
        assets: load_assets(st, ctx).await?,
        journals: load_journals(st, ctx).await?,
        module,
        custom,
        // Boxed: the books are loaded deep inside the assistant's and MCP's own futures.
        recovery: Box::pin(async {
            match crate::filings::settings(&st.db, ctx.id).await? {
                Some(cal) => Ok::<_, AppError>(Some(Box::new((
                    cal,
                    crate::recovery::load(st, ctx).await?,
                    crate::bank::income(st, ctx).await?,
                )))),
                None => Ok(None),
            }
        })
        .await?,
    };
    if !src.runs.is_empty() {
        src.fx_accounts = crate::bank::fx_accounts(st, ctx, Some(&src)).await?;
    }
    if let Some((_, _, residual)) = group {
        (src.residual, src.group) = (residual.clone(), true);
    } else if let Some((cal, s, income)) = src.recovery.as_deref() {
        src.residual =
            Box::pin(residual_of(st, ctx, (cal, s, income), &src.invoices, &src.expenses, &src.assets)).await?;
    }
    Ok(src)
}

/// What each purchase's own VAT period recovered of its residual input tax, as the books use it (`sources`): for the
/// input VAT changes `listed` purchases show (`expenses::vat_context`), with the deferrals `windows` set. Only the VAT
/// periods holding them are worked out, from their own purchases; their supplies are read only on the supplies basis
/// (tax years from October 2027), whose percentage needs them.
pub(crate) async fn residual(
    st: &AppState,
    ctx: &CompanyCtx,
    windows: &HashMap<Uuid, expenses::Deferral>,
    listed: &[&StoredExpense],
) -> AppResult<crate::recovery::Residual> {
    let Some(cal) = crate::filings::settings(&st.db, ctx.id).await? else { return Ok(Default::default()) };
    let s = crate::recovery::load(st, ctx).await?;
    let period = |d: Date| crate::filings::vat_period(&cal, d).end;
    let ends: std::collections::BTreeSet<Date> = listed.iter().filter_map(|e| e.data.tax_point()).map(period).collect();
    let Some(&last) = ends.last() else { return Ok(Default::default()) };
    // A tax point is never before the purchase's date: these hold every purchase of those periods.
    let mut expenses = expenses::load_range(st, ctx, None, Some(last)).await?;
    expenses.retain(|e| e.data.tax_point().is_some_and(|d| ends.contains(&period(d))));
    for e in &mut expenses {
        e.deferral = windows.get(&e.id).cloned();
    }
    let (mut invoices, mut income, mut stored) = (Vec::new(), Vec::new(), Vec::new());
    if ends.iter().any(|end| crate::recovery::on_supplies_basis(&s, &cal, *end)) {
        invoices = invoices::load_all(st, ctx).await?.into_iter().filter(|s| s.issued()).collect();
        income = crate::bank::income(st, ctx).await?;
        stored = load_assets(st, ctx).await?;
    }
    Box::pin(residual_of(st, ctx, (&cal, &s, &income), &invoices, &expenses, &stored)).await
}

async fn residual_of(
    st: &AppState,
    ctx: &CompanyCtx,
    (cal, s, income): (&crate::filings::Settings, &crate::recovery::Settings, &[crate::bank::Income]),
    invoices: &[Stored],
    expenses: &[StoredExpense],
    stored: &[StoredAsset],
) -> AppResult<crate::recovery::Residual> {
    let sales = disposals(&assets(stored, expenses));
    let docs = crate::recovery::Docs {
        assigned: None,
        invoices: invoices.iter().filter(|i| crate::filings::in_returns(i)).collect(),
        expenses,
        disposals: &sales,
        capital: &[],
        income,
    };
    crate::filings::residual_bills(st, ctx, s, cal, &docs).await
}

// IAS 16.16(a): only acquisition-period residual VAT is part of cost. Later scheme and wash-up entries stay on 7260.
fn register(src: &Sources) -> Vec<Asset> {
    let mut list = assets(&src.assets, &src.expenses);
    let Some((cal, s, income)) = src.recovery.as_deref() else { return list };
    let sales = disposals(&list);
    let docs = crate::recovery::Docs {
        assigned: None,
        invoices: src.invoices.iter().collect(),
        expenses: &src.expenses,
        disposals: &sales,
        capital: &[],
        income,
    };
    let mut percentages = BTreeMap::new();
    for e in src.expenses.iter().filter(|e| e.data.capitalize && e.data.capitalize_residual && e.imported.is_none()) {
        let residual = e.data.totals().residual_vat_aed;
        if residual.is_zero() {
            continue;
        }
        let Some(a) = list.iter_mut().find(|a| a.id == e.id) else { continue };
        // The part of its period the return reporting it covers (`recovery::period_part`).
        let p = crate::recovery::period_part(s, cal, a.acquired);
        let mut percent = || {
            *percentages
                .entry(p.start)
                .or_insert_with(|| crate::recovery::period(s, cal, &docs, p.start, p.end).percent)
        };
        // In a VAT group's books, what the group's return recovered of it.
        let pooled = src
            .residual
            .recovered
            .get(&e.id)
            .filter(|_| src.group || src.residual.pooled.contains(&e.id))
            .map(|(box9, box10)| box9 + box10);
        a.capital_vat = src.closed_capital_vat.get(&e.id).copied().unwrap_or_else(|| {
            residual - pooled.unwrap_or_else(|| round2(residual * percent() / Decimal::ONE_HUNDRED))
        });
        a.cost += a.capital_vat;
    }
    list
}

/// Every posting on `basis`, sorted by date.
pub fn derive(src: &Sources, basis: Basis) -> Vec<Posting> {
    derive_postings(src, basis, false)
}

fn derive_postings(src: &Sources, basis: Basis, group: bool) -> Vec<Posting> {
    let docs = src.invoices.iter().map(|s| (s.id, s)).collect();
    let mut out: Vec<Posting> =
        src.invoices.iter().flat_map(|s| invoice_postings_since(s, basis, src.rules, &docs)).collect();
    let suspended = role_code(&src.custom, acct::VAT_SUSPENDED).unwrap_or_else(|| acct::VAT_SUSPENDED.into());
    let purchases: HashMap<Uuid, &StoredExpense> = src.expenses.iter().map(|e| (e.id, e)).collect();
    let credits = Credits { from: src.rules.credited, purchase: &|id| purchases.get(&id).copied() };
    let with_vat = |e: &StoredExpense| {
        let mut p = expense_with_suspension(e, basis, &suspended, src.rules.settled, &credits);
        if basis == Basis::Accrual {
            p.extend(input_vat_postings_with(e, &suspended, src.residual.of(e.id), src.rules.settled));
        }
        p
    };
    out.extend(src.expenses.iter().flat_map(with_vat));
    out.extend(src.reversed.iter().flat_map(|e| with_reversal(with_vat(e))));
    let register = register(src);
    let mut capitalised = BTreeMap::new();
    if basis == Basis::Accrual
        && let Some((cal, s, _)) = src.recovery.as_deref()
    {
        for a in register.iter().filter(|a| !a.capital_vat.is_zero()) {
            let end = crate::recovery::period_part(s, cal, a.acquired).end;
            out.push(entry(
                a.acquired,
                "capital_vat",
                a.id,
                &a.name,
                "Non-recoverable purchase VAT",
                vec![
                    PostLine::debit(a.terms.accounts().0, a.capital_vat),
                    PostLine::credit(acct::VAT_INPUT, a.capital_vat),
                ],
            ));
            *capitalised.entry(end).or_insert(Decimal::ZERO) += a.capital_vat;
        }
    }
    out.extend(register.iter().flat_map(|a| asset_postings(a, basis)));
    let reversed = reversed_assets(&src.assets, &src.reversed);
    // Nothing after the reversal: a reversed asset is not depreciated for the months it is out of the register.
    out.extend(reversed.iter().flat_map(|a| {
        let until = a.reversal.as_ref().and_then(Reversal::on);
        with_reversal(asset_postings(a, basis).into_iter().filter(|p| until.is_none_or(|u| p.date <= u)).collect())
    }));
    out.extend(src.journals.iter().filter_map(journal_posting));
    out.extend(src.module.iter().filter(|(b, _)| b.is_none_or(|b| b == basis)).map(|(_, p)| p.clone()));
    if let Some((cal, s, income)) = src.recovery.as_deref() {
        let (disposals, capital) = (disposals(&register), capital(&register, &src.expenses));
        let invoices = src.invoices.iter().collect();
        let docs = crate::recovery::Docs {
            assigned: Some(&src.residual),
            invoices,
            expenses: &src.expenses,
            disposals: &disposals,
            capital: &capital,
            income,
        };
        out.extend(crate::recovery::postings_net_of_assets(
            s,
            cal,
            &docs,
            src.filing_day,
            match basis {
                Basis::Accrual => crate::recovery::PostingBasis::Accrual(&capitalised),
                Basis::Cash => crate::recovery::PostingBasis::Cash(src.rules),
            },
            &src.residual,
            src.group,
        ));
    }
    // Unrealised exchange differences are an accrual measure (IAS 21.23): the cash basis books money only.
    if basis == Basis::Accrual {
        out.extend(revaluations(src, group));
    }
    out.sort_by_key(|p| p.date);
    if basis == Basis::Cash {
        // Each payment can clear gratuity, pension, savings contributions and loan interest once.
        let role = |c: &str| role_code(&src.custom, c).unwrap_or_else(|| c.into());
        bank_advances(&mut out, &role(acct::SUPPLIER_ADVANCES), src.rules.credited);
        let accounts = [
            (acct::GRATUITY_PROVISION.into(), acct::GRATUITY.into()),
            (role(acct::PENSION_PAYABLE), role(acct::PENSION_EMPLOYER)),
            (role(acct::SCHEME_PAYABLE), acct::GRATUITY.into()),
            (role(acct::ACCRUED_INTEREST), role(acct::INTEREST_EXPENSE)),
        ];
        cash_provisions(&mut out, accounts, src.rules);
        let roles = [acct::PENSION_PAYABLE, acct::PENSION_EMPLOYER, acct::EMPLOYEE_ADVANCES].map(role);
        pension_claims(&mut out, &src.module, &roles, src.rules.credited);
    }
    out
}

/// Cash books: money a bank line pays into 1450 without a purchase is a cost of its day like an advance recorded as one
/// (`Credits::expensed`), and money a supplier gives back takes the cost back, after what 1450 still holds from before the
/// rule. Journals post as written.
fn bank_advances(out: &mut [Posting], advances: &str, rules_from: Option<Date>) {
    let mut held = Decimal::ZERO;
    for p in out {
        let moved: Decimal = p.lines.iter().filter(|l| l.account == advances).map(|l| l.debit - l.credit).sum();
        held += moved;
        if p.source != "bank" || moved.is_zero() || rules_from.is_some_and(|from| p.date < from) {
            continue;
        }
        let stays = moved.clamp(-(held - moved).max(Decimal::ZERO), Decimal::ZERO);
        let cost = moved - stays;
        if !cost.is_zero() {
            held -= cost;
            p.lines.extend([signed(acct::OTHER_EXPENSES, cost), signed(advances, -cost)]);
        }
    }
}

/// Cash books expense a provision when paid, directly or via another liability. Each cash, debit
/// and transfer leg can be allocated only once. A reversed payment restores the amount owed. What a loan's repayment settles
/// of the interest accrued beyond the interest the bank charged is credited to the cost in the same entry, and expensed
/// with it: the cost is what the bank charged, and nothing stays accrued.
fn cash_provisions(out: &mut [Posting], accounts: [(String, String); 4], rules: Rules) {
    let money_out = |p: &Posting| -> Decimal {
        p.lines.iter().filter(|l| l.account.starts_with("10")).map(|l| l.credit - l.debit).sum()
    };
    let mut provisions =
        accounts.map(|(code, cost)| (code, cost, HashMap::<String, Decimal>::new(), HashMap::<String, Decimal>::new()));
    let mut left = Vec::new();
    for day in out.chunk_by_mut(|a, b| a.date == b.date) {
        // Count transfers first, then payments, then refunds regardless of entry order.
        for pass in [std::cmp::Ordering::Equal, std::cmp::Ordering::Greater, std::cmp::Ordering::Less] {
            for p in day.iter_mut().filter(|p| money_out(p).cmp(&Decimal::ZERO) == pass) {
                if !p.lines.iter().any(|l| l.account.starts_with('2')) {
                    continue;
                }
                let net = money_out(p);
                let mut cash = net;
                left.clear();
                for (provision, cost_account, owed, paid) in &mut provisions {
                    if left.is_empty() || rules.settled.is_some_and(|from| p.date < from) {
                        cash = net;
                        left.clear();
                        left.extend(p.lines.iter().map(|l| (l.debit, l.credit)));
                    }
                    let mut uncharged = Decimal::ZERO;
                    if p.source == "bank" && rules.credited.is_none_or(|from| p.date >= from) {
                        uncharged = p.lines.iter().filter(|l| l.account == *cost_account).map(|l| l.credit).sum();
                    }
                    let (mut cost, mut free) = (Decimal::ZERO, Decimal::ZERO);
                    for (l, (debit, _)) in p.lines.iter().zip(&mut left) {
                        let held = if l.account == *provision {
                            *debit
                        } else if let Some(m) = owed.get_mut(&l.account) {
                            let x = (*debit).min(*m);
                            *m -= x;
                            x
                        } else {
                            continue;
                        };
                        *debit -= held;
                        let x = held.min(cash.max(Decimal::ZERO) + uncharged);
                        let credited = x.min(uncharged);
                        uncharged -= credited;
                        cash -= x - credited;
                        cost += x;
                        free += held - x;
                        *paid.entry(l.account.clone()).or_default() += x - credited;
                    }
                    for (l, (_, credit)) in p.lines.iter().zip(&mut left).filter(|(l, _)| l.account.starts_with('2')) {
                        let back = paid.get_mut(&l.account).map_or(Decimal::ZERO, |b| {
                            let y = (*credit).min(*b).min((-cash).max(Decimal::ZERO));
                            *b -= y;
                            y
                        });
                        cash += back;
                        cost -= back;
                        *credit -= back;
                        if l.account != *provision {
                            let x = (*credit).min(free);
                            *credit -= x;
                            free -= x;
                            *owed.entry(l.account.clone()).or_default() += back + x;
                        }
                    }
                    if !cost.is_zero() {
                        p.lines.extend([signed(cost_account, cost), signed(provision, -cost)]);
                    }
                }
            }
        }
    }
}

/// Cash books: of what a payment to the pension fund costs (`cash_provisions`), the shares payroll paid for employees
/// whose pay could not carry them are a claim on them (1460). A payment clears the runs' shares oldest first, in each run
/// the claim last. Pay that gives a share back clears its claim; given back before the fund was paid here it is only a
/// lower salary cost, and no claim follows. A settlement can take a share back before the run that advanced it is booked, at
/// the month end: from `rules_from` on, the payment to the fund makes no claim of it, and one reversed takes back what it did,
/// the last cleared share first: the claim as far as the employee still owes it, else cost.
fn pension_claims(
    out: &mut Vec<Posting>,
    module: &[(Option<Basis>, Posting)],
    roles: &[String; 3],
    rules_from: Option<Date>,
) {
    let [fund, cost, advances] = roles;
    let sum = |p: &Posting, code: &str, side: fn(&PostLine) -> Decimal| -> Decimal {
        p.lines.iter().filter(|l| l.account == code).map(side).sum()
    };
    // Each run's entry of the shares: its day, what of them is cost (or came off pay), and the claim on employees.
    let mut owed: Vec<(Date, Decimal, Decimal)> = module
        .iter()
        .filter(|(b, p)| *b == Some(Basis::Accrual) && p.source == "payroll")
        .map(|(_, p)| (p.date, sum(p, fund, |l| l.credit - l.debit), sum(p, advances, |l| l.debit)))
        .filter(|(_, shares, _)| !shares.is_zero())
        .map(|(day, shares, claim)| (day, shares - claim, claim))
        .collect();
    if owed.iter().all(|o| o.2.is_zero()) {
        return;
    }
    owed.sort_by_key(|o| (o.0, o.2));
    // A contribution a settlement took back is not owed for its month.
    let (back, mut owed): (Vec<_>, Vec<_>) = owed.into_iter().partition(|o| o.1 < Decimal::ZERO);
    for (day, shares, _) in back {
        let (first, last) = crate::payroll::month_bounds(day);
        let mut rest = -shares;
        for o in owed.iter_mut().filter(|o| first <= o.0 && o.0 <= last) {
            let x = rest.min(o.1);
            (o.1, rest) = (o.1 - x, rest - x);
        }
    }
    let (mut held, mut early) = (Decimal::ZERO, Decimal::ZERO);
    // What the payments cleared: the run (none: paid beyond what was owed), its cost and its claim.
    let mut cleared: Vec<(Option<usize>, Decimal, Decimal)> = Vec::new();
    for day in out.chunk_by_mut(|a, b| a.date == b.date) {
        for p in day.iter_mut().filter(|p| p.lines.iter().any(|l| l.account.starts_with("10"))) {
            // The pair of lines `cash_provisions` added.
            let paid = |w: &[PostLine]| {
                w[0].account == *cost && w[1].account == *fund && !w[0].debit.is_zero() && w[0].debit == w[1].credit
            };
            let Some(at) = p.lines.windows(2).position(paid) else { continue };
            if rules_from.is_none_or(|from| p.date >= from) {
                for o in owed.iter_mut().filter(|o| o.0 <= p.date) {
                    let x = early.min(o.2);
                    (o.1, o.2, early) = (o.1 + x, o.2 - x, early - x);
                }
            }
            let (mut left, mut claim) = (p.lines[at].debit, Decimal::ZERO);
            for (k, o) in owed.iter_mut().enumerate().filter(|(_, o)| o.0 <= p.date) {
                let x = left.min(o.1);
                let y = (left - x).min(o.2);
                (o.1, o.2, left, claim) = (o.1 - x, o.2 - y, left - x - y, claim + y);
                cleared.push((Some(k), x, y));
            }
            cleared.push((None, left, Decimal::ZERO));
            if !claim.is_zero() {
                p.lines[at].debit -= claim;
                p.lines.push(PostLine::debit(advances, claim));
                p.lines.retain(|l| !(l.debit.is_zero() && l.credit.is_zero()));
                held += claim;
            }
        }
        for p in day.iter_mut().filter(|p| rules_from.is_none_or(|from| p.date >= from)) {
            let undone = |w: &[PostLine]| {
                w[0].account == *cost && w[1].account == *fund && !w[0].credit.is_zero() && w[0].credit == w[1].debit
            };
            if !p.lines.iter().any(|l| l.account.starts_with("10")) {
                continue;
            }
            let Some(at) = p.lines.windows(2).position(undone) else { continue };
            let (mut left, mut claim) = (p.lines[at].credit, Decimal::ZERO);
            while !left.is_zero()
                && let Some((run, x, y)) = cleared.pop()
            {
                let b = left.min(y);
                let a = (left - b).min(x);
                left -= a + b;
                let still = b.min(held);
                (held, claim) = (held - still, claim + still);
                if let Some(k) = run {
                    let o = &mut owed[k];
                    (o.1, o.2) = (o.1 + a + b - still, o.2 + still);
                }
                if a < x || b < y {
                    cleared.push((run, x - a, y - b));
                }
            }
            if !claim.is_zero() {
                p.lines[at].credit -= claim;
                p.lines.push(PostLine::credit(advances, claim));
                p.lines.retain(|l| !(l.debit.is_zero() && l.credit.is_zero()));
            }
        }
        for p in day.iter_mut().filter(|p| p.source == "payroll" && p.memo == crate::payroll::SHARE_GIVEN_BACK) {
            let back = sum(p, advances, |l| l.credit);
            let owed_back = back.min(held);
            held -= owed_back;
            let mut rest = back - owed_back;
            for o in owed.iter_mut().filter(|o| o.0 <= p.date) {
                let y = rest.min(o.2);
                (o.1, o.2, rest) = (o.1 + y, o.2 - y, rest - y);
            }
            early += rest;
            let mut over = [back - owed_back; 2];
            for l in &mut p.lines {
                for (amount, over) in [&mut l.debit, &mut l.credit].into_iter().zip(&mut over) {
                    let x = (*amount).min(*over);
                    (*amount, *over) = (*amount - x, *over - x);
                }
            }
            p.lines.retain(|l| !(l.debit.is_zero() && l.credit.is_zero()));
        }
    }
    out.retain(|p| p.source != "payroll" || !p.lines.is_empty());
}

/// A balance in another currency the books hold at the end of a day (IAS 21.23, a monetary item): its account, its
/// currency, the amount in that currency signed as the account's debit balance, and the AED it is carried at.
struct Open {
    document: Option<Uuid>,
    account: String,
    currency: String,
    fcy: Decimal,
    carried: Decimal,
}

/// The AED still on the control accounts. Subtract the actual rounded settlements, including
/// each side of an applied credit. Re-converting the foreign balance can lose the last fils.
fn invoice_carried(s: &Stored, day: Date, rules_from: Option<Date>) -> (Decimal, Decimal) {
    let t = s.doc.totals();
    let by = |d: &str| v::parse_date(d).is_some_and(|d| d <= day);
    let mut receivable = match s.imported {
        Some(cut) => round2(crate::statements::invoice_open(s, cut).abs() * s.doc.fx()),
        None => t.tax_inclusive_aed,
    };
    for (p, (aed, _)) in s.doc.payments.iter().zip(invoice_values(s, rules_from)) {
        if by(&p.date) && s.imported.is_none_or(|cut| v::parse_date(&p.date).is_some_and(|d| d > cut)) {
            receivable -= aed;
        }
    }
    if s.kind == "credit_note" {
        receivable = -receivable;
    }
    let mut held = Decimal::ZERO;
    if s.doc.input.retention.as_ref().is_some_and(|r| r.vat == "upfront") {
        let r = Retained::of(s, &t);
        held = r.upfront;
        receivable -= held;
        let changes = net_by_account(&retention_events(s, r.account, "", ""), None, day);
        receivable += changes.get(acct::RECEIVABLES).copied().unwrap_or_default();
        held += changes.get(r.account).copied().unwrap_or_default();
    }
    for debt in s.doc.bad_debts().events.iter().filter(|e| e.date <= day) {
        receivable += if debt.written_off { -debt.aed } else { debt.aed };
    }
    for r in s.doc.online_refunds.iter().filter(|r| r.credit_note_id.is_none() && r.status == "refunded") {
        if r.date.as_deref().is_some_and(by) {
            receivable += round2(r.amount * s.doc.fx());
        }
    }
    (receivable, held)
}

/// Payment ID, what recorded a bill's payment (`BillPayment::by`), currency, posting date, signed native amount and
/// signed AED carrying amount.
pub(crate) type BankReceipt = (Uuid, Option<Uuid>, String, Date, Decimal, Decimal);

/// Bank movements at the exact AED amounts used in the journal, including the last payment's rounding.
/// A document can have several payments on the same day. Ordinary purchases are keyed by document alone.
#[derive(Default)]
pub(crate) struct BankAmounts {
    pub payments: HashMap<(Uuid, Option<Uuid>), Decimal>,
    pub legacy_credits: HashMap<Uuid, Decimal>,
    pub receipts: HashMap<String, Vec<BankReceipt>>,
    pub bill_payments: HashMap<String, Vec<BankReceipt>>,
    pub cheques: HashMap<Uuid, Decimal>,
    /// Cheques marked cleared by hand, by the account they cleared to, on that day: a bank line matched later takes over.
    pub by_hand: HashMap<String, Vec<BankReceipt>>,
    /// The other payments a bank account's code holds: of documents in dirhams, recorded without an account (on 1010),
    /// and purchases paid at once.
    pub moved: HashMap<String, Vec<BankReceipt>>,
}

impl Sources {
    pub(crate) fn bank_amounts(&self) -> BankAmounts {
        let mut out = BankAmounts::default();
        for s in &self.invoices {
            if s.doc.payments.is_empty() {
                continue;
            }
            for m in payments_aed(s, &invoice_values(s, self.rules.settled)) {
                let money = if s.kind == "invoice" { m.money } else { -m.money };
                out.payments.insert((s.id, Some(m.id)), money);
                if !s.doc.deemed && !m.cheque && m.deposit.is_none() && s.imported.is_none_or(|cut| m.date > cut) {
                    let amount = if s.kind == "invoice" { m.amount } else { -m.amount };
                    let named = s.doc.input.currency != "AED"
                        && s.doc.payments.iter().any(|p| p.id == m.id && p.account.is_some());
                    let list = if named { &mut out.receipts } else { &mut out.moved };
                    list.entry(m.account.to_owned()).or_default().push((
                        m.id,
                        None,
                        s.doc.input.currency.clone(),
                        m.date,
                        amount,
                        money,
                    ));
                }
                if m.cheque
                    && let Some(d) = m.deposit
                {
                    *out.cheques.entry(d.line).or_default() += money;
                    if d.line.is_nil()
                        && let Some(day) = v::parse_date(&d.date)
                    {
                        let movement = (m.id, None, s.doc.input.currency.clone(), day, m.amount, money);
                        out.by_hand.entry(d.account.clone()).or_default().push(movement);
                    }
                }
            }
        }
        for e in self.expenses.iter().filter(|e| e.booked()) {
            let sign = if e.data.credit_note { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
            let t = e.data.totals();
            if e.is_bill() {
                let total = if e.imported.is_some() { t.net_aed + t.vat_aed } else { t.total_aed };
                for m in bill_payments_aed(e, &bill_values(e, total, self.rules.settled)) {
                    out.payments.insert((e.id, Some(m.id)), sign * m.money);
                    if !m.cheque
                        && !m.retention
                        && e.imported.is_none_or(|cut| m.day > cut)
                        && let Some(p) = e.data.paid().iter().find(|p| p.id == m.id)
                    {
                        let named = e.data.currency != "AED"
                            && p.account.is_some()
                            && crate::expenses::MONEY_METHODS.contains(&p.method.as_str());
                        let list = if named { &mut out.bill_payments } else { &mut out.moved };
                        list.entry(m.account).or_default().push((
                            m.id,
                            p.by,
                            e.data.currency.clone(),
                            m.day,
                            sign * m.amount,
                            sign * m.money,
                        ));
                    }
                    if m.cheque
                        && let Some((day, account, line)) = m.cleared
                    {
                        *out.cheques.entry(line).or_default() += sign * m.money;
                        if line.is_nil() {
                            let currency = e.data.currency.clone();
                            let movement = (m.id, None, currency, day, sign * m.amount, sign * m.money);
                            out.by_hand.entry(account).or_default().push(movement);
                        }
                    }
                }
            } else {
                // Immediate credits already carry a negative document total.
                out.payments.insert((e.id, None), -t.total_aed);
                if e.data.credit_note {
                    out.legacy_credits.insert(e.id, t.total_aed);
                }
                if let Some(day) = e.data.paid_date() {
                    let (amount, money) = (sign * e.payable_amount(), sign * t.total_aed.abs());
                    let movement = (e.id, None, e.data.currency.clone(), day, amount, money);
                    out.moved.entry(paid_from(&e.data).to_string()).or_default().push(movement);
                }
            }
        }
        out
    }
}

/// What a revaluation run on `day` restates (B063), at their document's rate: what invoices and credit notes leave open
/// in 1100 that day (`statements::invoice_open`: credit applied, payments, refunds and bad debts counted) and the
/// retention they withhold upfront still held in 1105 (B151), open bills and supplier credit notes and purchases paid on
/// a later day (2000), goods received and not billed (2000), supplier retention still owed (2010), and the
/// balances of foreign-currency bank, card and clearing accounts at the rates they were posted at
/// (`bank::FxAccount::at`). Deemed supplies hold no receivable.
fn open_foreign(src: &Sources, day: Date, rules: Option<&crate::fx::RunData>) -> Vec<Open> {
    let current = src.rules.settled.is_none_or(|from| day >= from);
    let mut out = Vec::new();
    for s in src.invoices.iter().filter(|s| s.doc.input.currency != "AED" && !s.doc.deemed) {
        if !["invoice", "credit_note"].contains(&s.kind.as_str())
            || booked_on(s).is_none_or(|d| d > day)
            || (current && s.imported.is_some_and(|cut| day < cut))
        {
            continue;
        }
        let held = s.doc.retention_held(&s.doc.totals(), day); // credit notes withhold none
        let retention = s.doc.retention_account.as_deref().unwrap_or(acct::RETENTION_RECEIVABLE);
        let open = crate::statements::invoice_open(s, day);
        let (ar, retained) = if current {
            invoice_carried(s, day, src.rules.settled)
        } else {
            (round2(open * s.doc.fx()), round2(held * s.doc.fx()))
        };
        for (account, fcy, carried) in [(acct::RECEIVABLES, open, ar), (retention, held, retained)] {
            out.push(Open {
                document: Some(s.id),
                account: account.into(),
                currency: s.doc.input.currency.clone(),
                fcy,
                carried,
            });
        }
    }
    for e in src.expenses.iter().filter(|e| e.booked() && e.data.currency != "AED") {
        let sign = if e.data.credit_note { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
        if !e.is_bill() {
            // Bought and paid on a later day (a credit card settled since): owed in 2000 until then, at what its entry
            // booked. What an employee paid is owed in dirhams.
            let owed = src.rules.credited.is_none_or(|from| day >= from)
                && e.data.payment_method.as_deref() != Some("employee")
                && e.data.tax_point().is_some_and(|d| d <= day)
                && e.data.paid_date().is_some_and(|d| d > day);
            if owed {
                out.push(Open {
                    document: Some(e.id),
                    account: acct::PAYABLES.into(),
                    currency: e.data.currency.clone(),
                    fcy: sign * e.payable_amount(),
                    carried: sign * e.data.totals().total_aed.abs(),
                });
            }
            continue;
        }
        if e.data.tax_point().is_none_or(|d| d > day) || (current && e.imported.is_some_and(|cut| day < cut)) {
            continue;
        }
        let t = e.data.totals();
        let gross = if e.imported.is_some() { t.net_aed + t.vat_aed } else { t.total_aed };
        let values = bill_values(e, gross, src.rules.settled);
        let mut open = e.payable_amount();
        let mut carried = gross.abs();
        for (p, (aed, _)) in e.data.paid().iter().zip(&values) {
            if v::parse_date(&p.date).is_some_and(|d| d <= day) {
                open -= p.amount;
                carried -= aed;
            }
        }
        let carried = if current { carried } else { round2(open * e.data.fx()) };
        out.push(Open {
            document: Some(e.id),
            account: acct::PAYABLES.into(),
            currency: e.data.currency.clone(),
            fcy: sign * open,
            carried: sign * carried,
        });
        if current {
            // A hold transfers a monetary liability from AP to the stored retention account.
            // A release transfers it back. Revalue the net still held (IAS 21.23(a)).
            let mut retained = BTreeMap::<String, (Decimal, Decimal)>::new();
            for m in bill_payments_aed(e, &values).into_iter().filter(|m| m.retention && m.day <= day) {
                let part = retained.entry(m.account).or_default();
                part.0 -= m.amount;
                part.1 -= m.money;
            }
            for (account, (fcy, carried)) in retained {
                out.push(Open { document: Some(e.id), account, currency: e.data.currency.clone(), fcy, carried });
            }
        }
    }
    // Goods received in another currency and not billed: owed like a payable, at the rate of the day they came in. A bill
    // takes over what it charges on its own day.
    if rules.is_none_or(|r| r.receipts) {
        let mut received = BTreeMap::<Uuid, (Decimal, Option<(&str, Decimal)>)>::new();
        for (basis, p) in &src.module {
            if p.source != "stock" || *basis == Some(Basis::Cash) || p.date > day {
                continue;
            }
            for l in p.lines.iter().filter(|l| l.account == acct::PAYABLES) {
                let owed = received.entry(p.source_id.unwrap_or_default()).or_default();
                owed.0 += l.debit - l.credit;
                if let Some(leg) = l.transfer.as_ref().filter(|x| !x.amount.is_zero()) {
                    owed.1 = Some((&leg.currency, (l.debit + l.credit) / leg.amount));
                }
            }
        }
        for (id, (carried, leg)) in received {
            let Some((currency, rate)) = leg.filter(|x| !x.1.is_zero()) else { continue };
            out.push(Open {
                document: Some(id),
                account: acct::PAYABLES.into(),
                currency: currency.into(),
                fcy: round2(carried / rate),
                carried,
            });
        }
    }
    for a in &src.fx_accounts {
        let (fcy, carried) = a.at(day, rules);
        out.push(Open { document: None, account: a.code.clone(), currency: a.currency.clone(), fcy, carried });
    }
    // A bank account spent to nil at other rates than it was filled at still carries dirhams: restated to nil too.
    out.retain(|o| !o.fcy.is_zero() || !o.carried.is_zero());
    out
}

/// The entries of the revaluation runs (B063, `fx::runs`): on its day each currency's balances restated at its rate,
/// the difference on the company's unrealised exchange differences account (7310), and the same reversed the next day,
/// so the settlement books what is left as realised (7300). One entry a currency, its reference the currency's code.
fn revaluation_postings(src: &Sources) -> Vec<Posting> {
    revaluations(src, false)
}

fn revaluations(src: &Sources, group: bool) -> Vec<Posting> {
    let unrealised = role_code(&src.custom, acct::FX_UNREALISED).unwrap_or_else(|| acct::FX_UNREALISED.into());
    let mut out = Vec::new();
    for run in &src.runs {
        let mut by: BTreeMap<(String, String), Decimal> = BTreeMap::new();
        for o in open_foreign(src, run.date, Some(&run.data)) {
            if let Some(rate) = run.data.rates.get(&o.currency) {
                let diff = round2(o.fcy * rate) - o.carried;
                // Keep the run intact in the member's ledger. In group reports keep
                // the source of each monetary balance through the next-day reversal, whatever `rules`:
                // it only names the documents, and one member's date would leave the other's side alone.
                if group && let Some(id) = o.document {
                    if !diff.is_zero() {
                        let p = entry(
                            run.date,
                            "fx_revaluation",
                            id,
                            &o.currency,
                            "Document revaluation",
                            vec![signed(&o.account, diff), signed(&unrealised, -diff)],
                        );
                        let back = Posting { date: run.date.next_day().unwrap_or(run.date), ..flipped(p.clone()) };
                        out.extend([p, back]);
                    }
                } else {
                    *by.entry((o.currency, o.account)).or_default() += diff;
                }
            }
        }
        for (currency, rate) in &run.data.rates {
            let mut lines: Vec<PostLine> =
                by.iter().filter(|((c, _), _)| c == currency).map(|((_, a), diff)| signed(a, *diff)).collect();
            let total: Decimal = by.iter().filter(|((c, _), _)| c == currency).map(|(_, d)| *d).sum();
            lines.push(signed(&unrealised, -total));
            let memo = format!("Revaluation of {currency} balances at {rate}");
            let p = entry(run.date, "fx_revaluation", run.id, currency, &memo, lines);
            if p.lines.is_empty() {
                continue;
            }
            let back = Posting {
                date: run.date.next_day().unwrap_or(run.date),
                memo: format!("Reversal: {memo}"),
                ..flipped(p.clone())
            };
            out.extend([p, back]);
        }
    }
    out
}

/// What each realised exchange difference of a payment or credit applied is, from the documents (gains positive):
/// `(date, currency, kind, document id, reference, amount in its currency, gain)`.
type FxItem = (Date, String, &'static str, Uuid, String, Decimal, Decimal);

fn realised_fx(src: &Sources, basis: Basis) -> Vec<FxItem> {
    let mut out = Vec::new();
    let docs: HashMap<Uuid, &Stored> = src.invoices.iter().map(|s| (s.id, s)).collect();
    for s in
        src.invoices.iter().filter(|s| s.doc.input.currency != "AED" || s.doc.payments.iter().any(|p| p.rate.is_some()))
    {
        let cash = basis == Basis::Cash && s.imported.is_none();
        let values = invoice_values(s, src.rules.settled);
        let (currency, number) = (s.doc.input.currency.clone(), s.number.clone().unwrap_or_default());
        let invoice = s.kind == "invoice";
        if !cash && s.doc.input.lines.iter().any(|l| l.retention_of.is_some()) {
            let t = s.doc.totals();
            let amount: Decimal = s
                .doc
                .input
                .lines
                .iter()
                .zip(&t.lines)
                .filter(|(l, _)| l.retention_of.is_some())
                .map(|(_, x)| x.net)
                .sum();
            for p in document_postings(s, basis, src.rules, &values, &HashMap::new())
                .into_iter()
                .filter(|p| matches!(p.source, "invoice" | "credit_note"))
            {
                let gain =
                    p.lines.iter().filter(|l| l.account == acct::FX_DIFFERENCES).map(|l| l.credit - l.debit).sum();
                out.push((
                    p.date,
                    currency.clone(),
                    "retention_release",
                    s.id,
                    number.clone(),
                    if invoice { amount } else { -amount },
                    gain,
                ));
            }
        }
        for m in payments_aed(s, &values)
            .into_iter()
            .filter_map(|m| if cash { cash_receipt(m) } else { Some(m) })
            .filter(|m| s.imported.is_none_or(|cut| m.date > cut))
        {
            let gain = if invoice { m.money - m.aed } else { m.aed - m.money };
            let kind = if invoice { "payment" } else { "refund" };
            out.push((m.date, currency.clone(), kind, s.id, number.clone(), m.amount, gain));
        }
        for m in overpayment_money(s, s.imported) {
            out.push((m.date, currency.clone(), "refund", s.id, number.clone(), m.amount, m.aed - m.money));
        }
        if cash {
            for m in opening_credit(s, &values, &docs, src.rules) {
                let gain = if invoice { m.money - m.aed } else { m.aed - m.money };
                out.push((m.date, currency.clone(), "credit_applied", s.id, number.clone(), Decimal::ZERO, gain));
            }
            continue;
        }
        for p in applied_fx(s, &values) {
            let gain: Decimal =
                p.lines.iter().filter(|l| l.account == acct::FX_DIFFERENCES).map(|l| l.credit - l.debit).sum();
            out.push((p.date, currency.clone(), "credit_applied", s.id, number.clone(), Decimal::ZERO, gain));
        }
    }
    let purchases: HashMap<Uuid, &StoredExpense> = src.expenses.iter().map(|e| (e.id, e)).collect();
    let credits = Credits { from: src.rules.credited, purchase: &|id| purchases.get(&id).copied() };
    for e in src.expenses.iter().filter(|e| e.is_bill()) {
        let cash = basis == Basis::Cash && e.imported.is_none();
        let (currency, number) = (e.data.currency.clone(), e.data.document_number.clone().unwrap_or_default());
        let t = e.data.totals();
        let total = if e.imported.is_some() { t.net_aed + t.vat_aed } else { t.total_aed };
        let values = bill_values(e, total, src.rules.settled);
        let payments = if cash { bill_cash_money(e, &values) } else { bill_payments_aed(e, &values) };
        for m in payments.into_iter().filter(|m| e.imported.is_none_or(|cut| m.day > cut)) {
            let gain = if e.data.credit_note { m.money - m.aed } else { m.aed - m.money };
            let gain = gain + ahead_of(e, m.id).iter().sum::<Decimal>();
            out.push((m.day, currency.clone(), "bill_payment", e.id, number.clone(), m.amount, gain));
        }
        if cash {
            for m in opening_bill_credit(e, &values, &credits) {
                let gain = if e.data.credit_note { m.money - m.aed } else { m.aed - m.money };
                out.push((m.day, currency.clone(), "credit_applied", e.id, number.clone(), Decimal::ZERO, gain));
            }
            continue;
        }
        for p in applied_bill_fx(e, &values) {
            let gain: Decimal =
                p.lines.iter().filter(|l| l.account == acct::FX_DIFFERENCES).map(|l| l.credit - l.debit).sum();
            let gain = if e.data.credit_note { -gain } else { gain };
            out.push((p.date, currency.clone(), "credit_applied", e.id, number.clone(), Decimal::ZERO, gain));
        }
    }
    out.retain(|x| !x.6.is_zero());
    out
}

fn tags(src: &Sources) -> HashMap<Uuid, ExpenseTax> {
    src.expenses
        .iter()
        .map(|e| {
            let by_account = if e.data.lines.is_empty() {
                Vec::new()
            } else {
                e.data.parts().iter().map(|p| (p.cost_account(), p.deductibility().to_string())).collect()
            };
            let tax = ExpenseTax {
                deductibility: e.data.deductibility().to_string(),
                private_percent: e.data.private_percent,
                connected_person: e.data.connected_person,
                by_account,
                booked_to: (e.data.parts().iter())
                    .filter(|p| !e.data.capitalize && p.category != "supplier_advance")
                    .map(|p| p.cost_account())
                    .collect(),
            };
            (e.id, tax)
        })
        .collect()
}

/// Every posting of the company on `basis`, sorted by date.
pub async fn postings(st: &AppState, ctx: &CompanyCtx, basis: Basis) -> AppResult<Vec<Posting>> {
    Ok(derive(&sources(st, ctx).await?, basis))
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

/// Debit minus credit per account, for postings dated in `[from, to]`.
fn net_by_account(postings: &[Posting], from: Option<Date>, to: Date) -> BTreeMap<String, Decimal> {
    let mut out = BTreeMap::new();
    for p in postings.iter().filter(|p| p.date <= to && from.is_none_or(|f| p.date >= f)) {
        for l in &p.lines {
            *out.entry(l.account.clone()).or_insert(Decimal::ZERO) += l.debit - l.credit;
        }
    }
    out
}

#[derive(Serialize)]
pub struct TrialBalanceRow {
    pub code: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: AccountType,
    pub debit: Decimal,
    pub credit: Decimal,
}

#[derive(Serialize)]
pub struct TrialBalance {
    #[serde(serialize_with = "ymd")]
    pub as_of: Date,
    pub basis: Basis,
    pub rows: Vec<TrialBalanceRow>,
    pub total_debit: Decimal,
    pub total_credit: Decimal,
}

fn trial_balance(postings: &[Posting], chart: &Chart, as_of: Date, basis: Basis) -> TrialBalance {
    let rows: Vec<TrialBalanceRow> = net_by_account(postings, None, as_of)
        .into_iter()
        .filter(|(_, b)| !b.is_zero())
        .map(|(code, b)| {
            let a = chart.get(&code);
            TrialBalanceRow {
                code,
                name: a.name,
                kind: a.kind,
                debit: b.max(Decimal::ZERO),
                credit: (-b).max(Decimal::ZERO),
            }
        })
        .collect();
    let total_debit = rows.iter().map(|r| r.debit).sum();
    let total_credit = rows.iter().map(|r| r.credit).sum();
    TrialBalance { as_of, basis, rows, total_debit, total_credit }
}

#[derive(Serialize, Clone)]
pub struct PlLine {
    pub code: String,
    pub name: String,
    /// "revenue", "other_income", "cost_of_sales", "operating_expenses" or "tax".
    pub group: &'static str,
    pub amount: Decimal,
}

/// Profit and loss for a period. Amounts are positive for income and for costs.
#[derive(Serialize, Clone)]
pub struct ProfitAndLoss {
    #[serde(serialize_with = "ymd")]
    pub from: Date,
    #[serde(serialize_with = "ymd")]
    pub to: Date,
    pub basis: Basis,
    pub lines: Vec<PlLine>,
    pub revenue: Decimal,
    pub cost_of_sales: Decimal,
    pub gross_profit: Decimal,
    pub operating_expenses: Decimal,
    pub other_income: Decimal,
    pub profit_before_tax: Decimal,
    pub corporate_tax: Decimal,
    pub net_profit: Decimal,
    /// All income (revenue and other income, net of VAT) of the period measured on each basis, for
    /// the AED 3m cash-basis and Small Business Relief tests and the AED 50m IFRS for SMEs test.
    pub income_accrual_basis: Decimal,
    pub income_cash_basis: Decimal,
    /// Sale proceeds of fixed assets disposed of in the period that this basis's income does not
    /// already hold (accrual: proceeds minus the gain; cash: none), added to "revenue" for thresholds.
    pub disposal_proceeds: Decimal,
    pub tax: TaxSummary,
}

/// Expense costs in the P&L of the period, by their Corporate Tax tags (accounting amounts; the CT
/// computation decides what to add back).
#[derive(Serialize, Clone, Default, Debug)]
pub struct TaxSummary {
    /// Cost per `expenses::DEDUCTIBILITY` code, "normal" included.
    pub by_deductibility: BTreeMap<String, Decimal>,
    /// The owner's private-use share of costs.
    pub private_use: Decimal,
    /// Costs paid to connected persons.
    pub connected_persons: Decimal,
    /// A cost of the user's own figure (`Gaps::connected`) is also added back by its tag or its private share.
    #[serde(skip)]
    pub connected_added: bool,
    /// What the values recorded in the returns change (`transfer_pricing::Gaps`), before rounding. The tags and the
    /// private share are on what it leaves of a cost.
    #[serde(skip)]
    pub market: Gap,
    /// Of what the period adds back, the part that is depreciation: by tag, then the private share and the excess over
    /// market value together (`corporate_tax::deducted_depreciation`).
    #[serde(skip)]
    pub depreciation: (BTreeMap<String, Decimal>, Decimal),
}

/// The cost a purchase's entry takes to the profit and loss. A disposal's is the net book value it writes out: the
/// books hold only the difference to the proceeds (MD 134/2023 Art. 3(1)(a)(2)). A cost booked outside the profit and
/// loss and not kept as a fixed asset counts with the purchase; what paying it at another exchange rate made is no part of
/// its price (IAS 21.28).
fn deducted(p: &Posting, chart: &Chart, tag: &ExpenseTax, before_tax: impl Fn(&&PostLine) -> bool) -> Decimal {
    let net = |l: &PostLine| l.debit - l.credit;
    if p.source == "disposal" {
        return -p.lines.iter().filter(|l| written_out(l, chart)).map(net).sum::<Decimal>();
    }
    // shortcut: goods still in stock, and a lease's payments, count when billed; follow the stock layers and the lease
    // schedule once related parties' goods are held over a year end in size.
    let elsewhere = |l: &&PostLine| {
        p.source == "expense" && pl_group(&chart.get(&l.account)).is_none() && tag.booked_to.contains(&l.account)
    };
    p.lines.iter().filter(|l| l.account != acct::FX_DIFFERENCES && (before_tax(l) || elsewhere(l))).map(net).sum()
}

/// A line of a disposal that takes the asset's cost or depreciation out of the books.
fn written_out(l: &PostLine, chart: &Chart) -> bool {
    l.account != acct::BANK && chart.get(&l.account).kind == AccountType::Asset
}

/// Of each entry of a fixed asset (by its place in `postings`), what is the difference between the price and the market
/// value: above it and below it (MD 134/2023 Art. 3(1); FTA guide CTGACS1, examples 9 and 10). Bought above market
/// value, its depreciation and write-downs are no deduction until the net book value is down to the market value, and a
/// sale leaves out what the book value still holds above it. Bought below it, only a sale counts the difference: whatever
/// the book value is by then, the last one releases all that is left. A purchase from a Connected Person who is no Related
/// Party is not here (`Gaps::limited`).
fn asset_gaps(
    postings: &[Posting],
    chart: &Chart,
    tags: &HashMap<Uuid, ExpenseTax>,
    gaps: &Gaps,
    costs: &HashMap<Uuid, Decimal>,
    before_tax: impl Fn(&&PostLine) -> bool + Copy,
) -> HashMap<usize, (Decimal, Decimal)> {
    let zero = Decimal::ZERO;
    // On one day the month's depreciation comes first, then a write-down, then what leaves the books (`Asset::schedule`).
    let order = |s: &str| ["depreciation", "impairment", "partial_disposal", "disposal"].iter().position(|x| *x == s);
    let mut entries: Vec<(Uuid, Date, usize, usize)> = postings
        .iter()
        .enumerate()
        .filter_map(|(i, p)| Some((p.source_id.filter(|id| costs.contains_key(id))?, p.date, order(p.source)?, i)))
        .collect();
    entries.sort_unstable();
    let mut out = HashMap::new();
    for of_one in entries.chunk_by(|a, b| a.0 == b.0) {
        let id = &of_one[0].0;
        if gaps.limited.contains(id) {
            continue;
        }
        let (Some(share), Some(tag)) = (gaps.cost.get(id), tags.get(id)) else { continue };
        let mut book = costs[id];
        let (mut above, mut below) = ((share.up + share.taxed) * book, share.down * book);
        // What the sale released, while the asset is sold.
        let mut sold: Option<(Decimal, Decimal)> = None;
        for (_, _, kind, i) in of_one {
            let of = deducted(&postings[*i], chart, tag, before_tax);
            let part = match kind {
                0 | 1 if above > zero => (of.min(above), zero), // a write-down taken back returns its part
                2 if book > zero => (above * of / book, below * of / book),
                0..=2 => (zero, zero),
                // The cash basis has no asset to write out: its cost went when it was paid.
                _ if !postings[*i].lines.iter().any(|l| written_out(l, chart)) => (zero, zero),
                _ => match sold.take() {
                    Some((up, down)) => (-up, -down), // taken back by a credit note
                    None => *sold.insert((above, below)),
                },
            };
            (book, above, below) = (book - of, above - part.0, below - part.1);
            out.insert(*i, part);
        }
    }
    out
}

/// The Corporate Tax tag of a cost no purchase tags, by its account: tax penalties are fines (CT Law Art. 33(2)) and
/// entertainment is of clients (Art. 32), as `ExpenseData::deductibility` takes it.
pub(crate) fn account_tag(a: &Account) -> Option<&'static str> {
    match a.code.as_str() {
        _ if a.role == Some(acct::TAX_PENALTIES) => Some("fine_penalty"),
        acct::ENTERTAINMENT => Some("client_entertainment"),
        _ => None,
    }
}

/// Of an entry's untagged `cost`, the Corporate Tax: set against the liability (2600), it is no more deductible on
/// another expense account than on 8000 (CT Law Art. 33(6)). What the entry has on 8xxx is the liability's first: profit
/// before tax never held it. An entry with income or equity is balances brought over.
fn untagged_corporate_tax(p: &Posting, chart: &Chart, cost: Decimal) -> Decimal {
    let balances = |l: &PostLine| matches!(chart.get(&l.account).kind, AccountType::Income | AccountType::Equity);
    if p.lines.iter().any(balances) {
        return Decimal::ZERO;
    }
    let zero = Decimal::ZERO;
    let owed: Decimal =
        p.lines.iter().filter(|l| l.account == acct::CORPORATE_TAX_PAYABLE).map(|l| l.credit - l.debit).sum();
    let on_tax = |l: &&PostLine| pl_group(&chart.get(&l.account)) == Some("tax");
    let booked: Decimal = p.lines.iter().filter(on_tax).map(|l| l.debit - l.credit).sum();
    if cost > zero {
        cost.min((owed - booked.max(zero)).max(zero))
    } else {
        cost.max((owed - booked.min(zero)).min(zero))
    }
}

#[allow(clippy::too_many_arguments)]
fn tax_summary(
    postings: &[Posting],
    chart: &Chart,
    tags: &HashMap<Uuid, ExpenseTax>,
    (gaps, asset_costs): (&Gaps, &HashMap<Uuid, Decimal>),
    depreciation: &std::collections::BTreeSet<String>,
    keep: impl Fn(&Uuid) -> bool,
    from: Date,
    to: Date,
) -> TaxSummary {
    let mut out = TaxSummary { market: gaps.at_once, ..Default::default() };
    // Per entry and tag: the cost left after the excess over market value, its private share, whether the user's own
    // figure of the excess is about it, and the share of it that is depreciation.
    let mut costs: Vec<(&str, Decimal, Decimal, bool, Decimal)> = Vec::new();
    // CT Law Arts. 20, 33. Only expenses included in profit before tax
    // can require an add-back, irrespective of the purchase's tag.
    let before_tax =
        |l: &&PostLine| matches!(pl_group(&chart.get(&l.account)), Some("cost_of_sales" | "operating_expenses"));
    let assets = asset_gaps(postings, chart, tags, gaps, asset_costs, before_tax);
    for (i, p) in postings.iter().enumerate().filter(|(_, p)| p.date >= from && p.date <= to) {
        if !p.source_id.as_ref().is_some_and(&keep) {
            continue;
        }
        if let Some(share) = p.source_id.and_then(|id| gaps.income.get(&id)) {
            let earned = |l: &&PostLine| chart.get(&l.account).kind == AccountType::Income;
            out.market.add(share, p.lines.iter().filter(earned).map(|l| l.credit - l.debit).sum());
        }
        // What no purchase booked (a disclosure, a journal, a bank line) goes by its account; a purchase keeps its own tag.
        let Some(tag) = p.source_id.and_then(|id| tags.get(&id)) else {
            let mut cost = Decimal::ZERO;
            for l in p.lines.iter().filter(before_tax) {
                // A reversed purchase's lines keep their tags too, but left the books with their add-backs.
                let own = l.deductibility.as_deref().filter(|_| p.source == "disclosure");
                let Some(tag) = own.or_else(|| account_tag(&chart.get(&l.account))) else {
                    cost += l.debit - l.credit;
                    continue;
                };
                *out.by_deductibility.entry(tag.into()).or_default() += l.debit - l.credit;
            }
            let tax = untagged_corporate_tax(p, chart, cost);
            if !tax.is_zero() {
                *out.by_deductibility.entry("corporate_tax".into()).or_default() += tax;
            }
            continue;
        };
        // Per tag its cost, the depreciation in it, and the exchange difference in it.
        let mut by_tag: Vec<(&str, Decimal, Decimal, Decimal)> = Vec::new();
        for l in p.lines.iter().filter(before_tax) {
            let t = l.deductibility.as_deref().unwrap_or_else(|| {
                tag.by_account.iter().find(|(a, _)| *a == l.account).map_or(tag.deductibility.as_str(), |x| &x.1)
            });
            let cost = l.debit - l.credit;
            let worn = if depreciation.contains(&l.account) { cost } else { Decimal::ZERO };
            let exchange = if l.account == acct::FX_DIFFERENCES { cost } else { Decimal::ZERO };
            match by_tag.iter_mut().find(|x| x.0 == t) {
                Some(x) => (x.1, x.2, x.3) = (x.1 + cost, x.2 + worn, x.3 + exchange),
                None => by_tag.push((t, cost, worn, exchange)),
            }
        }
        let id = p.source_id.unwrap_or_default();
        // The excess in this entry, and the deduction it is part of.
        let share = match p.lines.iter().find_map(|l| l.taken_by) {
            Some(bill) => gaps.taken_back(id, bill),
            None => gaps.cost.get(&id),
        };
        let excess = share.map(|share| {
            let of = deducted(p, chart, tag, before_tax);
            let Some((above, below)) = assets.get(&i) else {
                out.market.add(share, of);
                return ((share.up + share.taxed) * of, of);
            };
            if share.taxed.is_zero() {
                out.market.up += above;
            }
            out.market.down += below;
            (*above, of)
        });
        for (deductibility, cost, worn, exchange) in by_tag.into_iter().filter(|x| !x.1.is_zero()) {
            if tag.connected_person {
                out.connected_persons += cost;
            }
            let left = match excess {
                None => cost,
                // The loss on a disposal is less than what it writes out: the excess may take all of it.
                Some((above, _)) if p.source == "disposal" && cost > Decimal::ZERO => (cost - above).max(Decimal::ZERO),
                Some((above, _)) if p.source == "disposal" => (cost - above).min(Decimal::ZERO),
                Some((_, of)) if of.is_zero() => cost,
                Some((above, of)) => cost - (cost - exchange) * above / of,
            };
            let worn = worn / cost;
            // What an earlier return taxed is not added back here: this period deducts it.
            if share.is_some_and(|share| share.taxed.is_zero()) {
                out.depreciation.1 += (cost - left) * worn;
            }
            costs.push((deductibility, left, tag.private_percent, gaps.connected.contains(&id), worn));
        }
    }
    // The user's own figure of the excess in purchases is taken off the Connected Persons' costs in proportion.
    let connected: Decimal = costs.iter().filter(|c| c.3).map(|c| c.1).sum();
    let typed = if connected > Decimal::ZERO {
        (gaps.typed_excess.max(Decimal::ZERO) / connected).min(Decimal::ONE)
    } else {
        Decimal::ZERO
    };
    for (deductibility, left, private_percent, paid_to_connected, worn) in costs {
        let cost = if paid_to_connected { left - left * typed } else { left };
        let deducted = matches!(deductibility, "normal" | "staff_entertainment" | "donation_qualifying" | "pension");
        out.connected_added |= paid_to_connected && !left.is_zero() && (!deducted || private_percent > Decimal::ZERO);
        // The private share is added back whole; only the business share follows its category's rule.
        let private = round2(cost * private_percent / Decimal::ONE_HUNDRED);
        *out.by_deductibility.entry(deductibility.to_string()).or_default() += cost - private;
        out.private_use += private;
        if !worn.is_zero() {
            *out.depreciation.0.entry(deductibility.to_string()).or_default() += (cost - private) * worn;
            out.depreciation.1 += (left - cost + private) * worn;
        }
    }
    out
}

fn income_total(postings: &[Posting], chart: &Chart, from: Date, to: Date) -> Decimal {
    nz(-net_by_account(postings, Some(from), to)
        .into_iter()
        .filter(|(code, _)| chart.get(code).kind == AccountType::Income)
        .map(|(_, b)| b)
        .sum::<Decimal>())
}

/// Negating a zero gives "-0" in `Decimal`; reports show plain 0.
fn nz(d: Decimal) -> Decimal {
    if d.is_zero() { Decimal::ZERO } else { d }
}

impl ProfitAndLoss {
    /// Amount of one account (0 when it has no activity).
    pub fn account(&self, code: &str) -> Decimal {
        self.lines.iter().find(|l| l.code == code).map(|l| l.amount).unwrap_or_default()
    }
}

pub fn pl_group(a: &Account) -> Option<&'static str> {
    match a.kind {
        AccountType::Income if a.code.starts_with("40") => Some("revenue"),
        AccountType::Income => Some("other_income"),
        AccountType::Expense if a.code.starts_with('5') => Some("cost_of_sales"),
        AccountType::Expense if a.code.starts_with('8') => Some("tax"),
        AccountType::Expense => Some("operating_expenses"),
        _ => None,
    }
}

/// The P&L of `[from, to]` on `basis`, with the income of the period on both bases.
/// The books loaded once, for computing many periods (the Corporate Tax loss and revenue history).
pub struct Books {
    src: Sources,
    chart: Chart,
}

impl Books {
    pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        Self::load_in_group(st, ctx, None).await
    }

    /// Only the representative preparing the group return has the keys to apportion over every member: its return's
    /// allocation goes into each member's books, its own too (`sources_in_group`).
    pub(crate) async fn load_in_group(st: &AppState, ctx: &CompanyCtx, group: Option<InGroup<'_>>) -> AppResult<Self> {
        Ok(Self { chart: Chart::load(st, ctx).await?, src: sources_in_group(st, ctx, group).await? })
    }

    pub fn profit_and_loss(&self, from: Date, to: Date, basis: Basis) -> ProfitAndLoss {
        profit_and_loss_of(&self.src, &self.chart, from, to, basis, None)
    }
    /// The same with what the values recorded in the returns change in `tax` (`TaxSummary::market`).
    pub fn profit_and_loss_at_market(&self, from: Date, to: Date, basis: Basis, gaps: &Gaps) -> ProfitAndLoss {
        profit_and_loss_with(&self.src, &self.chart, from, to, basis, None, gaps)
    }
}

/// Building blocks for reports over many periods or companies (budgets, consolidation).
impl Books {
    pub fn postings(&self, basis: Basis) -> Vec<Posting> {
        derive(&self.src, basis)
    }
    /// The P&L of `[from, to]` from postings already derived (no income-by-basis or tax summary).
    pub fn pl(&self, postings: &[Posting], from: Date, to: Date, basis: Basis) -> ProfitAndLoss {
        pl_of(postings, &self.chart, from, to, basis)
    }
    /// The balance sheet at `as_of` from postings already derived; `year_start` splits the earnings.
    pub fn balance_sheet(&self, postings: &[Posting], as_of: Date, year_start: Date, basis: Basis) -> BalanceSheet {
        balance_sheet_of(postings, &self.chart, as_of, year_start, basis)
    }
    /// Signed AED balances before revaluation, including the actual settlement rounding.
    pub(crate) fn foreign_balances(&self, day: Date, account: &str) -> HashMap<Uuid, Decimal> {
        open_foreign(&self.src, day, None)
            .into_iter()
            .filter(|o| o.account == account)
            .filter_map(|o| Some((o.document?, o.carried)))
            .collect()
    }
    pub(crate) fn group_postings(&self, basis: Basis) -> Vec<Posting> {
        derive_postings(&self.src, basis, true)
    }
    pub(crate) fn register(&self) -> Vec<Asset> {
        register(&self.src)
    }
    pub fn account(&self, code: &str) -> Account {
        self.chart.get(code)
    }
    /// `depreciation_codes` of these books.
    pub fn depreciation_codes(&self) -> std::collections::BTreeSet<String> {
        depreciation_codes(&self.src, &self.chart)
    }
    /// The tax tags of the expenses `keep` selects, from postings already derived.
    pub fn tax_summary(&self, postings: &[Posting], from: Date, to: Date, keep: impl Fn(&Uuid) -> bool) -> TaxSummary {
        let none = (&Gaps::default(), &HashMap::new());
        tax_summary(postings, &self.chart, &tags(&self.src), none, &self.depreciation_codes(), keep, from, to)
    }
    pub fn invoices(&self) -> &[Stored] {
        &self.src.invoices
    }
    /// The books with the foreign-currency bank accounts a revaluation restates (B063), which `sources` loads only once
    /// there are runs: for the first run, and for the period-end checklist asking for one.
    pub async fn load_for_revaluation(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        let mut books = Self::load(st, ctx).await?;
        if books.src.runs.is_empty() {
            books.src.fx_accounts = crate::bank::fx_accounts(st, ctx, Some(&books.src)).await?;
        }
        Ok(books)
    }
    /// The currencies of the balances a revaluation run on `day` restates (B063).
    pub fn foreign_currencies(&self, day: Date) -> Vec<String> {
        let mut all: Vec<String> = open_foreign(&self.src, day, None).into_iter().map(|o| o.currency).collect();
        all.sort();
        all.dedup();
        all
    }

    /// A backdated transaction can introduce a currency after a run was saved.
    pub(crate) fn missing_closing_rates(&self, day: Date) -> usize {
        let run = self.src.runs.iter().find(|r| r.date == day);
        self.foreign_currencies(day).iter().filter(|c| run.is_none_or(|r| !r.data.rates.contains_key(*c))).count()
    }
    /// Payments and refunds of `[from, to]` still booked at their document's rate because the rate of their day could not
    /// be had (`fx::fill_missing`).
    pub(crate) fn payments_without_rate(&self, from: Date, to: Date) -> usize {
        let dated = |date: Option<&str>| date.and_then(v::parse_date).is_some_and(|d| from <= d && d <= to);
        let sales = self.src.invoices.iter().map(|s| {
            let payments = s.doc.payments.iter().filter(|p| p.rate.is_none() && p.rate_missing.is_some());
            let refunds = s.doc.online_refunds.iter().filter(|r| r.rate.is_none() && r.rate_missing.is_some());
            payments.filter(|p| dated(Some(&p.date))).count() + refunds.filter(|r| dated(r.date.as_deref())).count()
        });
        let bills = self.src.expenses.iter().map(|e| {
            let paid = e.data.paid().iter().filter(|p| p.rate.is_none() && p.rate_missing.is_some());
            paid.filter(|p| dated(Some(&p.date))).count()
        });
        sales.chain(bills).sum()
    }
    /// A run's unrealised gain (positive) or loss per currency on its day.
    pub fn revaluation_effect(&self, run: Uuid, day: Date) -> BTreeMap<String, Decimal> {
        let mut out = BTreeMap::new();
        for p in revaluation_postings(&self.src).into_iter().filter(|p| p.source_id == Some(run) && p.date == day) {
            let gain: Decimal = p.lines.iter().filter(|l| l.account.starts_with('7')).map(|l| l.credit - l.debit).sum();
            out.insert(p.reference, gain);
        }
        out
    }
    /// Exchange differences of `[from, to]` per currency (docs/FX-RATES.md "Exchange differences"): realised on
    /// payments, refunds, bill payments and credit applied (7300), unrealised of revaluation runs and their reversals
    /// (7310), each with what makes it up. Gains are positive.
    pub(crate) fn fx_report(
        &self,
        from: Date,
        to: Date,
        basis: Basis,
        claims: &HashMap<Uuid, Vec<(Fcy, Decimal)>>,
    ) -> Value {
        let mut items: Vec<FxItem> =
            realised_fx(&self.src, basis).into_iter().filter(|x| from <= x.0 && x.0 <= to).collect();
        for (only, p) in &self.src.module {
            if only.is_some_and(|b| b != basis) || !(from..=to).contains(&p.date) {
                continue;
            }
            let Some(id) = p.source_id else { continue };
            for line in p.lines.iter().filter(|l| l.account == acct::FX_DIFFERENCES) {
                let gain = line.credit - line.debit;
                if let Some(leg) = &line.transfer {
                    let kind = if p.source == "stock" { "receipt" } else { "transfer" };
                    items.push((p.date, leg.currency.clone(), kind, id, p.reference.clone(), leg.amount, gain));
                } else if p.source == "expense_claim" {
                    // The posting fixes the total even if older receipt detail is unavailable.
                    let parts = claims.get(&id).map(Vec::as_slice).unwrap_or_default();
                    if parts.iter().map(|(_, x)| *x).sum::<Decimal>() == gain {
                        for (leg, part) in parts {
                            items.push((
                                p.date,
                                leg.currency.clone(),
                                "claim",
                                id,
                                p.reference.clone(),
                                leg.amount,
                                *part,
                            ));
                        }
                    } else {
                        items.push((p.date, "AED".into(), "claim", id, p.reference.clone(), Decimal::ZERO, gain));
                    }
                }
            }
        }
        if basis == Basis::Accrual {
            for p in revaluation_postings(&self.src).into_iter().filter(|p| from <= p.date && p.date <= to) {
                let gain: Decimal =
                    p.lines.iter().filter(|l| l.account.starts_with('7')).map(|l| l.credit - l.debit).sum();
                let kind = if p.memo.starts_with("Reversal") { "reversal" } else { "revaluation" };
                let id = p.source_id.unwrap_or_default();
                items.push((p.date, p.reference.clone(), kind, id, p.memo.clone(), Decimal::ZERO, gain));
            }
        }
        items.sort_by(|a, b| (&a.1, a.0).cmp(&(&b.1, b.0)));
        let unrealised = |k: &str| ["revaluation", "reversal"].contains(&k);
        let currencies: Vec<Value> = items
            .chunk_by(|a, b| a.1 == b.1)
            .map(|c| {
                let sum = |f: &dyn Fn(&FxItem) -> bool| c.iter().filter(|x| f(x)).map(|x| x.6).sum::<Decimal>();
                let (realised, open) = (sum(&|x| !unrealised(x.2)), sum(&|x| unrealised(x.2)));
                let list: Vec<Value> = c
                    .iter()
                    .map(|x| json!({ "date": x.0.to_string(), "kind": x.2, "source_id": x.3, "reference": x.4,
                                     "amount": x.5, "gain": x.6 }))
                    .collect();
                json!({ "currency": c[0].1, "realised": nz(realised), "unrealised": nz(open), "total": nz(realised + open),
                        "items": list })
            })
            .collect();
        let total: Decimal = items.iter().map(|x| x.6).sum();
        json!({ "from": from.to_string(), "to": to.to_string(), "currencies": currencies, "total": nz(total) })
    }
    pub fn expenses(&self) -> &[StoredExpense] {
        &self.src.expenses
    }
    /// The journal the journal `id` reverses.
    pub(crate) fn reverses(&self, id: Uuid) -> Option<Uuid> {
        self.src.journals.iter().find(|j| j.id == id)?.data.reverses
    }
    /// Journals up to `to` that move income or costs to retained earnings and nothing else: year-end closing entries,
    /// after which the year's profit and Corporate Tax read nil (the books carry the result over by themselves). One
    /// reversed on its own day is none.
    pub(crate) fn closing_entries(&self, to: Date) -> Vec<Uuid> {
        let closes = |j: &&Journal| {
            let of = |l: &JournalLine| {
                let a = self.chart.get(&l.account);
                (pl_group(&a).is_some(), a.subtype == "retained_earnings" && a.code != acct::OWNER_DRAWINGS)
            };
            let sides: Vec<_> = j.data.lines.iter().map(of).collect();
            v::parse_date(&j.data.date).is_some_and(|d| d <= to)
                && sides.iter().all(|s| s.0 || s.1)
                && sides.iter().any(|s| s.0)
                && sides.iter().any(|s| s.1)
        };
        let all: Vec<&Journal> = self.src.journals.iter().filter(closes).collect();
        let undoes = |a: &Journal, b: &Journal| a.data.reverses == Some(b.id) && a.data.date == b.data.date;
        all.iter().filter(|j| !all.iter().any(|o| undoes(o, j) || undoes(j, o))).map(|j| j.id).collect()
    }

    /// Reversed purchases (their entries and the reversal are in `postings`).
    pub fn reversed(&self) -> &[StoredExpense] {
        &self.src.reversed
    }
}

/// Expense accounts holding depreciation and amortisation: 7200, the right-of-use role (7210), the expense account of each
/// registered asset's class and the accounts of sub-type `depreciation` (EBITDA, `corporate_tax::period_input`).
fn depreciation_codes(src: &Sources, chart: &Chart) -> std::collections::BTreeSet<String> {
    let mut out: std::collections::BTreeSet<String> =
        src.assets.iter().map(|a| a.data.terms.accounts().2.to_string()).collect();
    // The class of a capital bill lives on the purchase, even with a register overlay.
    out.extend(
        src.expenses
            .iter()
            .filter(|e| e.data.capitalize)
            .filter_map(|e| e.data.asset_class.as_ref())
            .map(|c| c.expense_account.clone()),
    );
    out.insert(acct::DEPRECIATION.into());
    out.extend(role_code(&src.custom, "7210"));
    out.extend(chart.0.values().filter(|a| a.subtype == "depreciation").map(|a| a.code.clone()));
    out
}

fn profit_and_loss_of(
    src: &Sources,
    chart: &Chart,
    from: Date,
    to: Date,
    basis: Basis,
    filter: Option<&crate::dimensions::Filter>,
) -> ProfitAndLoss {
    profit_and_loss_with(src, chart, from, to, basis, filter, &Gaps::default())
}

fn profit_and_loss_with(
    src: &Sources,
    chart: &Chart,
    from: Date,
    to: Date,
    basis: Basis,
    filter: Option<&crate::dimensions::Filter>,
    gaps: &Gaps,
) -> ProfitAndLoss {
    let of = |b: Basis| filter.map_or_else(|| derive(src, b), |f| f.apply(derive(src, b)));
    let postings = of(basis);
    let other = of(if basis == Basis::Cash { Basis::Accrual } else { Basis::Cash });
    let (accrual, cash) = if basis == Basis::Cash { (&other, &postings) } else { (&postings, &other) };
    let mut pl = pl_of(&postings, chart, from, to, basis);
    pl.income_accrual_basis = income_total(accrual, chart, from, to);
    pl.income_cash_basis = income_total(cash, chart, from, to);
    // Proceeds not already in this basis's income: the cash basis books them whole, accrual only the gain.
    pl.disposal_proceeds = postings
        .iter()
        .filter(|p| p.source == "disposal" && p.date >= from && p.date <= to)
        .flat_map(|p| &p.lines)
        .map(|l| match l.account.as_str() {
            acct::BANK => l.debit - l.credit,
            // Sold on an invoice, the disposal takes its proceeds out of other income (`asset_postings`).
            acct::OTHER_INCOME => l.debit - l.credit,
            _ => Decimal::ZERO,
        })
        .sum();
    let assets = if gaps.cost.is_empty() { Vec::new() } else { register(src) };
    let costs = assets.iter().filter(|a| gaps.cost.contains_key(&a.id)).map(|a| (a.id, a.cost + a.added(to))).collect();
    let codes = depreciation_codes(src, chart);
    pl.tax = tax_summary(&postings, chart, &tags(src), (gaps, &costs), &codes, |_| true, from, to);
    pl
}

fn pl_of(postings: &[Posting], chart: &Chart, from: Date, to: Date, basis: Basis) -> ProfitAndLoss {
    let lines: Vec<PlLine> = net_by_account(postings, Some(from), to)
        .into_iter()
        .filter_map(|(code, b)| {
            let a = chart.get(&code);
            let group = pl_group(&a)?;
            let amount = if a.kind == AccountType::Income { -b } else { b };
            (!amount.is_zero()).then_some(PlLine { code, name: a.name, group, amount })
        })
        .collect();
    let sum = |g: &str| lines.iter().filter(|l| l.group == g).map(|l| l.amount).sum::<Decimal>();
    let (revenue, cost_of_sales, operating_expenses, other_income, corporate_tax) =
        (sum("revenue"), sum("cost_of_sales"), sum("operating_expenses"), sum("other_income"), sum("tax"));
    let gross_profit = revenue - cost_of_sales;
    let profit_before_tax = gross_profit - operating_expenses + other_income;
    ProfitAndLoss {
        from,
        to,
        basis,
        lines,
        revenue: nz(revenue),
        cost_of_sales: nz(cost_of_sales),
        gross_profit: nz(gross_profit),
        operating_expenses: nz(operating_expenses),
        other_income: nz(other_income),
        profit_before_tax: nz(profit_before_tax),
        corporate_tax: nz(corporate_tax),
        net_profit: nz(profit_before_tax - corporate_tax),
        income_accrual_basis: Decimal::ZERO,
        income_cash_basis: Decimal::ZERO,
        disposal_proceeds: Decimal::ZERO,
        tax: TaxSummary::default(),
    }
}

/// Profit and loss from the books, for the Corporate Tax computation and reports.
pub async fn profit_and_loss(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
    basis: Basis,
) -> AppResult<ProfitAndLoss> {
    let chart = Chart::load(st, ctx).await?;
    Ok(profit_and_loss_of(&sources(st, ctx).await?, &chart, from, to, basis, None))
}

#[derive(Serialize)]
pub struct BsLine {
    pub code: String,
    pub name: String,
    pub amount: Decimal,
}

#[derive(Serialize)]
pub struct BalanceSheet {
    #[serde(serialize_with = "ymd")]
    pub as_of: Date,
    pub basis: Basis,
    #[serde(serialize_with = "ymd")]
    pub year_start: Date,
    pub assets: Vec<BsLine>,
    pub liabilities: Vec<BsLine>,
    pub equity: Vec<BsLine>,
    /// Profit of earlier financial years not yet closed to retained earnings by a journal.
    pub prior_years_earnings: Decimal,
    pub current_year_earnings: Decimal,
    pub total_assets: Decimal,
    pub total_liabilities: Decimal,
    pub total_equity: Decimal,
}

fn balance_sheet_of(postings: &[Posting], chart: &Chart, as_of: Date, year_start: Date, basis: Basis) -> BalanceSheet {
    let (mut assets, mut liabilities, mut equity) = (Vec::new(), Vec::new(), Vec::new());
    let mut earnings = Decimal::ZERO;
    for (code, b) in net_by_account(postings, None, as_of) {
        let a = chart.get(&code);
        match a.kind {
            AccountType::Asset => assets.push(BsLine { code, name: a.name, amount: b }),
            AccountType::Liability => liabilities.push(BsLine { code, name: a.name, amount: -b }),
            AccountType::Equity => equity.push(BsLine { code, name: a.name, amount: -b }),
            AccountType::Income | AccountType::Expense => earnings -= b,
        }
    }
    let current: Decimal = net_by_account(postings, Some(year_start), as_of)
        .into_iter()
        .filter(|(code, _)| matches!(chart.get(code).kind, AccountType::Income | AccountType::Expense))
        .map(|(_, b)| -b)
        .sum();
    for list in [&mut assets, &mut liabilities, &mut equity] {
        list.retain(|l| !l.amount.is_zero());
    }
    let total = |l: &Vec<BsLine>| l.iter().map(|x| x.amount).sum::<Decimal>();
    let (total_assets, total_liabilities) = (total(&assets), total(&liabilities));
    let total_equity = total(&equity) + earnings;
    BalanceSheet {
        as_of,
        basis,
        year_start,
        assets,
        liabilities,
        equity,
        prior_years_earnings: nz(earnings - current),
        current_year_earnings: nz(current),
        total_assets: nz(total_assets),
        total_liabilities: nz(total_liabilities),
        total_equity: nz(total_equity),
    }
}

#[derive(Serialize)]
pub struct GlLine {
    #[serde(serialize_with = "ymd")]
    pub date: Date,
    pub source: &'static str,
    pub source_id: Option<Uuid>,
    pub reference: String,
    pub memo: String,
    pub debit: Decimal,
    pub credit: Decimal,
    /// In the account's natural direction (debit for assets and costs, credit otherwise).
    pub balance: Decimal,
    /// The line's amount in the document's currency, when not AED (`PostLine::fcy`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fcy: Option<Fcy>,
}

#[derive(Serialize)]
pub struct GeneralLedger {
    pub account: Account,
    #[serde(serialize_with = "ymd")]
    pub from: Date,
    #[serde(serialize_with = "ymd")]
    pub to: Date,
    pub opening: Decimal,
    pub lines: Vec<GlLine>,
    pub closing: Decimal,
}

fn general_ledger_of(postings: &[Posting], account: Account, from: Date, to: Date) -> GeneralLedger {
    let sign = if matches!(account.kind, AccountType::Asset | AccountType::Expense) {
        Decimal::ONE
    } else {
        Decimal::NEGATIVE_ONE
    };
    let mut balance = Decimal::ZERO;
    let mut lines = Vec::new();
    for p in postings.iter().filter(|p| p.date <= to) {
        for l in p.lines.iter().filter(|l| l.account == account.code) {
            balance += sign * (l.debit - l.credit);
            if p.date >= from {
                lines.push(GlLine {
                    date: p.date,
                    source: p.source,
                    source_id: p.source_id,
                    reference: p.reference.clone(),
                    memo: p.memo.clone(),
                    debit: l.debit,
                    credit: l.credit,
                    balance: nz(balance),
                    fcy: l.fcy.clone(),
                });
            }
        }
    }
    let moved: Decimal = lines.iter().map(|l| sign * (l.debit - l.credit)).sum();
    GeneralLedger { account, from, to, opening: nz(balance - moved), lines, closing: nz(balance) }
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default, Clone)]
struct ReportQuery {
    format: Option<String>,
    from: Option<String>,
    to: Option<String>,
    as_of: Option<String>,
    basis: Option<Basis>,
    account: Option<String>,
    /// A tracking dimension and one of its values (`none`: what none of them takes): the report as far as it is that
    /// value's (B115, `dimensions::Filter`).
    dimension: Option<Uuid>,
    value: Option<String>,
    /// The report by dimension (`dimension_report`): "pl" (default), "tb" or "bs".
    report: Option<String>,
}

fn opt_date(field: &'static str, s: &Option<String>) -> AppResult<Option<Date>> {
    s.as_deref().map(|d| v::parse_date(d).ok_or_else(|| AppError::field(field, "invalid_date"))).transpose()
}

/// Everything a report needs, with defaults: `to`/`as_of` today, `from` the start of that financial year.
struct ReportCtx {
    chart: Chart,
    basis: Basis,
    sources: Sources,
    postings: Vec<Posting>,
    from: Date,
    to: Date,
    year_start: Date,
    /// The dimension value the report is of, applied to `postings` already.
    filter: Option<crate::dimensions::Filter>,
}

async fn report_ctx(st: &AppState, ctx: &CompanyCtx, q: &ReportQuery) -> AppResult<ReportCtx> {
    let s = settings(st, ctx).await?;
    let basis = q.basis.unwrap_or(s.basis);
    let to = opt_date("to", &q.to)?.or(opt_date("as_of", &q.as_of)?).unwrap_or_else(invoices::today);
    let year_start = years(st, ctx).await?.start(to);
    let from = opt_date("from", &q.from)?.unwrap_or(year_start);
    if from > to {
        return Err(AppError::field("from", "out_of_range"));
    }
    let filter = crate::dimensions::Filter::parse(&s.dimensions, q.dimension, q.value.as_deref())?;
    let sources = sources(st, ctx).await?;
    let postings = derive(&sources, basis);
    let postings = match &filter {
        Some(f) => f.apply(postings),
        None => postings,
    };
    let chart = Chart::of(full_chart(st, ctx, &s).await?);
    Ok(ReportCtx { chart, basis, sources, postings, from, to, year_start, filter })
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let s = settings(&st, &ctx).await?;
    let closed = crate::filings::books_closed_until(&st.db, ctx.id).await?;
    let adjusting = crate::filings::adjusting_only(&st.db, ctx.id).await?;
    let (years, today) = (years(&st, &ctx).await?, invoices::today());
    let (start, end) = years.of(today);
    let starts: Vec<String> = years.budget_starts(today).iter().map(Date::to_string).collect();
    Ok(Json(
        json!({ "basis": s.basis,"framework":s.framework, "accounts": full_chart(&st, &ctx, &s).await?, "cash_basis_limit": CASH_BASIS_REVENUE_LIMIT,
                    "books_closed_until": closed.map(|d| d.to_string()), "adjusting_entries_only": adjusting,
                    "financial_year": { "start": start.to_string(), "end": end.to_string() }, "budget_starts": starts }),
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    framework: Option<String>,
    basis: Option<Basis>,
    /// Close the books up to this date; sent as `null`, reopens them all.
    books_closed_until: Option<String>,
    /// Why closed books are reopened (moving the date back).
    reason: Option<String>,
    /// "Corrections by adjusting entries only" (docs/LEDGER.md "Corrections by adjusting entries").
    adjusting_entries_only: Option<bool>,
}

/// Closes the books up to `until` (`None` reopens them all): nothing dated on or before it can be added,
/// changed or deleted, as in a filed VAT period (FTA checklist 2.22). Moving the date back reopens closed
/// periods: the owner only, with a reason kept, sealed, in the accounting settings' history. Returns the audit entry
/// to write once committed, `None` when the date stays.
async fn set_closed_until(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    until: Option<Date>,
    reason: Option<&str>,
) -> AppResult<Option<(&'static str, Value)>> {
    if until.is_some_and(|d| d > invoices::today()) {
        return Err(AppError::field("books_closed_until", "out_of_range"));
    }
    // `FOR UPDATE` waits for every write that began before (`CompanyCtx::begin` holds the row `FOR KEY SHARE`).
    let before: Option<Date> = sqlx::query_scalar("SELECT books_closed_until FROM companies WHERE id = $1 FOR UPDATE")
        .bind(ctx.id)
        .fetch_one(&mut *db)
        .await?;
    if before == until {
        return Ok(None);
    }
    let reopens = before.is_some_and(|b| until.is_none_or(|u| u < b));
    if reopens {
        ctx.require(Role::Owner)?;
        let mut e = Errors::default();
        e.text("reason", reason.unwrap_or_default().trim(), 3, 500);
        e.finish()?;
    }
    sqlx::query("UPDATE companies SET books_closed_until = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(until)
        .execute(&mut *db)
        .await?;
    if reopens {
        crate::closing::end_sign_offs(&mut *db, ctx, until).await?;
    }
    let after = json!({ "books_closed_until": until.map(|d| d.to_string()), "reason": reason.map(str::trim) });
    let before = json!({ "books_closed_until": before.map(|d| d.to_string()) });
    crate::revisions::record(db, ctx, "ledger_settings", ctx.id, Some(&before), &after).await?;
    let action = if reopens { "ledger.books_reopened" } else { "ledger.books_closed" };
    Ok(Some((action, json!({ "from": before["books_closed_until"], "until": after["books_closed_until"] }))))
}

/// Switches "corrections by adjusting entries only", kept in the accounting settings' history; `Some(on)` when it
/// changed (the audit entry to write once committed).
async fn set_adjusting_only(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, on: bool) -> AppResult<Option<bool>> {
    let before: bool =
        sqlx::query_scalar("SELECT adjusting_entries_only FROM companies WHERE id = $1 FOR NO KEY UPDATE")
            .bind(ctx.id)
            .fetch_one(&mut *db)
            .await?;
    if before == on {
        return Ok(None);
    }
    sqlx::query("UPDATE companies SET adjusting_entries_only = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(on)
        .execute(&mut *db)
        .await?;
    let (before, after) = (json!({ "adjusting_entries_only": before }), json!({ "adjusting_entries_only": on }));
    crate::revisions::record(db, ctx, "ledger_settings", ctx.id, Some(&before), &after).await?;
    Ok(Some(on))
}

/// Income measured on the cash basis over the last 12 months, for the cash-basis limit.
async fn recent_cash_income(st: &AppState, ctx: &CompanyCtx) -> AppResult<Decimal> {
    let (chart, today) = (Chart::load(st, ctx).await?, invoices::today());
    Ok(income_total(&postings(st, ctx, Basis::Cash).await?, &chart, today - Duration::days(365), today))
}

pub(crate) async fn close_books(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    end: Date,
) -> AppResult<Option<(&'static str, Value)>> {
    change_settings(st, ctx, tx, Some(Some(end)), &SettingsIn::default()).await
}

// Both entry points freeze the acquisition-period VAT under the same company lock.
async fn change_settings(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    close: Option<Option<Date>>,
    body: &SettingsIn,
) -> AppResult<Option<(&'static str, Value)>> {
    let closed = match close {
        Some(until) => set_closed_until(tx, ctx, until, body.reason.as_deref()).await?,
        None => None,
    };
    if body.basis.is_some() || body.framework.is_some() || closed.is_some() {
        // Not over an account `add_account` saves meanwhile: the settings hold both.
        lock_chart(tx, ctx).await?;
        let mut s = settings(st, ctx).await?;
        let previous = (s.closed_capital_vat.clone(), s.closed_years.clone());
        if closed.is_some() {
            if let Some(until) = close.flatten() {
                let purchases = expenses::load_range(st, ctx, None, Some(until)).await?;
                let ids: std::collections::BTreeSet<_> = purchases
                    .iter()
                    .filter(|e| e.data.capitalize_residual && !e.data.totals().residual_vat_aed.is_zero())
                    .map(|e| e.id)
                    .collect();
                s.closed_capital_vat.retain(|id, _| ids.contains(id));
                if ids.len() > s.closed_capital_vat.len() {
                    let src = Box::pin(sources(st, ctx)).await?;
                    for a in register(&src).into_iter().filter(|a| ids.contains(&a.id)) {
                        s.closed_capital_vat.insert(a.id, a.capital_vat);
                    }
                }
            } else {
                s.closed_capital_vat.clear();
            }
            // Days open again take the financial years as they are now.
            match close.flatten() {
                Some(until) => s.closed_years.iter_mut().for_each(|kept| kept.0 = kept.0.min(until)),
                None => s.closed_years.clear(),
            }
            s.closed_years.dedup_by_key(|kept| kept.0);
        }
        if let Some(basis) = body.basis {
            s.basis = basis;
        }
        if let Some(f) = &body.framework {
            if !matches!(f.as_str(), "ifrs" | "sme") {
                return Err(AppError::field("framework", "invalid"));
            }
            if f != "ifrs" && !leases::load(st, ctx).await?.is_empty() {
                return Err(AppError::conflict("leases_exist", "The lease register uses full IFRS"));
            }
            s.framework = Some(f.clone());
        }
        if body.basis.is_some()
            || body.framework.is_some()
            || previous != (s.closed_capital_vat.clone(), s.closed_years.clone())
        {
            save_settings(tx, ctx, &s).await?;
        }
    }
    Ok(closed)
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    v::Patch(body, cleared): v::Patch<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    // Both changes are checked before either is saved, and saved together: a refused one leaves both unchanged.
    let close = match &body.books_closed_until {
        Some(d) => Some(Some(v::parse_date(d).ok_or_else(|| AppError::field("books_closed_until", "invalid_date"))?)),
        None => cleared.iter().any(|f| f == "books_closed_until").then_some(None),
    };
    if body.basis == Some(Basis::Cash) && recent_cash_income(&st, &ctx).await? > Decimal::from(CASH_BASIS_REVENUE_LIMIT)
    {
        return Err(AppError::field("basis", "cash_basis_over_limit"));
    }
    let mut tx = if close.is_some() { ctx.begin_exclusive(&st.db).await? } else { ctx.begin(&st.db).await? };
    if let Some(Some(until)) = close {
        crate::closing::ensure_not_signed_before(&mut tx, &ctx, until).await?;
    }
    let closed = change_settings(&st, &ctx, &mut tx, close, &body).await?;
    let adjusting = match body.adjusting_entries_only {
        Some(on) => set_adjusting_only(&mut tx, &ctx, on).await?,
        None => None,
    };
    if let Some(on) = adjusting {
        ctx.audit_tx(&mut tx, "ledger.adjusting_entries_only", json!({ "on": on })).await?;
    }
    if let Some(basis) = body.basis {
        ctx.audit_tx(&mut tx, "ledger.settings_updated", json!({ "basis": basis })).await?;
    }
    if body.framework.is_some() {
        ctx.audit_tx(&mut tx, "ledger.framework_updated", json!({})).await?;
    }
    if let Some((action, details)) = &closed {
        ctx.audit_tx(&mut tx, action, details.clone()).await?;
    }
    tx.commit().await?;
    if let Some((action, details)) = closed {
        // The days just closed: their audit files and the audit trail, kept in Files (docs/FILES.md "Tax archive").
        let until = details["until"].as_str().and_then(v::parse_date);
        if let (Some(until), "ledger.books_closed") = (until, action) {
            let before = details["from"].as_str().and_then(v::parse_date);
            let fresh = ctx.refreshed(&st.db).await?;
            let from = crate::closing::closed_from(before, until, &years(&st, &ctx).await?);
            crate::return_file::archive_books_or_log(&st, &fresh, from, until).await;
        }
    }
    get_settings(State(st), ctx).await
}

async fn add_account(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(a): Input<CustomAccount>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    // A new bank account cannot take this code meanwhile.
    lock_chart(&mut tx, &ctx).await?;
    let mut s = settings(&st, &ctx).await?;
    let mut e = Errors::default();
    if a.code.len() != 4 || !a.code.bytes().all(|b| b.is_ascii_digit()) || a.code.starts_with('0') {
        e.add("code", "invalid");
    } else if full_chart(&st, &ctx, &s).await?.iter().any(|x| x.code == a.code) {
        e.add("code", "taken"); // a bank account's code included
    } else if kind_by_code(&a.code) != a.kind {
        e.add("type", "invalid"); // 1xxx assets, 2xxx liabilities, 3xxx equity, 4xxx income, 5xxx-9xxx costs
    }
    e.text("name", &a.name, 1, 100);
    e.finish()?;
    s.accounts.push(a.clone());
    save_settings(&mut tx, &ctx, &s).await?;
    ctx.audit_tx(&mut tx, "ledger.account_added", json!({ "code": a.code })).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!(full_chart(&st, &ctx, &s).await?))).into_response())
}

async fn accounts(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ReportQuery>) -> AppResult<Json<Value>> {
    let r = report_ctx(&st, &ctx, &q).await?;
    let balances = net_by_account(&r.postings, None, r.to);
    Ok(Json(json!(
        full_chart(&st, &ctx, &settings(&st, &ctx).await?)
            .await?
            .into_iter()
            .map(|a| {
                let b = balances.get(&a.code).copied().unwrap_or_default();
                let natural = if matches!(a.kind, AccountType::Asset | AccountType::Expense) { b } else { nz(-b) };
                json!({ "code": a.code, "name": a.name, "type": a.kind, "custom": a.custom, "role": a.role,
                        "subtype": a.subtype, "balance": natural })
            })
            .collect::<Vec<_>>()
    )))
}

async fn trial_balance_report(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ReportQuery>,
) -> AppResult<Json<TrialBalance>> {
    let r = report_ctx(&st, &ctx, &q).await?;
    Ok(Json(trial_balance(&r.postings, &r.chart, r.to, r.basis)))
}

async fn profit_and_loss_report(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ReportQuery>,
) -> AppResult<Json<ProfitAndLoss>> {
    let r = report_ctx(&st, &ctx, &q).await?;
    Ok(Json(profit_and_loss_of(&r.sources, &r.chart, r.from, r.to, r.basis, r.filter.as_ref())))
}

/// A report by tracking dimension (B115): `report` "pl" (the default), "tb" or "bs" of each value of `dimension` (an
/// archived one when it has postings) and of the part none of them takes, with the company's whole report: the columns
/// add up to it to the fils.
async fn dimension_report(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ReportQuery>,
) -> AppResult<Json<Value>> {
    let id = q.dimension.ok_or_else(|| AppError::field("dimension", "required"))?;
    let all = crate::dimensions::load(&st, &ctx).await?;
    let d = all.iter().find(|d| d.id == id).ok_or_else(AppError::not_found)?;
    let kind = q.report.clone().unwrap_or_else(|| "pl".into());
    if !["pl", "tb", "bs"].contains(&kind.as_str()) {
        return Err(AppError::field("report", "invalid"));
    }
    let r = report_ctx(&st, &ctx, &ReportQuery { dimension: None, value: None, ..q }).await?;
    let report = |postings: &[Posting]| match kind.as_str() {
        "tb" => json!(trial_balance(postings, &r.chart, r.to, r.basis)),
        "bs" => json!(balance_sheet_of(postings, &r.chart, r.to, r.year_start, r.basis)),
        _ => json!(pl_of(postings, &r.chart, r.from, r.to, r.basis)),
    };
    // Only the entries the report reads (a P&L its period, the others everything up to `to`), copied once per value.
    let in_range = |p: &&Posting| p.date <= r.to && (kind != "pl" || p.date >= r.from);
    let scoped: Vec<Posting> = r.postings.iter().filter(in_range).cloned().collect();
    let columns: Vec<Value> = crate::dimensions::columns(d)
        .into_iter()
        .filter_map(|(v, f)| {
            let postings = f.apply(scoped.clone());
            let used = !postings.is_empty();
            (used || v.is_some_and(|v| !v.archived)).then(|| {
                json!({ "value_id": v.map(|v| v.id), "name": v.map(|v| v.name.clone()),
                        "archived": v.is_some_and(|v| v.archived), "report": report(&postings) })
            })
        })
        .collect();
    Ok(Json(json!({ "dimension": { "id": d.id, "name": d.name }, "report": kind, "from": r.from.to_string(),
                    "to": r.to.to_string(), "basis": r.basis, "columns": columns, "total": report(&r.postings) })))
}

async fn balance_sheet_report(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ReportQuery>,
) -> AppResult<Json<BalanceSheet>> {
    let r = report_ctx(&st, &ctx, &q).await?;
    Ok(Json(balance_sheet_of(&r.postings, &r.chart, r.to, r.year_start, r.basis)))
}

async fn general_ledger_report(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ReportQuery>,
) -> AppResult<Response> {
    let r = report_ctx(&st, &ctx, &q).await?;
    let code = q.account.as_deref().ok_or_else(|| AppError::field("account", "required"))?;
    let gl = general_ledger_of(&r.postings, r.chart.get(code), r.from, r.to);
    match q.format.as_deref() {
        None | Some("json") => Ok(Json(gl).into_response()),
        Some(f) => {
            let name = format!("general-ledger-{}-{}", gl.account.code, r.to);
            let mut sheet = statements::gl_sheet(&gl);
            sheet.note.push_str(crate::payroll::left_out(&st, &ctx).await?);
            statements::download(&st, &ctx, f, &name, sheet).await
        }
    }
}

async fn list_postings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ReportQuery>,
) -> AppResult<Json<Vec<Posting>>> {
    let r = report_ctx(&st, &ctx, &q).await?;
    Ok(Json(r.postings.into_iter().filter(|p| p.date >= r.from && p.date <= r.to).collect()))
}

fn journal_json(j: &Journal) -> Value {
    let mut out = serde_json::to_value(&j.data).expect("journal serialises");
    out["id"] = json!(j.id);
    out["created_at"] = json!(crate::rfc3339(j.created_at));
    out
}

/// Every journal, newest first, with its approval when it had one (`approval`: pending, approved, rejected; one
/// pending or rejected is not in the books).
async fn list_journals(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let mut all = all_journals(&st.db, &ctx).await?;
    all.sort_by(|a, b| b.data.date.cmp(&a.data.date).then(b.created_at.cmp(&a.created_at)));
    let requests = crate::approvals::latest(&st, &ctx, &["journal"]).await?;
    let approval = |j: &Journal| {
        requests.get(&j.id).or_else(|| j.data.reverses.filter(|_| j.data.auto_reversal).and_then(|r| requests.get(&r)))
    };
    // Rejected attempts leave the original available, pending ones reserve it without cancelling it.
    let reversals: HashMap<_, _> = all
        .iter()
        .filter_map(|j| {
            let original = j.data.reverses?;
            match approval(j).map(|r| r.status.as_str()) {
                Some("rejected") => None,
                Some("pending") => Some((original, "pending")),
                _ => Some((original, "posted")),
            }
        })
        .collect();
    Ok(Json(
        all.iter()
            .map(|j| {
                let mut out = journal_json(j);
                out["reversed"] = json!(reversals.get(&j.id) == Some(&"posted"));
                out["reversal_pending"] = json!(reversals.get(&j.id) == Some(&"pending"));
                let own = approval(j);
                out["approval"] = json!(own.map(|r| r.summary()));
                out["posted"] = json!(own.is_none_or(|r| r.status == "approved"));
                out
            })
            .collect(),
    ))
}

async fn create_journal(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut data): Input<JournalData>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    (data.reverses, data.auto_reversal) = (None, false);
    let (id, pending) = post_journal(&st, &ctx, &data).await?;
    let status = if pending { StatusCode::ACCEPTED } else { StatusCode::CREATED };
    Ok((status, Json(json!({ "id": id, "approval": if pending { Some("pending") } else { None } }))).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReverseIn {
    date: Option<String>,
}

async fn reverse_journal(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(body): Input<ReverseIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    // Held through the insert: a second reversal at once would pass the check below too.
    let lease = crate::try_lock(&st.db, &format!("journal-reverse:{id}"))
        .await?
        .ok_or_else(|| AppError::conflict("already_reversed", "This journal is being reversed right now"))?;
    let done = reverse_locked(&st, &ctx, id, body).await;
    lease.release().await;
    let (rid, pending) = done?;
    let status = if pending { StatusCode::ACCEPTED } else { StatusCode::CREATED };
    Ok((status, Json(json!({ "id": rid, "approval": if pending { Some("pending") } else { None } }))).into_response())
}

fn reversal_of(j: &Journal, date: String) -> JournalData {
    JournalData {
        date,
        reference: j.data.reference.clone(),
        memo: format!("Reversal: {}", j.data.memo).chars().take(300).collect(),
        lines: j
            .data
            .lines
            .iter()
            .map(|l| JournalLine { account: l.account.clone(), debit: l.credit, credit: l.debit, dims: l.dims.clone() })
            .collect(),
        reverses: Some(j.id),
        auto_reversal: false,
    }
}

async fn reverse_locked(st: &AppState, ctx: &CompanyCtx, id: Uuid, body: ReverseIn) -> AppResult<(Uuid, bool)> {
    // Posted journals only; a reversal waiting for approval counts (it is not made twice), a rejected one does not.
    let all = all_journals(&st.db, ctx).await?;
    let requests = crate::approvals::latest(st, ctx, &["journal"]).await?;
    let state = |j: Uuid| requests.get(&j).map(|r| r.status.as_str());
    let j = all.iter().find(|j| j.id == id).ok_or_else(AppError::not_found)?;
    if matches!(state(id), Some("pending" | "rejected")) {
        return Err(AppError::conflict(
            "not_posted",
            "This journal is not in the books: it waits for approval or was rejected",
        ));
    }
    if all.iter().any(|x| x.data.reverses == Some(id) && state(x.id) != Some("rejected")) || j.data.reverses.is_some() {
        return Err(AppError::conflict("already_reversed", "This journal is already reversed"));
    }
    let data = reversal_of(j, body.date.unwrap_or_else(|| invoices::today().to_string()));
    data.validate(&Chart::load(st, ctx).await?)?;
    insert_journal(st, ctx, &data, None).await
}

fn asset_json(a: &Asset, today: Date) -> Value {
    let plan = a.schedule();
    let schedule = plan.monthly;
    let (cost, acc, ..) = a.terms.accounts();
    let delta = |code: &str| {
        plan.adjustments
            .iter()
            .filter(|p| p.date <= today)
            .flat_map(|p| &p.lines)
            .filter(|l| l.account == code)
            .map(|l| l.debit - l.credit)
            .sum::<Decimal>()
    };
    let accumulated = schedule.iter().filter(|(d, _)| *d <= today).map(|x| x.1).sum::<Decimal>() - delta(acc);
    let mut out = serde_json::to_value(a).expect("asset serialises");
    out["accumulated_depreciation"] = json!(accumulated);
    // What the books hold today: nothing before it is acquired; a disposal takes the cost out (IAS 16.67), until a
    // credit note takes the sale back, and a partial one its part of it.
    let out_of_books = a.acquired > today
        || a.disposed.is_some_and(|d| d <= today)
        || a.returned_sale().is_some_and(|(sold, back)| sold <= today && today < back);
    let held = if out_of_books { Decimal::ZERO } else { a.cost + a.added(today) + delta(cost) };
    out["cost_held"] = json!(held);
    out["net_book_value"] = json!(if held.is_zero() { Decimal::ZERO } else { held - accumulated });
    out["monthly_depreciation"] = json!(schedule.first().map(|x| x.1).unwrap_or_default());
    out["schedule"] =
        json!(schedule.iter().map(|(d, x)| json!({ "date": d.to_string(), "amount": x })).collect::<Vec<_>>());
    out
}

/// The version of each asset an edit is checked against, by the id the register shows: a capitalised purchase and what
/// the register keeps of it are one asset, so the later change of either counts.
fn asset_versions(stored: &[StoredAsset], expenses: &[StoredExpense]) -> HashMap<Uuid, time::OffsetDateTime> {
    let mut out: HashMap<Uuid, _> =
        expenses.iter().filter(|e| e.data.capitalize).map(|e| (e.id, e.updated_at)).collect();
    for s in stored {
        out.entry(s.expense_id.unwrap_or(s.id)).and_modify(|at| *at = s.updated_at.max(*at)).or_insert(s.updated_at);
    }
    out
}

/// The register, then the reversed manual assets (`reversal` set) the history keeps.
async fn list_assets(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let src = Box::pin(sources(&st, &ctx)).await?;
    let today = invoices::today();
    let reversed = reversed_assets(&src.assets, &[]);
    let seen = asset_versions(&src.assets, &src.expenses);
    let row = |a: &Asset| {
        let mut out = asset_json(a, today);
        out["updated_at"] = json!(seen.get(&a.id).map(|at| crate::rfc3339(*at)));
        out
    };
    Ok(Json(register(&src).iter().chain(&reversed).map(row).collect()))
}

/// `linked`: the posting date and capitalised purchase an overlay belongs to.
fn validate_asset(a: &AssetData, chart: &Chart, linked: Option<(Date, &StoredExpense)>) -> AppResult<()> {
    let mut e = Errors::default();
    let max = Decimal::from(1_000_000_000_000_i64);
    let (acquired, cost) = match linked {
        Some((day, e)) => (Some(day), expense_cost(e)),
        None => {
            e.text("name", &a.name, 1, 200);
            let acquired = v::parse_date(&a.acquired);
            if acquired.is_none() {
                e.add("acquired", if a.acquired.is_empty() { "required" } else { "invalid_date" });
            }
            e.decimal("cost", a.cost, Decimal::new(1, 2), max, 2);
            if !(1..=600).contains(&a.useful_life_months) {
                e.add("useful_life_months", "out_of_range");
            }
            if !chart.0.contains_key(&a.paid_from) {
                e.add("paid_from", "invalid");
            }
            (acquired, a.cost)
        }
    };
    if linked.is_some() {
        e.opt_text("name", &Some(a.name.clone()).filter(|n| !n.is_empty()), 200);
    }
    e.decimal("residual", a.residual, Decimal::ZERO, cost, 2);
    if let Some(d) = &a.disposed {
        match (v::parse_date(d), acquired) {
            (None, _) => e.add("disposed", "invalid_date"),
            (Some(d), Some(acq))
                if d < acq || a.sale.as_ref().and_then(|s| opt_day(&s.returned)).is_some_and(|r| d < r) =>
            {
                e.add("disposed", "out_of_range")
            }
            _ => {}
        }
        e.decimal("proceeds", a.proceeds.unwrap_or_default(), Decimal::ZERO, max, 2);
    }
    e.opt_text("notes", &a.notes, 1000);
    if let Some(c) = &a.capital_scheme {
        let purchase = linked.map(|(_, bill)| &bill.data);
        let start = purchase.filter(|_| c.supply_acquisition).and_then(|d| d.supply_day()).or(acquired);
        c.validate(&mut e, start, purchase.map(capital_use), a.disposed.as_deref());
    }
    e.finish()
}

/// A sale for a price is a supply: made on an invoice line (`sell_assets`), with its VAT. The register records a
/// scrapping (no proceeds), or a transfer with the business, which is no supply (Decree-Law Art. 7(2): the
/// capital assets scheme's `transferred` on the disposal day); a disposal recorded with proceeds before this rule is
/// kept as it is.
fn ensure_scrapped(a: &AssetData, before: Option<&AssetData>) -> AppResult<()> {
    let proceeds = |d: &AssetData| d.proceeds.unwrap_or_default();
    let changed = before.is_none_or(|b| b.disposed != a.disposed || proceeds(b) != proceeds(a));
    let with_business =
        a.capital_scheme.as_ref().is_some_and(|c| c.transferred.is_some() && c.transferred == a.disposed);
    if a.disposed.is_some() && proceeds(a) > Decimal::ZERO && changed && !with_business {
        return Err(AppError::field("proceeds", "invoice_required"));
    }
    Ok(())
}

/// `409 sold_on_invoice`: an asset an invoice sold leaves the register with it; that invoice is credited first.
fn ensure_not_sold(data: &AssetData) -> AppResult<()> {
    if data.sale.as_ref().is_some_and(|x| x.returned.is_none()) {
        return Err(AppError::conflict(
            "sold_on_invoice",
            "An invoice sold this asset: issue a credit note for it first",
        ));
    }
    Ok(())
}

/// Lock the purchase even before its first overlay exists. Multi-line sales take both sets in ID order.
async fn lock_assets(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<()> {
    expenses::lock_rows(tx, ctx, ids).await?;
    sqlx::query(
        "SELECT id FROM fixed_assets WHERE company_id=$1 AND (id=ANY($2) OR expense_id=ANY($2)) ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(ids)
    .fetch_all(tx)
    .await?;
    Ok(())
}

/// The caller has already locked or updated the purchase in this transaction.
pub(crate) async fn ensure_not_sold_id(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    check_purchase_asset(tx, ctx, id, None).await
}

pub(crate) async fn check_purchase_asset(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    next: Option<&StoredExpense>,
) -> AppResult<()> {
    let row: Option<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT id,data FROM fixed_assets WHERE company_id=$1 AND expense_id=$2 FOR UPDATE")
            .bind(ctx.id)
            .bind(id)
            .fetch_optional(tx)
            .await?;
    if let Some((rid, data)) = row {
        let overlay = open_doc(&ctx.dek, "fixed_assets", rid, &data)?;
        if let Some(a) = next.and_then(|e| expense_asset(e, Some(&overlay))) {
            if a.residual > a.cost || a.disposed.is_some_and(|d| d < a.acquired) {
                return Err(AppError::field("capitalize", "out_of_range"));
            }
            a.check_terms()?;
        } else {
            ensure_not_sold(&overlay)?;
        }
    }
    Ok(())
}

async fn create_asset_inner(st: &AppState, ctx: &CompanyCtx, mut a: AssetData) -> AppResult<Uuid> {
    if a.paid_from.is_empty() {
        a.paid_from = acct::BANK.into();
    }
    (a.reversal, a.corrects, a.sale) = (None, None, None);
    scheme_calendar(&mut a, None);
    a.prepare(st, ctx, None).await?;
    validate_asset(&a, &Chart::load(st, ctx).await?, None)?;
    ensure_scrapped(&a, None)?;
    let id = Uuid::now_v7();
    let asset = manual_asset(id, &a);
    if let Some(x) = &asset {
        x.check_terms()?;
    }
    crate::filings::ensure_books_open(&st.db, ctx.id, changed_dates(None, asset.as_ref())).await?;
    if a.capital_scheme.is_some() {
        let expenses = expenses::load_range(st, ctx, None, None).await?;
        let before = assets(&load_assets(st, ctx).await?, &expenses);
        let after: Vec<Asset> = before.iter().cloned().chain(asset).collect();
        ensure_recovery_unlocked(st, ctx, &expenses, &before, &after).await?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO fixed_assets (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "fixed_assets", id, &a))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "ledger.asset_created", json!({ "asset_id": id })).await?;
    tx.commit().await?;
    Ok(id)
}

async fn create_asset(State(st): State<AppState>, ctx: CompanyCtx, Input(a): Input<AssetData>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let id = create_asset_inner(&st, &ctx, a).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))).into_response())
}

/// Preserve the calendar of an existing scheme on a partial edit. New schemes use Art. 58(3).
fn scheme_calendar(a: &mut AssetData, stored: Option<&AssetData>) {
    if let Some(s) = &mut a.capital_scheme {
        let prior = stored.and_then(|d| d.capital_scheme.as_ref());
        s.supply_acquisition = prior.is_none_or(|old| old.supply_acquisition);
        if s.first_use_year.is_none() {
            s.first_use_year = prior.map_or(Some(false), |c| c.first_use_year);
        } else if s.first_use_year == Some(true) && prior.is_some_and(|c| c.first_use_year.is_none()) {
            s.first_use_year = None;
        }
    }
}

/// The sale an invoice recorded stays as it is (server-only), and so do the disposal fields under it.
fn kept_sale(a: &mut AssetData, stored: Option<&AssetData>) {
    scheme_calendar(a, stored);
    a.sale = stored.and_then(|s| s.sale.clone());
    if a.sale.as_ref().is_some_and(|s| s.returned.is_none()) {
        (a.disposed, a.proceeds) = stored.map(|s| (s.disposed.clone(), s.proceeds)).unwrap_or_default();
    }
}

fn sale_values(s: &Stored) -> Vec<Decimal> {
    let t = s.doc.totals();
    let mut values = s.doc.line_values_aed(&t);
    // An asset-only invoice leaves no sales line to absorb the final conversion rounding.
    if s.doc.input.lines.iter().all(|l| l.asset_id.is_some())
        && let Some(largest) = (0..values.len()).max_by_key(|i| values[*i])
    {
        let rest = s.doc.asset_net_aed(&t) - values.iter().sum::<Decimal>();
        values[largest] += rest;
    }
    values
}

/// Records what an issued document's fixed-asset lines do to the register, in the issuing transaction (docs/LEDGER.md
/// "Selling a fixed asset"): an invoice sells the asset at its tax date, a credit note of that invoice credits the
/// sale. A return must account for the full sale including debit notes, without rewriting the original proceeds.
pub(crate) async fn sell_assets(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    s: &Stored,
    original: Option<Uuid>,
) -> AppResult<()> {
    let date = crate::filings::tax_date(s).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
    let ids: Vec<_> = s.doc.input.lines.iter().filter_map(|l| l.asset_id).collect();
    lock_assets(tx, ctx, &ids).await?;
    let expenses = expenses::load_ids(st, ctx, &ids).await?;
    let values = sale_values(s);
    let mut earlier_debits = None;
    for (i, (l, value)) in s.doc.input.lines.iter().zip(values).enumerate() {
        let Some(id) = l.asset_id else { continue };
        let invalid = || AppError::field(format!("lines.{i}.asset_id"), "invalid");
        // Read under the row lock: two documents selling the same asset at once do not both pass.
        let rows = sqlx::query(
            "SELECT id, expense_id, data, updated_at FROM fixed_assets \
             WHERE company_id = $1 AND (id = $2 OR expense_id = $2) \
             FOR UPDATE",
        )
        .bind(ctx.id)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let stored: Vec<StoredAsset> = rows
            .iter()
            .map(|r| {
                let rid: Uuid = r.get("id");
                let data = open_doc(&ctx.dek, "fixed_assets", rid, r.get::<Vec<u8>, _>("data").as_slice())?;
                Ok(StoredAsset { id: rid, expense_id: r.get("expense_id"), data, updated_at: r.get("updated_at") })
            })
            .collect::<AppResult<_>>()?;
        let before = assets(&stored, &expenses).into_iter().find(|a| a.id == id).ok_or_else(invalid)?;
        let row = stored.iter().find(|r| r.id == id || r.expense_id == Some(id));
        let mut data = row.map(|r| r.data.clone()).unwrap_or_default();
        let sold_by = data.sale.as_ref().filter(|x| x.returned.is_none()).map(|x| x.invoice_id);
        match (s.kind.as_str(), s.doc.input.debit_note.is_some()) {
            ("invoice", false) => {
                // shortcut: an asset taken back once is not sold on an invoice again; enter it anew to sell it.
                if before.disposed.is_some() || data.sale.is_some() {
                    return Err(AppError::conflict(
                        "asset_disposed",
                        "This fixed asset is already sold or disposed of",
                    ));
                }
                if date < before.acquired
                    || [&before.terms.impairments, &before.terms.partial_disposals, &before.terms.production]
                        .into_iter()
                        .flatten()
                        .any(|e| v::parse_date(&e.date).is_some_and(|d| d >= date))
                {
                    return Err(AppError::field("issue_date", "out_of_range"));
                }
                // A taxable (5% or 0%) or exempt sale: what the capital assets scheme's remaining years count as.
                let how =
                    data.capital_scheme.is_some().then(|| if l.tax_category == "E" { "exempt" } else { "taxable" });
                data.sale = Some(AssetSale {
                    invoice_id: s.id,
                    date: date.to_string(),
                    proceeds: value,
                    credited: Decimal::ZERO,
                    debited: Some(Decimal::ZERO),
                    returned: None,
                    disposal: how.map(Into::into),
                });
                if let Some(c) = &mut data.capital_scheme {
                    c.disposal = how.map(Into::into);
                }
            }
            // A credit or debit note corrects the invoice that sold it.
            _ if sold_by.is_none() || sold_by != original => return Err(invalid()),
            _ => {
                let sale = data.sale.as_mut().expect("open sale");
                if v::parse_date(&sale.date).is_none_or(|disposed| date < disposed) {
                    return Err(AppError::field("issue_date", "out_of_range"));
                }
                if sale.debited.is_none() && earlier_debits.is_none() {
                    let mut amounts = HashMap::<Uuid, Decimal>::new();
                    for d in invoices::load_kinds(&mut *tx, ctx, false).await?.iter().filter(|d| {
                        d.issued() && d.doc.input.debit_note.as_ref().and_then(|n| n.original_invoice_id) == original
                    }) {
                        for (line, amount) in d.doc.input.lines.iter().zip(sale_values(d)) {
                            if let Some(asset) = line.asset_id {
                                *amounts.entry(asset).or_default() += amount;
                            }
                        }
                    }
                    earlier_debits = Some(amounts);
                }
                let debited = sale.debited.get_or_insert_with(|| {
                    earlier_debits.as_ref().and_then(|m| m.get(&id)).copied().unwrap_or_default()
                });
                if s.kind == "credit_note" {
                    sale.credited += value;
                } else {
                    *debited += value;
                }
                let total = sale.proceeds + *debited;
                if sale.credited > total {
                    return Err(AppError::field(format!("lines.{i}.asset_id"), "out_of_range"));
                }
                // VAT Law Art. 61(1)(a),(c),(d): a price reduction alone returns no goods.
                if sale.credited == total && s.doc.moves_goods == Some(true) {
                    sale.returned = Some(date.to_string());
                    if let Some(c) = &mut data.capital_scheme {
                        // A sale recorded before `sale.disposal` existed has its treatment on the scheme only.
                        sale.disposal = sale.disposal.take().or(c.disposal.take());
                    }
                }
            }
        }
        let after = if before.source == "expense" {
            expenses.iter().find(|e| e.id == id).and_then(|e| expense_asset(e, Some(&data)))
        } else {
            manual_asset(id, &data)
        };
        crate::filings::ensure_books_open(&st.db, ctx.id, changed_dates(Some(&before), after.as_ref())).await?;
        // Its capital assets scheme entries (the years a sale settles, their reversal by a credit note) are input tax
        // of the periods they are reported in: none may move in a closed one.
        if before.capital_scheme.is_some() {
            ensure_recovery_unlocked(st, ctx, &expenses, std::slice::from_ref(&before), after.as_slice()).await?;
        }
        let row_id = row.map_or_else(Uuid::now_v7, |r| r.id);
        let expense_id = if before.source == "expense" { Some(id) } else { None };
        crate::revisions::record(tx, ctx, "fixed_assets", id, row.map(|r| &r.data), &data).await?;
        sqlx::query(
            "INSERT INTO fixed_assets (id, company_id, expense_id, data, updated_at) \
             VALUES ($1, $2, $3, $4, clock_timestamp()) \
             ON CONFLICT (id) DO UPDATE SET data = EXCLUDED.data, updated_at = EXCLUDED.updated_at",
        )
        .bind(row_id)
        .bind(ctx.id)
        .bind(expense_id)
        .bind(seal_doc(&ctx.dek, "fixed_assets", row_id, &data))
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Edits a manual asset, or saves the overlay (name, residual value, disposal) of a capitalised expense.
async fn update_asset(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut a, seen): Edit<AssetData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let chart = Chart::load(&st, &ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_assets(&mut tx, &ctx, &[id]).await?;
    let stored = load_assets(&st, &ctx).await?;
    let expenses = expenses::load_range(&st, &ctx, None, None).await?;
    if let Some(at) = asset_versions(&stored, &expenses).get(&id) {
        v::check_seen(seen, *at)?;
    }
    let (row_id, expense_id, mut after) = if let Some(s) = stored.iter().find(|s| s.id == id && s.expense_id.is_none())
    {
        if s.data.reversal.is_some() {
            return Err(already_reversed("asset"));
        }
        if a.paid_from.is_empty() {
            a.paid_from = s.data.paid_from.clone();
        }
        (a.reversal, a.corrects) = (None, s.data.corrects);
        kept_sale(&mut a, Some(&s.data));
        a.prepare(&st, &ctx, Some(&s.data)).await?;
        validate_asset(&a, &chart, None)?;
        ensure_scrapped(&a, Some(&s.data))?;
        (s.id, None, manual_asset(id, &a))
    } else {
        let e = expenses.iter().find(|e| e.id == id && e.data.capitalize).ok_or_else(AppError::not_found)?;
        (a.reversal, a.corrects) = (None, None);
        let overlay = stored.iter().find(|s| s.expense_id == Some(id)).map(|s| &s.data);
        kept_sale(&mut a, overlay);
        a.terms.class = None;
        a.terms.class_id = None;
        let acquired = e.data.tax_point().ok_or_else(AppError::not_found)?;
        validate_asset(&a, &chart, Some((acquired, e)))?;
        ensure_scrapped(&a, overlay)?;
        let row = stored.iter().find(|s| s.expense_id == Some(id)).map(|s| s.id).unwrap_or_else(Uuid::now_v7);
        (row, Some(id), expense_asset(e, Some(&a)))
    };
    // Compare the same depreciable bases as derive(), including irrecoverable VAT.
    let register = if expenses
        .iter()
        .any(|e| Some(e.id) == expense_id && e.data.capitalize_residual && !e.data.totals().residual_vat_aed.is_zero())
    {
        register(&Box::pin(sources(&st, &ctx)).await?)
    } else {
        assets(&stored, &expenses)
    };
    let before_asset = register.iter().find(|x| x.id == id).cloned();
    if let Some(x) = &mut after {
        if let Some(b) = &before_asset {
            x.capital_vat = b.capital_vat;
            x.cost += b.capital_vat;
        }
        x.check_terms()?;
    }
    if let (Some(b), Some(a)) = (&before_asset, &after)
        && posted_changed(b, a)
        && crate::filings::adjusting_only(&st.db, ctx.id).await?
    {
        return Err(crate::filings::adjusting_entries_only("asset"));
    }
    crate::filings::ensure_books_open(&st.db, ctx.id, changed_dates(before_asset.as_ref(), after.as_ref())).await?;
    // So do the capital assets scheme adjustments of the asset (and the input tax figures its sale changes).
    if before_asset.as_ref().is_some_and(|b| b.capital_scheme.is_some()) || a.capital_scheme.is_some() {
        let next: Vec<Asset> = register.iter().filter(|x| x.id != id).cloned().chain(after.clone()).collect();
        ensure_recovery_unlocked(&st, &ctx, &expenses, &register, &next).await?;
    }
    let before = stored.iter().find(|s| s.id == row_id).map(|s| &s.data);
    // Under the asset id the register shows (the expense id for a capitalised expense).
    crate::revisions::record(&mut tx, &ctx, "fixed_assets", id, before, &a).await?;
    sqlx::query(
        "INSERT INTO fixed_assets (id, company_id, expense_id, data, updated_at) \
         VALUES ($1, $2, $3, $4, clock_timestamp()) \
         ON CONFLICT (id) DO UPDATE SET data = EXCLUDED.data, updated_at = EXCLUDED.updated_at",
    )
    .bind(row_id)
    .bind(ctx.id)
    .bind(expense_id)
    .bind(seal_doc(&ctx.dek, "fixed_assets", row_id, &a))
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "ledger.asset_updated", json!({ "asset_id": id, "disposed": a.disposed })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": id })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReverseAssetIn {
    /// The corrected asset, entered with the reversal.
    replacement: Option<AssetData>,
}

/// Reverses a manual asset: it leaves the register and the books keep its entries with their reversal; with a
/// `replacement`, the corrected asset is entered in the same transaction (docs/LEDGER.md "Corrections by adjusting
/// entries"). An asset capitalised from a purchase is corrected by reversing the purchase.
async fn reverse_asset(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(body, seen): Edit<ReverseAssetIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_assets(&mut tx, &ctx, &[id]).await?;
    let stored = load_assets(&st, &ctx).await?;
    let s = stored.iter().find(|s| s.id == id || s.expense_id == Some(id)).ok_or_else(AppError::not_found)?;
    v::check_seen(seen, s.updated_at)?;
    if s.expense_id.is_some() {
        return Err(AppError::conflict(
            "from_purchase",
            "This asset was capitalised from a purchase: reverse the purchase",
        ));
    }
    ensure_not_sold(&s.data)?;
    // Every entry of it: reversed up to today, removed after (`register_dates`).
    let mut dates = changed_dates(manual_asset(id, &s.data).as_ref(), None);
    let replacement = match body.replacement {
        Some(mut r) => {
            if r.paid_from.is_empty() {
                r.paid_from = s.data.paid_from.clone();
            }
            (r.reversal, r.corrects, r.sale) = (None, Some(id), None);
            scheme_calendar(&mut r, None);
            r.prepare(&st, &ctx, Some(&s.data)).await?;
            validate_asset(&r, &Chart::load(&st, &ctx).await?, None)?;
            // As an edit: the asset it replaces may keep its disposal; a new sale for a price is made on an invoice.
            ensure_scrapped(&r, Some(&s.data))?;
            let rid = Uuid::now_v7();
            if let Some(x) = manual_asset(rid, &r) {
                x.check_terms()?;
                dates.extend(changed_dates(None, Some(&x)));
            }
            Some((rid, r))
        }
        None => None,
    };
    crate::filings::ensure_books_open(&st.db, ctx.id, dates).await?;
    // Its capital assets scheme adjustments, and the replacement's, may sit in a closed period of their own.
    let entered = replacement.as_ref().and_then(|(rid, r)| manual_asset(*rid, r));
    ensure_scheme_kept(&st, &ctx, id, entered).await?;
    let before = &s.data;
    if before.reversal.is_some() {
        return Err(already_reversed("asset"));
    }
    let replaced_by = replacement.as_ref().map(|r| r.0);
    let after = AssetData { reversal: Some(Reversal::now(&ctx, replaced_by)), ..before.clone() };
    crate::revisions::record(&mut tx, &ctx, "fixed_assets", id, Some(&before), &after).await?;
    sqlx::query("UPDATE fixed_assets SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "fixed_assets", id, &after))
        .execute(&mut *tx)
        .await?;
    if let Some((rid, r)) = &replacement {
        sqlx::query("INSERT INTO fixed_assets (id, company_id, data) VALUES ($1, $2, $3)")
            .bind(rid)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "fixed_assets", *rid, r))
            .execute(&mut *tx)
            .await?;
    }
    ctx.audit_tx(&mut tx, "ledger.asset_reversed", json!({ "asset_id": id, "replaced_by": replaced_by })).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "replaced_by": replaced_by }))).into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/ledger/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/ledger/accounts", get(accounts).post(add_account))
        .route("/api/companies/{cid}/ledger/accounts/{code}", put(statements::classify))
        .route("/api/companies/{cid}/ledger/journals", get(list_journals).post(create_journal))
        .route("/api/companies/{cid}/ledger/journals/{id}/reverse", post(reverse_journal))
        .route("/api/companies/{cid}/ledger/postings", get(list_postings))
        .route("/api/companies/{cid}/ledger/leases", get(leases::list).post(leases::create))
        .route("/api/companies/{cid}/ledger/leases/{id}", delete(leases::remove))
        .route("/api/companies/{cid}/ledger/leases/{id}/modify", post(leases::modify))
        .route("/api/companies/{cid}/ledger/asset-classes", get(assets::classes).post(assets::add_class))
        .route("/api/companies/{cid}/ledger/fixed-assets/roll-forward", get(assets::roll_forward))
        .route("/api/companies/{cid}/ledger/fixed-assets", get(list_assets).post(create_asset))
        .route("/api/companies/{cid}/ledger/fixed-assets/{id}", put(update_asset))
        .route("/api/companies/{cid}/ledger/fixed-assets/{id}/reverse", post(reverse_asset))
        .route("/api/companies/{cid}/ledger/reports/trial-balance", get(trial_balance_report))
        .route("/api/companies/{cid}/ledger/reports/profit-and-loss", get(profit_and_loss_report))
        .route("/api/companies/{cid}/ledger/reports/balance-sheet", get(balance_sheet_report))
        .route("/api/companies/{cid}/ledger/reports/general-ledger", get(general_ledger_report))
        .route("/api/companies/{cid}/ledger/reports/statement", get(statements::report))
        .route("/api/companies/{cid}/ledger/reports/by-dimension", get(dimension_report))
}

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "ledger_settings.data",
        aad: "ledger_settings",
        select: "SELECT company_id AS id, data FROM ledger_settings WHERE company_id = $1",
        update: "UPDATE ledger_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "journals.data",
        aad: "journals",
        select: "SELECT id, data FROM journals WHERE company_id = $1",
        update: "UPDATE journals SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "asset_classes.data",
        aad: "asset_classes",
        select: "SELECT id,data FROM asset_classes WHERE company_id=$1",
        update: "UPDATE asset_classes SET data=$2 WHERE id=$1",
    },
    Rotated {
        column: "leases.data",
        aad: "leases",
        select: "SELECT id,data FROM leases WHERE company_id=$1",
        update: "UPDATE leases SET data=$2 WHERE id=$1",
    },
    Rotated {
        column: "fixed_assets.data",
        aad: "fixed_assets",
        select: "SELECT id, data FROM fixed_assets WHERE company_id = $1",
        update: "UPDATE fixed_assets SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

const DATE: &str = "YYYY-MM-DD";

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "get_profit_and_loss",
        description: "Profit and loss from the books for a period (defaults to the current financial year to date): revenue, cost of sales, operating expenses by account, net profit. Basis defaults to the company setting (accrual or cash). With dimension and value (ids from list_dimensions; value \"none\" for the unassigned part) it is that branch's, cost centre's or department's P&L.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "from": { "type": "string", "description": DATE }, "to": { "type": "string", "description": DATE },
                        "basis": { "type": "string", "enum": ["accrual", "cash"] },
                        "dimension": { "type": "string" }, "value": { "type": "string" } }),
                &[],
            )
        },
    },
    Tool {
        name: "get_balance_sheet",
        description: "Balance sheet as of a date (default today): assets, liabilities, equity and earnings.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "as_of": { "type": "string", "description": DATE } }), &[]),
    },
    Tool {
        name: "get_trial_balance",
        description: "Trial balance as of a date (default today): debit or credit balance of every account.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "as_of": { "type": "string", "description": DATE } }), &[]),
    },
    Tool {
        name: "get_account_ledger",
        description: "General ledger of one account (code such as 1010 Bank, 1100 Receivables, 6100 Rent): opening balance, every posting with running balance, closing balance.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "account": { "type": "string", "description": "4-digit account code" },
                        "from": { "type": "string", "description": DATE }, "to": { "type": "string", "description": DATE } }),
                &["account"],
            )
        },
    },
    Tool {
        name: "create_journal_entry",
        description: "Post a manual journal entry (opening balances, accruals, corrections). Lines must balance: total debits = total credits; each line is either a debit or a credit on an account code from get_trial_balance or the chart. Never the VAT accounts 1300 or 2100: VAT is booked by invoices and purchases.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "date": { "type": "string", "description": DATE },
                    "memo": { "type": "string" },
                    "reference": { "type": "string" },
                    "lines": { "type": "array", "items": { "type": "object", "properties": {
                        "account": { "type": "string" }, "debit": { "type": "string" }, "credit": { "type": "string" },
                        "dims": crate::dimensions::schema() },
                        "required": ["account"] } }
                }),
                &["date", "memo", "lines"],
            )
        },
    },
    Tool {
        name: "create_recurring_journal",
        description: "Schedule a journal entry that repeats (a monthly accrual, an allocation): each run posts it dated on the run (no VAT accounts 1300/2100); reverse=true reverses each on the first day of the next month. It waits for approval when the company's rules say so. Runs are made when the app is opened.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            json!({ "type": "object", "properties": {
                "memo": { "type": "string" }, "reference": { "type": "string" },
                "lines": { "type": "array", "items": { "type": "object", "properties": {
                    "account": { "type": "string" }, "debit": { "type": "string" }, "credit": { "type": "string" },
                        "dims": crate::dimensions::schema() },
                    "required": ["account"] } },
                "frequency": { "type": "string", "enum": ["weekly", "monthly", "quarterly", "yearly"] },
                "start_date": { "type": "string", "description": "first entry YYYY-MM-DD, e.g. a month's last day" },
                "end_date": { "type": "string" }, "reverse": { "type": "boolean" } },
                "required": ["memo", "lines", "frequency", "start_date"] })
        },
    },
    Tool {
        name: "list_fixed_assets",
        description: "Fixed asset register: cost, monthly depreciation, accumulated depreciation and net book value of each asset.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
    Tool {
        name: "create_fixed_asset",
        description: "Add an asset to the fixed asset register (straight-line monthly depreciation). Use for equipment, vehicles, furniture or IT bought outside the expenses list; for a purchase already recorded as an expense, mark that expense as a capital asset instead.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "name": { "type": "string" }, "acquired": { "type": "string", "description": DATE },
                    "cost": { "type": "string", "description": "AED" }, "residual": { "type": "string", "description": "AED, default 0" },
                    "useful_life_months": { "type": "integer" },
                    "paid_from": { "type": "string", "description": "account code it was paid from, default 1010 Bank" }
                }),
                &["name", "acquired", "cost", "useful_life_months"],
            )
        },
    },
];

fn text(input: &Value, key: &str) -> Option<String> {
    input[key].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string)
}

/// A journal's lines as a tool gives them: an amount that is no number is refused, never booked as zero.
fn tool_lines(input: &Value) -> AppResult<Vec<JournalLine>> {
    let lines = input["lines"].as_array().into_iter().flatten().enumerate();
    lines
        .map(|(i, l)| {
            let amount = |k: &str| crate::agent::tool_decimal(l, k, &format!("lines.{i}.{k}"));
            Ok(JournalLine {
                account: text(l, "account").unwrap_or_default(),
                debit: amount("debit")?.unwrap_or_default(),
                credit: amount("credit")?.unwrap_or_default(),
                dims: crate::dimensions::from_json(&l["dims"], &format!("lines.{i}.dims"))?,
            })
        })
        .collect()
}

fn query_from(input: &Value) -> AppResult<ReportQuery> {
    Ok(ReportQuery {
        format: None,
        from: text(input, "from"),
        to: text(input, "to"),
        as_of: text(input, "as_of"),
        basis: text(input, "basis").map(|b| if b == "cash" { Basis::Cash } else { Basis::Accrual }),
        account: text(input, "account"),
        dimension: text(input, "dimension").and_then(|d| d.parse().ok()),
        value: text(input, "value"),
        report: None,
    })
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let link = Some(format!("/c/{}/accounting", ctx.id));
    let result: AppResult<ToolOutput> = async {
        let q = query_from(input)?;
        match name {
            "get_profit_and_loss" => {
                let r = report_ctx(st, ctx, &q).await?;
                Ok((json!(profit_and_loss_of(&r.sources, &r.chart, r.from, r.to, r.basis, r.filter.as_ref())), None))
            }
            "get_balance_sheet" => {
                let r = report_ctx(st, ctx, &q).await?;
                Ok((json!(balance_sheet_of(&r.postings, &r.chart, r.to, r.year_start, r.basis)), None))
            }
            "get_trial_balance" => {
                let r = report_ctx(st, ctx, &q).await?;
                Ok((json!(trial_balance(&r.postings, &r.chart, r.to, r.basis)), None))
            }
            "get_account_ledger" => {
                let r = report_ctx(st, ctx, &q).await?;
                let code = q.account.ok_or_else(|| AppError::field("account", "required"))?;
                let mut gl = general_ledger_of(&r.postings, r.chart.get(&code), r.from, r.to);
                gl.lines = gl.lines.split_off(gl.lines.len().saturating_sub(200)); // the latest 200 are enough for a chat
                Ok((json!(gl), None))
            }
            "create_recurring_journal" => {
                let journal = JournalData {
                    memo: text(input, "memo").unwrap_or_default(),
                    reference: text(input, "reference"),
                    lines: tool_lines(input)?,
                    ..Default::default()
                };
                let data = crate::sales::RecurringData {
                    frequency: text(input, "frequency").unwrap_or_else(|| "monthly".into()),
                    start_date: text(input, "start_date").unwrap_or_default(),
                    end_date: text(input, "end_date"),
                    reverse: input["reverse"] == true || input["reverse"] == "true",
                    journal: Some(journal),
                    ..Default::default()
                };
                let r = crate::sales::insert_kind(st, ctx, data, "journal").await?;
                let summary = format!(
                    "Recurring journal {}: next {}",
                    r["name"].as_str().unwrap_or(""),
                    r["next_run"].as_str().unwrap_or("-")
                );
                Ok((
                    json!({ "created": { "id": r["id"], "next_run": r["next_run"], "upcoming": r["upcoming"] } }),
                    Some(ChatAction {
                        tool: name.into(),
                        ok: true,
                        summary,
                        link: Some(format!("/c/{}/recurring?kind=journal", ctx.id)),
                    }),
                ))
            }
            "create_journal_entry" => {
                let data = JournalData {
                    date: text(input, "date").unwrap_or_default(),
                    reference: text(input, "reference"),
                    memo: text(input, "memo").unwrap_or_default(),
                    lines: tool_lines(input)?,
                    reverses: None,
                    auto_reversal: false,
                };
                data.validate(&Chart::load(st, ctx).await?)?;
                data.refuse_vat_accounts()?;
                data.check_dims(st, ctx).await?;
                let total: Decimal = data.lines.iter().map(|l| l.debit).sum();
                let (id, pending) = insert_journal(st, ctx, &data, None).await?;
                crate::review::consider(st, ctx, "journal", id, Some("agent")).await?;
                let summary = if pending {
                    format!("Journal entry {}: {} (AED {total}) sent for approval", data.date, data.memo)
                } else {
                    format!("Journal entry {}: {} (AED {total})", data.date, data.memo)
                };
                Ok((
                    json!({ "journal_id": id, "posted": !pending, "submitted_for_approval": pending }),
                    Some(ChatAction { tool: name.into(), ok: true, summary, link }),
                ))
            }
            "list_fixed_assets" => {
                let today = invoices::today();
                let list: Vec<Value> = register(&Box::pin(sources(st, ctx)).await?)
                    .iter()
                    .map(|a| {
                        let mut j = asset_json(a, today);
                        j.as_object_mut().map(|o| o.remove("schedule"));
                        j
                    })
                    .collect();
                Ok((json!({ "assets": list }), None))
            }
            "create_fixed_asset" => {
                let a = AssetData {
                    name: text(input, "name").unwrap_or_default(),
                    acquired: text(input, "acquired").unwrap_or_default(),
                    cost: crate::agent::tool_decimal(input, "cost", "cost")?.unwrap_or_default(),
                    residual: crate::agent::tool_decimal(input, "residual", "residual")?.unwrap_or_default(),
                    useful_life_months: input["useful_life_months"]
                        .as_u64()
                        .or_else(|| text(input, "useful_life_months").and_then(|s| s.parse().ok()))
                        .and_then(|m| u32::try_from(m).ok())
                        .unwrap_or(0),
                    paid_from: text(input, "paid_from").unwrap_or_default(),
                    ..Default::default()
                };
                let summary = format!("Fixed asset {}: AED {}", a.name, a.cost);
                let id = create_asset_inner(st, ctx, a).await?;
                Ok((json!({ "asset_id": id }), Some(ChatAction { tool: name.into(), ok: true, summary, link })))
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
    use crate::expenses::ExpenseData;
    use crate::invoices::{InvoiceDoc, InvoiceInput, Payment};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn day(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }

    /// 1,100 of October's pension shares, 454.84 of them paid for an employee (`payroll::RunLine.pension_carried`), and
    /// his pay gives them back on 1 December. Only what the fund was paid before that is a claim on him.
    #[test]
    fn a_pension_claim_follows_the_payment_to_the_fund() {
        let post = |date: Date, source: &'static str, memo: &str, lines: Vec<PostLine>| Posting {
            date,
            source,
            source_id: None,
            reference: String::new(),
            memo: memo.into(),
            lines,
        };
        let roles = ["2310", "6305", "1460"].map(String::from);
        let shares = vec![PostLine::credit("2310", d("1100")), PostLine::debit("1460", d("454.84"))];
        let module = [(Some(Basis::Accrual), post(day("2026-10-31"), "payroll", "Salaries", shares))];
        // As `cash_provisions` leaves a payment to the fund.
        let fund = |date: Date, x: &str| {
            let paid = vec![PostLine::debit("2310", d(x)), PostLine::credit("1010", d(x))];
            post(date, "bank", "", [paid, vec![PostLine::debit("6305", d(x)), PostLine::credit("2310", d(x))]].concat())
        };
        let books = |payments: Vec<Posting>| {
            let back = vec![PostLine::debit("6300", d("454.84")), PostLine::credit("1460", d("454.84"))];
            let mut out = payments;
            out.push(post(day("2026-12-01"), "payroll", crate::payroll::SHARE_GIVEN_BACK, back));
            out.sort_by_key(|p| p.date);
            pension_claims(&mut out, &module, &roles, None);
            let of = |code: &str| -> Decimal {
                out.iter().flat_map(|p| &p.lines).filter(|l| l.account == code).map(|l| l.debit - l.credit).sum()
            };
            (of("6305"), of("6300"), of("1460"))
        };
        let (nov, dec) = (day("2026-11-10"), day("2026-12-10"));
        assert_eq!(books(vec![fund(nov, "1100")]), (d("645.16"), d("454.84"), d("0")), "paid first");
        assert_eq!(books(vec![fund(dec, "1100")]), (d("1100"), d("0"), d("0")), "paid after he gave it back");
        let parts = vec![fund(nov, "700"), fund(dec, "400")];
        assert_eq!(books(parts), (d("1045.16"), d("54.84"), d("0")), "54.84 of the first payment was for him");
    }

    /// December's run, booked on the 31st, advances 132.26 of a share of 1,100; the settlement paid on the 29th takes it back;
    /// the fund is paid 2,350 on 5 January. All of it is cost and nobody owes anything. Books whose rules start later keep
    /// January as it was.
    #[test]
    fn a_share_taken_back_before_its_run_makes_no_claim() {
        let post = |date: &str, source: &'static str, memo: &str, lines: Vec<PostLine>| Posting {
            date: day(date),
            source,
            source_id: None,
            reference: String::new(),
            memo: memo.into(),
            lines,
        };
        let roles = ["2310", "6305", "1460"].map(String::from);
        let shares = vec![PostLine::credit("2310", d("1100")), PostLine::debit("1460", d("132.26"))];
        let module = [
            (Some(Basis::Accrual), post("2026-12-31", "payroll", "Salaries", shares)),
            (
                Some(Basis::Accrual),
                post("2026-12-31", "payroll", "Employer", vec![PostLine::credit("2310", d("1250"))]),
            ),
        ];
        let books = |rules_from: Option<&str>| {
            let back = vec![PostLine::debit("6300", d("132.26")), PostLine::credit("1460", d("132.26"))];
            // As `cash_provisions` leaves the payment.
            let fund = vec![
                PostLine::debit("2310", d("2350")),
                PostLine::credit("1010", d("2350")),
                PostLine::debit("6305", d("2350")),
                PostLine::credit("2310", d("2350")),
            ];
            let mut out = vec![
                post("2026-12-29", "payroll", crate::payroll::SHARE_GIVEN_BACK, back),
                post("2027-01-05", "journal", "GPSSA", fund),
            ];
            pension_claims(&mut out, &module, &roles, rules_from.map(day));
            let of = |code: &str| -> Decimal {
                out.iter().flat_map(|p| &p.lines).filter(|l| l.account == code).map(|l| l.debit - l.credit).sum()
            };
            (of("6305"), of("6300"), of("1460"))
        };
        assert_eq!(books(None), (d("2350"), d("0"), d("0")));
        assert_eq!(books(Some("2027-02-01")), (d("2217.74"), d("0"), d("132.26")));
    }

    /// A month's shares of 2,350, 1,100 of them paid for an employee without pay, paid to the fund by a journal reversed five
    /// days later: neither a cost nor a claim is left. Where his pay gave the 1,100 back in between, the reversal takes them
    /// off the cost, and the next payment costs all 2,350. Books whose rules start later keep the reversal as it was.
    #[test]
    fn a_reversed_payment_to_the_fund_takes_back_its_claim() {
        let post = |date: &str, source: &'static str, memo: &str, lines: Vec<PostLine>| Posting {
            date: day(date),
            source,
            source_id: None,
            reference: String::new(),
            memo: memo.into(),
            lines,
        };
        let shares = vec![PostLine::credit("2310", d("1100")), PostLine::debit("1460", d("1100"))];
        let module = [
            (Some(Basis::Accrual), post("2026-11-30", "payroll", "Salaries", shares)),
            (
                Some(Basis::Accrual),
                post("2026-11-30", "payroll", "Employer", vec![PostLine::credit("2310", d("1250"))]),
            ),
        ];
        let fund = |date: &str| {
            post(
                date,
                "journal",
                "GPSSA",
                vec![PostLine::debit("2310", d("2350")), PostLine::credit("1010", d("2350"))],
            )
        };
        let given_back = || {
            let lines = vec![PostLine::debit("6300", d("1100")), PostLine::credit("1460", d("1100"))];
            post("2026-12-12", "payroll", crate::payroll::SHARE_GIVEN_BACK, lines)
        };
        let books = |mut out: Vec<Posting>, rules_from: Option<&str>| {
            let pairs = [("2300", "6310"), ("2310", "6305"), ("2320", "6310"), ("2150", "7150")];
            cash_provisions(&mut out, pairs.map(|(a, b)| (a.into(), b.into())), Rules::default());
            pension_claims(&mut out, &module, &["2310", "6305", "1460"].map(String::from), rules_from.map(day));
            let of = |code: &str| -> Decimal {
                out.iter().flat_map(|p| &p.lines).filter(|l| l.account == code).map(|l| l.debit - l.credit).sum()
            };
            (of("6305"), of("6300"), of("1460"), of("2310"))
        };
        let undone = || flipped(fund("2026-12-15"));
        let (paid, again) = (|| fund("2026-12-10"), || fund("2026-12-20"));
        let zero = Decimal::ZERO;
        assert_eq!(books(vec![paid()], None), (d("1250"), zero, d("1100"), zero));
        assert_eq!(books(vec![paid(), undone()], None), (zero, zero, zero, zero));
        assert_eq!(books(vec![paid(), undone()], Some("2027-01-01")), (d("-1100"), zero, d("1100"), zero));
        assert_eq!(books(vec![paid(), undone(), again()], None), (d("1250"), zero, d("1100"), zero));
        assert_eq!(books(vec![paid(), given_back(), undone()], None), (d("-1100"), d("1100"), zero, zero));
        assert_eq!(books(vec![paid(), given_back(), undone(), again()], None), (d("1250"), d("1100"), zero, zero));
    }

    /// 100 of interest debited where the schedule accrued 150: the cost on the cash basis is 100 and nothing is left on
    /// 2620, also with 40 of principal in the entry. Entries before the rule keep 50 on both.
    #[test]
    fn interest_accrued_beyond_what_the_bank_charged_is_no_cost() {
        let books = |principal: &str, credited: Option<&str>| {
            let mut lines = vec![PostLine::debit("2620", d("150")), PostLine::credit("7150", d("50"))];
            lines.extend([PostLine::debit("2610", d(principal)), PostLine::credit("1010", d("100") + d(principal))]);
            let mut out = [Posting {
                date: day("2026-02-01"),
                source: "bank",
                source_id: None,
                reference: String::new(),
                memo: String::new(),
                lines,
            }];
            let pairs = [("2300", "6310"), ("2310", "6305"), ("2320", "6310"), ("2620", "7150")];
            let rules = Rules { settled: None, credited: credited.map(day) };
            cash_provisions(&mut out, pairs.map(|(a, b)| (a.into(), b.into())), rules);
            ["7150", "2620", "2610"].map(|code| -> Decimal {
                out[0].lines.iter().filter(|l| l.account == code).map(|l| l.debit - l.credit).sum()
            })
        };
        assert_eq!(books("0", None), [d("100"), d("0"), d("0")]);
        assert_eq!(books("40", None), [d("100"), d("0"), d("40")]);
        assert_eq!(books("0", Some("2026-02-02")), [d("50"), d("50"), d("0")]);
    }

    #[test]
    fn a_later_overpayment_keeps_the_clearing_event_rounding() {
        let payment = (d("1"), true, None, false, None);
        // Entered out of order. An already closed January keeps the old allocation, including
        // which day took the last fils. A new January puts it on the date of settlement.
        let rows = [("2027-01-03", payment), ("2027-01-02", payment), ("2027-02-01", payment)];
        for from in [None, Some(day("2027-02-01"))] {
            let at = |n| dated_settlements(rows.into_iter().take(n), d("3.6725"), d("2"), d("7.35"), true, None, from);
            let jan = at(2);
            assert_eq!(jan[usize::from(from.is_some())], (d("3.68"), d("3.68")));
            let feb = at(3);
            assert_eq!(feb[..2], jan);
            assert_eq!(feb[2], (d("3.67"), d("3.67")));
        }
    }

    #[test]
    fn an_opening_balance_cleared_before_the_cutoff_keeps_its_booked_amount() {
        let payment = (d("1"), true, None, false, None);
        let rows = [("2026-12-31", payment), ("2027-01-03", payment), ("2027-02-01", payment)];
        let at = |n, from| {
            dated_settlements(
                rows.into_iter().take(n),
                d("3.6725"),
                d("2"),
                d("7.35"),
                true,
                Some(day("2026-12-31")),
                from,
            )
        };
        for (from, jan) in [(None, d("3.67")), (Some(day("2027-02-01")), d("3.68"))] {
            assert_eq!(at(2, from)[1], (jan, jan));
            assert_eq!(at(3, from)[1], (jan, jan));
        }
    }

    #[test]
    fn returned_cheque_rounding_replacement_and_history() {
        let id = Uuid::new_v4();
        let values = |marked, replace| {
            let mut rows = vec![
                (d("1.05"), true, None, false, None),
                (d("1.05"), true, Some(id), false, None),
                (d("-1.05"), true, Some(id), marked, None),
            ];
            if replace {
                rows.push((d("1.05"), true, None, false, None));
            }
            settlement_values(rows.into_iter(), d("3.6725"), d("2.10"), d("7.71"), replace, usize::MAX)
        };
        assert_eq!(values(false, false)[1], (d("3.86"), d("3.86")));
        let after = values(true, false);
        assert_eq!(after[1], (d("3.85"), d("3.85")));
        assert_eq!(after[2], (d("-3.86"), d("-3.85")));
        let replaced = values(true, true);
        assert_eq!(replaced[..3], after);
        assert_eq!(replaced[3], (d("3.86"), d("3.86")));
    }

    fn invoice(
        kind: &str,
        issue: &str,
        amount: &str,
        period: Option<(&str, &str)>,
        payments: &[(&str, &str)],
    ) -> Stored {
        let line = crate::invoices::Line {
            description: "Service".into(),
            name: None,
            item_type: "S".into(),
            hs_code: None,
            service_code: None,
            quantity: d("1"),
            unit_code: "C62".into(),
            unit_price: d(amount),
            discount_percent: None,
            tax_category: "S".into(),
            exemption_code: None,
            item_id: None,
            rc_goods_type: None,
            gtin: None,
            project_id: None,
            project_work: false,
            asset_id: None,
            would_be_taxable: false,
            summary: false,
            purchase_price: None,
            order_line: None,
            deposit_id: None,
            deposit_rate: None,
            deposit_aed: None,
            lots: Vec::new(),
            components: Vec::new(),
            kit_deliveries: Vec::new(),
            attributes: Vec::new(),
            origin_country: None,
            margin_sources: Vec::new(),
            margin_cost: None,
            margin_credit: Vec::new(),
            retention: false,
            retention_of: None,
            retention_rate: None,
            retention_aed: None,
            rounding: None,
            account: None,
            dims: Default::default(),
        };
        Stored {
            id: Uuid::now_v7(),
            kind: kind.into(),
            status: "issued".into(),
            number: Some("INV-1".into()),
            imported: None,
            doc: InvoiceDoc {
                input: InvoiceInput {
                    kind: kind.into(),
                    issue_date: issue.into(),
                    period_start: period.map(|p| p.0.into()),
                    period_end: period.map(|p| p.1.into()),
                    lines: vec![line],
                    ..Default::default()
                },
                payments: payments
                    .iter()
                    .map(|(date, a)| Payment {
                        id: Uuid::now_v7(),
                        date: (*date).into(),
                        amount: d(a),
                        method: "30".into(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            created_at: time::OffsetDateTime::now_utc(),
            updated_at: time::OffsetDateTime::now_utc(),
        }
    }

    fn expense(date: &str, net: &str, category: &str, f: impl FnOnce(&mut ExpenseData)) -> StoredExpense {
        let mut data = ExpenseData {
            date: date.into(),
            supplier_name: "Landlord".into(),
            description: "Office rent".into(),
            category: category.into(),
            net_amount: d(net),
            vat_amount: round2(d(net) * d("0.05")),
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

    fn chart0() -> Chart {
        Chart::of(chart(&LedgerSettings::default()))
    }

    /// Debit less credit per account of `postings` dated by `to`.
    fn by_account(postings: &[Posting], to: &str) -> BTreeMap<String, Decimal> {
        net_by_account(postings, None, day(to))
    }

    fn payment(date: &str, amount: &str) -> crate::expenses::BillPayment {
        crate::expenses::BillPayment {
            id: Uuid::now_v7(),
            date: date.into(),
            amount: d(amount),
            account: Some("1010".into()),
            ..Default::default()
        }
    }

    /// A bill with a rent line (6100, standard) and an insurance line on a custom account (6450, exempt), paid in two
    /// parts: on the cash basis each payment takes the same share of every line (B006 with B001).
    fn rent_and_insurance(payments: Vec<crate::expenses::BillPayment>) -> StoredExpense {
        expense("2027-01-20", "0", "rent", |e| {
            e.lines = vec![
                crate::expenses::PurchaseLine {
                    description: "Rent".into(),
                    category: "rent".into(),
                    net_amount: d("1000.00"),
                    vat_amount: d("50.00"),
                    ..Default::default()
                },
                crate::expenses::PurchaseLine {
                    description: "Insurance".into(),
                    category: "other".into(),
                    account: Some("6450".into()),
                    net_amount: d("500.00"),
                    treatment: "exempt".into(),
                    ..Default::default()
                },
            ];
            e.normalize();
            e.due_date = Some("2027-02-28".into());
            e.payments = Some(payments);
        })
    }

    #[test]
    fn bills_post_each_line_and_each_payment() {
        let paid = vec![payment("2027-02-10", "1000.00"), payment("2027-03-10", "550.00")];
        let e = rent_and_insurance(paid.clone());
        assert_eq!((e.data.gross(), e.open_balance()), (d("1550.00"), d("0.00")));
        // Cash basis: 1,000 of 1,550 recognises 64.52% of every line, the rest with the second payment.
        let cash = expense_postings(&e, Basis::Cash);
        assert!(cash.iter().all(Posting::is_balanced));
        let feb = by_account(&cash, "2027-02-28");
        assert_eq!(
            (feb["6100"], feb["1300"], feb["6450"], feb["1010"]),
            (d("645.16"), d("32.26"), d("322.58"), d("-1000.00"))
        );
        let second: BTreeMap<String, Decimal> = net_by_account(&cash, Some(day("2027-03-01")), day("2027-03-31"));
        assert_eq!((second["6100"], second["1300"], second["6450"]), (d("354.84"), d("17.74"), d("177.42")));
        let all = by_account(&cash, "2027-03-31");
        assert_eq!((all["6100"], all["1300"], all["6450"], all["1010"]), (d("1000"), d("50"), d("500"), d("-1550")));
        // Accrual: the bill at its date, each payment on its own day; 2000 clears when the last one is made.
        let acc = expense_postings(&e, Basis::Accrual);
        assert!(acc.iter().all(Posting::is_balanced));
        let jan = by_account(&acc, "2027-01-31");
        assert_eq!((jan["6100"], jan["6450"], jan["1300"], jan["2000"]), (d("1000"), d("500"), d("50"), d("-1550")));
        assert_eq!(by_account(&acc, "2027-02-28")["2000"], d("-550.00"));
        assert_eq!(by_account(&acc, "2027-03-31").get("2000").copied().unwrap_or_default(), d("0"));
        // Unpaid, it stays owed past its due date and moves no money, whatever the date.
        let open = rent_and_insurance(Vec::new());
        let acc = expense_postings(&open, Basis::Accrual);
        let later = by_account(&acc, "2027-12-31");
        assert_eq!((later["2000"], later.get("1010").copied().unwrap_or_default()), (d("-1550"), d("0")));
        assert!(expense_postings(&open, Basis::Cash).is_empty(), "the cash basis waits for the money");
        // Credit applied moves no money; an advance's application moves its share out of 1450.
        let mut credited = rent_and_insurance(vec![payment("2027-02-10", "1000.00")]);
        credited.data.payments.as_mut().unwrap().push(crate::expenses::BillPayment {
            method: "credit_note".into(),
            account: None,
            applied_with: Some(Uuid::now_v7()),
            ..payment("2027-02-15", "50.00")
        });
        credited.data.payments.as_mut().unwrap().push(crate::expenses::BillPayment {
            method: "advance".into(),
            account: None,
            applied_with: Some(Uuid::now_v7()),
            ..payment("2027-02-20", "500.00")
        });
        let acc = by_account(&expense_postings(&credited, Basis::Accrual), "2027-02-28");
        assert_eq!((acc["2000"], acc["1010"], acc["1450"]), (d("-50.00"), d("-1000.00"), d("-500.00")));
    }

    /// A one-line purchase written as one line is stored and posted as the purchase itself (every purchase recorded
    /// before lines), and the cash basis never splits it.
    #[test]
    fn one_line_is_the_purchase_itself() {
        let legacy = expense("2026-11-02", "1000", "rent", |_| {});
        let lined = expense("2026-11-02", "0", "office", |e| {
            e.lines = vec![crate::expenses::PurchaseLine {
                description: "Office rent".into(),
                category: "rent".into(),
                net_amount: d("1000"),
                vat_amount: d("50.00"),
                ..Default::default()
            }];
            e.normalize();
        });
        assert!(lined.data.lines.is_empty());
        assert_eq!(lined.data.posted(), legacy.data.posted());
        for basis in [Basis::Accrual, Basis::Cash] {
            let lines = |e: &StoredExpense| -> Vec<_> {
                expense_postings(e, basis).into_iter().map(|p| (p.date, p.source, p.lines)).collect()
            };
            assert_eq!(lines(&lined), lines(&legacy));
        }
    }

    fn all_balanced(ps: &[Posting]) {
        for p in ps {
            assert!(p.is_balanced(), "{p:?}");
        }
    }

    #[test]
    fn asset_income_follows_receipts_and_keeps_currency_rounding() {
        let mut inv =
            invoice("invoice", "2026-01-01", "50000", None, &[("2026-02-01", "18900"), ("2026-03-01", "44100")]);
        inv.doc.asset_only_net = true;
        inv.doc.input.lines[0].asset_id = Some(Uuid::now_v7());
        let sale = invoice("invoice", "2026-01-01", "10000", None, &[]);
        inv.doc.input.lines.extend(sale.doc.input.lines);
        let ps = invoice_postings(&inv, Basis::Cash);
        all_balanced(&ps);
        let net = |p: &Posting, code: &str| {
            p.lines.iter().filter(|l| l.account == code).map(|l| l.credit - l.debit).sum::<Decimal>()
        };
        assert_eq!(
            ps.iter().map(|p| (net(p, "4000"), net(p, "4100"))).collect::<Vec<_>>(),
            [(d("3000"), d("15000")), (d("7000"), d("35000"))]
        );
        let mut eur = invoice("invoice", "2026-01-01", "1.01", None, &[("2026-01-02", "1.06")]);
        eur.doc.input.currency = "EUR".into();
        eur.doc.input.exchange_rate = Some(d("4.09"));
        eur.doc.input.lines[0].asset_id = Some(Uuid::now_v7());
        assert_eq!(eur.doc.booked_aed().0 - eur.doc.totals().lines[0].net_aed, d("0.01"));
        eur.doc.asset_only_net = true;
        assert!(eur.doc.revenue_aed().is_zero());
        for basis in [Basis::Cash, Basis::Accrual] {
            let ps = invoice_postings(&eur, basis);
            all_balanced(&ps);
            assert!(ps.iter().all(|p| net(p, "4000").is_zero()));
            assert_eq!(ps.iter().map(|p| net(p, "4100")).sum::<Decimal>(), eur.doc.booked_aed().0);
        }
    }

    #[test]
    fn production_units_and_legacy_monthly_rounding() {
        let data: AssetData = serde_json::from_value(
            json!({"name":"Machine","acquired":"2026-01-01","cost":"100","useful_life_months":3}),
        )
        .unwrap();
        let mut a = manual_asset(Uuid::nil(), &data).unwrap();
        assert_eq!(depreciation(&a).iter().map(|p| p.1).collect::<Vec<_>>(), [d("33.33"), d("33.33"), d("33.34")]);
        a.terms=serde_json::from_value(json!({"method":"units_of_production","total_units":"20","production":[{"date":"2026-01-31","amount":"5"},{"date":"2026-03-31","amount":"15"}]})).unwrap();
        a.check_terms().unwrap();
        assert_eq!(depreciation(&a).iter().map(|p| p.1).collect::<Vec<_>>(), [d("25"), d("0"), d("75")]);
        a.terms.production[1].amount += d("0.0001");
        assert!(a.check_terms().is_err());
    }

    #[test]
    fn spread_by_days_adds_up() {
        let s = spread(d("120000"), day("2027-01-01"), day("2027-12-31"));
        assert_eq!(s.len(), 12);
        assert_eq!(s[0], (day("2027-01-31"), d("10191.78"))); // 31/365
        assert_eq!(s.iter().map(|x| x.1).sum::<Decimal>(), d("120000"));
        assert_eq!(spread(d("100"), day("2026-12-20"), day("2026-12-20")), vec![(day("2026-12-20"), d("100"))]);
        // Small amounts: rounded-up shares stop at what is left, the last month is never negative.
        let tiny: Vec<Decimal> =
            spread(d("0.02"), day("2026-01-01"), day("2026-04-01")).into_iter().map(|x| x.1).collect();
        assert_eq!(tiny, vec![d("0.01"), d("0.01"), d("0.00"), d("0.00")]);
    }

    /// A van delivered on 28 December 2026 and invoiced on 5 January 2027 for 50,000: its income is 2026's, the year
    /// its disposal is; issued before this rule, an invoice keeps its income on the issue date (books never move).
    #[test]
    fn asset_sale_income_on_the_date_of_supply() {
        let mut inv = invoice("invoice", "2027-01-05", "50000", None, &[]);
        inv.doc.input.supply_date = Some("2026-12-28".into());
        inv.doc.input.lines[0].asset_id = Some(Uuid::now_v7());
        let ch = chart0();
        let other =
            |ps: &[Posting], from: &str, to: &str| pl_of(ps, &ch, day(from), day(to), Basis::Accrual).other_income;
        let old = invoice_postings(&inv, Basis::Accrual);
        assert_eq!(
            (other(&old, "2026-01-01", "2026-12-31"), other(&old, "2027-01-01", "2027-12-31")),
            (d("0"), d("50000"))
        );
        inv.doc.asset_income_on_supply = true;
        let ps = invoice_postings(&inv, Basis::Accrual);
        all_balanced(&ps);
        assert_eq!(
            (other(&ps, "2026-01-01", "2026-12-31"), other(&ps, "2027-01-01", "2027-12-31")),
            (d("50000"), d("0"))
        );
        let bs = balance_sheet_of(&ps, &ch, day("2027-01-31"), day("2027-01-01"), Basis::Accrual);
        assert!(!bs.assets.iter().any(|l| l.code == acct::ACCRUED_INCOME && !l.amount.is_zero()), "1150 cleared");
        // Supplied in the month of the invoice, or no date of supply: one entry, as before; the cash basis waits for
        // the money.
        for supply in [Some("2027-01-02"), None] {
            inv.doc.input.supply_date = supply.map(Into::into);
            let ps = invoice_postings(&inv, Basis::Accrual);
            assert_eq!((ps.len(), other(&ps, "2027-01-01", "2027-01-31")), (1, d("50000")), "{supply:?}");
        }
        assert!(invoice_postings(&inv, Basis::Cash).is_empty(), "nothing received");
    }

    #[test]
    fn rent_paid_in_advance_accrual_vs_cash() {
        // AED 120,000 rent for 2027 paid on 20 Dec 2026 (VAT recoverable).
        let rent = expense("2026-12-20", "120000", "rent", |e| {
            e.service_start = Some("2027-01-01".into());
            e.service_end = Some("2027-12-31".into());
        });
        let ch = chart0();
        let acc = expense_postings(&rent, Basis::Accrual);
        all_balanced(&acc);
        let pl26 = pl_of(&acc, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual);
        assert_eq!(pl26.account(acct::RENT), Decimal::ZERO);
        let bs = balance_sheet_of(&acc, &ch, day("2026-12-31"), day("2026-01-01"), Basis::Accrual);
        assert_eq!(bs.assets.iter().find(|l| l.code == acct::PREPAID).unwrap().amount, d("120000"));
        assert_eq!(bs.total_assets, bs.total_liabilities + bs.total_equity);
        let pl27 = pl_of(&acc, &ch, day("2027-01-01"), day("2027-12-31"), Basis::Accrual);
        assert_eq!(pl27.account(acct::RENT), d("120000"));

        let cash = expense_postings(&rent, Basis::Cash);
        all_balanced(&cash);
        let pl26 = pl_of(&cash, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Cash);
        assert_eq!(pl26.account(acct::RENT), d("120000"));
    }

    #[test]
    fn employee_paid_expense_is_owed_to_them_until_reimbursed() {
        let mut taxi = expense("2026-11-10", "100", "travel", |e| e.payment_method = Some("employee".into()));
        let acc = expense_postings(&taxi, Basis::Accrual);
        all_balanced(&acc);
        assert_eq!((acc.len(), acc[0].date), (1, day("2026-11-10")));
        assert!(acc[0].lines.iter().any(|l| l.account == acct::EMPLOYEE_CLAIMS && l.credit == d("105")));
        assert!(expense_postings(&taxi, Basis::Cash).is_empty(), "cash basis: nothing before reimbursement");
        taxi.data.paid_at = Some("2026-12-05".into());
        let again = expense_postings(&taxi, Basis::Accrual);
        assert_eq!(format!("{again:?}"), format!("{acc:?}"), "accrual ignores the reimbursement date");
        let cash = expense_postings(&taxi, Basis::Cash);
        assert_eq!(cash[0].date, day("2026-12-05"));
        assert!(cash[0].lines.iter().any(|l| l.account == acct::EMPLOYEE_CLAIMS && l.credit == d("105")));
    }

    #[test]
    fn cost_incurred_before_payment_is_accrued() {
        // December 2026 consultancy, paid 10 January 2027.
        let fee = expense("2027-01-10", "5000", "professional_fees", |e| {
            e.service_start = Some("2026-12-01".into());
            e.service_end = Some("2026-12-31".into());
        });
        let ps = expense_postings(&fee, Basis::Accrual);
        all_balanced(&ps);
        let ch = chart0();
        assert_eq!(
            pl_of(&ps, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual).account(acct::PROFESSIONAL_FEES),
            d("5000")
        );
        let bs = balance_sheet_of(&ps, &ch, day("2026-12-31"), day("2026-01-01"), Basis::Accrual);
        assert_eq!(bs.liabilities.iter().find(|l| l.code == acct::ACCRUED_EXPENSES).unwrap().amount, d("5000"));
        let bs = balance_sheet_of(&ps, &ch, day("2027-01-31"), day("2027-01-01"), Basis::Accrual);
        assert!(bs.liabilities.iter().all(|l| l.code != acct::ACCRUED_EXPENSES), "cleared on payment");
    }

    #[test]
    fn service_invoice_issued_upfront_is_deferred() {
        // 12 months of support from 1 Jan 2027, invoiced and paid 15 Dec 2026: AED 12,000 + VAT.
        let inv =
            invoice("invoice", "2026-12-15", "12000", Some(("2027-01-01", "2027-12-31")), &[("2026-12-20", "12600")]);
        let ps = invoice_postings(&inv, Basis::Accrual);
        all_balanced(&ps);
        let ch = chart0();
        let pl26 = pl_of(&ps, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual);
        assert_eq!(pl26.revenue, Decimal::ZERO);
        let bs = balance_sheet_of(&ps, &ch, day("2026-12-31"), day("2026-01-01"), Basis::Accrual);
        assert_eq!(bs.liabilities.iter().find(|l| l.code == acct::DEFERRED_REVENUE).unwrap().amount, d("12000"));
        assert_eq!(bs.liabilities.iter().find(|l| l.code == acct::VAT_OUTPUT).unwrap().amount, d("600"));
        assert_eq!(bs.total_assets, bs.total_liabilities + bs.total_equity);
        let h1 = pl_of(&ps, &ch, day("2027-01-01"), day("2027-06-30"), Basis::Accrual);
        assert_eq!(h1.revenue, round2(d("12000") * d("181") / d("365")) + d("0.01")); // monthly shares round up here
        assert_eq!(pl_of(&ps, &ch, day("2027-01-01"), day("2027-12-31"), Basis::Accrual).revenue, d("12000"));
        // Cash basis: revenue when the money arrived.
        let cash = invoice_postings(&inv, Basis::Cash);
        all_balanced(&cash);
        assert_eq!(pl_of(&cash, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Cash).revenue, d("12000"));
    }

    #[test]
    fn invoice_in_arrears_accrues_income_before_issue() {
        let inv = invoice("invoice", "2027-01-05", "3000", Some(("2026-10-01", "2026-12-31")), &[]);
        let ps = invoice_postings(&inv, Basis::Accrual);
        all_balanced(&ps);
        let ch = chart0();
        assert_eq!(pl_of(&ps, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual).revenue, d("3000"));
        let bs = balance_sheet_of(&ps, &ch, day("2026-12-31"), day("2026-01-01"), Basis::Accrual);
        assert_eq!(bs.assets.iter().find(|l| l.code == acct::ACCRUED_INCOME).unwrap().amount, d("3000"));
        let bs = balance_sheet_of(&ps, &ch, day("2027-01-31"), day("2027-01-01"), Basis::Accrual);
        assert!(bs.assets.iter().all(|l| l.code != acct::ACCRUED_INCOME));
        assert_eq!(bs.assets.iter().find(|l| l.code == acct::RECEIVABLES).unwrap().amount, d("3150"));
    }

    #[test]
    fn cash_basis_receipts_add_up_to_the_invoice_sales_and_vat() {
        // AED 0.30 + 0.02 VAT paid in four receipts of 0.08: each rounds its sales up, the last takes the rest.
        let inv = invoice("invoice", "2026-11-01", "0.30", None, &[("2026-11-02", "0.08"); 4]);
        let cash = invoice_postings(&inv, Basis::Cash);
        all_balanced(&cash);
        let credited = |a: &str| cash.iter().flat_map(|p| &p.lines).filter(|l| l.account == a).map(|l| l.credit).sum();
        assert_eq!((credited(acct::SALES), credited(acct::VAT_OUTPUT)), (d("0.30"), d("0.02")));
    }

    #[test]
    fn deemed_supplies_book_their_vat_only() {
        let mut gift = invoice("invoice", "2027-01-20", "1000", None, &[]);
        (gift.doc.input.transaction_flags, gift.doc.deemed) = ("01000000".into(), true);
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = invoice_postings(&gift, basis);
            let lines: Vec<_> =
                ps.iter().flat_map(|p| &p.lines).map(|l| (l.account.as_str(), l.debit - l.credit)).collect();
            assert_eq!(lines, [(acct::OTHER_EXPENSES, d("50")), (acct::VAT_OUTPUT, d("-50"))], "{basis:?}");
        }
        // Billed for a principal, the supply and its tax are the principal's: nothing of ours.
        gift.doc.input.transaction_flags = "01000100".into();
        assert!(invoice_postings(&gift, Basis::Accrual).is_empty());
    }

    #[test]
    fn money_received_twice_stays_in_the_bank() {
        // Two AED 1,050 receipts (old and new payment link both paid) on an AED 1,050 invoice.
        let inv = invoice("invoice", "2026-11-01", "1000", None, &[("2026-11-10", "1050"), ("2026-11-11", "1050")]);
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = invoice_postings(&inv, basis);
            all_balanced(&ps);
            let tb = trial_balance(&ps, &chart0(), day("2026-11-30"), basis);
            let row =
                |code: &str| tb.rows.iter().find(|r| r.code == code).map(|r| r.debit - r.credit).unwrap_or_default();
            assert_eq!(row(acct::BANK), d("2100"), "both receipts reached the bank ({basis:?})");
            assert_eq!(row(acct::RECEIVABLES), d("-1050"), "the extra is owed back to the customer ({basis:?})");
            assert_eq!((row(acct::SALES), row(acct::VAT_OUTPUT)), (d("-1000"), d("-50")), "{basis:?}");
        }
        // AED 105 of credit applied first: of a full AED 1,050 receipt only 945 was still asked for.
        let mut inv = invoice("invoice", "2026-11-01", "1000", None, &[("2026-11-05", "105"), ("2026-11-10", "1050")]);
        inv.doc.payments[0].applied_with = Some(Uuid::now_v7());
        let ps = invoice_postings(&inv, Basis::Cash);
        all_balanced(&ps);
        let tb = trial_balance(&ps, &chart0(), day("2026-11-30"), Basis::Cash);
        let row = |code: &str| tb.rows.iter().find(|r| r.code == code).map(|r| r.debit - r.credit).unwrap_or_default();
        assert_eq!(
            [row(acct::BANK), row(acct::SALES), row(acct::VAT_OUTPUT), row(acct::RECEIVABLES)],
            [d("1050"), d("-900"), d("-45"), d("-105")]
        );
        // A receipt of 28 Nov synced after a manual payment of 2 Dec: the earlier one is the sale.
        let inv = invoice("invoice", "2026-11-01", "1000", None, &[("2026-12-02", "1050"), ("2026-11-28", "1050")]);
        let ps = invoice_postings(&inv, Basis::Cash);
        let revenue = |from, to| pl_of(&ps, &chart0(), day(from), day(to), Basis::Cash).revenue;
        assert_eq!(revenue("2026-11-01", "2026-11-30"), d("1000"));
        assert_eq!(revenue("2026-12-01", "2026-12-31"), Decimal::ZERO, "the later receipt is a customer credit");
        // Paid in three parts: the last receipt takes the rounding, so sales and VAT match the invoice.
        let inv = invoice(
            "invoice",
            "2026-11-01",
            "10",
            None,
            &[("2026-11-02", "3.50"), ("2026-11-03", "3.50"), ("2026-11-04", "3.50")],
        );
        let ps = invoice_postings(&inv, Basis::Cash);
        all_balanced(&ps);
        let tb = trial_balance(&ps, &chart0(), day("2026-11-30"), Basis::Cash);
        let row = |code: &str| tb.rows.iter().find(|r| r.code == code).map(|r| r.debit - r.credit).unwrap_or_default();
        assert_eq!((row(acct::SALES), row(acct::VAT_OUTPUT)), (d("-10.00"), d("-0.50")));
    }

    #[test]
    fn small_receipts_never_post_negative_sales_or_vat() {
        // AED 1.00 + 0.05 VAT paid in nine receipts of 0.11 and one of 0.06.
        let mut paid = vec![("2026-11-02", "0.11"); 9];
        paid.push(("2026-11-03", "0.06"));
        let inv = invoice("invoice", "2026-11-01", "1", None, &paid);
        let ps = invoice_postings(&inv, Basis::Cash);
        all_balanced(&ps);
        assert!(
            ps.iter().flat_map(|p| &p.lines).all(|l| l.debit >= Decimal::ZERO && l.credit >= Decimal::ZERO),
            "{ps:?}"
        );
        let tb = trial_balance(&ps, &chart0(), day("2026-11-30"), Basis::Cash);
        let row = |code: &str| tb.rows.iter().find(|r| r.code == code).map(|r| r.debit - r.credit).unwrap_or_default();
        assert_eq!((row(acct::SALES), row(acct::VAT_OUTPUT)), (d("-1.00"), d("-0.05")));
    }

    #[test]
    fn disposals_come_from_the_register() {
        let sold = |expense_id: Option<Uuid>| StoredAsset {
            id: Uuid::now_v7(),
            expense_id,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
            data: AssetData {
                name: "Van".into(),
                acquired: "2026-01-15".into(),
                cost: d("60000"),
                disposed: Some("2026-06-15".into()),
                proceeds: Some(d("55000")),
                ..Default::default()
            },
        };
        let mut laptop = expense("2026-02-01", "5000", "office", |e| {
            e.capitalize = true;
            e.useful_life_months = Some(36);
        });
        let stored = [sold(None), sold(Some(laptop.id)), sold(Some(Uuid::now_v7()))];
        let got = |expenses: &[StoredExpense]| disposals(&assets(&stored, expenses));
        // The overlay of an expense in the trash (not loaded) is no disposal.
        assert_eq!(got(std::slice::from_ref(&laptop)).len(), 2);
        laptop.data.capitalize = false;
        assert_eq!(got(&[laptop]), vec![(day("2026-06-15"), d("55000"))], "nor one no longer capitalised");
    }

    #[test]
    fn credit_note_reverses_and_payments_clear_receivables() {
        let inv = invoice("invoice", "2026-11-01", "1000", None, &[("2026-11-10", "1050")]);
        let cn = invoice("credit_note", "2026-11-20", "200", None, &[]);
        let mut ps = invoice_postings(&inv, Basis::Accrual);
        ps.extend(invoice_postings(&cn, Basis::Accrual));
        all_balanced(&ps);
        let ch = chart0();
        let pl = pl_of(&ps, &ch, day("2026-11-01"), day("2026-11-30"), Basis::Accrual);
        assert_eq!(pl.revenue, d("800"));
        let tb = trial_balance(&ps, &ch, day("2026-11-30"), Basis::Accrual);
        assert_eq!(tb.total_debit, tb.total_credit);
        let ar = tb.rows.iter().find(|r| r.code == acct::RECEIVABLES).unwrap();
        assert_eq!((ar.debit, ar.credit), (Decimal::ZERO, d("210")), "the credit note is owed back");
    }

    /// Two branches (A, B) of one dimension, as `dimensions::Filter` reads them.
    fn branches() -> (Uuid, Uuid, Vec<Uuid>) {
        let (a, b) = (Uuid::from_u128(10), Uuid::from_u128(11));
        (a, b, vec![a, b])
    }

    fn one(v: Uuid) -> Dims {
        Dims::from([(v, d("100"))])
    }

    /// A goods line on 4010 in branch A and a service line on 4020 in branch B (B115, B116).
    fn two_lines(kind: &str, issue: &str, payments: &[(&str, &str)]) -> Stored {
        let (a, b, _) = branches();
        let mut inv = invoice(kind, issue, "600", None, payments);
        let first = inv.doc.input.lines[0].clone();
        inv.doc.input.lines = vec![
            crate::invoices::Line { account: Some("4010".into()), dims: one(a), ..first.clone() },
            crate::invoices::Line { account: Some("4020".into()), dims: one(b), unit_price: d("400"), ..first },
        ];
        inv
    }

    #[test]
    fn revenue_follows_each_lines_account_and_dimensions() {
        let (a, b, of) = branches();
        let inv = two_lines("invoice", "2027-01-10", &[]);
        let ps = invoice_postings(&inv, Basis::Accrual);
        all_balanced(&ps);
        let line = |acc: &str| ps[0].lines.iter().find(|l| l.account == acc).cloned().unwrap();
        assert_eq!((line("4010").credit, line("4010").dims.clone()), (d("600.00"), one(a)));
        assert_eq!((line("4020").credit, line("4020").dims.clone()), (d("400.00"), one(b)));
        assert!(!ps[0].lines.iter().any(|l| l.account == acct::SALES));
        // The credit note mirrors the same accounts and dimensions.
        let cn = invoice_postings(&two_lines("credit_note", "2027-01-20", &[]), Basis::Accrual);
        assert_eq!(
            cn[0].lines.iter().find(|l| l.account == "4020").map(|l| (l.debit, l.dims.clone())),
            Some((d("400.00"), one(b)))
        );
        // Cash basis: each receipt shares its sales by the lines (60/40), the shares ending as the accrual's.
        let paid = two_lines("invoice", "2027-01-10", &[("2027-01-15", "333.33"), ("2027-02-15", "716.67")]);
        let cash = invoice_postings(&paid, Basis::Cash);
        all_balanced(&cash);
        let credited = |acc: &str| {
            cash.iter().flat_map(|p| &p.lines).filter(|l| l.account == acc).map(|l| l.credit).sum::<Decimal>()
        };
        assert_eq!(
            (credited("4010"), credited("4020"), credited(acct::VAT_OUTPUT)),
            (d("600.00"), d("400.00"), d("50.00"))
        );
        assert_eq!(cash[0].lines.iter().find(|l| l.account == "4010").map(|l| l.credit), Some(d("190.48")));
        // Each branch's P&L and the unassigned part add up to the company's, to the fils, on both bases.
        for postings in [ps, cash] {
            let ch = chart0();
            let pl = |p: &[Posting]| pl_of(p, &ch, day("2027-01-01"), day("2027-12-31"), Basis::Accrual).revenue;
            let col = |v| pl(&crate::dimensions::Filter { of: of.clone(), value: v }.apply(postings.clone()));
            assert_eq!((col(Some(a)), col(Some(b)), col(None)), (d("600.00"), d("400.00"), Decimal::ZERO));
            assert_eq!(col(Some(a)) + col(Some(b)) + col(None), pl(&postings));
        }
    }

    #[test]
    fn documents_without_accounts_or_dimensions_post_as_before() {
        // One credit to sales, the whole net, whatever the lines: the posting of every document saved before B115/B116.
        let mut inv = invoice("invoice", "2027-01-10", "100.01", None, &[]);
        let first = inv.doc.input.lines[0].clone();
        inv.doc.input.lines.push(crate::invoices::Line { unit_price: d("-0.01"), ..first });
        let ps = invoice_postings(&inv, Basis::Accrual);
        let revenue: Vec<&PostLine> = ps[0].lines.iter().filter(|l| l.account.starts_with('4')).collect();
        assert_eq!(revenue.len(), 1);
        assert_eq!(
            (revenue[0].account.as_str(), revenue[0].credit, revenue[0].dims.is_empty()),
            (acct::SALES, d("100.00"), true)
        );
        // A service period spreads each account's revenue over the same months.
        let (a, _, of) = branches();
        let mut spread = two_lines("invoice", "2027-01-31", &[]);
        (spread.doc.input.period_start, spread.doc.input.period_end) =
            (Some("2027-01-01".into()), Some("2027-03-31".into()));
        let ps = invoice_postings(&spread, Basis::Accrual);
        all_balanced(&ps);
        let earned: Vec<&Posting> = ps.iter().filter(|p| p.source == "revenue_recognition").collect();
        assert_eq!(earned.len(), 3);
        let a_rev: Decimal = earned.iter().flat_map(|p| &p.lines).filter(|l| l.dims == one(a)).map(|l| l.credit).sum();
        assert_eq!(a_rev, d("600.00"));
        let ch = chart0();
        let q1 = |v| {
            pl_of(
                &crate::dimensions::Filter { of: of.clone(), value: v }.apply(ps.clone()),
                &ch,
                day("2027-02-01"),
                day("2027-02-28"),
                Basis::Accrual,
            )
            .revenue
        };
        assert_eq!(
            q1(Some(a)) + q1(Some(Uuid::from_u128(11))) + q1(None),
            pl_of(&ps, &ch, day("2027-02-01"), day("2027-02-28"), Basis::Accrual).revenue
        );
    }

    #[test]
    fn rent_shared_sixty_forty_between_branches() {
        let (a, b, of) = branches();
        let rent = expense("2027-01-05", "1000.01", "rent", |e| e.dims = Dims::from([(a, d("60")), (b, d("40"))]));
        let ps = expense_postings(&rent, Basis::Accrual);
        all_balanced(&ps);
        let ch = chart0();
        let cost = |v| {
            pl_of(
                &crate::dimensions::Filter { of: of.clone(), value: v }.apply(ps.clone()),
                &ch,
                day("2027-01-01"),
                day("2027-01-31"),
                Basis::Accrual,
            )
            .operating_expenses
        };
        assert_eq!((cost(Some(a)), cost(Some(b)), cost(None)), (d("600.01"), d("400.00"), Decimal::ZERO));
        assert_eq!(
            pl_of(&ps, &ch, day("2027-01-01"), day("2027-01-31"), Basis::Accrual).operating_expenses,
            d("1000.01")
        );
        // Lines of one account in two branches stay two lines; the cash basis keeps them apart too.
        let bill = expense("2027-01-05", "0", "rent", |e| {
            let line = |net: &str, dims: Dims| crate::expenses::PurchaseLine {
                category: "rent".into(),
                net_amount: d(net),
                vat_amount: round2(d(net) * d("0.05")),
                dims,
                ..Default::default()
            };
            e.lines = vec![line("700", one(a)), line("300", one(b))];
            e.normalize();
        });
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = expense_postings(&bill, basis);
            let rent: Vec<(Decimal, Dims)> =
                ps[0].lines.iter().filter(|l| l.account == acct::RENT).map(|l| (l.debit, l.dims.clone())).collect();
            assert_eq!(rent, vec![(d("700.00"), one(a)), (d("300.00"), one(b))], "{basis:?}");
        }
    }

    #[test]
    fn credit_note_refund_counts_when_paid_back() {
        let inv = invoice("invoice", "2026-11-01", "1000", None, &[("2026-11-10", "1050")]);
        let cn = invoice("credit_note", "2026-11-20", "200", None, &[("2026-12-05", "210")]);
        let ch = chart0();
        let ps = |basis| [invoice_postings(&inv, basis), invoice_postings(&cn, basis)].concat();
        for basis in [Basis::Accrual, Basis::Cash] {
            all_balanced(&ps(basis));
            let tb = trial_balance(&ps(basis), &ch, day("2026-12-31"), basis);
            let bank = tb.rows.iter().find(|r| r.code == acct::BANK).unwrap();
            assert_eq!(bank.debit - bank.credit, d("840"), "{basis:?}");
            assert!(tb.rows.iter().all(|r| r.code != acct::RECEIVABLES), "{basis:?}: nothing left owed either way");
        }
        let revenue = |basis, from, to| pl_of(&ps(basis), &ch, day(from), day(to), basis).revenue;
        assert_eq!(revenue(Basis::Accrual, "2026-11-01", "2026-11-30"), d("800"));
        assert_eq!(revenue(Basis::Cash, "2026-11-01", "2026-11-30"), d("1000"));
        assert_eq!(revenue(Basis::Cash, "2026-12-01", "2026-12-31"), d("-200"), "the refund month");
    }

    #[test]
    fn a_refunded_overpayment_leaves_the_bank_and_clears_the_credit() {
        // 1,050 due, paid 100 by hand and 1,050 by card; the extra 100 refunded to the card in December.
        let mut inv = invoice("invoice", "2026-11-01", "1000", None, &[("2026-11-10", "100"), ("2026-11-12", "1050")]);
        inv.doc.online_refunds.push(crate::payments::OnlineRefund {
            amount: d("100"),
            status: "refunded".into(),
            date: Some("2026-12-03".into()),
            ..Default::default()
        });
        let ch = chart0();
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = invoice_postings(&inv, basis);
            all_balanced(&ps);
            let tb = trial_balance(&ps, &ch, day("2026-12-31"), basis);
            let bank = tb.rows.iter().find(|r| r.code == acct::BANK).unwrap();
            assert_eq!(bank.debit - bank.credit, d("1050"), "{basis:?}");
            assert!(tb.rows.iter().all(|r| r.code != acct::RECEIVABLES), "{basis:?}: no credit left on the customer");
            let revenue = pl_of(&ps, &ch, day("2026-11-01"), day("2026-12-31"), basis).revenue;
            assert_eq!(revenue, d("1000"), "{basis:?}: no sales change");
        }
    }

    #[test]
    fn applied_credit_moves_no_money() {
        let mut inv = invoice("invoice", "2026-11-01", "1000", None, &[("2026-11-20", "210"), ("2026-11-28", "840")]);
        let mut cn = invoice("credit_note", "2026-11-20", "200", None, &[("2026-11-20", "210")]);
        inv.doc.payments[0].applied_with = Some(cn.id);
        cn.doc.payments[0].applied_with = Some(inv.id);
        assert!(cn.doc.totals().due.is_zero() && inv.doc.totals().due.is_zero());
        let ch = chart0();
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = [invoice_postings(&inv, basis), invoice_postings(&cn, basis)].concat();
            all_balanced(&ps);
            let tb = trial_balance(&ps, &ch, day("2026-11-30"), basis);
            let bank = tb.rows.iter().find(|r| r.code == acct::BANK).unwrap();
            assert_eq!(bank.debit - bank.credit, d("840"), "{basis:?}");
            assert!(tb.rows.iter().all(|r| r.code != acct::RECEIVABLES), "{basis:?}");
            assert_eq!(pl_of(&ps, &ch, day("2026-11-01"), day("2026-11-30"), basis).revenue, d("800"), "{basis:?}");
        }
    }

    /// `amount` of `credit` applied to `doc` on `date`, on both sides as `invoices::apply` records it.
    fn apply_note(doc: &mut Stored, credit: &mut Stored, date: &str, amount: &str) {
        let side = |with: Uuid| Payment {
            id: Uuid::now_v7(),
            date: date.into(),
            amount: d(amount),
            method: "97".into(),
            applied_with: Some(with),
            ..Default::default()
        };
        doc.doc.payments.push(side(credit.id));
        credit.doc.payments.push(side(doc.id));
    }

    /// The same for a supplier's credit note or advance (`expenses::apply_in`).
    fn apply_bill(bill: &mut StoredExpense, credit: &mut StoredExpense, date: &str, amount: &str) {
        let advance = credit.data.category == "supplier_advance";
        let side = |method: &str, with: Uuid| crate::expenses::BillPayment {
            method: method.into(),
            account: None,
            applied_with: Some(with),
            ..payment(date, amount)
        };
        let (on_bill, on_credit) =
            (side(if advance { "advance" } else { "credit_note" }, credit.id), side("applied", bill.id));
        bill.data.payments.get_or_insert_default().push(on_bill);
        credit.data.payments.get_or_insert_default().push(on_credit);
    }

    fn line_of(category: &str, net: &str, vat: &str) -> crate::expenses::PurchaseLine {
        crate::expenses::PurchaseLine {
            description: category.into(),
            category: category.into(),
            net_amount: d(net),
            vat_amount: d(vat),
            treatment: if d(vat).is_zero() { "zero" } else { "standard" }.into(),
            ..Default::default()
        }
    }

    /// 1,000 standard-rated and 1,000 zero-rated, 2,050 in all. The zero-rated line is credited and the 1,050 left is
    /// received: sales 1,000 and VAT 50, whenever the credit is applied. Until then 1,050 of 2,050 is sales of 1,024.39 and
    /// VAT of 25.61.
    #[test]
    fn a_credit_note_leaves_its_own_lines_out_of_later_receipts() {
        let docs = |receipt: &str, applied: &str| {
            let mut inv = invoice("invoice", "2026-11-01", "1000", None, &[(receipt, "1050")]);
            let zero = crate::invoices::Line { tax_category: "Z".into(), ..inv.doc.input.lines[0].clone() };
            inv.doc.input.lines.push(zero.clone());
            let mut cn = invoice("credit_note", "2026-11-05", "1000", None, &[]);
            cn.doc.input.lines = vec![zero];
            apply_note(&mut inv, &mut cn, applied, "1000");
            sources_of(vec![inv, cn], vec![])
        };
        let at = |ps: &[Posting], to: &str| {
            let b = by_account(ps, to);
            let of = |c: &str| b.get(c).copied().unwrap_or_default();
            (of(acct::SALES), of(acct::VAT_OUTPUT), of(acct::BANK), of(acct::RECEIVABLES))
        };
        let right = (d("-1000.00"), d("-50.00"), d("1050"), Decimal::ZERO);
        let split = (d("-1024.39"), d("-25.61"), d("1050"), Decimal::ZERO);
        let ps = derive(&docs("2026-12-20", "2026-11-05"), Basis::Cash);
        all_balanced(&ps);
        assert_eq!(at(&ps, "2026-12-31"), right);
        assert_eq!(at(&derive(&docs("2026-12-20", "2026-11-05"), Basis::Accrual), "2026-12-31"), right);
        // Credited after the receipt: the day it is applied moves the difference, not the receipt's own day.
        let mut later = docs("2026-11-20", "2026-12-10");
        let ps = derive(&later, Basis::Cash);
        all_balanced(&ps);
        assert_eq!((at(&ps, "2026-12-09"), at(&ps, "2026-12-10")), (split, right));
        // Both in periods closed before the rule: they stay as they were.
        later.rules.credited = Some(day("2027-01-01"));
        assert_eq!(at(&derive(&later, Basis::Cash), "2027-01-31"), split);
        // The rest received since: the first open day takes what the earlier receipt split differently.
        let mut rest = docs("2026-11-20", "2026-11-25");
        rest.invoices[0].doc.payments[0].amount = d("500");
        rest.invoices[0].doc.payments.push(Payment {
            id: Uuid::now_v7(),
            date: "2027-01-10".into(),
            amount: d("550"),
            method: "30".into(),
            ..Default::default()
        });
        rest.rules.credited = Some(day("2027-01-01"));
        let ps = derive(&rest, Basis::Cash);
        all_balanced(&ps);
        // 500 of 2,050: 487.80 of sales.
        assert_eq!(at(&ps, "2026-12-31"), (d("-487.80"), d("-12.20"), d("500"), Decimal::ZERO));
        assert_eq!(at(&ps, "2027-01-31"), right);
    }

    /// A paid sale of 1,000 (4010) and 50 VAT, half credited; the credit settles a zero-rated sale of 525 (4020) whole. No
    /// money moves then, but the books hold 500 less of the first sale, its 25 of VAT, and the 525.
    #[test]
    fn credit_that_settles_another_invoice_moves_its_account_and_vat() {
        let with = |s: &mut Stored, account: &str| s.doc.input.lines[0].account = Some(account.into());
        let mut first = invoice("invoice", "2026-11-01", "1000", None, &[("2026-11-10", "1050")]);
        let mut note = invoice("credit_note", "2026-11-12", "500", None, &[]);
        let mut other = invoice("invoice", "2026-11-15", "525", None, &[]);
        with(&mut first, "4010");
        with(&mut note, "4010");
        with(&mut other, "4020");
        other.doc.input.lines[0].tax_category = "Z".into();
        apply_note(&mut other, &mut note, "2026-11-20", "525");
        let src = sources_of(vec![first, note, other], vec![]);
        for basis in [Basis::Cash, Basis::Accrual] {
            let ps = derive(&src, basis);
            all_balanced(&ps);
            let b = by_account(&ps, "2026-11-30");
            assert_eq!((b["4010"], b["4020"], b["2100"], b["1010"]), (d("-500"), d("-525"), d("-25"), d("1050")));
            assert_eq!(b.get("1100").copied().unwrap_or_default(), Decimal::ZERO, "{basis:?}");
        }
    }

    /// Office 1,000 and 50 VAT with travel 1,000 without, 2,050; the supplier credits the travel and is paid 1,050.
    fn office_and_travel(paid: &str, applied: &str) -> Sources {
        let mut bill = expense("2027-01-05", "0", "office", |e| {
            e.lines = vec![line_of("office", "1000.00", "50.00"), line_of("travel", "1000.00", "0")];
            e.normalize();
            e.due_date = Some("2027-02-28".into());
            e.payments = Some(vec![payment(paid, "1050.00")]);
        });
        let mut note = expense("2027-01-08", "1000", "travel", |e| {
            (e.credit_note, e.vat_amount, e.treatment) = (true, d("0"), "zero".into());
            e.due_date = Some("2027-02-28".into());
        });
        apply_bill(&mut bill, &mut note, applied, "1000.00");
        sources_of(vec![], vec![bill, note])
    }

    #[test]
    fn a_supplier_credit_leaves_its_own_lines_out_of_later_payments() {
        let at = |ps: &[Posting], to: &str| {
            let b = by_account(ps, to);
            ["7000", "6400", "1300", "1010"].map(|c| b.get(c).copied().unwrap_or_default())
        };
        let right = ["1000", "0", "50", "-1050"].map(d);
        let split = ["512.20", "512.19", "25.61", "-1050"].map(d);
        let first = office_and_travel("2027-02-10", "2027-01-20");
        for basis in [Basis::Cash, Basis::Accrual] {
            let ps = derive(&first, basis);
            all_balanced(&ps);
            assert_eq!(at(&ps, "2027-02-28"), right, "{basis:?}");
        }
        let mut later = office_and_travel("2027-01-20", "2027-02-10");
        let ps = derive(&later, Basis::Cash);
        all_balanced(&ps);
        assert_eq!((at(&ps, "2027-02-09"), at(&ps, "2027-02-10")), (split, right));
        later.rules.credited = Some(day("2027-03-01"));
        assert_eq!(at(&derive(&later, Basis::Cash), "2027-03-31"), split, "closed before the rule");
    }

    /// The residual input tax is the office line's alone: once the rest of the bill is paid, all 20 the period did not
    /// recover of it has left 1300 (10.24 if the credited travel counted as unpaid).
    #[test]
    fn a_supplier_credit_without_vat_delays_no_vat_adjustment() {
        let mut src = office_and_travel("2027-02-10", "2027-01-20");
        src.expenses[0].data.lines[0].attribution = "residual".into();
        let lookup = |id: Uuid| src.expenses.iter().find(|e| e.id == id);
        let shares = |credits: &Credits| -> Decimal {
            cash_vat_shares(&src.expenses[0], d("20"), credits).iter().map(|x| x.1).sum()
        };
        assert_eq!(shares(&Credits { from: None, purchase: &lookup }), d("20"));
        assert_eq!(shares(&Credits { from: Some(day("2027-03-01")), purchase: &lookup }), d("10.24"));
    }

    /// Office 1,000 with 50 of residual VAT and travel 1,000 without: the travel is credited and the 1,050 left is paid. The
    /// period recovers 30 of the 50 (60%), so 20 is a cost. Books closed before credit counted keep 20 x 1,050 / 2,050,
    /// whatever day the payment timing starts on.
    #[test]
    fn a_closed_vat_adjustment_keeps_the_credit_rule_it_was_booked_with() {
        let calendar = || crate::filings::Settings {
            vat_months: 3,
            vat_anchor: day("2026-01-01"),
            vat_first_end: None,
            vat_changes: vec![],
            vat_final: None,
            ct_year_end_month: 12,
            reminders: false,
            ct_first: None,
            ct_uae_formation: false,
            ct_transitions: vec![],
            tourist_refunds: false,
            rc_declarations: "refuse".into(),
            holidays: Default::default(),
        };
        for (settled, credited, lost) in [
            (None, None, "20"),
            (None, Some("2027-04-01"), "10.24"),
            (Some("2027-01-01"), Some("2027-04-01"), "10.24"),
            (Some("2027-01-01"), Some("2027-01-01"), "20"),
        ] {
            let mut src = office_and_travel("2027-02-10", "2027-01-20");
            src.expenses[0].data.lines[0].attribution = "residual".into();
            let bill = src.expenses[0].id;
            src.residual.recovered.insert(bill, (d("30"), Decimal::ZERO));
            let settings = crate::recovery::Settings { exempt_supplies: true, ..Default::default() };
            src.recovery = Some(Box::new((calendar(), settings, vec![])));
            src.filing_day = day("2027-03-31");
            src.rules = Rules { settled: settled.map(day), credited: credited.map(day) };
            let ps = derive(&src, Basis::Cash);
            all_balanced(&ps);
            assert_eq!(by_account(&ps, "2027-03-31")[acct::VAT_NOT_RECOVERED], d(lost), "{settled:?} {credited:?}");
        }
    }

    /// 1,000 of client entertainment is paid, cancelled and credited; the credit settles part of a 1,500 training bill on the
    /// same account, paid 300 before and 200 after. Nothing of the entertainment is left to add back, and training is 1,500, on
    /// both bases. When the credit is applied, 300 of the 500 it leaves is paid: 900 of the training and 600 of the credit.
    #[test]
    fn credit_keeps_the_tax_tags_of_both_sides() {
        let zero = |e: &mut ExpenseData| (e.vat_amount, e.treatment) = (d("0"), "zero".into());
        let party = expense("2027-01-05", "1000", "office", |e| {
            zero(e);
            e.deductibility = Some("client_entertainment".into());
        });
        let mut note = expense("2027-01-10", "1000", "office", |e| {
            zero(e);
            (e.credit_note, e.due_date) = (true, Some("2027-02-28".into()));
            e.deductibility = Some("client_entertainment".into());
        });
        let mut training = expense("2027-01-12", "1500", "office", |e| {
            zero(e);
            e.due_date = Some("2027-02-28".into());
            e.payments = Some(vec![payment("2027-01-15", "300"), payment("2027-01-25", "200")]);
        });
        apply_bill(&mut training, &mut note, "2027-01-20", "1000");
        let src = sources_of(vec![], vec![party, note, training]);
        let tax = |ps: &[Posting], to: &str| {
            let (none, codes) = ((&Gaps::default(), &HashMap::new()), Default::default());
            let by = tax_summary(ps, &chart0(), &tags(&src), none, &codes, |_| true, day("2027-01-01"), day(to))
                .by_deductibility;
            ["client_entertainment", "normal"].map(|t| by.get(t).copied().unwrap_or_default())
        };
        for basis in [Basis::Cash, Basis::Accrual] {
            let ps = derive(&src, basis);
            all_balanced(&ps);
            assert_eq!(tax(&ps, "2027-01-31"), [d("0"), d("1500")], "{basis:?}");
            assert_eq!(by_account(&ps, "2027-01-31")["7000"], d("1500"), "{basis:?}");
        }
        let ps = derive(&src, Basis::Cash);
        assert_eq!(tax(&ps, "2027-01-15"), [d("1000"), d("300")]);
        assert_eq!(tax(&ps, "2027-01-20"), [d("400"), d("900")]);
    }

    /// Credit between a document of the opening balance (1,050 with VAT, in its journal) and one made here. A new sale of
    /// 1,000, collected and then credited, whose credit settles the old invoice: no sale and no VAT is left, and 1100 loses
    /// the old 1,050. An old credit note settling half of a new sale of 2,000: all of it is sold, and 1100 loses what the
    /// journal owed the customer. Applied before the rule, the cash books keep what they had.
    #[test]
    fn credit_across_the_opening_balance_settles_both_sides() {
        let brought = |mut s: Stored| {
            s.imported = Some(day("2026-12-31"));
            s
        };
        let onto_old = || {
            let mut old = brought(invoice("invoice", "2026-12-01", "1000", None, &[]));
            let sale = invoice("invoice", "2027-01-05", "1000", None, &[("2027-01-06", "1050")]);
            let mut note = invoice("credit_note", "2027-01-08", "1000", None, &[]);
            apply_note(&mut old, &mut note, "2027-01-10", "1050");
            sources_of(vec![old, sale, note], vec![])
        };
        let onto_new = || {
            let mut old = brought(invoice("credit_note", "2026-12-01", "1000", None, &[]));
            let mut new = invoice("invoice", "2027-01-05", "2000", None, &[("2027-01-20", "1050")]);
            apply_note(&mut new, &mut old, "2027-01-10", "1050");
            sources_of(vec![old, new], vec![])
        };
        let at = |src: &Sources, basis: Basis, to: &str| {
            let ps = derive(src, basis);
            all_balanced(&ps);
            let b = by_account(&ps, to);
            [acct::SALES, acct::VAT_OUTPUT, acct::RECEIVABLES, acct::BANK]
                .map(|c| b.get(c).copied().unwrap_or_default())
        };
        for basis in [Basis::Cash, Basis::Accrual] {
            let end = "2027-01-31";
            assert_eq!(at(&onto_old(), basis, end), ["0", "0", "-1050", "1050"].map(d), "{basis:?}");
            assert_eq!(at(&onto_new(), basis, end), ["-2000", "-100", "1050", "1050"].map(d), "{basis:?}");
        }
        assert_eq!(at(&onto_new(), Basis::Cash, "2027-01-10"), ["-1000", "-50", "1050", "0"].map(d));
        let closed = |mut src: Sources| {
            src.rules.credited = Some(day("2027-02-01"));
            at(&src, Basis::Cash, "2027-02-28")
        };
        assert_eq!(closed(onto_old()), ["-1000", "-50", "0", "1050"].map(d));
        assert_eq!(closed(onto_new()), ["-1000", "-50", "0", "1050"].map(d));
    }

    /// The same at two rates: an old credit note of USD 100 at 3.60, in the opening balance at 360, settles a new zero-rated
    /// sale of USD 100 at 3.70: 370 sold, 360 out of 1100 and a loss of 10 on both bases, which the exchange report names.
    #[test]
    fn credit_across_the_opening_balance_at_another_rate() {
        let zero_rated = |mut s: Stored, rate: &str| {
            s.doc.input.lines[0].tax_category = "Z".into();
            usd(s, rate)
        };
        let mut old = zero_rated(invoice("credit_note", "2026-12-01", "100", None, &[]), "3.60");
        old.imported = Some(day("2026-12-31"));
        let mut new = zero_rated(invoice("invoice", "2027-01-05", "100", None, &[]), "3.70");
        apply_note(&mut new, &mut old, "2027-01-10", "100");
        new.doc.payments[0].rate = Some(d("3.60"));
        old.doc.payments[0].rate = Some(d("3.70"));
        let src = sources_of(vec![old, new], vec![]);
        for basis in [Basis::Cash, Basis::Accrual] {
            let ps = derive(&src, basis);
            all_balanced(&ps);
            let b = by_account(&ps, "2027-01-31");
            let got = (b[acct::SALES], b[acct::RECEIVABLES], b[acct::FX_DIFFERENCES]);
            assert_eq!(got, (d("-370"), d("360"), d("10")), "{basis:?}");
            let fx: Vec<_> = realised_fx(&src, basis).into_iter().map(|x| (x.2, x.6)).collect();
            assert_eq!(fx, [("credit_applied", d("-10"))], "{basis:?}");
        }
    }

    /// The purchase side: a new purchase of 1,000 and 50 VAT, paid and credited, whose credit settles an old bill of 1,050;
    /// and an old supplier credit of 1,050 settling half of a new bill of 2,100. 2000 loses what the opening journal holds.
    #[test]
    fn supplier_credit_across_the_opening_balance_settles_both_sides() {
        let bill = |date: &str, net: &str, credit: bool| {
            expense(date, net, "office", |e| {
                (e.credit_note, e.due_date) = (credit, Some("2027-02-28".into()));
            })
        };
        let brought = |mut e: StoredExpense| {
            e.imported = Some(day("2026-12-31"));
            e
        };
        let mut old = brought(bill("2026-12-01", "1000", false));
        let paid = expense("2027-01-05", "1000", "office", |_| {});
        let mut note = bill("2027-01-08", "1000", true);
        apply_bill(&mut old, &mut note, "2027-01-10", "1050");
        let onto_old = || sources_of(vec![], vec![old.clone(), paid.clone(), note.clone()]);

        let mut old_note = brought(bill("2026-12-01", "1000", true));
        let mut new = bill("2027-01-05", "2000", false);
        new.data.payments = Some(vec![payment("2027-01-20", "1050")]);
        apply_bill(&mut new, &mut old_note, "2027-01-10", "1050");
        let onto_new = || sources_of(vec![], vec![old_note.clone(), new.clone()]);

        let at = |src: &Sources, basis: Basis, to: &str| {
            let ps = derive(src, basis);
            all_balanced(&ps);
            let b = by_account(&ps, to);
            ["7000", acct::VAT_INPUT, acct::PAYABLES, acct::BANK].map(|c| b.get(c).copied().unwrap_or_default())
        };
        for basis in [Basis::Cash, Basis::Accrual] {
            let end = "2027-01-31";
            assert_eq!(at(&onto_old(), basis, end), ["0", "0", "1050", "-1050"].map(d), "{basis:?}");
            assert_eq!(at(&onto_new(), basis, end), ["2000", "100", "-1050", "-1050"].map(d), "{basis:?}");
        }
        assert_eq!(at(&onto_new(), Basis::Cash, "2027-01-10"), ["1000", "50", "-1050", "0"].map(d));
        let mut closed = onto_old();
        closed.rules.credited = Some(day("2027-02-01"));
        assert_eq!(at(&closed, Basis::Cash, "2027-02-28"), ["1000", "50", "0", "-1050"].map(d));
    }

    /// Goods 1,000 and freight 1,000, no VAT; 1,500 paid in January clears 750 of the goods' receipt. 500 of the goods is
    /// credited in February: nothing is left to pay, so all 1,000 received is cleared.
    #[test]
    fn a_supplier_credit_clears_the_goods_it_settles() {
        let mut bill = expense("2027-01-05", "0", "cost_of_sales", |e| {
            e.lines = vec![line_of("cost_of_sales", "1000.00", "0"), line_of("travel", "1000.00", "0")];
            e.normalize();
            e.due_date = Some("2027-02-28".into());
            e.payments = Some(vec![payment("2027-01-15", "1500.00")]);
        });
        let mut note = expense("2027-02-01", "500", "cost_of_sales", |e| {
            (e.credit_note, e.vat_amount, e.treatment) = (true, d("0"), "zero".into());
            e.due_date = Some("2027-02-28".into());
        });
        apply_bill(&mut bill, &mut note, "2027-02-10", "500.00");
        let lookup = |id: Uuid| (id == note.id).then_some(&note);
        for (from, second) in [(None, true), (Some(day("2027-02-01")), true), (Some(day("2027-03-01")), false)] {
            let credits = Credits { from, purchase: &lookup };
            let got = CashStock::new(&bill, acct::COST_OF_SALES, &Dims::new(), &credits).take(&bill, d("1000"));
            let mut right = vec![(day("2027-01-15"), d("750.00"))];
            right.extend(second.then(|| (day("2027-02-10"), d("250.00"))));
            assert_eq!(got, right, "{from:?}");
        }
    }

    /// MD 114/2023 Art. 1: 40,000 paid to a supplier on 10 December is a cost of 2026 on the cash basis. Its bill of 50,000
    /// and 2,500 VAT comes in January and takes it over: 7900 is clear, 2027 has the 10,000 left. The accrual basis holds
    /// it in 1450.
    #[test]
    fn an_advance_is_a_cost_when_paid_on_the_cash_basis() {
        let mut advance = expense("2026-12-10", "40000", "supplier_advance", |e| {
            (e.vat_amount, e.treatment) = (d("0"), "out_of_scope".into());
        });
        let mut bill = expense("2027-01-15", "50000", "office", |e| {
            e.deductibility = Some("fine_penalty".into());
            e.due_date = Some("2027-01-31".into());
        });
        apply_bill(&mut bill, &mut advance, "2027-01-20", "40000");
        bill.data.payments.as_mut().unwrap().push(payment("2027-01-25", "12500"));
        let mut src = sources_of(vec![], vec![advance, bill]);
        let at = |ps: &[Posting], from: Option<&str>, to: &str| {
            let b = net_by_account(ps, from.map(day), day(to));
            ["7900", "7000", "1300", "1450", "1010"].map(|c| b.get(c).copied().unwrap_or_default())
        };
        let ps = derive(&src, Basis::Cash);
        all_balanced(&ps);
        assert_eq!(at(&ps, None, "2026-12-31"), ["40000", "0", "0", "0", "-40000"].map(d));
        // 40,000 of 52,500: 38,095.24 of the cost and 1,904.76 of the VAT.
        assert_eq!(at(&ps, None, "2027-01-20"), ["0", "38095.24", "1904.76", "0", "-40000"].map(d));
        assert_eq!(at(&ps, None, "2027-01-31"), ["0", "50000", "2500", "0", "-52500"].map(d));
        assert_eq!(at(&ps, Some("2027-01-01"), "2027-01-31"), ["-40000", "50000", "2500", "0", "-12500"].map(d));
        // The bill's Corporate Tax tag is on its whole cost, the advance's comes back under its own.
        let tax = |ps: &[Posting]| {
            let (none, codes) = ((&Gaps::default(), &HashMap::new()), Default::default());
            tax_summary(ps, &chart0(), &tags(&src), none, &codes, |_| true, day("2026-12-01"), day("2027-12-31"))
                .by_deductibility
        };
        assert_eq!((tax(&ps)["fine_penalty"], tax(&ps)["normal"]), (d("50000"), Decimal::ZERO));
        let accrual = derive(&src, Basis::Accrual);
        assert_eq!(at(&accrual, None, "2026-12-31"), ["0", "0", "0", "40000", "-40000"].map(d));
        assert_eq!(at(&accrual, None, "2027-01-31"), ["0", "50000", "2500", "0", "-52500"].map(d));
        // Paid in a year closed before the rule, it stays an asset there and leaves 1450 with the bill.
        src.rules.credited = Some(day("2027-01-01"));
        let ps = derive(&src, Basis::Cash);
        all_balanced(&ps);
        assert_eq!(at(&ps, None, "2026-12-31"), ["0", "0", "0", "40000", "-40000"].map(d));
        assert_eq!(at(&ps, None, "2027-01-31"), ["0", "50000", "2500", "0", "-52500"].map(d));
    }

    /// EUR 4,000 paid to a supplier abroad at 3.90 on `paid`, a bill of EUR 10,000 at 4.10 on 1 September, and `applied`
    /// of the advance set against it on 5 October.
    fn paid_partly_ahead(
        category: &str,
        paid: &str,
        applied: &str,
        f: impl FnOnce(&mut ExpenseData),
    ) -> (StoredExpense, StoredExpense) {
        let abroad = |e: &mut ExpenseData, rate: &str| {
            (e.currency, e.exchange_rate) = ("EUR".into(), Some(d(rate)));
            (e.vat_amount, e.treatment) = (d("0"), "out_of_scope".into());
        };
        let mut advance = expense(paid, "4000", "supplier_advance", |e| abroad(e, "3.9"));
        let mut bill = expense("2026-09-01", "10000", category, |e| {
            abroad(e, "4.1");
            e.due_date = Some("2026-12-31".into());
            f(e);
        });
        apply_bill(&mut bill, &mut advance, "2026-10-05", applied);
        let on_bill = &mut bill.data.payments.as_mut().unwrap()[0];
        (on_bill.rate, on_bill.paid_on) = (Some(d("3.9")), Some(paid.into()));
        (advance, bill)
    }

    /// The part of a bill paid ahead costs what was paid for it (IFRIC 22.8): 4,000 x 3.90 + 6,000 x 4.10 = 40,200, and
    /// nothing on 7300. A part of the advance: 1,000 x 3.90 + 9,000 x 4.10 = 40,800. Paid after the bill it settles a debt:
    /// 41,000 and a gain of 800; so it stays on days closed before the rule.
    #[test]
    fn a_bill_paid_ahead_costs_what_was_paid() {
        let account = expense_account("office");
        let books = |paid: &str, applied: &str, rules: Option<&str>, basis: Basis| {
            let (advance, mut bill) = paid_partly_ahead("office", paid, applied, |_| {});
            bill.rules_from = rules.map(day);
            let mut src = sources_of(vec![], vec![advance, bill]);
            src.rules.credited = rules.map(day);
            let ps = derive(&src, basis);
            all_balanced(&ps);
            let b = by_account(&ps, "2026-12-31");
            let gain: Decimal = realised_fx(&src, basis).iter().map(|x| x.6).sum();
            assert_eq!(gain, -b.get("7300").copied().unwrap_or_default(), "the exchange report says the same");
            [account, "7300", "1450", "2000", "1010"].map(|c| b.get(c).copied().unwrap_or_default())
        };
        let ahead = "2026-08-01";
        let accrual = |paid, applied, rules| books(paid, applied, rules, Basis::Accrual);
        assert_eq!(accrual(ahead, "4000", None), ["40200", "0", "0", "-24600", "-15600"].map(d));
        assert_eq!(accrual(ahead, "1000", None), ["40800", "0", "11700", "-36900", "-15600"].map(d));
        assert_eq!(accrual("2026-09-20", "4000", None), ["41000", "-800", "0", "-24600", "-15600"].map(d));
        assert_eq!(accrual(ahead, "4000", Some("2026-11-01")), ["41000", "-800", "0", "-24600", "-15600"].map(d));
        // On cash books the cost is the money paid.
        assert_eq!(books(ahead, "4000", None, Basis::Cash), ["15600", "0", "0", "0", "-15600"].map(d));
    }

    /// The same over a service period of 122 days, September to December: 30 days of the 41,000 are 10,081.97, 31 are
    /// 10,418.03; of the 800 less 196.72 and 203.28, from the day the advance is applied.
    #[test]
    fn a_service_paid_ahead_is_cheaper_month_by_month() {
        let (advance, bill) = paid_partly_ahead("office", "2026-08-01", "4000", |e| {
            (e.service_start, e.service_end) = (Some("2026-09-01".into()), Some("2026-12-31".into()));
        });
        let ps = derive(&sources_of(vec![], vec![advance, bill]), Basis::Accrual);
        all_balanced(&ps);
        let at = |to: &str| {
            let b = by_account(&ps, to);
            [expense_account("office"), "1400", "7300"].map(|c| b.get(c).copied().unwrap_or_default())
        };
        assert_eq!(at("2026-09-30"), ["10081.97", "30918.03", "0"].map(d));
        assert_eq!(at("2026-10-31"), ["20100.00", "20100.00", "0"].map(d));
        assert_eq!(at("2026-12-31"), ["40200", "0", "0"].map(d));
    }

    /// A machine of EUR 10,000 used for ten months: 4,100 in September; the 800 less from 5 October lowers what is left,
    /// 36,100 over nine months, 4,011.11 each. Scrapped on 15 December, the 40,200 leave the books.
    #[test]
    fn an_asset_paid_ahead_is_depreciated_on_what_was_paid() {
        let (advance, bill) = paid_partly_ahead("equipment", "2026-08-01", "4000", |e| {
            (e.capitalize, e.useful_life_months) = (true, Some(10));
        });
        let scrapped = AssetData { disposed: Some("2026-12-15".into()), ..Default::default() };
        let mut impaired = AssetData::default();
        impaired.terms.impairments = vec![assets::Change { date: "2026-09-30".into(), amount: d("36500") }];
        let kept = |data: AssetData| StoredAsset {
            id: Uuid::now_v7(),
            expense_id: Some(bill.id),
            data,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let (overlay, impaired) = (kept(scrapped), kept(impaired));
        let mut src = sources_of(vec![], vec![advance, bill]);
        let at = |src: &Sources, to: &str| {
            let ps = derive(src, Basis::Accrual);
            all_balanced(&ps);
            let b = by_account(&ps, to);
            [acct::FIXED_ASSETS, acct::ACCUMULATED_DEPRECIATION, acct::DEPRECIATION, "7300"]
                .map(|c| b.get(c).copied().unwrap_or_default())
        };
        assert_eq!(at(&src, "2026-09-30"), ["41000", "-4100", "4100", "0"].map(d));
        assert_eq!(at(&src, "2026-10-31"), ["40200", "-8111.11", "8111.11", "0"].map(d));
        assert_eq!(at(&src, "2027-12-31"), ["40200", "-40200", "40200", "0"].map(d));
        // Impaired to 400 in September: 400 of the 800 take it to nothing, the other 400 are less depreciation of the day.
        src.assets.push(impaired);
        assert_eq!(at(&src, "2026-10-31"), ["40200", "-40200", "3700", "0"].map(d));
        assert_eq!(at(&src, "2027-12-31"), ["40200", "-40200", "3700", "0"].map(d));
        src.assets = vec![overlay];
        // Three months: 4,100 + 2 x 4,011.11.
        assert_eq!(at(&src, "2026-12-31"), ["0", "0", "12122.22", "0"].map(d));
        let left = by_account(&derive(&src, Basis::Accrual), "2026-12-31")[acct::OTHER_EXPENSES];
        assert_eq!(left, d("28077.78"));
    }

    /// Used for one month only, the machine is depreciated in full, 41,000, when the advance is applied: the 800 less come off
    /// the depreciation of that day and nothing is left, never -800.
    #[test]
    fn an_asset_past_its_life_takes_an_advance_at_once() {
        let (advance, bill) = paid_partly_ahead("equipment", "2026-08-01", "4000", |e| {
            (e.capitalize, e.useful_life_months) = (true, Some(1));
        });
        let src = sources_of(vec![], vec![advance, bill]);
        let ps = derive(&src, Basis::Accrual);
        all_balanced(&ps);
        assert!(ps.iter().flat_map(|p| &p.lines).all(|l| !l.debit.is_sign_negative() && !l.credit.is_sign_negative()));
        let at = |to: &str| {
            let b = by_account(&ps, to);
            [acct::FIXED_ASSETS, acct::ACCUMULATED_DEPRECIATION, acct::DEPRECIATION]
                .map(|c| b.get(c).copied().unwrap_or_default())
        };
        assert_eq!(at("2026-10-04"), ["41000", "-41000", "41000"].map(d));
        assert_eq!(at("2026-10-05"), ["40200", "-40200", "40200"].map(d));
        let shown = asset_json(&register(&src)[0], day("2026-12-31"));
        assert_eq!(d(shown["net_book_value"].as_str().unwrap()), Decimal::ZERO);
    }

    /// An application saved without the day its advance was paid takes it from the advance: paid on 20 September, after the
    /// bill, it settles a debt (41,000 and a gain of 800); paid in August it is part of the cost (40,200).
    #[test]
    fn an_application_takes_the_day_of_its_advance() {
        for (paid, books) in [("2026-09-20", ["41000", "-800"]), ("2026-08-01", ["40200", "0"])] {
            let (advance, mut bill) = paid_partly_ahead("office", paid, "4000", |_| {});
            bill.data.payments.as_mut().unwrap()[0].paid_on = None;
            let mut list = vec![bill];
            crate::expenses::take_days(&mut list, std::slice::from_ref(&advance));
            assert_eq!(list[0].data.paid()[0].paid_on.as_deref(), Some(paid));
            list.push(advance);
            let b = by_account(&derive(&sources_of(vec![], list), Basis::Accrual), "2026-12-31");
            let got = [expense_account("office"), "7300"].map(|c| b.get(c).copied().unwrap_or_default());
            assert_eq!(got, books.map(d), "{paid}");
        }
    }

    /// Bank lines booked to 1450 without a purchase: 1,000 paid and 1,500 given back on the cash basis, with 700 still held
    /// from before the rule: the money back clears the 700 first, the other 800 are less cost.
    #[test]
    fn a_bank_line_on_supplier_advances_is_a_cost_on_the_cash_basis() {
        let mut src = sources_of(vec![], vec![]);
        let line = |date: &str, debit: &str, credit: &str, amount: &str| {
            let lines = vec![PostLine::debit(debit, d(amount)), PostLine::credit(credit, d(amount))];
            (None, entry(day(date), "bank", Uuid::now_v7(), "", "", lines))
        };
        src.module = vec![
            line("2026-12-01", "1450", "1010", "700"),
            line("2027-01-05", "1450", "1010", "1000"),
            line("2027-01-20", "1010", "1450", "1500"),
        ];
        src.rules.credited = Some(day("2027-01-01"));
        let ps = derive(&src, Basis::Cash);
        all_balanced(&ps);
        let at = |to: &str| {
            let b = by_account(&ps, to);
            ["1450", "7900"].map(|c| b.get(c).copied().unwrap_or_default())
        };
        assert_eq!((at("2026-12-31"), at("2027-01-10")), (["700", "0"].map(d), ["700", "1000"].map(d)));
        assert_eq!(at("2027-01-31"), ["0", "200"].map(d));
        assert_eq!(by_account(&derive(&src, Basis::Accrual), "2027-01-31")["1450"], d("200"));
    }

    /// The statement of `kind` for `from`–`to` from the books of `src`: its amounts by row key.
    fn shown(src: Sources, kind: &'static str, basis: Basis, from: &str, to: &str) -> impl Fn(&str) -> Decimal {
        let books = Books { src, chart: chart0() };
        let spec = statements::Spec {
            kind,
            basis,
            periods: vec![(day(from), day(to))],
            extra: statements::Extra::None,
            ifrs18: false,
            framework: None,
            years: Years::ending(12),
        };
        let s = books.statement(&books.postings(basis), &spec);
        move |key: &str| {
            let row = s.rows.iter().find(|r| r.key == key && r.kind != "heading");
            row.and_then(|r| r.amounts[0]).unwrap_or_default()
        }
    }

    /// IAS 7.16(a): the money that left for a fixed asset is investing, its VAT and exchange difference included, whether
    /// it was paid when bought or as a bill. The cash basis has no asset: the purchase is a cost.
    #[test]
    fn money_paid_for_an_asset_is_investing() {
        let machine = |f: &dyn Fn(&mut ExpenseData)| {
            let mut e =
                expense("2026-12-05", "100000", "office", |e| (e.capitalize, e.useful_life_months) = (true, Some(60)));
            f(&mut e.data);
            e
        };
        let bill = |amount: &str, rate: Option<&str>| crate::expenses::BillPayment {
            rate: rate.map(d),
            ..payment("2026-12-05", amount)
        };
        let abroad = |e: &mut ExpenseData| e.treatment = "reverse_charge".into();
        for (name, e, basis, invested, operating) in [
            ("paid when bought", machine(&|_| {}), Basis::Accrual, "-105000", "0"),
            (
                "a bill",
                machine(&|e| {
                    e.due_date = Some("2026-12-05".into());
                    e.payments = Some(vec![bill("105000", None)]);
                }),
                Basis::Accrual,
                "-105000",
                "0",
            ),
            ("reverse charge", machine(&abroad), Basis::Accrual, "-100000", "0"),
            ("reverse charge, cash basis", machine(&abroad), Basis::Cash, "0", "-100000"),
            (
                "in euros, paid at another rate",
                machine(&|e| {
                    (e.currency, e.exchange_rate) = ("EUR".into(), Some(d("4.00")));
                    (e.vat_amount, e.treatment) = (d("0"), "zero".into());
                    e.due_date = Some("2026-12-05".into());
                    e.payments = Some(vec![bill("100000", Some("4.30"))]);
                }),
                Basis::Accrual,
                "-430000",
                "0",
            ),
        ] {
            let of = shown(sources_of(vec![], vec![e]), "cash_flow", basis, "2026-12-01", "2026-12-20");
            assert_eq!((of("purchases"), of("operating_activities")), (d(invested), d(operating)), "{name}");
            assert_eq!(of("net_change"), d(invested) + d(operating), "{name}");
            if name.starts_with("in euros") {
                assert_eq!((of("profit_before_tax"), of("non_cash")), (d("-30000"), d("30000")));
            }
        }
    }

    /// IAS 7.16(a): 40,000 paid ahead for a machine of 105,000 is investing once applied to its bill, with the 65,000 paid
    /// then. Applied in the next year, that year shows the move and December stays operating; applied before the rules'
    /// date it stays there. For an ordinary cost it is operating throughout.
    #[test]
    fn an_advance_for_an_asset_is_investing_once_applied() {
        let books = |applied: &str, capital: bool, rules: Option<&str>| {
            let mut advance = expense("2026-12-01", "40000", "supplier_advance", |e| {
                (e.vat_amount, e.treatment) = (d("0"), "out_of_scope".into());
            });
            let mut bill = expense(applied, "100000", "office", |e| {
                (e.capitalize, e.useful_life_months) = (capital, capital.then_some(60));
                e.due_date = Some(applied.into());
            });
            apply_bill(&mut bill, &mut advance, applied, "40000");
            bill.data.payments.as_mut().unwrap().push(payment(applied, "65000"));
            let mut src = sources_of(vec![], vec![advance, bill]);
            src.rules.credited = rules.map(day);
            src
        };
        for (applied, capital, rules, year, invested, operating, moved) in [
            ("2026-12-20", true, None, "2026", "-105000", "0", "0"),
            ("2027-01-10", true, None, "2026", "0", "-40000", "-40000"),
            ("2027-01-10", true, None, "2027", "-105000", "40000", "40000"),
            ("2027-01-10", true, Some("2027-02-01"), "2027", "-65000", "0", "0"),
            ("2026-12-20", false, None, "2026", "0", "-105000", "0"),
        ] {
            let (from, to) = (format!("{year}-01-01"), format!("{year}-12-31"));
            let of = shown(books(applied, capital, rules), "cash_flow", Basis::Accrual, &from, &to);
            let got = (of("purchases"), of("operating_activities"), of("1450"));
            assert_eq!(got, (d(invested), d(operating), d(moved)), "{applied} {year} {rules:?}");
            assert_eq!(of("net_change"), d(invested) + d(operating), "{applied} {year}");
        }
    }

    /// IAS 7.16(b): a fixed asset and a service at 10,000 each and 5% VAT, 21,000 in all; the service is credited and the
    /// 10,500 received is the asset's price. Received first, half of it was for the service until the credit was applied: that
    /// day moves the other 5,250, as the cash books move it to 4100. Applied before the rule, the split stays.
    #[test]
    fn a_receipt_is_split_by_what_credit_leaves_of_an_asset_sale() {
        let books = |received: &str, applied: &str, rules: Option<&str>| {
            let mut inv = invoice("invoice", "2026-11-01", "10000", None, &[(received, "10500")]);
            let service = inv.doc.input.lines[0].clone();
            inv.doc.input.lines[0].asset_id = Some(Uuid::now_v7());
            inv.doc.input.lines.push(service);
            let mut note = invoice("credit_note", applied, "10000", None, &[]);
            apply_note(&mut inv, &mut note, applied, "10500");
            let mut src = sources_of(vec![inv, note], vec![]);
            src.rules.credited = rules.map(day);
            src
        };
        for basis in [Basis::Accrual, Basis::Cash] {
            for (received, applied, rules, month, investing, operating) in [
                ("2026-12-20", "2026-11-05", None, "12", "10500", "0"),
                ("2026-11-20", "2026-12-10", None, "11", "5250", "5250"),
                ("2026-11-20", "2026-12-10", None, "12", "5250", "-5250"),
                ("2026-12-20", "2026-11-05", Some("2027-01-01"), "12", "5250", "5250"),
                ("2026-11-20", "2026-12-10", Some("2027-01-01"), "12", "0", "0"),
            ] {
                let (from, to) = (format!("2026-{month}-01"), format!("2026-{month}-30"));
                let of = shown(books(received, applied, rules), "cash_flow", basis, &from, &to);
                let got = (of("disposals"), of("operating_activities"));
                let name = format!("{basis:?} {received} {applied} {rules:?} {month}");
                assert_eq!(got, (d(investing), d(operating)), "{name}");
                assert_eq!(of("net_change"), d(investing) + d(operating), "{name}");
            }
        }
        // The cash books' 5,000 of asset income leaves operating with its 250 of VAT.
        let of = shown(books("2026-11-20", "2026-12-10", None), "cash_flow", Basis::Cash, "2026-12-01", "2026-12-31");
        assert_eq!((of("disposal_gains"), of("2100")), (d("-5000"), d("-250")));
    }

    /// IAS 7.16(a), 7.43: a machine of 105,000 settled by 1,050 of a supplier's credit for another purchase and 103,950 of
    /// money: what is left of the bill is all the machine, so the money paid is investing and the credit is no cash flow.
    #[test]
    fn credit_applied_to_an_asset_bill_leaves_its_payment_investing() {
        let mut bill = expense("2026-12-05", "100000", "office", |e| {
            (e.capitalize, e.useful_life_months) = (true, Some(60));
            e.due_date = Some("2026-12-20".into());
            e.payments = Some(vec![payment("2026-12-15", "103950")]);
        });
        let mut note = expense("2026-12-06", "1000", "office", |e| {
            (e.credit_note, e.due_date) = (true, Some("2026-12-20".into()));
        });
        apply_bill(&mut bill, &mut note, "2026-12-10", "1050");
        let of = shown(sources_of(vec![], vec![bill, note]), "cash_flow", Basis::Accrual, "2026-12-01", "2026-12-20");
        assert_eq!(
            (of("purchases"), of("operating_activities"), of("net_change")),
            (d("-103950"), d("0"), d("-103950"))
        );
    }

    /// IAS 21.23(a): EUR 1,000 of goods received on 20 December at 4.00 and billed on 5 January at 4.12. A run on 31 December
    /// at 4.10 owes 4,100 and loses 100; on 31 January nothing of the receipt is left to restate, only the bill. With 400 of
    /// it billed on 28 December, 600 is owed: 60. A run saved without the rule leaves goods received alone.
    #[test]
    fn goods_received_and_not_billed_are_revalued() {
        let id = Uuid::now_v7();
        let stock =
            |date: &str, lines: Vec<PostLine>| (None, entry(day(date), "stock", id, "PO-1", "Stock received", lines));
        let received = PostLine {
            transfer: Some(Fcy { currency: "EUR".into(), amount: d("1000") }),
            ..PostLine::credit(acct::PAYABLES, d("4000"))
        };
        let received = stock("2026-12-20", vec![PostLine::debit(acct::INVENTORY, d("4000")), received]);
        let billed = |date: &str, share: &str, rate: &str| {
            let at = |rate: &str| d(share) * d(rate);
            let exchange = at(rate) - at("4.00");
            [
                stock(date, vec![signed(acct::FX_DIFFERENCES, exchange), signed(acct::PAYABLES, -exchange)]),
                stock(date, vec![signed(acct::PAYABLES, at(rate)), signed(acct::COST_OF_SALES, -at(rate))]),
            ]
        };
        let run = |date: &str, receipts: bool| {
            let mut run = run_at(date, "4.10");
            run.data.rates = [("EUR".to_string(), d("4.10"))].into();
            run.data.receipts = receipts;
            run
        };
        for (bills, date, receipts, owed) in [
            (vec![billed("2027-01-05", "1000", "4.12")], "2026-12-31", true, "-100.00"),
            (vec![billed("2027-01-05", "1000", "4.12")], "2026-12-31", false, "0"),
            (vec![billed("2027-01-05", "1000", "4.12")], "2027-01-31", true, "0"),
            (
                vec![billed("2026-12-28", "400", "4.05"), billed("2027-01-05", "600", "4.12")],
                "2026-12-31",
                true,
                "-60.00",
            ),
        ] {
            let mut src = sources_of(vec![], vec![]);
            src.module = [received.clone()].into_iter().chain(bills.into_iter().flatten()).collect();
            src.runs = vec![run(date, receipts)];
            let ps = derive(&src, Basis::Accrual);
            all_balanced(&ps);
            let got = (revalued(&ps, acct::PAYABLES), revalued(&ps, acct::FX_UNREALISED));
            assert_eq!(got, (d(owed), -d(owed)), "{date} {receipts}");
        }
    }

    /// The day the books first hold a document's income or cost: a service of December billed in January is one of December,
    /// one of the next year billed ahead begins later than its bill, and money paid ahead counts on the cash basis only.
    #[test]
    fn a_document_counts_from_the_day_the_books_recognise_it() {
        let cost = |date: &str, months: Option<(&str, &str)>, paid: Option<&str>| {
            expense(date, "1000", "office", |e| {
                (e.service_start, e.service_end) = months.map(|(a, b)| (a.to_string(), b.to_string())).unzip();
                e.paid_at = paid.map(Into::into);
            })
        };
        let december = Some(("2026-12-01", "2026-12-31"));
        let from = |e: &StoredExpense| purchase_from(e).unwrap();
        assert_eq!(from(&cost("2027-01-05", december, None)), (day("2026-12-31"), day("2026-12-31")));
        assert_eq!(from(&cost("2027-01-05", None, Some("2026-12-20"))), (day("2027-01-05"), day("2026-12-20")));
        let ahead = Some(("2027-01-01", "2027-12-31"));
        assert_eq!(from(&cost("2026-12-20", ahead, None)).0, day("2026-12-20"));
        let sale = |date: &str, months, paid: &[(&str, &str)]| {
            sale_from(&invoice("invoice", date, "1000", months, paid)).unwrap()
        };
        assert_eq!(sale("2027-01-05", december, &[]), (day("2026-12-31"), day("2026-12-31")));
        assert_eq!(sale("2027-01-05", None, &[("2026-12-20", "1050")]), (day("2027-01-05"), day("2026-12-20")));
        assert_eq!(sale("2026-12-15", ahead, &[]), (day("2027-01-31"), day("2027-01-31")));
    }

    /// IAS 7.20(a): a year of support billed ahead, 36,500 and 1,825 VAT from 1 February, paid in February. 31 days of
    /// January 2027 are deferred at the year's end, the VAT is owed, nothing is receivable.
    #[test]
    fn working_capital_lines_are_the_changes_of_their_accounts() {
        let inv =
            invoice("invoice", "2026-02-01", "36500", Some(("2026-02-01", "2027-01-31")), &[("2026-02-10", "38325")]);
        let of = shown(sources_of(vec![inv], vec![]), "cash_flow", Basis::Accrual, "2026-01-01", "2026-12-31");
        assert_eq!((of("1100"), of("2400"), of("2100")), (Decimal::ZERO, d("3100"), d("1825")));
        assert_eq!((of("profit_before_tax"), of("operating_activities")), (d("33400"), d("38325")));
    }

    /// IAS 21.23(a): EUR 100,000 bought on a card on 24 November at 4.0496 and settled on 5 December is owed in between: a
    /// run on 30 November at 3.9844 restates it by 6,520, as the same purchase entered as a bill. Aged payables carry
    /// USD 96.40 and 4.82 VAT at the 364.86 its entry booked, not 101.22 × 3.6047 = 364.87.
    #[test]
    fn a_purchase_paid_on_a_later_day_is_owed_in_its_currency() {
        let card = |bill: bool| {
            expense("2026-11-24", "100000", "office", |e| {
                (e.currency, e.exchange_rate) = ("EUR".into(), Some(d("4.0496")));
                (e.vat_amount, e.treatment) = (d("0"), "zero".into());
                if bill {
                    e.due_date = Some("2026-12-05".into());
                    e.payments = Some(vec![payment("2026-12-05", "100000")]);
                } else {
                    e.paid_at = Some("2026-12-05".into());
                }
            })
        };
        let run = |date: &str| {
            let mut run = run_at(date, "3.9844");
            run.data.rates = [("EUR".to_string(), d("3.9844"))].into();
            run
        };
        for bill in [false, true] {
            let mut src = sources_of(vec![], vec![card(bill)]);
            src.runs = vec![run("2026-11-30")];
            let ps = derive(&src, Basis::Accrual);
            all_balanced(&ps);
            let got = (revalued(&ps, acct::PAYABLES), revalued(&ps, acct::FX_UNREALISED));
            assert_eq!(got, (d("6520.00"), d("-6520.00")), "bill: {bill}");
            assert_eq!(by_account(&ps, "2026-11-30")[acct::PAYABLES], d("-398440.00"));
            src.runs = vec![run("2026-12-31")];
            assert_eq!(revalued(&derive(&src, Basis::Accrual), acct::PAYABLES), Decimal::ZERO, "settled");
        }
        let mut employee = card(false);
        employee.data.payment_method = Some("employee".into());
        let mut src = sources_of(vec![], vec![employee]);
        src.runs = vec![run("2026-11-30")];
        assert_eq!(revalued(&derive(&src, Basis::Accrual), acct::PAYABLES), Decimal::ZERO, "owed in dirhams");
        let mut closed = sources_of(vec![], vec![card(false)]);
        (closed.runs, closed.rules.credited) = (vec![run("2026-11-30")], Some(day("2027-01-01")));
        assert_eq!(revalued(&derive(&closed, Basis::Accrual), acct::PAYABLES), Decimal::ZERO, "a run closed before");

        let bought = expense("2026-06-30", "96.40", "office", |e| {
            (e.currency, e.exchange_rate, e.vat_amount) = ("USD".into(), Some(d("3.6047")), d("4.82"));
            e.paid_at = Some("2026-07-14".into());
        });
        let id = bought.id;
        let books = Books { src: sources_of(vec![], vec![bought]), chart: chart0() };
        assert_eq!(books.foreign_balances(day("2026-06-30"), acct::PAYABLES)[&id], d("-364.86"));
        assert!(books.foreign_balances(day("2026-07-14"), acct::PAYABLES).is_empty());
    }

    #[test]
    fn supplier_credit_note_reverses_the_purchase() {
        let bill = expense("2026-11-05", "1000", "rent", |_| {});
        let credit = expense("2026-11-15", "200", "rent", |e| e.credit_note = true);
        assert_eq!(credit.data.totals().recoverable_vat_aed, d("-10"), "input VAT falls");
        let ch = chart0();
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = [expense_postings(&bill, basis), expense_postings(&credit, basis)].concat();
            all_balanced(&ps);
            assert!(
                ps[1..].iter().flat_map(|p| &p.lines).all(|l| l.debit >= Decimal::ZERO && l.credit >= Decimal::ZERO)
            );
            let pl = pl_of(&ps, &ch, day("2026-11-01"), day("2026-11-30"), basis);
            assert_eq!(pl.operating_expenses, d("800"), "{basis:?}");
        }
    }

    #[test]
    fn depreciation_schedule_and_disposal() {
        let mut a = Asset {
            terms: Default::default(),
            capital_vat: Decimal::ZERO,
            id: Uuid::now_v7(),
            source: "manual",
            name: "Laptop".into(),
            acquired: day("2026-03-15"),
            cost: d("10000"),
            residual: d("1000"),
            useful_life_months: 36,
            paid_from: Some(acct::BANK.into()),
            disposed: None,
            proceeds: Decimal::ZERO,
            notes: None,
            reversal: None,
            corrects: None,
            capital_scheme: None,
            sale: None,
            dims: Dims::new(),
            ahead: Vec::new(),
        };
        let s = depreciation(&a);
        assert_eq!(s.len(), 36);
        assert_eq!(s[0], (day("2026-03-31"), d("250")));
        assert_eq!(s.iter().map(|x| x.1).sum::<Decimal>(), d("9000"));
        a.disposed = Some(day("2027-03-10"));
        a.proceeds = d("7500");
        let ps = asset_postings(&a, Basis::Accrual);
        all_balanced(&ps);
        assert_eq!(depreciation(&a).len(), 12, "Mar 2026 to Feb 2027");
        let ch = chart0();
        let pl = pl_of(&ps, &ch, day("2027-01-01"), day("2027-12-31"), Basis::Accrual);
        assert_eq!(pl.account(acct::OTHER_INCOME), d("500")); // NBV 7,000 sold for 7,500
        let bs = balance_sheet_of(&ps, &ch, day("2027-12-31"), day("2027-01-01"), Basis::Accrual);
        assert!(bs.assets.iter().all(|l| l.code != acct::FIXED_ASSETS && l.code != acct::ACCUMULATED_DEPRECIATION));
        // B115: sold on an invoice (which credited the 7,500 proceeds untagged) in a branch, then taken back by a
        // credit note: the branch has the 500 gain and its reversal, never the proceeds.
        let (branch, _, of) = branches();
        a.dims = one(branch);
        a.disposed = None;
        a.sale = Some(AssetSale {
            invoice_id: Uuid::now_v7(),
            date: "2027-03-10".into(),
            proceeds: d("7500"),
            credited: d("7500"),
            debited: Some(Decimal::ZERO),
            returned: Some("2027-04-05".into()),
            disposal: None,
        });
        let ps = asset_postings(&a, Basis::Accrual);
        all_balanced(&ps);
        let other_income = |value: Option<Uuid>, to: &str| -> Decimal {
            let sold: Vec<Posting> =
                ps.iter().filter(|p| p.source == "disposal" && p.date <= day(to)).cloned().collect();
            let lines = crate::dimensions::Filter { of: of.clone(), value }.apply(sold);
            lines
                .iter()
                .flat_map(|p| &p.lines)
                .filter(|l| l.account == acct::OTHER_INCOME)
                .map(|l| l.credit - l.debit)
                .sum()
        };
        assert_eq!(
            (other_income(Some(branch), "2027-03-31"), other_income(None, "2027-03-31")),
            (d("500"), d("-7500"))
        );
        assert_eq!((other_income(Some(branch), "2027-04-30"), other_income(None, "2027-04-30")), (d("0"), d("0")));
        let depreciation = ps.iter().filter(|p| p.source == "depreciation").flat_map(|p| &p.lines);
        assert!(depreciation.filter(|l| l.account == acct::DEPRECIATION).all(|l| l.dims == one(branch)));
    }

    #[test]
    fn lease_purchase_expenses_rent_only_on_the_cash_basis() {
        let e = expense("2026-03-31", "1000", "rent", |x| x.lease_id = Some(Uuid::now_v7()));
        let e = with_role_accounts(e, &[]);
        for (basis, code) in [(Basis::Accrual, "2630"), (Basis::Cash, expense_account("rent"))] {
            let entries = expense_postings(&e, basis);
            all_balanced(&entries);
            assert_eq!(net(&entries, "expense", code), d("1000"));
        }
    }

    #[test]
    fn capitalised_expense_is_an_asset_not_a_cost() {
        let e = expense("2026-06-01", "6000", "office", |x| {
            x.capitalize = true;
            x.useful_life_months = Some(24);
        });
        let mut ps = expense_postings(&e, Basis::Accrual);
        let reg = assets(&[], std::slice::from_ref(&e));
        ps.extend(reg.iter().flat_map(|a| asset_postings(a, Basis::Accrual)));
        all_balanced(&ps);
        let ch = chart0();
        let pl = pl_of(&ps, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual);
        assert_eq!(pl.account(acct::OFFICE), Decimal::ZERO);
        assert_eq!(pl.account(acct::DEPRECIATION), d("1750")); // 7 months x 250
        let tb = trial_balance(&ps, &ch, day("2026-12-31"), Basis::Accrual);
        assert_eq!(tb.total_debit, tb.total_credit);
    }

    #[test]
    fn cash_basis_counts_a_gratuity_payout_as_a_cost_when_paid() {
        let mut src = sources_of(vec![], vec![]);
        let line = |account: &str, debit: &str, credit: &str| JournalLine {
            account: account.into(),
            debit: d(debit),
            credit: d(credit),
            ..Default::default()
        };
        src.journals.push(Journal {
            id: Uuid::now_v7(),
            data: JournalData {
                date: "2026-09-30".into(),
                memo: "End-of-service gratuity".into(),
                lines: vec![line(acct::GRATUITY_PROVISION, "5000", "0"), line(acct::BANK, "0", "5000")],
                ..Default::default()
            },
            created_at: time::OffsetDateTime::now_utc(),
        });
        let ch = chart0();
        let cash = derive(&src, Basis::Cash);
        all_balanced(&cash);
        let pl = pl_of(&cash, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Cash);
        assert_eq!(pl.account(acct::GRATUITY), d("5000"));
        let acc = derive(&src, Basis::Accrual);
        assert_eq!(
            pl_of(&acc, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual).account(acct::GRATUITY),
            Decimal::ZERO,
            "accrual uses the provision"
        );
        // Moving the provision to salaries payable pays nothing: no cost on the cash basis.
        src.journals.push(Journal {
            id: Uuid::now_v7(),
            data: JournalData {
                date: "2026-10-31".into(),
                memo: "Gratuity due to the leaver".into(),
                lines: vec![line(acct::GRATUITY_PROVISION, "1000", "0"), line(acct::SALARIES_PAYABLE, "0", "1000")],
                ..Default::default()
            },
            created_at: time::OffsetDateTime::now_utc(),
        });
        let cash = derive(&src, Basis::Cash);
        assert_eq!(
            pl_of(&cash, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Cash).account(acct::GRATUITY),
            d("5000")
        );
        // Paying salaries payable (with AED 3,000 of ordinary pay) is when that gratuity costs, on the cash basis.
        src.journals.push(Journal {
            id: Uuid::now_v7(),
            data: JournalData {
                date: "2026-11-05".into(),
                memo: "Final settlement paid".into(),
                lines: vec![line(acct::SALARIES_PAYABLE, "4000", "0"), line(acct::BANK, "0", "4000")],
                ..Default::default()
            },
            created_at: time::OffsetDateTime::now_utc(),
        });
        let cash = derive(&src, Basis::Cash);
        all_balanced(&cash);
        let gratuity =
            |from: &str, to: &str| pl_of(&cash, &ch, day(from), day(to), Basis::Cash).account(acct::GRATUITY);
        assert_eq!(gratuity("2026-10-01", "2026-10-31"), Decimal::ZERO, "not when moved");
        assert_eq!(gratuity("2026-11-01", "2026-11-30"), d("1000"), "when paid");
        let tb = trial_balance(&cash, &ch, day("2026-11-30"), Basis::Cash);
        let row = |code: &str| tb.rows.iter().find(|r| r.code == code).map(|r| r.debit - r.credit).unwrap_or_default();
        assert_eq!(row(acct::GRATUITY_PROVISION), Decimal::ZERO, "no provision left on the cash basis");
        let acc = derive(&src, Basis::Accrual);
        assert_eq!(
            pl_of(&acc, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual).account(acct::GRATUITY),
            Decimal::ZERO,
            "accrual still uses the provision"
        );
    }

    #[test]
    fn cash_basis_gratuity_cost_is_only_the_money_that_left() {
        let mut src = sources_of(vec![], vec![]);
        let mut post = |date: &str, lines: &[(&str, &str, &str)]| {
            let lines = lines.iter().map(|(a, dr, cr)| JournalLine {
                account: (*a).into(),
                debit: d(dr),
                credit: d(cr),
                ..Default::default()
            });
            src.journals.push(Journal {
                id: Uuid::now_v7(),
                data: JournalData {
                    date: date.into(),
                    memo: "Gratuity".into(),
                    lines: lines.collect(),
                    ..Default::default()
                },
                created_at: time::OffsetDateTime::now_utc(),
            });
        };
        use acct::{ACCRUED_EXPENSES as ACCRUED, BANK, GRATUITY_PROVISION as PROVISION, SALARIES_PAYABLE as PAYABLE};
        // AED 1,000 moved to salaries payable; clearing it, 100 leaves the bank and 900 goes to accrued expenses.
        post("2026-10-31", &[(PROVISION, "1000", "0"), (PAYABLE, "0", "1000")]);
        post("2026-11-05", &[(PAYABLE, "1000", "0"), (BANK, "0", "100"), (ACCRUED, "0", "900")]);
        // Straight from the provision: 100 paid, 200 left owed in salaries payable.
        post("2026-11-06", &[(PROVISION, "300", "0"), (BANK, "0", "100"), (PAYABLE, "0", "200")]);
        // The 900 paid in December and the payment reversed; a direct payout reversed the same day.
        post("2026-12-10", &[(ACCRUED, "900", "0"), (BANK, "0", "900")]);
        post("2026-12-20", &[(BANK, "900", "0"), (ACCRUED, "0", "900")]);
        post("2026-12-11", &[(BANK, "500", "0"), (PROVISION, "0", "500")]);
        post("2026-12-11", &[(PROVISION, "500", "0"), (BANK, "0", "500")]);
        // The reversed 900 is owed again: paid in January, it costs then.
        post("2027-01-15", &[(ACCRUED, "900", "0"), (BANK, "0", "900")]);
        let cash = derive(&src, Basis::Cash);
        all_balanced(&cash);
        let gratuity = |from, to| pl_of(&cash, &chart0(), day(from), day(to), Basis::Cash).account(acct::GRATUITY);
        assert_eq!(gratuity("2026-11-01", "2026-11-30"), d("200"), "only the cash paid");
        assert_eq!(gratuity("2026-12-10", "2026-12-10"), d("900"));
        assert_eq!(gratuity("2026-12-01", "2026-12-31"), Decimal::ZERO, "the money came back");
        assert_eq!(gratuity("2027-01-01", "2027-01-31"), d("900"));
        let tb = trial_balance(&cash, &chart0(), day("2026-12-31"), Basis::Cash);
        let row = |code: &str| tb.rows.iter().find(|r| r.code == code).map(|r| r.debit - r.credit).unwrap_or_default();
        assert_eq!([row(PROVISION), row(PAYABLE), row(ACCRUED)], [d("1100"), d("-200"), d("-900")], "owed, unpaid");
    }

    #[test]
    fn cash_basis_expenses_capital_purchases_when_paid() {
        let e = expense("2026-06-01", "6000", "office", |x| {
            x.capitalize = true;
            x.useful_life_months = Some(24);
            x.paid_at = Some("2026-07-15".into());
        });
        let src = sources_of(vec![], vec![e]);
        let ch = chart0();
        let cash = derive(&src, Basis::Cash);
        all_balanced(&cash);
        let pl = pl_of(&cash, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Cash);
        assert_eq!(pl.account(acct::OFFICE), d("6000"), "whole cost when paid");
        assert_eq!(pl.account(acct::DEPRECIATION), Decimal::ZERO);
        assert!(cash.iter().all(|p| p.date == day("2026-07-15")), "dated on payment");
    }

    #[test]
    fn paid_later_goes_through_payables_and_cash_basis_follows_payment() {
        let e = expense("2026-12-28", "1000", "utilities", |x| x.paid_at = Some("2027-01-05".into()));
        let src = sources_of(vec![], vec![e]);
        let ch = chart0();
        let acc = derive(&src, Basis::Accrual);
        all_balanced(&acc);
        assert_eq!(
            pl_of(&acc, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual).account(acct::UTILITIES),
            d("1000")
        );
        let bs = balance_sheet_of(&acc, &ch, day("2026-12-31"), day("2026-01-01"), Basis::Accrual);
        assert_eq!(bs.liabilities.iter().find(|l| l.code == acct::PAYABLES).unwrap().amount, d("1050"));
        let cash = derive(&src, Basis::Cash);
        assert_eq!(
            pl_of(&cash, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Cash).account(acct::UTILITIES),
            Decimal::ZERO
        );
        assert_eq!(
            pl_of(&cash, &ch, day("2027-01-01"), day("2027-12-31"), Basis::Cash).account(acct::UTILITIES),
            d("1000")
        );
    }

    #[test]
    fn tax_summary_and_income_on_both_bases() {
        let client = expense("2026-05-01", "1000", "entertainment", |x| x.recoverable_percent = Decimal::ZERO);
        let staff = expense("2026-05-02", "400", "entertainment", |x| {
            x.recoverable_percent = Decimal::ZERO;
            x.deductibility = Some("staff_entertainment".into());
        });
        let car = expense("2026-05-03", "2000", "vehicles", |x| {
            x.recoverable_percent = Decimal::ZERO;
            x.private_percent = d("25");
            x.connected_person = true;
        });
        // Invoiced in 2026, paid in 2027: accrual income 2026, cash income 2027.
        let inv = invoice("invoice", "2026-11-01", "5000", None, &[("2027-01-10", "5250")]);
        let src = sources_of(vec![inv], vec![client, staff, car]);
        let ch = chart0();
        let pl = profit_and_loss_of(&src, &ch, day("2026-01-01"), day("2026-12-31"), Basis::Accrual, None);
        assert_eq!(
            pl.tax.by_deductibility["client_entertainment"],
            d("1050"),
            "VAT on entertainment is blocked, so a cost"
        );
        assert_eq!(pl.tax.by_deductibility["staff_entertainment"], d("420"));
        assert_eq!(pl.tax.private_use, d("525.00")); // 25% of 2,100 (vehicle VAT is blocked)
        assert_eq!(pl.tax.connected_persons, d("2100"));
        assert_eq!((pl.income_accrual_basis, pl.income_cash_basis), (d("5000"), Decimal::ZERO));
    }

    /// B001: each line of a bill keeps its own Corporate Tax tag (a client dinner on a hotel bill).
    #[test]
    fn line_tags_follow_their_accounts() {
        let hotel = expense("2026-05-01", "0", "travel", |x| {
            x.lines = vec![
                crate::expenses::PurchaseLine {
                    description: "Rooms".into(),
                    category: "travel".into(),
                    net_amount: d("1000"),
                    vat_amount: d("50"),
                    ..Default::default()
                },
                crate::expenses::PurchaseLine {
                    description: "Client dinner".into(),
                    category: "entertainment".into(),
                    net_amount: d("400"),
                    vat_amount: d("20"),
                    recoverable_percent: Decimal::ZERO,
                    ..Default::default()
                },
            ];
            x.normalize();
        });
        let src = sources_of(vec![], vec![hotel]);
        let pl = profit_and_loss_of(&src, &chart0(), day("2026-01-01"), day("2026-12-31"), Basis::Accrual, None);
        assert_eq!(
            (pl.tax.by_deductibility["normal"], pl.tax.by_deductibility["client_entertainment"]),
            (d("1000"), d("420")),
            "the dinner (its VAT blocked) is client entertainment, the rooms are not"
        );
    }

    #[test]
    fn private_share_and_category_add_back_never_exceed_the_cost() {
        // AED 1,000 (no VAT), half private: the private half is added back once, the business half by its rule.
        for (tag, added_back) in [("fine_penalty", "1000"), ("client_entertainment", "750")] {
            let e = expense("2026-05-01", "1000", "other", |x| {
                x.vat_amount = Decimal::ZERO;
                x.private_percent = d("50");
                x.deductibility = Some(tag.into());
            });
            let pl = profit_and_loss_of(
                &sources_of(vec![], vec![e]),
                &chart0(),
                day("2026-01-01"),
                day("2026-12-31"),
                Basis::Accrual,
                None,
            );
            assert_eq!((pl.tax.by_deductibility[tag], pl.tax.private_use), (d("500"), d("500")), "{tag}");
            assert_eq!(crate::corporate_tax::add_backs(&pl.tax, &BTreeMap::new()).total(), d(added_back), "{tag}");
        }
    }

    /// AED 100,000 worth 40,000 on the market: 60,000 first, then half of what is left as private use or client
    /// entertainment. The same when the 60,000 is the user's own figure.
    #[test]
    fn the_excess_over_market_value_goes_before_private_use_and_tags() {
        // Taxed whole by an earlier return, the 60,000 is not added again and only the 40,000 left has a private half.
        let taxed = expense("2026-05-01", "100000", "other", |x| {
            (x.vat_amount, x.private_percent) = (Decimal::ZERO, d("50"));
        });
        let gaps = Gaps {
            cost: HashMap::from([(taxed.id, Gap { up: d("0.6"), ..Default::default() })]),
            ..Default::default()
        };
        let src = sources_of(vec![], vec![taxed]);
        let (from, to) = (day("2026-01-01"), day("2026-12-31"));
        let pl = profit_and_loss_with(&src, &chart0(), from, to, Basis::Accrual, None, &gaps.taxed());
        assert_eq!(crate::corporate_tax::add_backs(&pl.tax, &BTreeMap::new()).total(), d("20000.00"));
        for (tag, private, total) in [
            ("client_entertainment", "0", "80000.00"),
            ("normal", "50", "80000.00"),
            ("normal", "0", "60000.00"),
            ("client_entertainment", "50", "90000.00"),
        ] {
            let e = expense("2026-05-01", "100000", "other", |x| {
                x.vat_amount = Decimal::ZERO;
                x.private_percent = d(private);
                x.deductibility = Some(tag.into());
            });
            let share = Gap { up: d("0.6"), ..Default::default() };
            let recorded = Gaps { cost: HashMap::from([(e.id, share)]), ..Default::default() };
            let typed = Gaps { typed_excess: d("60000"), connected: [e.id].into(), ..Default::default() };
            let src = sources_of(vec![], vec![e]);
            let added = |gaps: &Gaps, adj: &str| {
                let (from, to) = (day("2026-01-01"), day("2026-12-31"));
                let pl = profit_and_loss_with(&src, &chart0(), from, to, Basis::Accrual, None, gaps);
                crate::corporate_tax::add_backs(&pl.tax, &BTreeMap::from([("connected_excess".into(), d(adj))])).total()
            };
            assert_eq!((added(&recorded, "0"), added(&typed, "60000")), (d(total), d(total)), "{tag} {private}%");
            let pl = profit_and_loss_with(&src, &chart0(), from, to, Basis::Accrual, None, &typed);
            assert_eq!(pl.tax.connected_added, (tag, private) != ("normal", "0"), "{tag} {private}%");
        }
    }

    /// An asset bought for AED 1,000,000, depreciated over ten years (8,333.33 a month), with a market value of
    /// `share` less or more, what happened to it, and what the return adds and takes off in a period.
    fn asset_market(share: Gap, data: AssetData) -> impl Fn(&str, &str, Basis) -> (Decimal, Decimal, Decimal) {
        asset_bought(share, false, data)
    }

    /// The same, `limited`: from a Connected Person who is no Related Party.
    fn asset_bought(
        share: Gap,
        limited: bool,
        data: AssetData,
    ) -> impl Fn(&str, &str, Basis) -> (Decimal, Decimal, Decimal) {
        let e = expense("2026-01-01", "1000000", "other", |x| {
            x.vat_amount = Decimal::ZERO;
            x.capitalize = true;
            x.useful_life_months = Some(120);
        });
        let limited = limited.then_some(e.id).into_iter().collect();
        let gaps = Gaps { cost: HashMap::from([(e.id, share)]), limited, ..Default::default() };
        let asset = StoredAsset {
            id: Uuid::now_v7(),
            expense_id: Some(e.id),
            data,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let src = Sources { assets: vec![asset], ..sources_of(vec![], vec![e]) };
        move |from, to, basis| {
            let t = profit_and_loss_with(&src, &chart0(), day(from), day(to), basis, None, &gaps).tax;
            (
                round2(t.market.up),
                round2(t.market.down),
                round2(t.by_deductibility.get("normal").copied().unwrap_or_default()),
            )
        }
    }

    /// Worth 600,000 (MD 134/2023 Art. 3(1)(a) and 3(3); guide CTGACS1, example 9): no depreciation is deducted while
    /// the book value is above 600,000, that is for 48 months of 8,333.33 and 0.16 of the 49th; after that all of it is.
    #[test]
    fn an_asset_above_market_value_deducts_nothing_until_it_is_down_to_it() {
        let above = Gap { up: d("0.4"), ..Default::default() };
        let of = asset_market(above, AssetData::default());
        let (zero, year) = (d("0.00"), d("99999.96"));
        assert_eq!(of("2026-01-01", "2026-01-31", Basis::Accrual), (d("8333.33"), zero, zero));
        assert_eq!(of("2026-01-01", "2026-12-31", Basis::Accrual), (year, zero, zero));
        assert_eq!(of("2030-01-01", "2030-01-31", Basis::Accrual), (d("0.16"), zero, d("8333.17")));
        assert_eq!(of("2031-01-01", "2031-12-31", Basis::Accrual), (zero, zero, year));
        assert_eq!(of("2026-01-01", "2035-12-31", Basis::Accrual), (d("400000.00"), zero, d("600000.00")));
        // Bought in cash books it is all a cost when paid.
        assert_eq!(of("2026-01-01", "2026-12-31", Basis::Cash), (d("400000.00"), zero, d("600000.00")));
    }

    /// The same asset sold on 30 June for 900,000: 49,999.98 of depreciation and 350,000.02 of the 950,000.02 written
    /// out, so the gain is 900,000 - 600,000; of the loss in the books nothing is left for the tag. Half of it retired
    /// that day takes half of what is left, 175,000.01, with it. A write-down of 250,000.02 to 700,000 is no deduction, and
    /// 100,000 of it taken back a month later no income.
    #[test]
    fn the_excess_in_an_asset_goes_with_what_leaves_the_books() {
        let above = || Gap { up: d("0.4"), ..Default::default() };
        let zero = d("0.00");
        let sold = AssetData { disposed: Some("2026-06-30".into()), proceeds: Some(d("900000")), ..Default::default() };
        let of = asset_market(above(), sold);
        assert_eq!(of("2026-06-01", "2026-06-30", Basis::Accrual), (d("358333.35"), zero, zero));
        assert_eq!(of("2026-01-01", "2026-12-31", Basis::Accrual), (d("400000.00"), zero, zero));
        let change = |date: &str, amount: &str| assets::Change { date: date.into(), amount: d(amount) };
        let half = assets::Terms { partial_disposals: vec![change("2026-06-30", "500000")], ..Default::default() };
        let of = asset_market(above(), AssetData { terms: half, ..Default::default() });
        assert_eq!(of("2026-06-01", "2026-06-30", Basis::Accrual).0, d("183333.34"));
        assert_eq!(of("2026-01-01", "2035-12-31", Basis::Accrual), (d("400000.00"), zero, d("600000.00")));
        let moved = vec![change("2026-06-30", "250000.02"), change("2026-07-31", "-100000")];
        let of = asset_market(
            above(),
            AssetData { terms: assets::Terms { impairments: moved, ..Default::default() }, ..Default::default() },
        );
        assert_eq!(of("2026-01-01", "2026-06-30", Basis::Accrual), (d("300000.00"), zero, zero));
        assert_eq!(of("2026-01-01", "2035-12-31", Basis::Accrual), (d("400000.00"), zero, d("600000.00")));
    }

    /// Bought for 1,000,000 and worth 1,250,000 (Art. 3(1)(b); example 10): its depreciation stays what the books say,
    /// and a sale is measured from the 250,000 more.
    #[test]
    fn an_asset_below_market_value_counts_the_difference_when_it_is_sold() {
        let below = Gap { down: d("0.25"), ..Default::default() };
        let sold =
            AssetData { disposed: Some("2026-06-30".into()), proceeds: Some(d("1300000")), ..Default::default() };
        let of = asset_market(below, sold);
        let zero = d("0.00");
        assert_eq!(of("2026-01-01", "2026-05-31", Basis::Accrual), (zero, zero, d("41666.65")));
        assert_eq!(of("2026-06-01", "2026-06-30", Basis::Accrual), (zero, d("250000.00"), d("8333.33")));
        // Fully depreciated in ten years and sold in the eleventh, nothing is left to write out: the 250,000 still counts,
        // comes back when a credit note takes the sale back, and counts again with the next sale.
        let below = || Gap { down: d("0.25"), ..Default::default() };
        let sale = AssetSale {
            invoice_id: Uuid::now_v7(),
            date: "2036-06-30".into(),
            proceeds: d("400000"),
            credited: d("400000"),
            debited: None,
            returned: Some("2036-07-31".into()),
            disposal: None,
        };
        let sold = AssetData {
            disposed: Some("2036-08-31".into()),
            proceeds: Some(d("400000")),
            sale: Some(sale),
            ..Default::default()
        };
        let of = asset_market(below(), sold);
        assert_eq!(of("2026-01-01", "2036-05-31", Basis::Accrual), (zero, zero, d("1000000.00")));
        assert_eq!(of("2036-06-01", "2036-06-30", Basis::Accrual).1, d("250000.00"));
        assert_eq!(of("2036-07-01", "2036-07-31", Basis::Accrual).1, d("-250000.00"));
        assert_eq!(of("2036-08-01", "2036-08-31", Basis::Accrual).1, d("250000.00"));
        // Cash books took it off with the payment, once.
        let of = asset_market(below(), AssetData { disposed: Some("2036-08-31".into()), ..Default::default() });
        assert_eq!(of("2036-01-01", "2036-12-31", Basis::Cash).1, zero);
    }

    /// Worth 600,000 and bought from a director who is no Related Party: Art. 36(1) allows 60% of every deduction from the
    /// first month on, 59,999.98 of a year's 99,999.96. Sold on 30 June for 900,000, 950,000.02 is written out: with June's
    /// depreciation 958,333.35 x 40% = 383,333.34 is added back, so the gain is 900,000 - 570,000.01.
    #[test]
    fn a_connected_persons_asset_loses_the_same_share_of_each_deduction() {
        let above = || Gap { up: d("0.4"), ..Default::default() };
        let of = asset_bought(above(), true, AssetData::default());
        let (zero, year) = (d("0.00"), (d("39999.98"), d("0.00"), d("59999.98")));
        assert_eq!(of("2026-01-01", "2026-12-31", Basis::Accrual), year);
        assert_eq!(of("2034-01-01", "2034-12-31", Basis::Accrual), year);
        assert_eq!(of("2026-01-01", "2035-12-31", Basis::Accrual), (d("400000.00"), zero, d("600000.00")));
        let sold = AssetData { disposed: Some("2026-06-30".into()), proceeds: Some(d("900000")), ..Default::default() };
        let of = asset_bought(above(), true, sold);
        assert_eq!(of("2026-06-01", "2026-06-30", Basis::Accrual), (d("383333.34"), zero, d("5000.00")));
        assert_eq!(of("2026-01-01", "2026-12-31", Basis::Accrual).0, d("400000.00"));
    }

    /// MD 126/2023 Art. 9(1)(b): EBITDA adds back the depreciation taxable income deducts. Of a year's 99,999.96: nothing
    /// of a Related Party's asset still above its market value, 60% of a Connected Person's, half with private use (each
    /// month's 4,166.665 rounds up) or as client entertainment, nothing of a fine; all when nothing is added back.
    #[test]
    fn ebitda_counts_the_depreciation_that_is_deducted() {
        let above = || Gap { up: d("0.4"), ..Default::default() };
        for (share, limited, private, tag, deducted) in [
            (above(), false, "0", "normal", "0.00"),
            (above(), true, "0", "normal", "59999.98"),
            (above(), true, "0", "client_entertainment", "29999.99"),
            (Gap { taxed: d("0.4"), ..Default::default() }, false, "0", "normal", "99999.96"),
            (Gap::default(), false, "50", "normal", "49999.92"),
            (Gap::default(), false, "0", "client_entertainment", "49999.98"),
            (Gap::default(), false, "0", "fine_penalty", "0.00"),
            (Gap::default(), false, "0", "normal", "99999.96"),
        ] {
            let e = expense("2026-01-01", "1000000", "other", |x| {
                (x.vat_amount, x.capitalize, x.useful_life_months) = (Decimal::ZERO, true, Some(120));
                (x.private_percent, x.deductibility) = (d(private), Some(tag.into()));
            });
            let gaps = Gaps {
                cost: HashMap::from([(e.id, share)]),
                limited: limited.then_some(e.id).into_iter().collect(),
                ..Default::default()
            };
            let src = sources_of(vec![], vec![e]);
            let (from, to) = (day("2026-01-01"), day("2026-12-31"));
            let pl = profit_and_loss_with(&src, &chart0(), from, to, Basis::Accrual, None, &gaps);
            let booked = pl.lines.iter().find(|l| l.code == acct::DEPRECIATION).unwrap().amount;
            assert_eq!(booked, d("99999.96"));
            let got = crate::corporate_tax::deducted_depreciation(booked, &pl.tax);
            assert_eq!(got, d(deducted), "{share:?} {private}% {tag}");
        }
    }

    /// A lease's payments are booked to its liability: the excess of a payment counts with it.
    #[test]
    fn the_excess_in_a_lease_payment_counts_with_the_payment() {
        let mut e = expense("2026-03-31", "1000", "rent", |x| {
            x.vat_amount = Decimal::ZERO;
            x.lease_id = Some(Uuid::now_v7());
        });
        e.data.account = Some("2630".into());
        let share = Gap { up: d("0.4"), ..Default::default() };
        let gaps = Gaps { cost: HashMap::from([(e.id, share)]), ..Default::default() };
        let src = sources_of(vec![], vec![e]);
        for basis in [Basis::Accrual, Basis::Cash] {
            let (from, to) = (day("2026-01-01"), day("2026-12-31"));
            let pl = profit_and_loss_with(&src, &chart0(), from, to, basis, None, &gaps);
            assert_eq!(round2(pl.tax.market.up), d("400.00"), "{basis:?}");
        }
    }

    /// USD 100,000 of client entertainment billed at 4.00 and worth AED 300,000: 100,000 above market value whatever the rate
    /// it is paid at. The 20,000 a payment at 4.20 or 3.80 makes more or less is an exchange difference, half of it with the
    /// tag: 100,000 + (300,000 +/- 20,000) / 2.
    #[test]
    fn a_payment_at_another_rate_does_not_change_the_excess() {
        for (rate, added) in [("3.80", "240000.00"), ("4.00", "250000.00"), ("4.20", "260000.00")] {
            let e = expense("2026-05-01", "100000", "other", |x| {
                (x.vat_amount, x.currency, x.exchange_rate) = (Decimal::ZERO, "USD".into(), Some(d("4")));
                x.deductibility = Some("client_entertainment".into());
                x.due_date = Some("2026-06-30".into());
                let payment = json!({ "id": Uuid::now_v7(), "date": "2026-06-30", "amount": "100000", "method": "30", "rate": rate });
                x.payments = Some(vec![serde_json::from_value(payment).unwrap()]);
            });
            let gaps = Gaps {
                cost: HashMap::from([(e.id, Gap { up: d("0.25"), ..Default::default() })]),
                ..Default::default()
            };
            let src = sources_of(vec![], vec![e]);
            for basis in [Basis::Accrual, Basis::Cash] {
                let (from, to) = (day("2026-01-01"), day("2026-12-31"));
                let pl = profit_and_loss_with(&src, &chart0(), from, to, basis, None, &gaps);
                assert_eq!(round2(pl.tax.market.up), d("100000.00"), "{rate} {basis:?}");
                let total = crate::corporate_tax::add_backs(&pl.tax, &BTreeMap::new()).total();
                assert_eq!(total, d(added), "{rate} {basis:?}");
            }
        }
    }

    /// AED 12,000 billed on 15 December for the next year, worth 15,000: the 3,000 is earned with the year's months, and
    /// on the cash basis with the money (12,600 with VAT on 20 December).
    #[test]
    fn income_below_market_value_counts_as_it_is_earned() {
        let inv =
            invoice("invoice", "2026-12-15", "12000", Some(("2027-01-01", "2027-12-31")), &[("2026-12-20", "12600")]);
        let share = Gap { up: d("0.25"), down: Decimal::ZERO, revenue: d("0.25"), taxed: Decimal::ZERO };
        let gaps = Gaps { income: HashMap::from([(inv.id, share)]), ..Default::default() };
        let src = sources_of(vec![inv], vec![]);
        let of = |year: &str, basis| {
            let (from, to) = (day(&format!("{year}-01-01")), day(&format!("{year}-12-31")));
            let m = profit_and_loss_with(&src, &chart0(), from, to, basis, None, &gaps).tax.market;
            (round2(m.up), round2(m.revenue))
        };
        let (none, all) = ((d("0.00"), d("0.00")), (d("3000.00"), d("3000.00")));
        assert_eq!([of("2026", Basis::Accrual), of("2027", Basis::Accrual)], [none, all]);
        assert_eq!([of("2026", Basis::Cash), of("2027", Basis::Cash)], [all, none]);
    }

    /// Corporate Tax set against 2600 on a cost account by a journal is added back, and a refund of it not taxed; bank
    /// charges paid with the tax are a cost, and balances brought over from another app are no tax of the period.
    #[test]
    fn corporate_tax_on_a_cost_account_is_not_deducted() {
        let books = Books { src: sources_of(vec![], vec![]), chart: chart0() };
        let post = |lines: Vec<PostLine>| Posting {
            date: day("2026-05-01"),
            source: "journal",
            source_id: Some(Uuid::now_v7()),
            reference: String::new(),
            memo: String::new(),
            lines,
        };
        let (debit, credit) = (PostLine::debit, PostLine::credit);
        let of = |lines: Vec<PostLine>| {
            let t = books.tax_summary(&[post(lines)], day("2026-01-01"), day("2026-12-31"), |_| true);
            t.by_deductibility.get("corporate_tax").copied().unwrap_or_default()
        };
        let (fees, bank, owed) = (acct::PROFESSIONAL_FEES, acct::BANK, acct::CORPORATE_TAX_PAYABLE);
        assert_eq!(of(vec![debit(fees, d("18000")), credit(owed, d("18000"))]), d("18000"));
        assert_eq!(of(vec![debit(owed, d("9000")), credit(fees, d("9000"))]), d("-9000"));
        let paid = vec![debit(owed, d("18000")), debit(acct::BANK_CHARGES, d("50")), credit(bank, d("18050"))];
        assert_eq!(of(paid), Decimal::ZERO);
        let opening =
            vec![debit(fees, d("50000")), credit(owed, d("18000")), credit(acct::RETAINED_EARNINGS, d("32000"))];
        assert_eq!(of(opening), Decimal::ZERO);
        // Fees paid beside the year's tax on 8000 stay a cost; of 18,000 owed with 10,000 on 8000, 8,000 sits on the fees.
        let tax = acct::CORPORATE_TAX;
        let beside =
            vec![debit(tax, d("18000")), credit(owed, d("18000")), debit(fees, d("1000")), credit(bank, d("1000"))];
        assert_eq!(of(beside), Decimal::ZERO);
        let shared = vec![debit(tax, d("10000")), debit(fees, d("8000")), credit(owed, d("18000"))];
        assert_eq!(of(shared), d("8000"));
        let refund =
            vec![debit(owed, d("9000")), credit(tax, d("9000")), debit(bank, d("500")), credit(fees, d("500"))];
        assert_eq!(of(refund), Decimal::ZERO);
    }

    /// A normal cost of AED 1,000 and a regulatory fine of AED 2,000 on one account (7900): the fine stays a fine (CT
    /// Law Art. 33(2)) on both bases, paid in thirds on the cash basis (the shares add up to each line's cost) and taken
    /// back by a credit note.
    #[test]
    fn lines_sharing_an_account_keep_their_own_tags() {
        let line = |net: &str, tag: &str| crate::expenses::PurchaseLine {
            description: tag.into(),
            category: "other".into(),
            account: Some("7900".into()),
            net_amount: d(net),
            deductibility: Some(tag.into()),
            ..Default::default()
        };
        let bill = |date: &str, credit_note: bool, payments: Vec<crate::expenses::BillPayment>| {
            expense(date, "0", "other", |x| {
                x.lines = vec![line("1000", "normal"), line("2000", "fine_penalty")];
                x.credit_note = credit_note;
                x.due_date = (!credit_note).then(|| "2026-12-31".into());
                x.payments = Some(payments);
                x.normalize();
            })
        };
        let thirds = vec![payment("2026-06-10", "1000"), payment("2026-09-10", "1000"), payment("2027-01-10", "1000")];
        let src = sources_of(vec![], vec![bill("2026-05-01", false, thirds), bill("2027-02-01", true, vec![])]);
        let tags = |basis, year: &str| {
            let t = profit_and_loss_of(
                &src,
                &chart0(),
                day(&format!("{year}-01-01")),
                day(&format!("{year}-12-31")),
                basis,
                None,
            )
            .tax
            .by_deductibility;
            (t.get("normal").copied().unwrap_or_default(), t.get("fine_penalty").copied().unwrap_or_default())
        };
        assert_eq!(tags(Basis::Accrual, "2026"), (d("1000"), d("2000")));
        assert_eq!(tags(Basis::Accrual, "2027"), (d("-1000"), d("-2000")), "the credit note");
        assert_eq!(tags(Basis::Cash, "2026"), (d("666.67"), d("1333.33")), "two thirds paid");
        assert_eq!(tags(Basis::Cash, "2027"), (d("-666.67"), d("-1333.33")), "the last third, less the credit note");
        // The return's accounting schedule reads the same tags (B117).
        let books = Books { src, chart: chart0() };
        let m = books.emaratax_pnl(
            &books.postings(Basis::Accrual),
            (day("2026-01-01"), day("2026-12-31")),
            |_| false,
            |_, _| false,
        );
        assert_eq!((m["other_expenses"], m["fines"]), (d("1000"), d("2000")), "{m:?}");
    }

    /// A Tax Group takes out only what its intercompany documents add back: a member's own FTA penalty booked by a
    /// journal stays added back (CT Law Art. 33(2)).
    #[test]
    fn intercompany_add_backs_leave_a_members_own_penalties() {
        let books = Books { src: sources_of(vec![], vec![]), chart: chart0() };
        let penalty = Posting {
            date: day("2026-05-01"),
            source: "journal",
            source_id: Some(Uuid::now_v7()),
            reference: String::new(),
            memo: "FTA penalty".into(),
            lines: vec![PostLine::debit(acct::TAX_PENALTIES, d("10000")), PostLine::credit(acct::BANK, d("10000"))],
        };
        let (from, to) = (day("2026-01-01"), day("2026-12-31"));
        // One paid from a bank line categorised to 7370 is a fine too.
        let paid = Posting { source: "bank", source_id: Some(Uuid::now_v7()), ..penalty.clone() };
        let posted = [penalty, paid];
        assert_eq!(books.tax_summary(&posted, from, to, |_| true).by_deductibility["fine_penalty"], d("20000"));
        assert!(books.tax_summary(&posted, from, to, |_| false).by_deductibility.is_empty());
        // The return's accounting schedule shows both as fines, the bank line's too (B117).
        let m = books.emaratax_pnl(&posted, (from, to), |_| false, |_, _| false);
        assert_eq!(m["fines"], d("20000"), "{m:?}");
    }

    /// A client dinner of 10,000 paid from a bank line and one of 4,000 by a journal, both on 6500, are entertainment as
    /// one bought is (CT Law Art. 32), and so is a purchase of another category put on that account; one tagged keeps its
    /// tag.
    #[test]
    fn entertainment_goes_by_its_account_without_a_tag() {
        let bought = |tag: Option<&str>| {
            expense("2026-05-01", "1000", "other", |x| {
                x.account = Some(acct::ENTERTAINMENT.into());
                x.recoverable_percent = Decimal::ZERO;
                x.deductibility = tag.map(str::to_owned);
            })
        };
        let src = sources_of(vec![], vec![bought(None), bought(Some("staff_entertainment"))]);
        let books = Books { src, chart: chart0() };
        let mut posted = books.postings(Basis::Accrual);
        for (source, amount) in [("bank", "10000"), ("journal", "4000")] {
            posted.push(Posting {
                date: day("2026-05-01"),
                source,
                source_id: Some(Uuid::now_v7()),
                reference: String::new(),
                memo: "Dinner".into(),
                lines: vec![PostLine::debit(acct::ENTERTAINMENT, d(amount)), PostLine::credit(acct::BANK, d(amount))],
            });
        }
        let year = (day("2026-01-01"), day("2026-12-31"));
        let tags = books.tax_summary(&posted, year.0, year.1, |_| true).by_deductibility;
        assert_eq!((tags["client_entertainment"], tags["staff_entertainment"]), (d("15050"), d("1050")), "{tags:?}");
        let m = books.emaratax_pnl(&posted, year, |_| false, |_, _| false);
        assert_eq!((m["client_entertainment"], m["other_expenses"]), (d("15050"), d("1050")), "{m:?}");
    }

    /// Income and costs to retained earnings, by one journal, are a closing entry; not one reversed that day, one with a
    /// balance (an opening) or one of the owner's drawings.
    #[test]
    fn closing_entries_are_the_journals_of_the_result_alone() {
        let journal = |date: &str, reverses: Option<Uuid>, lines: &[(&str, &str, &str)]| Journal {
            id: Uuid::now_v7(),
            data: JournalData {
                date: date.into(),
                memo: "Year end".into(),
                lines: (lines.iter())
                    .map(|(account, debit, credit)| JournalLine {
                        account: (*account).into(),
                        debit: d(debit),
                        credit: d(credit),
                        ..Default::default()
                    })
                    .collect(),
                reverses,
                ..Default::default()
            },
            created_at: time::OffsetDateTime::now_utc(),
        };
        let closing = [("4000", "900", "0"), ("5000", "0", "300"), ("3100", "0", "600")];
        let undone = [("4000", "0", "900"), ("5000", "300", "0"), ("3100", "600", "0")];
        let opening = [("1010", "700", "0"), ("6100", "200", "0"), ("4000", "0", "800"), ("3100", "0", "100")];
        let first = journal("2025-12-31", None, &closing);
        let (kept, taken) = (first.id, journal("2026-12-31", None, &closing));
        let (same_day, private) = (
            journal("2026-12-31", Some(taken.id), &undone),
            journal("2026-06-30", None, &[("3200", "50", "0"), ("6400", "0", "50")]),
        );
        let mut src = sources_of(vec![], vec![]);
        src.journals.extend([first, taken, same_day, private, journal("2026-01-01", None, &opening)]);
        let books = Books { src, chart: chart0() };
        assert_eq!(books.closing_entries(day("2026-12-31")), [kept]);
        assert!(books.closing_entries(day("2025-12-30")).is_empty(), "after the period");
    }

    #[test]
    fn asset_sale_counts_once_in_revenue_for_the_cash_basis_limit() {
        use crate::corporate_tax as ct;
        // Sales received in the year plus AED 60,000 from selling a van bought for 50,000 (a gain on accrual).
        let revenue = |sales: &str| {
            let gross = (d(sales) * d("1.05")).to_string();
            let inv = invoice("invoice", "2026-03-01", sales, None, &[("2026-03-10", gross.as_str())]);
            let van = StoredAsset {
                id: Uuid::now_v7(),
                expense_id: None,
                updated_at: time::OffsetDateTime::UNIX_EPOCH,
                data: AssetData {
                    name: "Van".into(),
                    acquired: "2026-01-10".into(),
                    cost: d("50000"),
                    useful_life_months: 60,
                    paid_from: acct::BANK.into(),
                    disposed: Some("2026-06-30".into()),
                    proceeds: Some(d("60000")),
                    ..Default::default()
                },
            };
            let books = Books { src: Sources { assets: vec![van], ..sources_of(vec![inv], vec![]) }, chart: chart0() };
            let profile = ct::Profile { basis: ct::Basis::Cash, ..Default::default() };
            let (year_start, year_end) = (day("2026-01-01"), day("2026-12-31"));
            let no_adj = BTreeMap::new();
            let (input, _) = ct::period_input(
                &books,
                &profile,
                &[],
                year_start,
                year_end,
                false,
                &Default::default(),
                &no_adj,
                Gaps::default(),
                &Default::default(),
                false,
                vec![],
                vec![],
                vec![],
            );
            (input.accrual.revenue, input.cash.as_ref().unwrap().revenue, ct::compute_basis(&input))
        };
        assert_eq!(revenue("2900000"), (d("2960000"), d("2960000"), ct::Basis::Cash));
        assert_eq!(revenue("2950000"), (d("3010000"), d("3010000"), ct::Basis::Accrual), "over AED 3m");
    }

    #[test]
    fn a_reversed_disposal_adds_no_proceeds_to_revenue() {
        // A disposal recorded before sales moved to invoices, then reversed. Its entries and their
        // reversals remain in the ledger, but neither basis keeps income or proceeds from the mistake.
        let data = AssetData {
            name: "Van".into(),
            acquired: "2026-01-10".into(),
            cost: d("50000"),
            useful_life_months: 60,
            paid_from: acct::BANK.into(),
            disposed: Some("2026-06-30".into()),
            proceeds: Some(d("60000")),
            reversal: Some(Reversal { at: "2026-07-01T00:00:00Z".into(), by: Uuid::nil(), replaced_by: None }),
            ..Default::default()
        };
        let src = Sources {
            assets: vec![StoredAsset {
                id: Uuid::now_v7(),
                expense_id: None,
                data,
                updated_at: time::OffsetDateTime::UNIX_EPOCH,
            }],
            ..sources_of(vec![], vec![])
        };
        for basis in [Basis::Accrual, Basis::Cash] {
            let pl = profit_and_loss_of(&src, &chart0(), day("2026-01-01"), day("2026-12-31"), basis, None);
            assert_eq!(pl.other_income, Decimal::ZERO, "{basis:?}");
            assert_eq!(pl.disposal_proceeds, Decimal::ZERO, "reversed proceeds must cancel ({basis:?})");
        }
    }

    /// A reversed asset posts nothing after its reversal: no depreciation (and its reversal) for the months after.
    #[test]
    fn a_reversed_asset_is_not_depreciated_after_its_reversal() {
        let id = Uuid::now_v7();
        let data = AssetData {
            name: "Laptop".into(),
            acquired: "2026-01-15".into(),
            cost: d("3600"),
            useful_life_months: 36,
            paid_from: acct::BANK.into(),
            // 10 February 2026 in the UAE.
            reversal: Some(Reversal { at: "2026-02-09T21:00:00Z".into(), by: Uuid::nil(), replaced_by: None }),
            ..Default::default()
        };
        let src = Sources {
            assets: vec![StoredAsset { id, expense_id: None, data, updated_at: time::OffsetDateTime::UNIX_EPOCH }],
            ..sources_of(vec![], vec![])
        };
        let dates: Vec<Date> =
            derive(&src, Basis::Accrual).iter().filter(|p| p.source_id == Some(id)).map(|p| p.date).collect();
        // The acquisition and January's depreciation, each with its reversal.
        assert_eq!(dates, [day("2026-01-15"), day("2026-01-15"), day("2026-01-31"), day("2026-01-31")]);
    }

    fn sources_of(invoices: Vec<Stored>, expenses: Vec<StoredExpense>) -> Sources {
        Sources {
            rules: Rules::default(),
            filing_day: crate::filings::today(),
            residual: Default::default(),
            group: false,
            closed_capital_vat: BTreeMap::new(),
            invoices,
            expenses,
            reversed: vec![],
            assets: vec![],
            journals: vec![],
            module: vec![],
            custom: vec![],
            recovery: None,
            runs: vec![],
            fx_accounts: vec![],
            loans: Default::default(),
        }
    }

    /// The first posting of `source` on `ps` and the net (debit less credit) of `account` in it.
    fn net(ps: &[Posting], source: &str, account: &str) -> Decimal {
        let p = ps.iter().find(|p| p.source == source).unwrap_or_else(|| panic!("no {source}: {ps:?}"));
        p.lines.iter().filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
    }

    /// B179: supplied on 28 December 2026 and issued on 5 January 2027, an invoice issued under the rule books its
    /// receivable, output VAT and revenue on the date of supply, the day its VAT return counts it; one issued before
    /// keeps its issue date (closed books never move); a credit note books on its own date (its supply date is
    /// cleared); the cash basis waits for the money as before.
    #[test]
    fn the_entry_is_booked_on_the_date_of_supply() {
        let mut inv = invoice("invoice", "2027-01-05", "1000", None, &[]);
        inv.doc.input.supply_date = Some("2026-12-28".into());
        let old = invoice_postings(&inv, Basis::Accrual);
        assert_eq!(old[0].date, day("2027-01-05"), "issued before the rule: on the issue date");
        assert_eq!(net(&old, "invoice", acct::VAT_OUTPUT), d("-50"));
        inv.doc.booked_on_supply = true;
        let ps = invoice_postings(&inv, Basis::Accrual);
        all_balanced(&ps);
        assert_eq!((ps.len(), ps[0].date), (1, day("2026-12-28")), "one entry, on the date of supply: {ps:?}");
        let by = by_account(&ps, "2026-12-31");
        assert_eq!((by[acct::VAT_OUTPUT], by[acct::SALES], by[acct::RECEIVABLES]), (d("-50"), d("-1000"), d("1050")));
        // The day before: nothing yet.
        assert!(by_account(&ps, "2026-12-27").is_empty());
        // Supplied on the day it is issued, or no date of supply: the issue date.
        inv.doc.input.supply_date = None;
        assert_eq!(invoice_postings(&inv, Basis::Accrual)[0].date, day("2027-01-05"));
        // A credit note: its own date.
        let mut cn = invoice("credit_note", "2027-01-07", "200", None, &[]);
        cn.doc.booked_on_supply = true;
        assert_eq!(invoice_postings(&cn, Basis::Accrual)[0].date, day("2027-01-07"));
        // Cash basis: the receipt.
        let mut paid = invoice("invoice", "2027-01-05", "1000", None, &[("2027-01-20", "1050")]);
        (paid.doc.input.supply_date, paid.doc.booked_on_supply) = (Some("2026-12-28".into()), true);
        let cash = invoice_postings(&paid, Basis::Cash);
        assert_eq!((cash.len(), cash[0].date), (1, day("2027-01-20")));
        // A service period in the supply's month: no deferral of a month the entry is already in.
        let mut period = invoice("invoice", "2027-01-05", "1000", Some(("2026-12-01", "2026-12-31")), &[]);
        (period.doc.input.supply_date, period.doc.booked_on_supply) = (Some("2026-12-31".into()), true);
        let ps = invoice_postings(&period, Basis::Accrual);
        assert_eq!((ps.len(), net(&ps, "invoice", acct::SALES)), (1, d("-1000")), "{ps:?}");
    }

    fn usd(mut s: Stored, rate: &str) -> Stored {
        (s.doc.input.currency, s.doc.input.exchange_rate) = ("USD".into(), Some(d(rate)));
        s
    }

    #[test]
    fn foreign_receivable_rounding() {
        for (kind, expected) in [("invoice", "3.68"), ("credit_note", "-3.68")] {
            let mut s = usd(invoice(kind, "2026-12-01", "2", None, &[("2026-12-15", "1")]), "3.6725");
            s.doc.input.lines[0].tax_category = "Z".into();
            let id = s.id;
            let books = Books { src: sources_of(vec![s], vec![]), chart: chart0() };
            let end = day("2026-12-31");
            let balances = books.foreign_balances(end, acct::RECEIVABLES);
            assert_eq!(balances[&id], d(expected));
            assert_eq!(net_by_account(&books.postings(Basis::Accrual), None, end)[acct::RECEIVABLES], d(expected));
        }
    }

    /// B063: a USD 1,000 invoice at 3.6725 paid USD 1,000 at 3.6700: the bank gets 3,670.00, 1100 is cleared at the
    /// invoice's 3,672.50 and the 2.50 is a realised loss (7300); paid at 3.6800, a 7.50 gain. Output VAT stays at the
    /// invoice's rate. A payment recorded before rates were kept (no rate) posts as before.
    #[test]
    fn a_payment_at_another_rate_books_the_exchange_difference() {
        let mut inv = usd(invoice("invoice", "2026-11-01", "952.38", None, &[("2026-11-20", "1000")]), "3.6725");
        let before = invoice_postings(&inv, Basis::Accrual);
        assert_eq!(net(&before[1..], "payment", acct::BANK), d("3672.50"), "no rate: the document's");
        inv.doc.payments[0].rate = Some(d("3.67"));
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = invoice_postings(&inv, basis);
            all_balanced(&ps);
            let pay: Vec<Posting> = ps.into_iter().filter(|p| p.source == "payment").collect();
            assert_eq!(net(&pay, "payment", acct::BANK), d("3670.00"), "{basis:?}");
            assert_eq!(net(&pay, "payment", acct::FX_DIFFERENCES), d("2.50"), "a loss, {basis:?}");
        }
        let acc = invoice_postings(&inv, Basis::Accrual);
        assert_eq!(by_account(&acc, "2026-11-30")[acct::RECEIVABLES], Decimal::ZERO, "1100 cleared");
        assert_eq!(by_account(&acc, "2026-11-30")[acct::VAT_OUTPUT], d("-174.88"), "VAT at the invoice's rate");
        inv.doc.payments[0].rate = Some(d("3.68"));
        let acc = invoice_postings(&inv, Basis::Accrual);
        assert_eq!(by_account(&acc, "2026-11-30")[acct::FX_DIFFERENCES], d("-7.50"), "a gain");
        assert_eq!(acc[1].lines[0].fcy, Some(Fcy { currency: "USD".into(), amount: d("1000") }), "the dollars");
        inv.doc.payments[0].cheque = Some(Uuid::now_v7());
        let mut src = sources_of(vec![inv], vec![]);
        assert!(realised_fx(&src, Basis::Cash).is_empty());
        src.invoices[0].doc.payments[0].deposit =
            Some(crate::invoices::Deposit { date: "2026-12-01".into(), account: "1010".into(), ..Default::default() });
        let gain = &realised_fx(&src, Basis::Cash)[0];
        assert_eq!((gain.0, gain.6), (day("2026-12-01"), d("7.50")));
        // A refund on a credit note at a higher rate costs more: a loss.
        let mut cn = usd(invoice("credit_note", "2026-11-05", "95.24", None, &[("2026-11-25", "100")]), "3.6725");
        cn.doc.payments[0].rate = Some(d("3.70"));
        let ps = invoice_postings(&cn, Basis::Accrual);
        all_balanced(&ps);
        assert_eq!(net(&ps, "refund", acct::FX_DIFFERENCES), d("2.75"));
        assert_eq!(net(&ps, "refund", acct::BANK), d("-370.00"));
    }

    /// B063: credit applied between documents at different rates: the invoice books the difference on the day it is
    /// applied, so 1100 nets to zero once both are settled; the credit note books nothing more.
    #[test]
    fn credit_applied_at_another_rate_books_the_difference() {
        let mut inv = usd(invoice("invoice", "2026-11-01", "95.24", None, &[]), "3.70");
        let mut cn = usd(invoice("credit_note", "2026-11-10", "95.24", None, &[]), "3.60");
        let entry = |with: Uuid, rate: &str| Payment {
            id: Uuid::nil(),
            date: "2026-11-12".into(),
            amount: d("100"),
            method: "97".into(),
            applied_with: Some(with),
            rate: Some(d(rate)),
            ..Default::default()
        };
        inv.doc.payments.push(entry(cn.id, "3.60"));
        cn.doc.payments.push(entry(inv.id, "3.70"));
        let ps: Vec<Posting> = [&inv, &cn].iter().flat_map(|s| invoice_postings(s, Basis::Accrual)).collect();
        all_balanced(&ps);
        let by = by_account(&ps, "2026-11-30");
        assert_eq!((by[acct::RECEIVABLES], by[acct::FX_DIFFERENCES]), (Decimal::ZERO, d("10.00")), "{ps:?}");
        assert!(invoice_postings(&cn, Basis::Cash).is_empty() && invoice_postings(&inv, Basis::Cash).is_empty());
        let mut src = sources_of(vec![inv, cn], vec![]);
        assert!(realised_fx(&src, Basis::Cash).is_empty());
        assert_eq!(realised_fx(&src, Basis::Accrual)[0].6, d("-10"));
        src.invoices[0].imported = Some(day("2026-11-11"));
        assert_eq!(realised_fx(&src, Basis::Cash)[0].6, d("-10"));

        let bill = expense("2026-11-01", "100", "rent", |e| {
            e.currency = "USD".into();
            e.exchange_rate = Some(d("3.70"));
            e.due_date = Some("2026-11-30".into());
            e.payments = Some(vec![crate::expenses::BillPayment {
                method: "credit_note".into(),
                account: None,
                applied_with: Some(Uuid::now_v7()),
                rate: Some(d("3.60")),
                ..payment("2026-11-12", "100")
            }]);
        });
        let mut src = sources_of(vec![], vec![bill]);
        assert!(realised_fx(&src, Basis::Cash).is_empty());
        assert_eq!(realised_fx(&src, Basis::Accrual)[0].6, d("10"));
        src.expenses[0].imported = Some(day("2026-11-11"));
        assert_eq!(realised_fx(&src, Basis::Cash)[0].6, d("10"));
    }

    /// B064: a cheque received into undeposited funds (1170) on 5 March and deposited by a bank line on 8 March: the
    /// receipt stays on its day in 1170, the deposit moves it to the bank on the 8th, on both bases.
    #[test]
    fn a_deposit_moves_money_in_hand_to_the_bank() {
        let mut inv = invoice("invoice", "2027-03-01", "1000", None, &[("2027-03-05", "1050")]);
        inv.doc.payments[0].account = Some(acct::UNDEPOSITED_FUNDS.into());
        inv.doc.payments[0].deposit =
            Some(crate::invoices::Deposit { line: Uuid::nil(), account: "1011".into(), date: "2027-03-08".into() });
        for basis in [Basis::Accrual, Basis::Cash] {
            let ps = invoice_postings(&inv, basis);
            all_balanced(&ps);
            let mid = by_account(&ps, "2027-03-07");
            assert_eq!((mid[acct::UNDEPOSITED_FUNDS], mid.get("1011")), (d("1050"), None), "{basis:?}");
            let after = by_account(&ps, "2027-03-08");
            assert_eq!((after[acct::UNDEPOSITED_FUNDS], after["1011"]), (Decimal::ZERO, d("1050")), "{basis:?}");
        }
    }

    /// B063: a revaluation run on 31 December at 3.6800 of an open USD 1,000 invoice booked at 3.6725 posts a 7.50
    /// unrealised gain (7310) that day and its reversal on 1 January; a payment at 3.6900 then realises 17.50 (7300).
    /// A USD bank account of 500 at its rate 3.6725 gains 3.75. The cash basis books none of it.
    #[test]
    fn a_revaluation_run_is_reversed_the_next_day() {
        let mut inv = usd(invoice("invoice", "2026-12-01", "952.38", None, &[("2027-01-10", "1000")]), "3.6725");
        inv.doc.payments[0].rate = Some(d("3.69"));
        let mut src = sources_of(vec![inv], vec![]);
        src.fx_accounts = vec![crate::bank::FxAccount::of(
            "1011",
            "USD",
            Default::default(),
            vec![(day("2026-12-02"), d("500"), d("1836.25"))],
        )];
        src.runs = vec![crate::fx::Run {
            id: Uuid::nil(),
            date: day("2026-12-31"),
            data: crate::fx::RunData { rates: [("USD".to_string(), d("3.68"))].into(), ..Default::default() },
        }];
        let ps = derive(&src, Basis::Accrual);
        all_balanced(&ps);
        let dec = by_account(&ps, "2026-12-31");
        // 1011's own lines post from the bank module: here only its revaluation, 500 × 0.0075.
        let got = (dec[acct::RECEIVABLES], dec["1011"], dec[acct::FX_UNREALISED]);
        assert_eq!(got, (d("3680.00"), d("3.75"), d("-11.25")));
        let jan1 = by_account(&ps, "2027-01-01");
        assert_eq!(jan1.get(acct::FX_UNREALISED).copied().unwrap_or_default(), Decimal::ZERO, "reversed");
        let after = by_account(&ps, "2027-01-31");
        assert_eq!((after[acct::RECEIVABLES], after[acct::FX_DIFFERENCES]), (Decimal::ZERO, d("-17.50")));
        assert!(derive(&src, Basis::Cash).iter().all(|p| p.source != "fx_revaluation"));
        let books = Books { src, chart: chart0() };
        assert_eq!(books.revaluation_effect(Uuid::nil(), day("2026-12-31"))["USD"], d("11.25"));
        let report = books.fx_report(day("2026-12-01"), day("2027-01-31"), Basis::Accrual, &HashMap::new());
        assert_eq!(report["currencies"][0]["realised"], json!(d("17.50")), "{report}");
        assert_eq!(report["currencies"][0]["unrealised"], json!(Decimal::ZERO), "run and reversal: {report}");
    }

    /// USD 1,000 (and 50 VAT) invoiced at 3.60 in 2026, unpaid and restated at 3.70: accrual books 3,600 and an unrealised
    /// gain of 105, cash nothing. With the realisation basis elected the 105 were not taxed (CT Law Art. 20(3)), so a
    /// change of basis in 2027 counts 3,600, also from returns kept before they said so.
    #[test]
    fn a_change_of_basis_counts_no_untaxed_unrealised_gain() {
        use crate::corporate_tax::{self as ct, Basis as Method};
        let mut src = sources_of(vec![usd(invoice("invoice", "2026-12-01", "1000", None, &[]), "3.60")], vec![]);
        src.runs = vec![run_at("2026-12-31", "3.70")];
        let books = Books { src, chart: chart0() };
        let election = ct::Realisation { option: "fair_value".into(), from: "2026-01-01".into(), ..Default::default() };
        let profile = ct::Profile { realisation: Some(election), ..Default::default() };
        let kept = |basis, timing: Option<&str>, unrealised: Option<&str>| ct::Result {
            basis,
            timing_difference: timing.map(d),
            accrual_unrealised: unrealised.map(d),
            unrealised_excluded: if basis == Method::Accrual { d("105.00") } else { Decimal::ZERO },
            ..Default::default()
        };
        for (r, to, adjustment) in [
            (kept(Method::Accrual, Some("3705.00"), Some("105.00")), Method::Cash, "-3600.00"),
            (kept(Method::Accrual, Some("3705.00"), None), Method::Cash, "-3600.00"),
            (kept(Method::Accrual, None, None), Method::Cash, "-3600.00"),
            (kept(Method::Cash, Some("3705.00"), Some("105.00")), Method::Accrual, "3600.00"),
            (kept(Method::Cash, Some("3705.00"), None), Method::Accrual, "3600.00"),
            (kept(Method::Cash, None, None), Method::Accrual, "3600.00"),
        ] {
            let mut history = ct::BasisHistory::default();
            history.bring_forward(&r, &books, &profile, day("2026-01-01"), day("2026-12-31"));
            let (mut input, _) = ct::period_input(
                &books,
                &profile,
                &[],
                day("2027-01-01"),
                day("2027-12-31"),
                false,
                &ct::PeriodInputs { basis: Some(to), ..Default::default() },
                &BTreeMap::new(),
                Gaps::default(),
                &Default::default(),
                false,
                vec![],
                vec![],
                vec![],
            );
            history.apply(&mut input);
            assert_eq!(
                input.basis_change.unwrap().adjustment,
                d(adjustment),
                "{:?}: {:?}",
                r.basis,
                r.timing_difference
            );
        }
    }

    fn run_at(date: &str, rate: &str) -> crate::fx::Run {
        let rates = [("USD".to_string(), d(rate))].into();
        crate::fx::Run { id: Uuid::nil(), date: day(date), data: crate::fx::RunData { rates, ..Default::default() } }
    }

    /// The net of `account` in the revaluation entries of `ps` (not their reversals).
    fn revalued(ps: &[Posting], account: &str) -> Decimal {
        let p = ps.iter().filter(|p| p.source == "fx_revaluation" && !p.memo.starts_with("Reversal"));
        p.flat_map(|p| &p.lines).filter(|l| l.account == account).map(|l| l.debit - l.credit).sum()
    }

    /// B063 with bad debts (Art. 64) and retention (B151): a USD 1,050 invoice at 3.60 written off in full leaves nothing
    /// in 1100 to restate at 3.70. One withholding 100 upfront has 950 in 1100 and the 100 still held in 1105: each is
    /// restated where it is (95.00 and 10.00).
    #[test]
    fn a_revaluation_restates_what_is_open_where_it_is() {
        let mut off = usd(invoice("invoice", "2026-01-10", "1000", None, &[]), "3.60");
        off.doc.write_offs = vec![crate::invoices::WriteOff {
            date: "2026-08-01".into(),
            amount: d("1050"),
            account: "6950".into(),
            ..Default::default()
        }];
        let mut src = sources_of(vec![off], vec![]);
        src.runs = vec![run_at("2026-12-31", "3.70")];
        let ps = derive(&src, Basis::Accrual);
        assert!(ps.iter().all(|p| p.source != "fx_revaluation"), "nothing open: {ps:?}");
        let mut held = usd(invoice("invoice", "2026-12-01", "1000", None, &[]), "3.60");
        held.doc.input.retention =
            Some(crate::invoices::Retention { percent: d("10"), vat: "upfront".into(), ..Default::default() });
        let mut src = sources_of(vec![held], vec![]);
        src.runs = vec![run_at("2026-12-31", "3.70")];
        let ps = derive(&src, Basis::Accrual);
        all_balanced(&ps);
        let got = (revalued(&ps, acct::RECEIVABLES), revalued(&ps, acct::RETENTION_RECEIVABLE));
        assert_eq!(got, (d("95.00"), d("10.00")));
    }

    /// B063: a USD 1,000 deposit posted at 3.60 (`Tx::rate`) and an opening balance of 500 carried at 3.60
    /// (`AccountData::opening_rate`) are restated from what they were posted at, whatever the account's rate is now:
    /// at 3.70 they gain 100.00 and 50.00.
    #[test]
    fn a_bank_balance_is_carried_at_the_rates_it_was_posted_at() {
        let mut src = sources_of(vec![], vec![]);
        src.fx_accounts = vec![crate::bank::FxAccount::of(
            "1011",
            "USD",
            (d("500"), d("1800")),
            vec![(day("2026-12-02"), d("1000"), d("3600"))],
        )];
        src.runs = vec![run_at("2026-12-31", "3.70")];
        let ps = derive(&src, Basis::Accrual);
        assert_eq!((revalued(&ps, "1011"), revalued(&ps, acct::FX_UNREALISED)), (d("150.00"), d("-150.00")));
        // USD 1,000 received at 3.60 and spent at 3.70: no dollars left, AED -100 carried; the run clears it, a gain.
        src.fx_accounts = vec![crate::bank::FxAccount::of(
            "1011",
            "USD",
            Default::default(),
            vec![(day("2026-12-02"), d("1000"), d("3600")), (day("2026-12-10"), d("-1000"), d("-3700"))],
        )];
        let ps = derive(&src, Basis::Accrual);
        assert_eq!((revalued(&ps, "1011"), revalued(&ps, acct::FX_UNREALISED)), (d("100.00"), d("-100.00")));
    }

    #[test]
    fn year_start_follows_year_end_month() {
        assert_eq!(year_start(day("2026-12-10"), 12), day("2026-01-01"));
        assert_eq!(year_start(day("2026-03-10"), 3), day("2025-04-01"));
        assert_eq!(year_start(day("2026-04-01"), 3), day("2026-04-01"));
    }

    /// The first Tax Period of 1 September 2026 to 31 December 2027 is one financial year; a change of the year end to
    /// June with a period of six months leaves the years before it alone, and one without leaves the closed ones.
    #[test]
    fn financial_years_follow_the_tax_settings() {
        let start = |y: &Years, d: &str| y.start(day(d)).to_string();
        let mut first = Years::with(12, Some((day("2026-09-01"), day("2027-12-31"))), &[]);
        for (d, want) in [
            ("2026-08-15", "2026-01-01"),
            ("2026-09-01", "2026-09-01"),
            ("2026-12-31", "2026-09-01"),
            ("2027-12-31", "2026-09-01"),
            ("2028-01-01", "2028-01-01"),
        ] {
            assert_eq!(start(&first, d), want, "{d}");
        }
        assert_eq!(first.of(day("2027-03-31")).1, day("2027-12-31"));
        assert!(first.starts_on(day("2026-09-01")) && first.starts_on(day("2027-01-01")));
        assert!(!first.starts_on(day("2027-09-01")));
        // The year before it ends the day before it.
        assert_eq!(first.of(day("2026-08-15")), (day("2026-01-01"), day("2026-08-31")));
        assert_eq!(first.before(day("2027-12-31")), (day("2026-01-01"), day("2026-08-31")));
        let starts = |y: &Years, d: &str| y.budget_starts(day(d)).iter().map(Date::to_string).collect::<Vec<_>>();
        assert_eq!(starts(&first, "2027-12-28"), ["2026-01-01", "2026-09-01", "2027-01-01", "2028-01-01"]);
        assert_eq!(starts(&Years::ending(12), "2026-12-28"), ["2025-01-01", "2026-01-01", "2027-01-01"]);
        assert_eq!(starts(&Years::ending(2), "2026-02-28"), ["2024-03-01", "2025-03-01", "2026-03-01"]);
        // The year end moves to June after it: its last twelve months still begin on 1 January 2027.
        let long = Some((day("2026-09-01"), day("2027-12-31")));
        let moved = Years::with(6, long, &[(day("2028-01-01"), day("2028-06-30"))]);
        assert!(moved.starts_on(day("2027-01-01")) && !moved.starts_on(day("2027-07-01")));
        assert_eq!(moved.before(day("2028-06-30")), (day("2026-09-01"), day("2027-12-31")));
        // Closed or filed to January 2027 before the books read the first Tax Period: those days stay as they were.
        first.first_from = Some(day("2027-02-01"));
        assert_eq!(first.next(day("2026-09-01")), day("2027-01-01"));
        assert_eq!(first.next(day("2027-01-31")), day("2028-01-01"));
        assert_eq!(
            (start(&first, "2027-01-31"), start(&first, "2027-02-01")),
            ("2027-01-01".into(), "2026-09-01".into())
        );

        let recorded = Years::with(6, None, &[(day("2026-01-01"), day("2026-06-30"))]);
        let kept = Years { closed: vec![(day("2025-12-31"), (12, None, Vec::new()))], ..Years::ending(6) };
        for (d, with, without) in [
            ("2024-12-31", "2024-01-01", "2024-01-01"),
            ("2025-12-31", "2025-01-01", "2025-01-01"),
            ("2026-06-30", "2026-01-01", "2025-07-01"),
            ("2026-07-01", "2026-07-01", "2026-07-01"),
        ] {
            assert_eq!((start(&recorded, d), start(&kept, d)), (with.into(), without.into()), "{d}");
        }

        // Closed to June 2026 under a December year end, which then moves to June: the year before July is the half year.
        let half = (day("2026-01-01"), day("2026-06-30"));
        let midyear = Years::closed_to(half.1, 12, 6);
        assert_eq!(midyear.before(day("2026-12-28")), half);
        assert_eq!(midyear.before(day("2026-01-01")), (day("2025-01-01"), day("2025-12-31")));
        assert_eq!(midyear.next(day("2026-01-01")), day("2026-07-01"));
        // The same with the change recorded and only March closed.
        let march = |change| Years {
            closed: vec![(day("2026-03-31"), (12, None, Vec::new()))],
            ..Years::with(6, None, &[change])
        };
        let longer = march((half.0, day("2027-06-30")));
        let march = march(half);
        assert_eq!((march.before(day("2026-12-28")), march.next(half.0)), (half, day("2026-07-01")));
        // Made longer instead: January 2026 to June 2027.
        assert_eq!(longer.next(half.0), day("2027-07-01"));
    }

    #[test]
    fn default_chart_has_unique_codes_and_maps_every_category() {
        let mut codes: Vec<&str> = DEFAULT_ACCOUNTS.iter().chain(ROLE_ACCOUNTS).map(|a| a.0).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), DEFAULT_ACCOUNTS.len() + ROLE_ACCOUNTS.len(), "no role code is a default code");
        for c in crate::expenses::CATEGORIES {
            assert!(codes.contains(&expense_account(c)), "{c}");
        }
        for (code, _, kind) in DEFAULT_ACCOUNTS.iter().chain(ROLE_ACCOUNTS) {
            assert_eq!(kind_by_code(code), *kind, "{code}");
        }
    }

    /// What lets a row be added to `ROLE_ACCOUNTS` without moving any company's role account: each role's ten codes
    /// are its own (no other role's code among them) and outside the bank module's ranges.
    #[test]
    fn role_codes_stay_apart() {
        for (code, ..) in ROLE_ACCOUNTS {
            let n: u32 = code.parse().unwrap();
            assert!(code.len() == 4 && !crate::bank::bank_code_ok(code), "{code}");
            for (other, ..) in ROLE_ACCOUNTS.iter().filter(|r| r.0 != *code) {
                assert!(n.abs_diff(other.parse().unwrap()) >= 10, "{code} and {other}");
            }
        }
    }

    /// The web names every default and role account in English and Arabic (`accountName`; else the server's English).
    #[test]
    fn every_default_account_has_a_name_in_each_language() {
        let dir = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../web/src/lib/i18n/modules")).unwrap();
        let web: String = dir.map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
        let keys = DEFAULT_ACCOUNTS.iter().map(|a| format!("'lg.acct.{}'", a.0));
        for key in keys.chain(ROLE_ACCOUNTS.iter().map(|a| format!("'lg.role.{}'", a.0))) {
            assert_eq!(web.matches(&key).count(), 2, "{key} in en and ar");
        }
    }

    fn own(code: &str) -> CustomAccount {
        CustomAccount { code: code.into(), name: format!("Own {code}"), kind: kind_by_code(code) }
    }

    /// A company's own account on a reserved code keeps it; the role takes the next free code of its ten, never a
    /// default, bank-range, other role's or own account's code.
    #[test]
    fn role_code_at_the_edges() {
        for (code, ..) in ROLE_ACCOUNTS {
            assert_eq!(role_code(&[], code).as_deref(), Some(*code), "free: the reserved code");
        }
        assert_eq!(role_code(&[own("4150")], "4150").as_deref(), Some("4151"));
        assert_eq!(role_code(&[own("4150"), own("4151")], "4150").as_deref(), Some("4152"), "the next one held too");
        assert_eq!(role_code(&[own("4151")], "4150").as_deref(), Some("4150"), "only the reserved code moves it");
        // 6310 is the default gratuity account: skipped.
        let held: Vec<CustomAccount> = (6305..6310).map(|n| own(&n.to_string())).collect();
        assert_eq!(role_code(&held, "6305").as_deref(), Some("6311"));
        // All ten held: none, and never 1460, the next role's code.
        let held: Vec<CustomAccount> = (1450..1460).map(|n| own(&n.to_string())).collect();
        assert_eq!(role_code(&held, "1450"), None);
        assert_eq!(role_code(&held, "1460").as_deref(), Some("1460"));
        assert!(matches!(role_code_for(&held, "1450"), Err(AppError::Api { code: "no_free_code", .. })));
        assert_eq!(role_code_for(&held, "1460").ok().as_deref(), Some("1460"));
        assert_eq!((role_code(&[], "6300"), role_code(&[], "9999")), (None, None), "no role's code");
        // Whatever the company holds of a role's ten codes, the answer is free, of the role's type and no other's.
        for (code, _, kind) in ROLE_ACCOUNTS {
            let n: u32 = code.parse().unwrap();
            for taken in 0..10 {
                let held: Vec<CustomAccount> = (n..n + taken).map(|c| own(&c.to_string())).collect();
                let Some(got) = role_code(&held, code) else { continue };
                assert_eq!(kind_by_code(&got), *kind, "{code}: {got}");
                assert!(!held.iter().any(|a| a.code == got), "{code}: {got} is the company's own");
                assert!(!DEFAULT_ACCOUNTS.iter().any(|d| d.0 == got) && !crate::bank::bank_code_ok(&got), "{got}");
                assert!(got == *code || !ROLE_ACCOUNTS.iter().any(|r| r.0 == got), "{code}: {got}");
            }
        }
    }

    /// The chart shows every role account at its code with its role; the company's own account keeps the reserved
    /// code and its name, and an older default whose code the company holds stays out of the chart (2150).
    #[test]
    fn the_chart_shows_role_accounts_beside_the_companys_own() {
        let s = LedgerSettings { accounts: vec![own("4150"), own("2150"), own("6320")], ..Default::default() };
        let c = chart(&s);
        let at = |code: &str| c.iter().find(|a| a.code == code).map(|a| (a.name.as_str(), a.custom, a.role));
        assert_eq!(at("4150"), Some(("Own 4150", true, None)));
        assert_eq!(at("4151"), Some(("Interest income", false, Some("4150"))));
        assert_eq!(at("6321"), Some(("Staff benefits", false, Some("6320"))));
        assert_eq!(at("7150"), Some(("Interest expense", false, Some("7150"))));
        assert_eq!(at("2150"), Some(("Own 2150", true, None)));
        assert_eq!(c.iter().filter(|a| a.name == "Excise tax payable").count(), 0);
        let mut codes: Vec<&str> = c.iter().map(|a| a.code.as_str()).collect();
        codes.dedup();
        assert_eq!(codes.len(), c.len(), "one account per code");
        // Settings an earlier build saved with its moves (`roles`) still read; the computed code is the same.
        let old = json!({ "basis": "accrual", "accounts": [{ "code": "2310", "name": "Retention", "type": "liability" }],
                          "roles": { "2310": "2311" } });
        let old: LedgerSettings = serde_json::from_value(old).unwrap();
        assert_eq!(role_code(&old.accounts, "2310").as_deref(), Some("2311"));
    }

    /// A purchase of a role category books to the company's account of that role; a line with an account of its own
    /// keeps it, even on a reserved code a company's account holds.
    #[test]
    fn role_categories_book_to_the_role_account() {
        let custom = [own("6320"), own("1450")];
        let mut e = expense("2026-03-10", "1000", "employee_benefits", |x| {
            x.treatment = "out_of_scope".into();
            x.vat_amount = Decimal::ZERO;
            x.lines = vec![
                crate::expenses::PurchaseLine {
                    description: "Medical cover".into(),
                    category: "employee_benefits".into(),
                    net_amount: d("600"),
                    treatment: "out_of_scope".into(),
                    ..Default::default()
                },
                crate::expenses::PurchaseLine {
                    description: "Bonus pool".into(),
                    category: "employee_benefits".into(),
                    account: Some("6320".into()),
                    net_amount: d("400"),
                    treatment: "out_of_scope".into(),
                    ..Default::default()
                },
            ];
        });
        e = with_role_accounts(e, &custom);
        let acc = by_account(&expense_postings(&e, Basis::Accrual), "2026-03-31");
        assert_eq!((acc.get("6321").copied(), acc.get("6320").copied()), (Some(d("600")), Some(d("400"))));
        let advance = with_role_accounts(expense("2026-03-10", "500", "supplier_advance", |_| {}), &custom);
        assert_eq!(advance.data.cost_account(), "1451");
        let fresh = with_role_accounts(expense("2026-03-10", "500", "supplier_advance", |_| {}), &[]);
        assert_eq!((fresh.data.account.as_deref(), fresh.data.cost_account()), (Some("1450"), "1450".into()));
        let rent = with_role_accounts(expense("2026-03-10", "500", "rent", |_| {}), &custom);
        assert_eq!(rent.data.account, None, "other categories keep their account");
    }

    /// On the cash basis pension contributions cost when the fund is paid, on the role accounts wherever they are.
    #[test]
    fn cash_basis_pension_follows_the_role_accounts() {
        let mut src = sources_of(vec![], vec![]);
        src.custom = vec![own("2310"), own("6305")];
        let line = |account: &str, debit: &str, credit: &str| JournalLine {
            account: account.into(),
            debit: d(debit),
            credit: d(credit),
            ..Default::default()
        };
        src.journals.push(Journal {
            id: Uuid::now_v7(),
            data: JournalData {
                date: "2026-12-10".into(),
                memo: "Pension fund paid".into(),
                lines: vec![line("2311", "2350", "0"), line(acct::BANK, "0", "2350")],
                ..Default::default()
            },
            created_at: time::OffsetDateTime::now_utc(),
        });
        let cash = derive(&src, Basis::Cash);
        all_balanced(&cash);
        let acc = by_account(&cash, "2026-12-31");
        assert_eq!((acc.get("6306").copied(), acc.get("6305").copied()), (Some(d("2350")), None));
        assert_eq!(acc.get("2311").copied(), Some(Decimal::ZERO), "nothing was owed on the cash basis");
    }
}
