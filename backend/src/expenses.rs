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
use crate::company::{CompanyCtx, Role, open_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input, InputOr};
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
pub const CATEGORIES: [&str; 16] = [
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
    // Goods and services employees use free of charge for their personal benefit: input VAT blocked unless an
    // exception applies (Executive Regulation Art. 53(1)(c); `EmployeeBenefit`).
    "employee_benefits",
    // Money paid to a supplier ahead of its bill, without a tax invoice yet: held in 1450 and applied to the bills
    // (`apply_credit`). No VAT: an advance that is itself a supply (the supplier's tax invoice for it, imported
    // services paid ahead) is entered as a purchase, and the final bill deducts it on a line of its own.
    "supplier_advance",
];
/// Categories whose input tax is blocked by default (Executive Regulation Art. 53(1)): entertainment, cars
/// available for private use, staff benefits.
pub const BLOCKED_CATEGORIES: [&str; 3] = ["entertainment", "vehicles", "employee_benefits"];
/// Exceptions to the block on employee benefits, Executive Regulation Art. 53(1)(c)(1)-(4) as amended by Cabinet
/// Decision 149/2026: required by labour law, a contract or documented policy (from 1 Oct 2026 only in a case
/// of FTA Decision 17/2026, `POLICY_CASES`), health insurance of the employee and family, a deemed supply.
pub const BENEFIT_EXCEPTIONS: [&str; 5] =
    ["none", "labour_law", "contract_or_policy", "health_insurance", "deemed_supply"];
/// The cases and conditions of FTA Decision 17/2026 under which a contract or documented policy restores recovery:
/// transport (home-work, clients, duties), food in remote areas and accommodation the work requires (each with no
/// cash alternative), new-hire accommodation (up to 30 days), phones and internet (a usage policy with monitoring),
/// business parking (a reimbursement policy).
pub const POLICY_CASES: [&str; 6] =
    ["transport", "remote_food", "work_accommodation", "new_hire_accommodation", "phone_internet", "parking"];
/// Cabinet Decision 149/2026 amended Art. 53(1)(c) from this day; purchases earlier keep the old rule.
pub fn benefits_rule_from() -> Date {
    Date::from_calendar_date(2026, time::Month::October, 1).expect("valid date")
}
/// How a bill payment was made; `set_off` and `credit_note` apply credit (no money moves), `advance` applies a
/// supplier advance (from 1450), `retention` holds part of it back in retention payable (B151; a negative one releases
/// it), `marketplace` is what a marketplace kept from its payout for its own bill (from 1160, `marketplaces.rs`).
pub const BILL_PAYMENT_METHODS: [&str; 10] = [
    "bank_transfer",
    "cheque",
    "cash",
    "card",
    "set_off",
    "credit_note",
    "advance",
    "loan",
    "retention",
    "marketplace",
];
/// The methods of a payment that moves money (`add_payment`); the others of `BILL_PAYMENT_METHODS` apply credit.
pub const MONEY_METHODS: [&str; 4] = ["bank_transfer", "cheque", "cash", "card"];
/// Payment methods that settle a purchase when it is made (not a bill to pay later).
const PAID_WHEN_BOUGHT: [&str; 5] = ["cash", "card", "credit_card", "employee", "marketplace"];
const FILE_MAX: usize = 5 * 1024 * 1024;
/// Executive Regulation Art. 54(3) (added by Cabinet Decision 149/2026), Ministerial Decision 256/2026 Art. 3(1): no
/// input tax on a supply whose value is above this when its consideration is paid, or intended to be paid, in cash.
/// The value is the consideration less the tax (Decree-Law Art. 34(1)): AED 100,000.00 is recovered, 100,000.01 not.
pub const CASH_LIMIT: Decimal = Decimal::from_parts(100_000, 0, 0, false, 0);
/// MD 256/2026 Art. 3(2): the supplies paid, or intended to be paid, in cash in any 12 consecutive months.
pub const CASH_LIMIT_YEAR: Decimal = Decimal::from_parts(1_000_000, 0, 0, false, 0);

/// MD 256/2026 Art. 5: the cash limit applies to supplies dated (date of supply) from this day.
pub fn cash_rule_from() -> Date {
    Date::from_calendar_date(2027, time::Month::January, 1).expect("valid date")
}

/// `d` plus `n` calendar months (`n` may be negative), on the month's last day when it is shorter (31 August plus six
/// months is 28 or 29 February).
pub fn add_months(d: Date, n: i32) -> Date {
    let index = d.year() * 12 + d.month() as i32 - 1 + n;
    let month = time::Month::try_from((index.rem_euclid(12) + 1) as u8).expect("1..=12");
    let year = index.div_euclid(12);
    Date::from_calendar_date(year, month, d.day().min(month.length(year))).expect("valid date")
}

/// The day whose VAT return reduces the input tax of a bill still unpaid six months after its agreed payment date
/// `due` (Executive Regulation Art. 54(2)): "the VAT Return of the tax period following the expiry of the six-month
/// period" (FTA public clarification VATP017). Read as the period holding the first day after the six months, as the
/// FTA's examples do: due 31 January, the six months end on 31 July and the reduction is in the return holding 1 August
/// (Q3 for calendar quarters), not in the first period that starts after the expiry (Q4). It is the earlier reading,
/// and the two differ only when the six months end inside a period.
pub fn unpaid_reduced_on(due: Date) -> Date {
    add_months(due, 6).next_day().expect("valid date")
}

/// Historical suspensions retain the recorded amount, including customs VAT
/// if it was suspended under the previous calculation.
#[derive(Clone, Debug)]
pub struct Deferral {
    pub from: Date,
    pub until: Option<Date>,
    /// What the filed return of the tax point deferred; `None` before it is filed: the supplier's input tax now, the
    /// residual share its period recovers included (`StoredExpense::input_vat_changes_with`).
    pub amount: Option<Decimal>,
    /// A marketplace fee's credits: the day each counts and the input tax it takes back, which is no longer deferred from
    /// then on (`marketplaces::fee_credits`).
    pub credits: Vec<(Date, Decimal)>,
}

/// One line of a purchase document (docs/PURCHASING.md "Lines"): its own amounts, VAT treatment, account and
/// Corporate Tax tag. Negative amounts deduct (an advance invoiced earlier) while the document stays positive.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct PurchaseLine {
    pub description: String,
    pub category: String,
    /// A ledger expense account of the chart for its cost instead of the category's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub net_amount: Decimal,
    pub vat_amount: Decimal,
    pub treatment: String,
    pub customs: String,
    /// VAT Decree-Law Art. 35 import value in document currency, when different from the supplier's net.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_value: Option<Decimal>,
    pub recoverable_percent: Decimal,
    pub attribution: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deductibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub employee_benefit: Option<EmployeeBenefit>,
    /// Tracking dimension values of its cost (B115); none: the document's (`ExpenseData::dims`).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
}

impl Default for PurchaseLine {
    fn default() -> Self {
        Self {
            description: String::new(),
            category: "other".into(),
            account: None,
            net_amount: Decimal::ZERO,
            vat_amount: Decimal::ZERO,
            treatment: "standard".into(),
            customs: "reverse_charge".into(),
            import_value: None,
            recoverable_percent: Decimal::ONE_HUNDRED,
            attribution: "taxable".into(),
            project_id: None,
            deductibility: None,
            employee_benefit: None,
            dims: Default::default(),
        }
    }
}

/// Why the input tax of an employee benefit is recoverable (`BENEFIT_EXCEPTIONS`), with what the exception needs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct EmployeeBenefit {
    pub exception: String,
    /// `contract_or_policy`: the case of FTA Decision 17/2026 (`POLICY_CASES`).
    pub policy_case: Option<String>,
    /// Employees get no cash instead (transport, remote food, work accommodation).
    pub no_cash_alternative: bool,
    /// Where the contract or documented policy is kept (a file reference).
    pub policy_file: Option<String>,
    /// Health insurance: family members covered (recoverable up to one spouse and three children under 18).
    pub spouses: u8,
    pub children: u8,
}

impl Default for EmployeeBenefit {
    fn default() -> Self {
        Self {
            exception: "none".into(),
            policy_case: None,
            no_cash_alternative: false,
            policy_file: None,
            spouses: 0,
            children: 0,
        }
    }
}

impl EmployeeBenefit {
    /// Whether the exception holds for a purchase whose tax point is `on`, and what to review if it holds only in
    /// part: `Err` for no exception, `Ok(Some(reason))` for one to check (family beyond the limit, a new hire housed
    /// over 30 days), `Ok(None)` when it holds.
    pub fn assess(&self, on: Date, days: Option<i64>) -> Result<Option<&'static str>, &'static str> {
        let new_rule = on >= benefits_rule_from();
        match self.exception.as_str() {
            "labour_law" | "deemed_supply" => Ok(None),
            "health_insurance" if self.spouses > 1 || self.children > 3 => Ok(Some("family_beyond_limit")),
            "health_insurance" => Ok(None),
            "contract_or_policy" if !new_rule => Ok(None),
            "contract_or_policy" => match self.policy_case.as_deref() {
                Some("transport" | "remote_food" | "work_accommodation") if self.no_cash_alternative => Ok(None),
                Some("new_hire_accommodation") if days.is_some_and(|d| d > 30) => Ok(Some("over_30_days")),
                Some("new_hire_accommodation") => Ok(None),
                Some("phone_internet" | "parking") if self.policy_file.is_some() => Ok(None),
                _ => Err("no_exception"),
            },
            _ => Err("no_exception"),
        }
    }
}

/// A payment of a bill, or money back on a supplier credit note; with `applied_with`, credit applied between two
/// documents (a credit note or an advance and a bill), recorded on both.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct BillPayment {
    pub id: Uuid,
    pub date: String,
    /// In the bill's currency, posted at its exchange rate.
    pub amount: Decimal,
    /// `BILL_PAYMENT_METHODS`; `applied` on the credit note or advance side of an application.
    pub method: String,
    pub reference: Option<String>,
    /// The ledger code the money left from: a bank-module account, 1000 cash, or the advance's account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_with: Option<Uuid>,
    /// The bank line or payment batch that recorded it: undone there, never deleted by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<Uuid>,
    /// AED per unit of the bill's currency when it was paid (B063): the difference from the bill's rate is a realised
    /// exchange difference (`ledger::bill_payments_aed`). `None`: the bill's rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<Decimal>,
    /// The day whose rate the provider did not give when this was recorded (`fx::fill_missing` looks again).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_missing: Option<String>,
    /// The cheque of the register (B085, `cheques.rs`) this payment is, or returns when negative. Its money leaves the
    /// bank when the bank pays the cheque (`cleared`); recorded and changed only by the register.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cheque: Option<Uuid>,
    /// Agreed payment date of this instalment, distinct from handover and bank clearance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cheque_date: Option<String>,
    /// On new returns only. Keep earlier settlements as posted, including their exchange rounding.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reverse_settlement: bool,
    /// The application uses 1450 in the ledger. For the cash limit the advance's original funding still counts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cash_funded: bool,
    /// The day an advance applied to this bill was paid (`ledger::paid_ahead`). Applied without it: the advance's own day,
    /// read with the bill (`date_advances`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paid_on: Option<String>,
    /// Applied share of a credit correcting this bill. Direct and residual VAT by box, in AED.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credited_vat: Option<[[Decimal; 2]; 2]>,
    /// When and from which bank account the bank paid the cheque: by a statement line, or marked by hand (`line` nil).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleared: Option<crate::invoices::Deposit>,
    /// Its payment voucher number, given once when first printed (B087).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voucher: Option<String>,
}

impl Default for BillPayment {
    fn default() -> Self {
        Self {
            id: Uuid::nil(),
            date: String::new(),
            amount: Decimal::ZERO,
            method: "bank_transfer".into(),
            reference: None,
            account: None,
            applied_with: None,
            by: None,
            rate: None,
            rate_missing: None,
            cheque: None,
            cheque_date: None,
            reverse_settlement: false,
            cash_funded: false,
            paid_on: None,
            credited_vat: None,
            cleared: None,
            voucher: None,
        }
    }
}

impl BillPayment {
    /// The ledger account it moves money from, `None` for credit applied (it moves none): a cheque of the register
    /// first leaves the issued cheques' account (2060, its company code stored with it).
    pub fn ledger_account(&self) -> Option<&str> {
        match self.method.as_str() {
            "set_off" | "credit_note" | "applied" => None,
            "advance" => Some(self.account.as_deref().unwrap_or(crate::ledger::acct::SUPPLIER_ADVANCES)),
            // The bank paid the supplier with a loan (a trust receipt, `facilities.rs`): owed to the bank instead.
            "loan" => Some(self.account.as_deref().unwrap_or(crate::ledger::acct::BORROWINGS)),
            "marketplace" => Some(crate::ledger::acct::MARKETPLACE),
            // Retention held back from a subcontractor (B151): owed in retention payable until released.
            "retention" => Some(self.account.as_deref().unwrap_or(crate::ledger::acct::RETENTION_PAYABLE)),
            _ => Some(match self.account.as_deref() {
                Some(c) if crate::ledger::issued_cheque(c) && self.cheque.is_some() => c,
                Some(c) if crate::bank::bank_code_ok(c) || c == crate::ledger::acct::CASH => c,
                _ if self.method == "cash" => crate::ledger::acct::CASH,
                _ => crate::ledger::acct::BANK,
            }),
        }
    }

    /// The day its money left the company, for what follows payment (the cash basis, the six-month rule of Executive
    /// Regulation Art. 54(2)): a cheque of the register when the bank paid it (a cheque is paid on presentment, not
    /// when handed over: Decree-Law 50/2022 Art. 648), never once returned; any other payment, its date.
    pub fn money_day(&self) -> Option<Date> {
        match self.cheque {
            Some(_) if self.amount <= Decimal::ZERO => None,
            Some(_) => v::parse_date(&self.cleared.as_ref()?.date),
            None => v::parse_date(&self.date),
        }
    }

    /// Money paid in cash (MD 256/2026 Art. 4(1)): by the method cash or out of the cash account.
    fn in_cash(&self) -> bool {
        self.method == "cash"
            || (self.method == "advance" && self.cash_funded)
            || self.ledger_account().is_some_and(crate::bank::cash_account)
    }
}

/// A supplier's notice that it wrote off what a bill still owes as a bad debt (Decree-Law Art. 64(1)(d)): the input
/// tax on it is reduced in the return of `date` and recovered again as the bill is paid (Art. 64(2)-(3)).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BadDebtNotice {
    pub date: String,
    /// The consideration written off, VAT included, in the bill's currency.
    pub amount: Decimal,
}

/// How expired deferred input tax was dealt with: a voluntary disclosure of the return that should have recovered it,
/// or giving it up (`reason`), by whom and when.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LateRecovery {
    pub reason: String,
    pub by: String,
    pub on: String,
}

/// A change of the input tax a bill recovers after its tax point (`StoredExpense::input_vat_changes`), reported in box
/// 9's adjustment column of the return holding `date`, the reverse charge's too (EmaraTax's VAT 201 has no other input
/// adjustment column).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct InputVatChange {
    #[serde(serialize_with = "ymd")]
    pub date: Date,
    /// "unpaid": six months after the due date (Executive Regulation Art. 54(2)); "bad_debt": the supplier's write-off
    /// notice (Decree-Law Art. 64(2)); "paid": paid afterwards, recovered again; "cash": paid in cash above the limit
    /// after the tax point, or paid another way when the cash limit had taken it (Art. 54(3)); "deferred" and
    /// "released": held until the supplier and the supply are verified (FTA Decision 13/2026, B177); "credited": a credit
    /// took back input tax still held.
    pub reason: &'static str,
    /// Input tax added (negative: taken back): of what boxes 9 (`box9`) and 10 (`box10`, the reverse charge) recovered.
    pub box9: Decimal,
    pub box10: Decimal,
    /// What moves into 1310 Input VAT suspended (negative: back out of it) and out of the purchase's cost into 1300
    /// (negative: into its cost): `box9 + box10 = cost - suspended`.
    pub suspended: Decimal,
    pub cost: Decimal,
}

fn ymd<S: serde::Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(d)
}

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
    pub class_id: Option<Uuid>,
    pub asset_class: Option<crate::ledger::Class>,
    pub capitalize_residual: bool,
    pub lease_id: Option<Uuid>,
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
    /// VAT Decree-Law Art. 35 import value in document currency, when different from the supplier's net.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_value: Option<Decimal>,
    /// Imported goods released from a customs suspension or a designated zone: their cost was booked when they
    /// arrived (`customs: suspended`), so this entry books only the import VAT now due.
    pub customs_release: bool,
    /// Project the cost belongs to (project profitability, re-billing).
    pub project_id: Option<Uuid>,
    /// The Central Bank publication its exchange rate is, set when saved (docs/FX-RATES.md); `None`: typed by
    /// hand or AED.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fx_source: Option<crate::fx::Source>,
    /// A bill made by a schedule or from a purchase order on a day without a Central Bank rate: it has the rate typed
    /// there, to be checked; a schedule's stays expected until then. Set by the server only; saving or confirming the
    /// purchase clears it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rate_unchecked: bool,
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
    /// A ledger expense account of the chart for the cost instead of the category's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The document's lines (`parts`). Empty: the purchase is one line, its header (every purchase recorded before
    /// lines). With lines, the header's amounts are their totals and its tax fields the first line's (`normalize`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<PurchaseLine>,
    /// Tracking dimension values of its cost (B115, docs/DIMENSIONS.md); with lines, of those naming none. Like the
    /// project, a tag: it labels the postings and moves no balance.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
    /// Employee benefits only (`EmployeeBenefit`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub employee_benefit: Option<EmployeeBenefit>,
    /// The day the tax invoice (a credit note: the credit note) was received; `None`: on its date. Input tax is
    /// recovered from then (Decree-Law Art. 55(1)), a credit note reduces it then (Art. 63(2)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received_on: Option<String>,
    /// A later day whose VAT return claims the input tax (VATP017: the period after the first one allowed; later
    /// needs a voluntary disclosure, check `input_tax_recovered_late`). Not on credit notes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vat_date: Option<String>,
    /// Date of supply (Decree-Law Art. 25), when not the document's date: the supplier's when before its invoice's
    /// date (a received e-invoice's tax point date), the customs clearance of imported goods, independent of receipt
    /// and input recovery. A VAT group membership counts by it (Art. 14; `vat_group::Group::internal_purchase`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supply_date: Option<String>,
    /// A bill: owed from its tax point until its payments settle it, due on this day (docs/PURCHASING.md "Bills").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    /// An expected bill's due date was worked out from the supplier's terms: worked out again when it is confirmed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) due_by_terms: bool,
    /// What paid the bill (set by the server only). `None` only in a purchase stored before bills had payments,
    /// read as one by `decode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payments: Option<Vec<BillPayment>>,
    /// New bills and first settlements clear stock as each payment posts.
    /// Older links already settled on the first payment keep that posting.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stock_by_payment: bool,
    /// The supplier's address it was dealt with (an office, or its registered address with an empty label), copied
    /// from the supplier profile when saved (`suppliers::place`): profile edits never rewrite it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_office: Option<crate::suppliers::Office>,
    /// The checks of this supply before its input tax is deducted (FTA Decision 13/2026 Art. 4), recorded through
    /// `verification::put_supply_check` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supply_check: Option<crate::verification::SupplyCheck>,
    /// A bill's intended means of payment (`MONEY_METHODS`): "cash" counts what is still owed as paid in cash for the
    /// cash limit (`CASH_LIMIT`; MD 256/2026 Art. 3: "paid, or intended to be paid, in cash").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intended_payment_method: Option<String>,
    /// Paid by an employee (`payment_method` "employee", an expense claim) in cash: banknotes, coins or any means a
    /// licensed financial institution cannot verify (MD 256/2026 Art. 4(1)).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paid_in_cash: bool,
    /// The supplier's bad-debt notice (set by the server only, `record_notice`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bad_debt_notice: Option<BadDebtNotice>,
    /// Input tax deferred until verified and no longer recoverable in a return, marked handled (set by the server only,
    /// `mark_late_recovery`): later returns stop listing it (`filings::vat_inputs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub late_recovery: Option<LateRecovery>,
    /// The input tax the previous app had taken back on an open bill brought over, when it said so (set on import only);
    /// `None`: all of it once six months had passed since the due date by the cut-over (`input_vat_changes_with`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vat_taken_back: Option<Decimal>,
    /// The payment voucher of a purchase paid when bought (a bill's are on its payments), given once when first
    /// printed (B087, `vouchers.rs`); set by the server only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voucher: Option<String>,
    /// Purchases converted from foreign-currency invoices round supplier VAT and gross once per
    /// document (PINT AE IBT-111 and BTAE-20). Older purchases retain their line-by-line amounts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) document_fx: bool,
    /// Art. 61 price reductions reverse both sides on receipt. Unmarked credits keep their booked dates.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) credit_on_receipt: bool,
    /// Supplier gross and VAT preceding this line in document currency, set only by `split`.
    #[serde(skip)]
    pub(crate) fx_before: (Decimal, Decimal),
    /// A line as `parts` splits a document: the document's cash limit is in its recoverable share already.
    #[serde(skip)]
    pub(crate) part: bool,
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
            class_id: None,
            asset_class: None,
            capitalize_residual: false,
            lease_id: None,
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
            import_value: None,
            customs_release: false,
            project_id: None,
            fx_source: None,
            rate_unchecked: false,
            custom_fields: Default::default(),
            supplier_id: None,
            reversal: None,
            corrects: None,
            corrects_version: None,
            account: None,
            lines: Vec::new(),
            dims: Default::default(),
            employee_benefit: None,
            received_on: None,
            vat_date: None,
            supply_date: None,
            due_date: None,
            due_by_terms: false,
            payments: None,
            stock_by_payment: false,
            supplier_office: None,
            supply_check: None,
            intended_payment_method: None,
            paid_in_cash: false,
            bad_debt_notice: None,
            late_recovery: None,
            vat_taken_back: None,
            voucher: None,
            document_fx: false,
            credit_on_receipt: false,
            fx_before: Default::default(),
            part: false,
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

/// Self-assessed VAT is rounded to a fil in AED (Executive Regulation Art. 61, VATP004).
/// Keep the exact 5% of the foreign net until `totals` applies the tax exchange rate.
pub(crate) fn self_assessed_vat(net: Decimal, currency: &str) -> Decimal {
    let vat = (net * Decimal::new(5, 2)).normalize();
    if currency != "AED" && vat.scale() > 2 { vat } else { round2(vat) }
}

/// What the purchase form fills in for a line when nobody types it (`suggestVat` on the web; both are tested on
/// `tests/fixtures/purchase_vat.json`): 5% of the net, of goods imported their customs value with freight, insurance and
/// duty (Decree-Law Art. 35(1)), nothing where the treatment bears no VAT.
pub(crate) fn usual_vat(l: &PurchaseLine, currency: &str) -> Decimal {
    let base = l.import_value.filter(|_| l.treatment == "import_goods").unwrap_or(l.net_amount);
    match (l.treatment.as_str(), l.customs.as_str()) {
        ("import_goods", "suspended") => Decimal::ZERO,
        ("standard", _) | ("import_goods", "paid_at_customs") => round2(base * Decimal::new(5, 2)),
        ("reverse_charge" | "import_goods", _) => self_assessed_vat(base, currency),
        _ => Decimal::ZERO,
    }
}

/// Whether a line's input tax is blocked unless somebody says otherwise (Executive Regulation Art. 53(1)).
pub(crate) fn usually_blocked(l: &PurchaseLine) -> bool {
    let excepted = l.employee_benefit.as_ref().is_some_and(|b| b.exception != "none");
    BLOCKED_CATEGORIES.contains(&l.category.as_str()) && !(l.category == "employee_benefits" && excepted)
}

/// VAT and recovery of a new line where the request (`asked`) names none.
fn fill_line(l: &mut PurchaseLine, asked: &Value, currency: &str) {
    if asked["vat_amount"].is_null() {
        l.vat_amount = usual_vat(l, currency);
    }
    if asked["recoverable_percent"].is_null() && usually_blocked(l) {
        l.recoverable_percent = Decimal::ZERO;
    }
}

/// VAT and recovery of a changed line whose basis changed and which the change (`asked`) does not name. VAT somebody
/// typed is not guessed again from another amount: it is asked for.
fn refill_line(
    (was, old_currency): (&PurchaseLine, &str),
    l: &mut PurchaseLine,
    asked: &Value,
    currency: &str,
    registered: bool,
) -> Result<(), &'static str> {
    let same_kind = (&was.treatment, &was.customs) == (&l.treatment, &l.customs);
    let same_base = (was.net_amount, was.import_value, old_currency) == (l.net_amount, l.import_value, currency);
    if asked["vat_amount"].is_null() && !(same_kind && same_base) {
        let usual = usual_vat(l, currency);
        if same_kind && !usual.is_zero() && was.vat_amount != usual_vat(was, old_currency) {
            return Err("required");
        }
        l.vat_amount = usual;
    }
    if asked["recoverable_percent"].is_null() && usually_blocked(l) != usually_blocked(was) {
        // A company that recovers nothing (not registered) stays at nothing.
        l.recoverable_percent = match usually_blocked(l) {
            true => Decimal::ZERO,
            false if registered => Decimal::ONE_HUNDRED,
            false => l.recoverable_percent,
        };
    }
    Ok(())
}

/// A purchase from a request, with the VAT and recovery it leaves out (`fill_line`). Stored purchases are read without.
fn filled<'de, D: serde::Deserializer<'de>>(d: D) -> Result<ExpenseData, D::Error> {
    let asked = Value::deserialize(d)?;
    ExpenseData::asked(&asked).map_err(serde::de::Error::custom)
}

/// Whether a new line names neither its treatment nor its VAT (`ExpenseData::abroad`).
fn unsaid(asked: &Value) -> bool {
    asked["treatment"].is_null() && asked["vat_amount"].is_null()
}

/// VAT paid to a supplier or Customs, not self-assessed.
fn vat_charged(treatment: &str, customs: &str) -> bool {
    treatment == "standard" || (treatment == "import_goods" && customs == "paid_at_customs")
}

impl ExpenseData {
    /// The purchase a request describes, each line's VAT and recovery worked out where it names none.
    pub(crate) fn asked(asked: &Value) -> serde_json::Result<Self> {
        let mut d: Self = serde_json::from_value(asked.clone())?;
        let currency = d.currency.to_ascii_uppercase();
        let abroad = d.abroad();
        if d.lines.is_empty() && abroad && unsaid(asked) {
            d.treatment.clear();
        }
        for (_, l) in d.lines.iter_mut().enumerate().filter(|(i, _)| abroad && unsaid(&asked["lines"][*i])) {
            l.treatment.clear();
        }
        let mut head = d.head_line();
        fill_line(&mut head, asked, &currency);
        (d.vat_amount, d.recoverable_percent) = (head.vat_amount, head.recoverable_percent);
        for (i, l) in d.lines.iter_mut().enumerate() {
            fill_line(l, &asked["lines"][i], &currency);
        }
        Ok(d)
    }

    /// From a supplier abroad without a TRN, who charges no UAE VAT: whether the purchase is under the reverse charge,
    /// imported or out of scope is not guessed. A new line that says neither (`unsaid`) is asked for its treatment
    /// (`validate_line`: `required`).
    fn abroad(&self) -> bool {
        let unregistered = self.supplier_trn.as_deref().is_none_or(|t| t.trim().is_empty());
        unregistered && !self.supplier_country.trim().eq_ignore_ascii_case("AE")
    }

    /// A one-line purchase as its line (its project and dimensions stay the document's).
    fn head_line(&self) -> PurchaseLine {
        PurchaseLine {
            description: self.description.clone(),
            category: self.category.clone(),
            account: self.account.clone(),
            net_amount: self.net_amount,
            vat_amount: self.vat_amount,
            treatment: self.treatment.clone(),
            customs: self.customs.clone(),
            import_value: self.import_value,
            recoverable_percent: self.recoverable_percent,
            attribution: self.attribution.clone(),
            deductibility: self.deductibility.clone(),
            employee_benefit: self.employee_benefit.clone(),
            ..Default::default()
        }
    }

    /// Its lines, of a one-line purchase the one it is.
    pub(crate) fn as_lines(&self) -> Vec<PurchaseLine> {
        if self.lines.is_empty() { vec![self.head_line()] } else { self.lines.clone() }
    }

    /// The purchase with `asked` laid over it: the fields it names, `lines` each over the one of `as_lines` that `from`
    /// says it changes (`None`: a new one), VAT and recovery following what they are worked out from (`refill_line`).
    pub(crate) fn changed(&self, asked: &Value, from: &[Option<usize>], registered: bool) -> AppResult<Self> {
        let invalid = |e: serde_json::Error| AppError::bad_request(format!("changes: {e}"));
        let mut header = asked.clone();
        let lines = header.as_object_mut().and_then(|o| o.remove("lines"));
        let mut d: Self = crate::agent::patched(self, &header)?;
        let (old, currency) = (self.currency.as_str(), d.currency.to_ascii_uppercase());
        let mut e = Errors::default();
        if let Some(lines) = lines.as_ref().and_then(Value::as_array) {
            let old_lines = self.as_lines();
            d.lines.clear();
            for (i, l) in lines.iter().enumerate() {
                let line = match from.get(i).copied().flatten().and_then(|at| old_lines.get(at)) {
                    Some(was) => {
                        let mut line = crate::agent::patched(was, l)?;
                        if let Err(code) = refill_line((was, old), &mut line, l, &currency, registered) {
                            e.add(format!("lines.{i}.vat_amount"), code);
                        }
                        line
                    }
                    None => {
                        let mut line: PurchaseLine = serde_json::from_value(l.clone()).map_err(invalid)?;
                        if d.abroad() && unsaid(l) {
                            line.treatment.clear();
                        }
                        fill_line(&mut line, l, &currency);
                        line
                    }
                };
                d.lines.push(line);
            }
        } else if d.lines.is_empty() {
            let mut line = d.head_line();
            if let Err(code) = refill_line((&self.head_line(), old), &mut line, asked, &currency, registered) {
                e.add("vat_amount", code);
            }
            (d.vat_amount, d.recoverable_percent) = (line.vat_amount, line.recoverable_percent);
        } else if currency != old {
            e.add("lines", "required"); // each line's amounts are in the document's currency
        }
        e.finish()?;
        Ok(d)
    }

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

    /// A company not registered for VAT recovers none (Decree-Law Arts. 54, 55(1)): what a supplier or Customs charged
    /// is cost (IAS 2.11). Self-assessed VAT is no charge: its two sides stay equal. Input tax paid before registering
    /// (Art. 56) is claimed by giving the purchase a `vat_date` in the first return and its share.
    pub(crate) fn recover_nothing(&mut self) {
        if vat_charged(&self.treatment, &self.customs) {
            self.recoverable_percent = Decimal::ZERO;
        }
        for l in self.lines.iter_mut().filter(|l| vat_charged(&l.treatment, &l.customs)) {
            l.recoverable_percent = Decimal::ZERO;
        }
    }

    /// Refuses a larger share than `kept` of VAT a supplier or Customs charged, where it was entered.
    fn check_recovers(&self, kept: Decimal) -> AppResult<()> {
        let mut e = Errors::default();
        if self.lines.is_empty() {
            if self.recovers() > kept {
                e.add("recoverable_percent", "vat_date_needed");
            }
        } else {
            for (i, l) in self.lines.iter().enumerate() {
                if vat_charged(&l.treatment, &l.customs) && l.recoverable_percent > kept {
                    e.add(format!("lines.{i}.recoverable_percent"), "vat_date_needed");
                }
            }
        }
        e.finish()
    }

    /// The largest share it recovers of VAT a supplier or Customs charged.
    fn recovers(&self) -> Decimal {
        let own = std::iter::once((&self.treatment, &self.customs, self.recoverable_percent));
        let lines = self.lines.iter().map(|l| (&l.treatment, &l.customs, l.recoverable_percent));
        let charged = own.chain(lines).filter(|(treatment, customs, _)| vat_charged(treatment, customs));
        charged.map(|(_, _, percent)| percent).max().unwrap_or_default()
    }

    /// A new purchase without what only the server writes on one: its checks, a write-off notice, a voucher, marks of how it
    /// posts. The links of a reversal and a correction are `insert_row`'s and the imports'.
    pub(crate) fn drop_marks(&mut self) {
        (self.supply_check, self.bad_debt_notice, self.late_recovery, self.voucher) = (None, None, None, None);
        (self.document_fx, self.stock_by_payment, self.capitalize_residual) = (false, true, self.capitalize);
        self.due_by_terms = false;
    }

    fn vat_precision(&self) -> u32 {
        if self.currency != "AED" && self.self_assessed() { 4 } else { 2 }
    }

    /// The purchase line by line, each as a one-line purchase: the header with the line's amounts, tax, account and
    /// tags. VAT boxes, the ledger, Corporate Tax and the FAF read these. Without lines, the purchase itself. A document
    /// the cash limit takes (`cash_blocked`) recovers nothing on any line.
    pub fn parts(&self) -> Vec<ExpenseData> {
        self.parts_at(self.tax_point())
    }

    /// The same lines as at a payment or report date, before apportioning residual VAT.
    pub(crate) fn parts_at(&self, day: Option<Date>) -> Vec<ExpenseData> {
        let mut parts = self.split();
        if self.blocked_at(day) {
            for p in &mut parts {
                p.recoverable_percent = Decimal::ZERO;
            }
        }
        parts
    }

    fn supplier_tax(&self) -> Decimal {
        if self.self_assessed() || !self.claims_vat() { Decimal::ZERO } else { self.vat_amount }
    }

    /// The difference of rounded running totals assigns each residual fils once. Recipient VAT
    /// never enters the supplier's totals and stays with its own line.
    fn amounts_aed(&self) -> (Decimal, Decimal) {
        let fx = self.fx();
        if !self.document_fx {
            return (round2(self.net_amount * fx), round2(self.vat_amount * fx));
        }
        let delta = |prior: Decimal, value: Decimal| round2((prior + value) * fx) - round2(prior * fx);
        let supplier_tax = self.supplier_tax();
        let gross = delta(self.fx_before.0, self.net_amount + supplier_tax);
        let tax = delta(self.fx_before.1, supplier_tax);
        let vat = if self.self_assessed() { round2(self.vat_amount * fx) } else { tax };
        (gross - tax, vat)
    }

    /// `parts` before the cash limit.
    fn split(&self) -> Vec<ExpenseData> {
        if self.lines.is_empty() {
            return vec![ExpenseData { part: true, ..self.clone() }];
        }
        let head = ExpenseData { lines: Vec::new(), payments: None, part: true, ..self.clone() };
        let mut before = (Decimal::ZERO, Decimal::ZERO);
        self.lines
            .iter()
            .map(|l| ExpenseData {
                description: l.description.clone(),
                category: l.category.clone(),
                account: l.account.clone(),
                net_amount: l.net_amount,
                vat_amount: l.vat_amount,
                treatment: l.treatment.clone(),
                customs: l.customs.clone(),
                import_value: l.import_value,
                recoverable_percent: l.recoverable_percent,
                attribution: l.attribution.clone(),
                project_id: l.project_id.or(self.project_id),
                deductibility: l.deductibility.clone(),
                employee_benefit: l.employee_benefit.clone(),
                dims: if l.dims.is_empty() { self.dims.clone() } else { l.dims.clone() },
                ..head.clone()
            })
            .map(|mut line| {
                if self.document_fx {
                    line.fx_before = before;
                    // Saturating: `validate` refuses an amount beyond the limit from these lines.
                    let tax = line.supplier_tax();
                    before.0 = before.0.saturating_add(line.net_amount.saturating_add(tax));
                    before.1 = before.1.saturating_add(tax);
                }
                line
            })
            .collect()
    }

    /// Input VAT in AED before it is attributed: blocked input tax (Executive Regulation Art. 53) is the share
    /// `recoverable_percent` leaves out.
    pub fn claimable_vat_aed(&self) -> Decimal {
        if !self.lines.is_empty() {
            return self.parts().iter().map(ExpenseData::claimable_vat_aed).sum();
        }
        let sign = if self.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let percent = if self.cash_blocked() { Decimal::ZERO } else { self.recoverable_percent };
        if self.claims_vat() {
            round2(sign * self.amounts_aed().1 * percent / Decimal::ONE_HUNDRED)
        } else {
            round2(Decimal::ZERO)
        }
    }

    /// Standard-rated supplier tax only. Box 9 also includes VAT paid at customs.
    pub(crate) fn supplier_input_vat(&self) -> Decimal {
        self.claimed_parts().iter().filter(|p| p.treatment == "standard").map(|p| p.totals().recoverable_vat_aed).sum()
    }

    /// The input tax the purchase claims, line by line: `parts`, but before the cash limit for a bill it took that is
    /// paid another way since (`cash_released_on`), which claims it from that day.
    pub(crate) fn claimed_parts(&self) -> Vec<ExpenseData> {
        if self.cash_released_on().is_some() { self.split() } else { self.parts() }
    }

    /// The first day a bill the cash limit took at its tax point (`cash_blocked`) is paid so that the limit no longer
    /// takes it: its input tax is claimed that day (Art. 54(3); `StoredExpense::input_vat_changes_with`, `cash`).
    pub(crate) fn cash_released_on(&self) -> Option<Date> {
        let tp = self.tax_point().filter(|_| self.cash_blocked())?;
        let days = self.paid().iter().filter_map(BillPayment::money_day).map(|t| t.max(tp));
        days.filter(|t| self.cash_value_aed(Some(*t)) <= CASH_LIMIT).min()
    }

    /// The VAT-exclusive value of the document in AED (Decree-Law Art. 34(1): the consideration less the tax).
    fn value_aed(&self) -> Decimal {
        if self.document_fx {
            return self.split().iter().map(|p| p.amounts_aed().0).sum();
        }
        let fx = self.fx();
        if self.lines.is_empty() {
            round2(self.net_amount * fx)
        } else {
            self.lines.iter().map(|l| round2(l.net_amount * fx)).sum()
        }
    }

    /// The share of the consideration paid, or intended to be paid, in cash (MD 256/2026 Art. 3-4) by the end of `day`
    /// (`None`: whatever is recorded): a purchase paid when bought in cash, or by an employee in cash, is cash
    /// throughout; a bill, its payments in cash and, when it is to be paid in cash, what is still owed.
    pub(crate) fn cash_share(&self, day: Option<Date>) -> Decimal {
        if self.due_date.is_none() {
            let cash = match self.payment_method.as_deref() {
                Some("cash") => true,
                Some("employee") => self.paid_in_cash,
                _ => false,
            };
            return if cash { Decimal::ONE } else { Decimal::ZERO };
        }
        // Retaining consideration or releasing it moves the liability. Neither pays the supplier.
        let by =
            |p: &&BillPayment| p.method != "retention" && day.is_none_or(|d| p.money_day().is_some_and(|x| x <= d));
        let intended = self.intended_payment_method.as_deref() == Some("cash");
        // Most bills have nothing in cash: `parts` asks this of every document, so skip adding up what it asks.
        if !intended && !self.paid().iter().filter(by).any(BillPayment::in_cash) {
            return Decimal::ZERO;
        }
        let total = self.gross();
        if total <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let paid: Decimal = self.paid().iter().filter(by).map(|p| p.amount).sum();
        let cash: Decimal = self.paid().iter().filter(by).filter(|p| p.in_cash()).map(|p| p.amount).sum();
        let open = if intended { (total - paid).max(Decimal::ZERO) } else { Decimal::ZERO };
        ((cash + open) / total).min(Decimal::ONE)
    }

    /// Whether a received document of this TRN and name is of the purchase's supplier (`suppliers::received_from`).
    pub(crate) fn received_from(
        &self,
        profiles: &[crate::suppliers::Profile],
        from: (Option<&str>, &str),
    ) -> Option<bool> {
        let of = (self.supplier_trn.as_deref(), self.supplier_name.as_str());
        crate::suppliers::received_from(profiles, from, self.supplier_id, of)
    }

    /// VAT Decree-Law Art. 69. Receipt may move recovery without changing the supply's rate.
    pub(crate) async fn vat_rate(&mut self, st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
        let day = self.supply_date.as_deref().unwrap_or(&self.date);
        self.fx_source = crate::fx::vat_rate(st, ctx, &self.currency, day, &mut self.exchange_rate).await?;
        Ok(())
    }

    /// The Central Bank's rate for a purchase made from a schedule or an order, else the rate `typed` there, to be checked.
    pub(crate) async fn generated_rate(
        &mut self,
        st: &AppState,
        ctx: &CompanyCtx,
        typed: Option<Decimal>,
    ) -> AppResult<()> {
        self.exchange_rate = None; // the typed rate belongs to a different supply (VAT Law Art. 69)
        self.vat_rate(st, ctx).await?;
        if self.currency != "AED" && self.exchange_rate.is_none() {
            (self.exchange_rate, self.rate_unchecked) = (typed, true);
        }
        Ok(())
    }

    /// Whether `credit` is this supplier's credit note for this bill.
    pub(crate) fn corrected_by(&self, credit: &Self) -> bool {
        let number = |x: &Option<String>| x.as_deref().map(v::fold).filter(|x| !x.is_empty());
        !self.credit_note
            && credit.credit_note
            && number(&self.document_number).is_some_and(|n| number(&credit.original_document) == Some(n))
            && self.same_supplier(credit)
    }

    /// Whether both are of one supplier: its profile where both name one, else its TRN or name.
    fn same_supplier(&self, other: &Self) -> bool {
        match (self.supplier_id, other.supplier_id) {
            (Some(x), Some(y)) => x == y,
            _ => crate::suppliers::same(
                self.supplier_trn.as_deref(),
                &self.supplier_name,
                other.supplier_trn.as_deref(),
                &other.supplier_name,
            ),
        }
    }

    /// Art. 63(2). Only a credit naming this bill reduces the underlying supply.
    /// Applying another supplier credit is ordinary settlement.
    pub(crate) fn credited_vat(&self, credit: &Self, amount: Decimal) -> Option<[[Decimal; 2]; 2]> {
        if !credit.credit_note || credit.original_document.as_ref()? != self.document_number.as_ref()? {
            return None;
        }
        let gross = credit.gross();
        if gross <= Decimal::ZERO {
            return None;
        }
        Some(credit.credit_tax().map(|row| row.map(|v| v * amount / gross)))
    }

    fn credit_tax(&self) -> [[Decimal; 2]; 2] {
        let mut vat = [[Decimal::ZERO; 2]; 2];
        for p in self.split() {
            let b = usize::from(p.self_assessed());
            let t = p.totals();
            vat[0][b] -= t.recoverable_vat_aed;
            vat[1][b] -= t.residual_vat_aed;
        }
        vat
    }

    /// MD 256/2026 dates a supply by its tax point, independent of receipt of the invoice.
    pub(crate) fn supply_day(&self) -> Option<Date> {
        v::parse_date(self.supply_date.as_deref().unwrap_or(&self.date))
    }

    /// The part of the supply's value paid, or intended to be paid, in cash by the end of `day` (`None`: whatever is
    /// recorded), in AED: the whole value, or for a supply paid partly in cash, its share (value × cash paid ÷ the
    /// consideration; the app's reading pending FTA guidance). Zero for a supply dated before the rule (MD 256/2026
    /// Art. 5) and for a supplier credit note.
    // shortcut: a credit note never takes the limit; one for a supply the limit took recovers nothing only when its
    // recoverable share is set to 0 by hand.
    pub fn cash_value_aed(&self, day: Option<Date>) -> Decimal {
        if self.credit_note || self.supply_day().is_none_or(|d| d < cash_rule_from()) {
            return Decimal::ZERO;
        }
        round2(self.value_aed() * self.cash_share(day))
    }

    /// The cash limit takes the input tax of this supply (Executive Regulation Art. 54(3); MD 256/2026 Art. 3(1)): its
    /// value paid, or to be paid, in cash as at its tax point is above `CASH_LIMIT`. Later payments change it in the
    /// return of their day (`StoredExpense::input_vat_changes`), never the tax point's.
    pub fn cash_blocked(&self) -> bool {
        self.blocked_at(self.tax_point())
    }

    pub(crate) fn blocked_at(&self, day: Option<Date>) -> bool {
        !self.part && day.is_some_and(|tp| self.cash_value_aed(Some(tp)) > CASH_LIMIT)
    }

    /// Some line claims input tax, the cash limit aside.
    pub fn claims_input_tax(&self) -> bool {
        self.split().iter().any(|p| !p.claimable_vat_aed().is_zero())
    }

    /// The input tax the cash limit took at the tax point: what it would recover without it.
    pub fn cash_blocked_vat(&self) -> Decimal {
        self.cash_blocked_vat_at(self.tax_point())
    }

    pub(crate) fn cash_blocked_vat_at(&self, day: Option<Date>) -> Decimal {
        if !self.blocked_at(day) {
            return Decimal::ZERO;
        }
        self.split().iter().map(ExpenseData::claimable_vat_aed).sum()
    }

    /// Residual input tax in boxes 9 and 10 before the cash limit: a supply it took still has it to recover when paid
    /// another way (`StoredExpense::input_vat_changes_with`).
    pub(crate) fn residual_by_box(&self) -> [Decimal; 2] {
        let mut vat = [Decimal::ZERO; 2];
        for p in self.split() {
            vat[usize::from(p.self_assessed())] += p.totals().residual_vat_aed;
        }
        vat
    }

    /// Input VAT before the cash limit, by originating line. Allocate each box's
    /// actual residual recovery on running totals so its last fils stays in that box.
    pub(crate) fn input_vat_lines(&self, residual: (Decimal, Decimal)) -> Vec<(ExpenseData, Decimal)> {
        let recovered = [residual.0, residual.1];
        let totals = if recovered == [Decimal::ZERO; 2] { recovered } else { self.residual_by_box() };
        let mut running = [Decimal::ZERO; 2];
        self.split()
            .into_iter()
            .filter_map(|p| {
                let i = match (p.treatment.as_str(), p.customs.as_str()) {
                    ("standard", _) | ("import_goods", "paid_at_customs") => 0,
                    ("reverse_charge", _) | ("import_goods", "reverse_charge") => 1,
                    _ => return None,
                };
                let t = p.totals();
                let mut vat = t.recoverable_vat_aed;
                if !totals[i].is_zero() && !t.residual_vat_aed.is_zero() {
                    let share = |amount: Decimal| round2(recovered[i] * amount / totals[i]);
                    let before = share(running[i]);
                    running[i] += t.residual_vat_aed;
                    vat += share(running[i]) - before;
                }
                (!vat.is_zero()).then_some((p, vat))
            })
            .collect()
    }

    /// Paid partly in cash, the value above `CASH_LIMIT` and the part paid in cash not: the app recovers the input tax
    /// (the cash share counts), and the adviser decides (`cash_part_paid`).
    pub fn cash_part_paid(&self) -> bool {
        let cash = self.cash_value_aed(None);
        cash > Decimal::ZERO && cash <= CASH_LIMIT && self.value_aed() > CASH_LIMIT && self.claims_input_tax()
    }

    /// Art. 35 includes freight, insurance, customs fees and import Excise. These may be paid separately
    /// from the goods, so the supplier payable and cost continue to use the invoice amounts.
    pub fn vat_base_aed(&self) -> Decimal {
        if !self.lines.is_empty() {
            return self.parts().iter().map(Self::vat_base_aed).sum();
        }
        let sign = if self.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        sign * round2(self.import_value.unwrap_or(self.net_amount) * self.fx())
    }

    /// The document's totals: its lines' added up, each line rounded in AED as the VAT return reports it.
    pub fn totals(&self) -> ExpenseTotals {
        if !self.lines.is_empty() {
            let zero = round2(Decimal::ZERO);
            let init = ExpenseTotals {
                net_aed: zero,
                vat_aed: zero,
                recoverable_vat_aed: zero,
                residual_vat_aed: zero,
                total_aed: zero,
            };
            return self.parts().iter().map(ExpenseData::totals).fold(init, |a, t| ExpenseTotals {
                net_aed: a.net_aed + t.net_aed,
                vat_aed: a.vat_aed + t.vat_aed,
                recoverable_vat_aed: a.recoverable_vat_aed + t.recoverable_vat_aed,
                residual_vat_aed: a.residual_vat_aed + t.residual_vat_aed,
                total_aed: a.total_aed + t.total_aed,
            });
        }
        let sign = if self.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let (net, vat) = self.amounts_aed();
        let (net_aed, vat_aed) = (sign * net, sign * vat);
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

    /// What the document asks to be paid, in its currency (positive on a credit note too): `totals().total_aed`
    /// before conversion.
    pub fn gross(&self) -> Decimal {
        self.split()
            .iter()
            .map(|p| {
                let vat = p.supplier_tax();
                if p.customs_release { vat } else { p.net_amount + vat }
            })
            .sum()
    }

    pub(crate) fn received(&self) -> Option<Date> {
        let date = v::parse_date(&self.date)?;
        let received = self.received_on.as_deref().and_then(v::parse_date).map_or(date, |r| r.max(date));
        Some(self.supply_date.as_deref().and_then(v::parse_date).map_or(received, |s| s.max(received)))
    }

    fn has_reverse_charge(&self) -> bool {
        self.self_assessed()
            || self.lines.iter().any(|l| {
                l.treatment == "reverse_charge" || (l.treatment == "import_goods" && l.customs == "reverse_charge")
            })
    }

    /// VAT Decree-Law Arts. 25, 48 and 55. Legacy purchases without a separate day keep their original posting.
    pub(crate) fn liability_day(&self) -> Option<Date> {
        if !self.has_reverse_charge() {
            return None;
        }
        if self.credit_note && self.credit_on_receipt {
            return self.tax_point();
        }
        self.supply_date.as_deref().and_then(v::parse_date).or_else(|| self.tax_point())
    }

    pub(crate) fn earlier_liability(&self) -> Option<Date> {
        self.liability_day().filter(|d| Some(*d) < self.tax_point())
    }

    /// The day the purchase enters the books and the VAT return (docs/TAX-FILING.md "When input tax is
    /// recovered"): its VAT date, else the later of its date and the day its tax invoice was received.
    pub fn tax_point(&self) -> Option<Date> {
        let received = self.received()?;
        Some(self.vat_date.as_deref().and_then(v::parse_date).map_or(received, |c| c.max(received)))
    }

    /// The ledger account of a one-line purchase's cost: its own account, else its category's.
    pub fn cost_account(&self) -> String {
        self.account.clone().unwrap_or_else(|| crate::ledger::expense_account(&self.category).to_string())
    }

    /// The net in AED of its lines charged to `project` (a line without one follows the document), `None` if none is.
    /// An advance is money held, no cost: the bill it is applied to brings the cost.
    pub fn project_net_aed(&self, project: Uuid) -> Option<Decimal> {
        let lines = self.project_lines(project);
        (!lines.is_empty()).then(|| lines.into_iter().map(|(_, net)| net).sum())
    }

    /// One-based line number and its cost in AED. A purchase without lines is one allocation.
    pub(crate) fn project_lines(&self, project: Uuid) -> Vec<(i32, Decimal)> {
        self.project_allocations()
            .into_iter()
            .filter_map(|(id, line, net)| (id == project).then_some((line, net)))
            .collect()
    }

    pub(crate) fn project_allocations(&self) -> Vec<(Uuid, i32, Decimal)> {
        if self.category == "supplier_advance"
            || (self.project_id.is_none() && self.lines.iter().all(|l| l.project_id.is_none()))
        {
            return Vec::new();
        }
        self.parts()
            .into_iter()
            .enumerate()
            .filter_map(|(i, p)| Some((p.project_id?, i as i32 + 1, p.totals().net_aed)))
            .collect()
    }

    pub(crate) fn has_application(&self) -> bool {
        self.paid().iter().any(|p| p.applied_with.is_some())
    }

    /// The payments recorded on it (a bill's).
    pub fn paid(&self) -> &[BillPayment] {
        self.payments.as_deref().unwrap_or_default()
    }

    /// A purchase entered before bills had payments (`payments` absent), read as one (`cut`: the day the company
    /// moved to recorded payments, `companies.bills_open_from`): a payment date still to come then is the bill's due
    /// date, and it stays open until a payment is recorded; one already passed stays paid on that date, so filed
    /// periods and closed books never move, and so does one of that very day a bank line or a payment batch recorded
    /// (`paid_account` set): its bank line stays matched to it. An open bill brought over from another app
    /// (`imported`) that a bank line paid has that payment, under the purchase's own id.
    pub fn upgrade(&mut self, id: Uuid, imported: bool, cut: Option<Date>) {
        if self.payments.is_some() {
            return;
        }
        let mut payments = Vec::new();
        let paid = self.paid_at.as_deref().and_then(v::parse_date);
        if imported {
            if let Some(p) = paid {
                // Out of the account the books paid it from (`ledger::paid_from`): cash, else the bank.
                let cash = self.payment_method.as_deref() == Some("cash");
                payments.push(BillPayment {
                    id,
                    date: p.to_string(),
                    amount: self.net_amount + self.vat_amount,
                    method: if cash { "cash" } else { "bank_transfer" }.into(),
                    account: self.paid_account.clone(),
                    ..Default::default()
                });
                self.paid_at = None;
            }
        } else if let (Some(p), Some(cut)) = (paid, cut)
            && (p > cut || (p == cut && self.paid_account.is_none()))
            && v::parse_date(&self.date).is_some_and(|d| p > d)
            && !self.payment_method.as_deref().is_some_and(|m| PAID_WHEN_BOUGHT.contains(&m))
        {
            (self.due_date, self.paid_at, self.paid_account) = (Some(p.to_string()), None, None);
        }
        self.payments = Some(payments);
    }

    /// A purchase saved with a payment date still to come is a bill due then: it is paid when a payment is
    /// recorded, never by the date passing (`today`). An advance is money paid, never a bill.
    pub fn plan_as_bill(&mut self, today: Date) {
        self.planned_due_date(today);
        if self.due_date.is_some() {
            self.paid_at = None;
        } else {
            self.intended_payment_method = None; // paid when bought
        }
    }

    fn planned_due_date(&mut self, today: Date) {
        let later = self.paid_at.as_deref().and_then(v::parse_date).is_some_and(|p| p > today);
        if self.due_date.is_none()
            && later
            && self.category != "supplier_advance"
            && !self.payment_method.as_deref().is_some_and(|m| PAID_WHEN_BOUGHT.contains(&m))
        {
            self.due_date = self.paid_at.take();
            self.paid_account = None;
        }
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
        self.paid_in_cash &= self.payment_method.as_deref() == Some("employee");
        let point = self.tax_point();
        let days = self.service_period().map(|(s, e)| (e - s).whole_days() + 1);
        // A single line is the header itself: stored as every one-line purchase is.
        if self.lines.len() == 1 {
            let l = self.lines.remove(0);
            if !l.description.trim().is_empty() {
                self.description = l.description;
            }
            (self.category, self.account, self.net_amount, self.vat_amount) =
                (l.category, l.account, l.net_amount, l.vat_amount);
            (self.treatment, self.customs, self.recoverable_percent, self.attribution) =
                (l.treatment, l.customs, l.recoverable_percent, l.attribution);
            (self.project_id, self.deductibility, self.employee_benefit) =
                (l.project_id.or(self.project_id), l.deductibility, l.employee_benefit);
            self.import_value = l.import_value;
            if !l.dims.is_empty() {
                self.dims = l.dims;
            }
        }
        for l in &mut self.lines {
            l.description = l.description.trim().to_string();
            l.account = l.account.take().filter(|a| !a.is_empty());
            if l.treatment != "import_goods" {
                l.customs = "reverse_charge".into();
            }
            if l.treatment != "import_goods" || l.customs == "suspended" {
                l.import_value = None;
            }
            benefit_rule(&l.category, &mut l.employee_benefit, &mut l.recoverable_percent, point, days);
        }
        benefit_rule(&self.category, &mut self.employee_benefit, &mut self.recoverable_percent, point, days);
        // With lines the header carries their totals, and the first line's tax fields for lists and older readers.
        if let Some(first) = self.lines.first().cloned() {
            self.net_amount = self.lines.iter().fold(Decimal::ZERO, |a, l| a.saturating_add(l.net_amount));
            self.vat_amount = self.lines.iter().fold(Decimal::ZERO, |a, l| a.saturating_add(l.vat_amount));
            (self.category, self.account, self.treatment, self.customs) =
                (first.category, first.account, first.treatment, first.customs);
            (self.recoverable_percent, self.attribution, self.deductibility, self.employee_benefit) =
                (first.recoverable_percent, first.attribution, first.deductibility, first.employee_benefit);
            self.customs_release = false; // a release books only import VAT: one line
        }
        self.account = self.account.take().filter(|a| !a.is_empty());
        if self.treatment != "import_goods" && !self.lines.iter().any(|l| l.treatment == "import_goods") {
            self.permit_no = None;
        }
        if self.treatment != "import_goods" {
            self.customs = "reverse_charge".into();
        }
        if !self.lines.is_empty() || self.treatment != "import_goods" || self.customs == "suspended" {
            self.import_value = None;
            self.customs_release = false;
        }
        for s in [
            &mut self.original_document,
            &mut self.permit_no,
            &mut self.received_on,
            &mut self.vat_date,
            &mut self.supply_date,
            &mut self.due_date,
            &mut self.intended_payment_method,
        ] {
            *s = s.take().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        }
        if self.supply_date.as_deref().is_some_and(|d| d == self.date) {
            self.supply_date = None;
        }
        self.credit_on_receipt = self.credit_note && self.has_reverse_charge();
        if !self.credit_note
            && self.has_reverse_charge()
            && self.supply_date.is_none()
            && self.tax_point() != v::parse_date(&self.date)
        {
            self.supply_date = Some(self.date.clone());
        }
        // Received on its date, or claimed when received: nothing to keep.
        if self.received_on.as_deref().is_some_and(|r| r == self.date) {
            self.received_on = None;
        }
        let received = self.received();
        if self.vat_date.as_deref().and_then(v::parse_date).is_some_and(|c| Some(c) == received) {
            self.vat_date = None;
        }
    }

    /// The purchase as posted, which "corrections by adjusting entries only" keeps (docs/LEDGER.md "Corrections by
    /// adjusting entries"): everything but what never reaches the books or the VAT return (notes, project, custom
    /// fields, the Corporate Tax tags; tracking dimensions post with its costs, so they stay), the payment (paid date,
    /// method and bank account: the settlement, which bank matching and payment batches record as well, but whether the
    /// cash limit takes its input tax stays) and the link to a supplier profile.
    pub fn posted(&self) -> Value {
        let mut d = ExpenseData { custom_fields: Default::default(), ..self.clone() };
        (d.notes, d.project_id, d.deductibility, d.private_percent, d.connected_person) =
            (None, None, None, Decimal::ZERO, false);
        (d.paid_at, d.payment_method, d.paid_account, d.supplier_id, d.fx_source) = (None, None, None, None, None);
        (d.reversal, d.corrects, d.corrects_version) = (None, None, None);
        // A bill's due date, payments, how it is to be paid and a supplier's write-off notice are its settlement too;
        // the benefit record is a tag (its share posts). The supplier's office and the supply's checks are evidence.
        (d.due_date, d.payments, d.employee_benefit, d.bad_debt_notice) = (None, None, None, None);
        d.stock_by_payment = false;
        d.late_recovery = None; // a note on the returns, not on the purchase
        d.rate_unchecked = false;
        (d.intended_payment_method, d.paid_in_cash) = (None, false);
        (d.supplier_office, d.supply_check) = (None, None);
        // "1000" and "1000.00" are the same amount.
        for x in [&mut d.net_amount, &mut d.vat_amount, &mut d.recoverable_percent] {
            *x = x.normalize();
        }
        for l in &mut d.lines {
            (l.project_id, l.deductibility, l.employee_benefit) = (None, None, None);
            l.import_value = l.import_value.map(|v| v.normalize());
            for x in [&mut l.net_amount, &mut l.vat_amount, &mut l.recoverable_percent] {
                *x = x.normalize();
            }
        }
        d.import_value = d.import_value.map(|v| v.normalize());
        d.exchange_rate = d.exchange_rate.map(|r| r.normalize());
        let mut posted = serde_json::to_value(d).expect("expense serialises");
        // How it is paid is settlement, except where the cash limit then takes its input tax on its tax point.
        posted["cash_blocked"] = json!(self.cash_blocked());
        posted
    }

    /// The day a purchase paid when bought was paid: `paid_at`, else the day it entered the books (its date, or the
    /// later day its tax invoice was received: a payment never lands in a period that had no tax invoice for it).
    pub fn paid_date(&self) -> Option<Date> {
        self.paid_at.as_deref().and_then(v::parse_date).or_else(|| self.tax_point())
    }

    /// The Corporate Tax tag in force: client entertainment is the default for entertainment, by category or account.
    pub fn deductibility(&self) -> &str {
        let entertainment =
            || self.category == "entertainment" || self.account.as_deref() == Some(crate::ledger::acct::ENTERTAINMENT);
        match self.deductibility.as_deref() {
            Some(d) => d,
            None if entertainment() => "client_entertainment",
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
        if self.lines.len() > MAX_LINES {
            e.add("lines", "out_of_range");
        }
        let max = Decimal::from(1_000_000_000);
        // A line may deduct (a negative amount, e.g. an advance invoiced earlier); the document never goes negative.
        let min = if self.lines.is_empty() { Decimal::ZERO } else { -max };
        if self.lines.is_empty() {
            self.validate_line("", &mut e, min, max);
        }
        // The lines as given, before the cash limit (`parts`): it adds up amounts not checked yet, and it zeroes every
        // recoverable share at the tax point, while a payment by bank later recovers at the line's own share.
        let parts = if self.lines.is_empty() { Vec::new() } else { self.split() };
        for (i, (l, part)) in self.lines.iter().zip(&parts).enumerate() {
            let p = format!("lines.{i}.");
            e.text(&format!("{p}description"), &l.description, 1, 500);
            part.validate_line(&p, &mut e, min, max);
        }
        // An advance is money held with the supplier: one amount, no VAT, no cost, and paid (never a bill to pay
        // later: applied to a bill, its open balance would read as settled while 2000 still owed it).
        if self.category == "supplier_advance"
            && (!self.lines.is_empty()
                || self.treatment != "out_of_scope"
                || self.capitalize
                || self.credit_note
                || self.due_date.is_some())
        {
            e.add("category", "invalid");
        }
        e.opt("account", &self.account, is_code, "invalid");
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
        e.decimal("net_amount", self.net_amount, Decimal::ZERO, max, 2);
        let precision = parts.iter().map(Self::vat_precision).max().unwrap_or_else(|| self.vat_precision());
        e.decimal("vat_amount", self.vat_amount, Decimal::ZERO, max, precision);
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
        if self.intended_payment_method.as_deref().is_some_and(|m| !MONEY_METHODS.contains(&m)) {
            e.add("intended_payment_method", "invalid");
        }
        e.decimal("private_percent", self.private_percent, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
        let days = |d: Date, x: Date| (x - d).whole_days();
        let received = match (self.received_on.as_deref().map(v::parse_date), date) {
            (Some(None), _) => {
                e.add("received_on", "invalid_date");
                None
            }
            (Some(Some(r)), Some(d)) if r < d || days(d, r) > 366 * 5 => {
                e.add("received_on", "out_of_range"); // received before it was issued
                None
            }
            (r, d) => r.flatten().or(d),
        };
        let received = received.map(|r| self.supply_date.as_deref().and_then(v::parse_date).map_or(r, |s| s.max(r)));
        match (self.vat_date.as_deref().map(v::parse_date), received) {
            (None, _) => {}
            (Some(_), _) if self.credit_note => e.add("vat_date", "invalid"), // reduced when received (Art. 63(2))
            (Some(None), _) => e.add("vat_date", "invalid_date"),
            (Some(Some(c)), Some(r)) if c < r || days(r, c) > 366 * 5 => e.add("vat_date", "out_of_range"),
            _ => {}
        }
        // A supplier's tax invoice dates the supply at the latest (Decree-Law Art. 25(7)); goods imported or services
        // received from abroad are supplied when cleared or received (Art. 25(4), 48), possibly after the invoice.
        match (self.supply_date.as_deref().map(v::parse_date), date) {
            (None, _) => {}
            (Some(None), _) => e.add("supply_date", "invalid_date"),
            (Some(Some(s)), Some(d)) if (s > d && !self.has_reverse_charge()) || days(d, s).abs() > 366 * 5 => {
                e.add("supply_date", "out_of_range")
            }
            _ => {}
        }
        match (self.due_date.as_deref().map(v::parse_date), date) {
            (None, _) => {}
            (Some(None), _) => e.add("due_date", "invalid_date"),
            (Some(Some(due)), Some(d)) if due < d || days(d, due) > 366 * 5 => e.add("due_date", "out_of_range"),
            // Paid when bought (cash, card, an employee, a marketplace): never a bill to pay later.
            _ if self.payment_method.as_deref().is_some_and(|m| PAID_WHEN_BOUGHT.contains(&m)) => {
                e.add("due_date", "invalid")
            }
            _ => {}
        }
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
                None if self.class_id.is_none() => e.add("useful_life_months", "required"),
                Some(m) if !(1..=600).contains(&m) => e.add("useful_life_months", "out_of_range"),
                _ => {}
            }
            if start.is_some() {
                e.add("service_start", "invalid"); // an asset is depreciated, not spread as a prepayment
            }
        }
        e.finish()?;
        Ok(self.tax_point().expect("validated"))
    }

    /// The checks of one line (`prefix` "lines.{i}.") or of a one-line purchase (no prefix).
    fn validate_line(&self, prefix: &str, e: &mut Errors, min: Decimal, max: Decimal) {
        let f = |name: &str| format!("{prefix}{name}");
        if !CATEGORIES.contains(&self.category.as_str()) {
            e.add(f("category"), "invalid");
        }
        if !TREATMENTS.contains(&self.treatment.as_str()) {
            e.add(f("treatment"), if self.treatment.is_empty() { "required" } else { "invalid" });
        }
        if !ATTRIBUTIONS.contains(&self.attribution.as_str()) {
            e.add(f("attribution"), "invalid");
        }
        if !CUSTOMS.contains(&self.customs.as_str()) {
            e.add(f("customs"), "invalid");
        }
        e.opt(&f("account"), &self.account, is_code, "invalid");
        e.decimal(&f("net_amount"), self.net_amount, min, max, 2);
        e.decimal(&f("vat_amount"), self.vat_amount, min, max, self.vat_precision());
        if let Some(value) = self.import_value {
            e.decimal(&f("import_value"), value, min, max, 2);
            if value.is_sign_negative() != self.net_amount.is_sign_negative() && !value.is_zero() {
                e.add(f("import_value"), "out_of_range");
            }
        }
        if (!self.claims_vat() && !self.vat_amount.is_zero())
            || (self.vat_amount.is_sign_negative() != self.net_amount.is_sign_negative() && !self.vat_amount.is_zero())
        {
            e.add(f("vat_amount"), "out_of_range"); // zero-rated, exempt and out-of-scope purchases carry no VAT
        }
        // A linked marketplace credit may need a more precise rate to reverse the last
        // fil of input tax on a large fee (marketplaces::fee_share).
        let precision = if self.credit_note && self.payment_method.as_deref() == Some("marketplace") { 12 } else { 2 };
        e.decimal(&f("recoverable_percent"), self.recoverable_percent, Decimal::ZERO, Decimal::ONE_HUNDRED, precision);
        if self.deductibility.as_deref().is_some_and(|d| !DEDUCTIBILITY.contains(&d)) {
            e.add(f("deductibility"), "invalid");
        }
        if let Some(b) = &self.employee_benefit {
            if !BENEFIT_EXCEPTIONS.contains(&b.exception.as_str()) {
                e.add(f("employee_benefit.exception"), "invalid");
            }
            if b.policy_case.as_deref().is_some_and(|c| !POLICY_CASES.contains(&c)) {
                e.add(f("employee_benefit.policy_case"), "invalid");
            }
            e.opt_text(&f("employee_benefit.policy_file"), &b.policy_file, 200);
            if b.spouses > 4 || b.children > 30 {
                e.add(f("employee_benefit.children"), "out_of_range");
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct CashReview {
    pub aggregate: Vec<Uuid>,
    pub split: Vec<Uuid>,
    pub partial: Vec<Uuid>,
}

/// MD 256/2026 Arts. 3(2), 4(2). Review current supplies and earlier bills
/// whose cash share increased in this return. The date of supply determines
/// the twelve-month windows. Payment dates determine when to review them.
pub(crate) fn cash_review(
    history: &[StoredExpense],
    current: &[StoredExpense],
    period: impl Fn(Uuid) -> (Date, Date),
) -> CashReview {
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    let current: HashSet<_> = current.iter().map(|e| e.id).collect();
    let mut daily = BTreeMap::<Date, Decimal>::new();
    let mut cash = Vec::new();
    for e in history {
        let d = &e.data;
        let Some(day) = d.supply_day() else { continue };
        let (start, end) = period(e.id);
        // An advance counts on the supply to which it is applied.
        if day > end || d.category == "supplier_advance" {
            continue;
        }
        let amount = d.cash_value_aed(Some(end));
        if amount > Decimal::ZERO {
            *daily.entry(day).or_default() += amount;
            cash.push((day, e, amount, start));
        }
    }

    // One window per supply day. An older bill may put a *later* window
    // over the limit even when its own supply day is below the limit.
    let mut over = BTreeSet::new();
    let mut total = Decimal::ZERO;
    let mut first = daily.iter().peekable();
    for (&day, amount) in &daily {
        total += amount;
        let from = add_months(day, -12);
        while let Some((_, old)) = first.next_if(|(d, _)| **d <= from) {
            total -= old;
        }
        if total > CASH_LIMIT_YEAR {
            over.insert(day);
        }
    }
    let mut review = CashReview::default();
    for &(day, e, mine, start) in &cash {
        let d = &e.data;
        let earlier = !current.contains(&e.id);
        if earlier && d.cash_value_aed(start.previous_day()) >= mine || !d.claims_input_tax() {
            continue;
        }
        // A bill first recovered this period can also change a window
        // ending in a previous period when its supply predates receipt.
        if over.contains(&day)
            || (earlier || day < start) && over.range(day..).next().is_some_and(|end| add_months(*end, -12) < day)
        {
            review.aggregate.push(e.id);
        }
        if mine > CASH_LIMIT {
            continue;
        }
        if d.value_aed() > CASH_LIMIT {
            review.partial.push(e.id);
        }
        let same = |o: &ExpenseData| match (d.supplier_id, o.supplier_id) {
            (Some(a), Some(b)) => a == b,
            _ => crate::suppliers::same(
                d.supplier_trn.as_deref(),
                &d.supplier_name,
                o.supplier_trn.as_deref(),
                &o.supplier_name,
            ),
        };
        let nearby: Decimal = cash
            .iter()
            .filter(|(other, bill, _, _)| (*other - day).whole_days().abs() <= 30 && same(&bill.data))
            .map(|(_, _, amount, _)| amount)
            .sum();
        if nearby > CASH_LIMIT {
            review.split.push(e.id);
        }
    }
    review
}

/// Lines of one purchase at most.
pub const MAX_LINES: usize = 200;

/// A four-digit ledger code (`ledger::check_accounts` checks the chart has it).
fn is_code(s: &str) -> bool {
    s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()) && !s.starts_with('0')
}

/// Employee benefits recover input tax only under an exception (Executive Regulation Art. 53(1)(c)): without one
/// the recoverable share is 0; other categories carry no benefit record.
fn benefit_rule(
    category: &str,
    benefit: &mut Option<EmployeeBenefit>,
    recoverable: &mut Decimal,
    on: Option<Date>,
    days: Option<i64>,
) {
    if category != "employee_benefits" {
        *benefit = None;
        return;
    }
    let b = benefit.get_or_insert_with(EmployeeBenefit::default);
    b.policy_file = b.policy_file.take().map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
    if b.exception != "contract_or_policy" {
        (b.policy_case, b.no_cash_alternative) = (None, false);
    }
    if b.exception != "health_insurance" {
        (b.spouses, b.children) = (0, 0);
    }
    if on.is_none_or(|on| b.assess(on, days).is_err()) {
        *recoverable = Decimal::ZERO;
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
    /// Under "defer input VAT until verified" (B177): its box 9 input tax is out of the returns from its tax point until
    /// the release day (`None`: still deferred). Set by `filings::deferrals` where returns and the books are worked out.
    pub deferral: Option<Deferral>,
    /// The company's `ledger::Rules::credited` for input VAT and stock clearings.
    pub(crate) rules_from: Option<time::Date>,
}

impl StoredExpense {
    /// In the books: approved (or approvals off) and not reversed.
    pub fn booked(&self) -> bool {
        self.approval.is_none() && self.data.reversal.is_none()
    }

    /// A bill (or a supplier credit note) settled by the payments recorded on it: one with a due date, or an open
    /// bill brought over from another app. Any other purchase is paid when bought (`paid_at`, else its date).
    pub fn is_bill(&self) -> bool {
        self.imported.is_some() || self.data.due_date.is_some()
    }

    /// What it asks to be paid in its currency: an open bill brought over owes its net and VAT, as its opening
    /// balance holds them.
    pub fn payable_amount(&self) -> Decimal {
        let d = &self.data;
        if self.imported.is_some() { d.net_amount + d.vat_amount } else { d.gross() }
    }

    /// What is still owed on a bill (still to come back on a supplier credit note, still to apply of an advance),
    /// in its currency.
    pub fn open_balance(&self) -> Decimal {
        round2(self.payable_amount() - self.data.paid().iter().map(|p| p.amount).sum::<Decimal>())
    }

    /// The day `open`, what is still owed at the end of `as_of`, fell due: retention from its release
    /// (`invoices::fell_due`), the rest on the bill's due date.
    pub(crate) fn due_on(&self, open: Decimal, as_of: Date) -> Option<Date> {
        let due = self.data.due_date.as_deref().and_then(v::parse_date)?;
        let paid = self.data.paid();
        let released = paid.iter().filter(|p| p.method == "retention" && p.amount < Decimal::ZERO);
        let released = released.filter_map(|p| Some((v::parse_date(&p.date).filter(|d| *d <= as_of)?, -p.amount)));
        Some(crate::invoices::fell_due(due, released.collect(), open))
    }

    /// The day a bill was settled: its last payment once nothing is left; a purchase paid when bought, `paid_at`.
    pub fn settled_on(&self) -> Option<Date> {
        if !self.is_bill() {
            return self.data.paid_date();
        }
        if !self.open_balance().is_zero() {
            return None;
        }
        self.data.paid().iter().filter_map(|p| v::parse_date(&p.date)).max()
    }

    /// For lock checks include potential residual changes even before the period's rate is known.
    fn vat_dates_at_risk(&self) -> Vec<InputVatChange> {
        let [box9, box10] = self.data.residual_by_box();
        self.input_vat_changes_with((box9, box10))
    }

    /// How the input tax a bill recovered at its tax point changes later, each change in the return of its day (docs/
    /// TAX-FILING.md "Unpaid bills and cash payments"). Derived from the bill's payments, due date and notice every
    /// time, never stored, so working a return out again never repeats one:
    /// - still unpaid six months after the due date, the input tax on the unpaid share is taken back on the first day
    ///   after them (Executive Regulation Art. 54(2), `unpaid_reduced_on`);
    /// - a supplier's write-off notice takes back the input tax on what it wrote off from its day (Decree-Law Art.
    ///   64(2)-(3)), never twice with the above;
    /// - what is paid later is recovered again on the day it is paid (VATP017; FTA VAT Returns User Guide, box 9);
    /// - a payment in cash that takes the value paid in cash above `CASH_LIMIT`, or a payment another way that brings
    ///   it back under, takes the input tax back or recovers it on its day (Art. 54(3)).
    ///
    /// Each happens on the tax point at the earliest, on a bill brought over after the cut-over. What the previous app had
    /// taken back by then (`vat_taken_back`) is held from the start: never taken back twice, recovered here as it is paid.
    pub fn input_vat_changes(&self) -> Vec<InputVatChange> {
        self.input_vat_changes_with(Default::default())
    }

    /// The return and accrual books also know how much residual VAT the original period
    /// recovered in boxes 9 and 10 (Executive Regulation Arts. 54(2), 55(7), VATP017).
    pub(crate) fn input_vat_changes_with(&self, residual: (Decimal, Decimal)) -> Vec<InputVatChange> {
        let changes = self.changes_by_rule(residual, true);
        // Days before the rule for bills brought over keep what their books and returns were closed with.
        let from = self.imported.and_then(|cut| self.rules_from.filter(|from| Some(*from) > cut.next_day()));
        let Some(from) = from.filter(|_| self.data.vat_taken_back.is_none()) else { return changes };
        let before = self.changes_by_rule(residual, false).into_iter().filter(|c| c.date < from);
        before.chain(changes.into_iter().filter(|c| c.date >= from)).collect()
    }

    /// `current`: a bill brought over holds from the start what the previous app had taken back; by the rule before
    /// (`ledger::Rules::credited`), one whose six months had ended by the cut-over was left to the previous app whole.
    fn changes_by_rule(&self, residual: (Decimal, Decimal), current: bool) -> Vec<InputVatChange> {
        let d = &self.data;
        // A reversed bill keeps its changes: the reversal undoes them on their own days (`ledger::derive`). A purchase
        // paid when bought changes only while its input tax is deferred until verified (`deferral`, box 9 only).
        if self.approval.is_some() || d.credit_note || (!self.is_bill() && self.deferral.is_none()) {
            return Vec::new();
        }
        let Some(tp) = d.tax_point() else { return Vec::new() };
        let first = self.imported.filter(|_| current).and_then(Date::next_day).map_or(tp, |day| day.max(tp));
        let mut vat = [Decimal::ZERO; 2];
        for (p, amount) in d.input_vat_lines(residual) {
            vat[usize::from(p.self_assessed())] += amount;
        }
        let [v9, v10] = vat;
        let payable = self.payable_amount();
        if (v9.is_zero() && v10.is_zero()) || payable <= Decimal::ZERO {
            return Vec::new();
        }
        // A cheque counts when the bank pays it; returned, neither it nor its return does. Retention held back (B151)
        // is not due until released: released, it is unpaid for the six-month rule only six months after its release,
        // as the rest is after the due date (the agreed date for payment of the retained part is its release). A
        // supplier's write-off counts it as owed from its release (Decree-Law Art. 64(2)).
        let dated = |p: &BillPayment, six: bool| match p.method.as_str() {
            "retention" if six && p.amount < Decimal::ZERO => v::parse_date(&p.date).map(unpaid_reduced_on),
            _ => p.money_day(),
        };
        let reduced_on = d.due_date.as_deref().and_then(v::parse_date).map(unpaid_reduced_on);
        // The part a cheque pays has the date on it, if it was handed over before the bill's own six months ended, and until
        // it comes back. Walk back to pair each holding with its own return, leaving earlier collections and fresh
        // presentations separate (cheques::live).
        let mut returned = std::collections::HashMap::new();
        let instalments: Vec<_> = d
            .paid()
            .iter()
            .rev()
            .filter_map(|p| {
                let id = p.cheque?;
                let day = v::parse_date(&p.date)?;
                if p.amount < Decimal::ZERO {
                    returned.insert(id, day);
                    return None;
                }
                if day >= reduced_on? {
                    return None;
                }
                let mut until = unpaid_reduced_on(v::parse_date(p.cheque_date.as_deref()?)?);
                if p.cleared.is_none()
                    && let Some(back) = returned.get(&id)
                {
                    until = until.min(*back);
                }
                Some((until, p.money_day(), p.amount))
            })
            .collect();
        let unpaid = |t: Date, six: bool| {
            let paid: Decimal =
                d.paid().iter().filter(|p| dated(p, six).is_some_and(|x| x <= t)).map(|p| p.amount).sum();
            // The bill's own deadline applies to all of it. Until a later cheque deadline only the
            // uncleared share waits, so a collection never counts twice.
            let waiting: Decimal = instalments
                .iter()
                .filter(|(until, paid, _)| six && t < *until && paid.is_none_or(|day| t < day))
                .map(|x| x.2)
                .sum();
            (payable - paid - waiting).max(Decimal::ZERO)
        };
        let reduced_on = reduced_on.filter(|r| current || self.imported.is_none_or(|cut| *r > cut));
        // Of what a bill brought over still asked, the part whose input tax the previous app had taken back.
        let taken = match (self.imported, d.vat_taken_back) {
            (None, _) => Decimal::ZERO,
            (_, Some(tax)) => (payable * tax / (v9 + v10)).clamp(Decimal::ZERO, payable),
            (Some(cut), None) if reduced_on.is_some_and(|r| r <= cut) => payable,
            _ => Decimal::ZERO,
        };
        let notice = d.bad_debt_notice.as_ref().and_then(|n| Some((v::parse_date(&n.date)?, n.amount)));
        // The share of the input tax taken back on `t`, and whether the cash limit takes it then.
        let corrections: Vec<_> =
            d.paid().iter().filter_map(|p| Some((p.money_day()?, p.amount, p.credited_vat?))).collect();
        let original_residual = d.residual_by_box();
        let unpaid_share = |t: Date| {
            let six = if reduced_on.is_some_and(|r| t >= r) { unpaid(t, true) } else { Decimal::ZERO };
            let written_off = notice.filter(|(on, _)| t >= *on).map_or(Decimal::ZERO, |(_, a)| a.min(unpaid(t, false)));
            let mut gross = payable;
            let mut remaining = vat;
            for (_, amount, tax) in corrections.iter().filter(|(on, _, _)| *on <= t) {
                gross -= *amount;
                for b in 0..2 {
                    remaining[b] -= tax[0][b];
                    if !original_residual[b].is_zero() {
                        remaining[b] -= tax[1][b] * [residual.0, residual.1][b] / original_residual[b];
                    }
                    remaining[b] = remaining[b].max(Decimal::ZERO);
                }
            }
            let owed = six.max(written_off).max(taken.min(unpaid(t, false)));
            let share = if gross > Decimal::ZERO { owed / gross } else { Decimal::ZERO };
            (remaining, share)
        };
        let recovers = |t: Date| if d.cash_value_aed(Some(t)) > CASH_LIMIT { Decimal::ZERO } else { Decimal::ONE };
        let at_tax_point = recovers(tp);
        // The supplier's share stays held until release (B177). A six-month take-back
        // inside that window must not move that share twice.
        let window = self.deferral.as_ref();
        let deferred = |t: Date| window.is_some_and(|w| w.from <= t && w.until.is_none_or(|u| t < u));
        let (deferred_from, released_on) = window.map_or((None, None), |w| (Some(w.from), w.until));
        let credits = window.map_or(&[][..], |w| &w.credits[..]);
        let credited = |t: Date| credits.iter().filter(|c| c.0 <= t).map(|c| c.1).sum::<Decimal>();
        // The supplier's residual share: what the period recovered of the purchase in box 9, less any VAT paid at customs.
        let residual_supplier = || {
            let standard: Decimal =
                d.split().iter().filter(|p| p.treatment == "standard").map(|p| p.totals().residual_vat_aed).sum();
            let box9 = d.residual_by_box()[0];
            if box9.is_zero() { Decimal::ZERO } else { round2(residual.0 * standard / box9) }
        };
        let supplier =
            window.map_or(Decimal::ZERO, |w| w.amount.unwrap_or_else(|| d.supplier_input_vat() + residual_supplier()));
        let days: std::collections::BTreeSet<Date> =
            [Some(first), reduced_on, notice.map(|n| n.0), deferred_from, released_on]
                .into_iter()
                .flatten()
                .chain(d.paid().iter().flat_map(|p| [dated(p, true), dated(p, false)]).flatten())
                .chain(instalments.iter().map(|x| x.0))
                .chain(credits.iter().map(|c| c.0))
                .map(|t| t.max(first))
                .collect();
        // What 1310 holds and what moved from the cost to 1300, by box: changes are their differences, so the rounding
        // of each state never adds up to a cent left over.
        let held_before = |vat: Decimal| round2(vat * taken / payable);
        let (mut held, mut moved) = ((held_before(v9), held_before(v10)), (Decimal::ZERO, Decimal::ZERO));
        let mut out = Vec::new();
        for t in days {
            let k = recovers(t);
            let ([left9, left10], f) = unpaid_share(t);
            let left9 = (left9 - credited(t)).max(Decimal::ZERO);
            // Verification concerns only supplier tax. Customs VAT follows the
            // ordinary rules even while the supplier's share is suspended.
            // The supplier can defer only the VAT left after a linked credit.
            let supplier = if left9 < v9 { supplier.min(left9) } else { supplier };
            let held9 = if deferred(t) { supplier + (left9 - supplier) * f } else { left9 * f };
            let now_held = (round2(held9 * k), round2(left10 * k * f));
            let now_moved = (v9 * (k - at_tax_point), v10 * (k - at_tax_point));
            let (cost9, cost10) = (now_moved.0 - moved.0, now_moved.1 - moved.1);
            let (susp9, susp10) = (now_held.0 - held.0, now_held.1 - held.1);
            let (box9, box10) = (cost9 - susp9, cost10 - susp10);
            let (suspended, cost) = (susp9 + susp10, cost9 + cost10);
            (held, moved) = (now_held, now_moved);
            if suspended.is_zero() && cost.is_zero() {
                continue;
            }
            let deferring = deferred_from == Some(t) && deferred(t) && suspended > Decimal::ZERO;
            if deferring && !cost.is_zero() {
                // A bill the cash limit took, paid another way on the day its deferral starts (`cash_released_on`): what
                // the limit gives back and what is deferred, apart, so its filed return records the deferral.
                let zero = Decimal::ZERO;
                out.push(InputVatChange { date: t, reason: "cash", box9: cost9, box10: cost10, suspended: zero, cost });
                let (box9, box10) = (zero - susp9, zero - susp10); // never a negative zero in the return
                out.push(InputVatChange { date: t, reason: "deferred", box9, box10, suspended, cost: zero });
                continue;
            }
            let reason = match () {
                _ if !cost.is_zero() => "cash",
                _ if released_on == Some(t) && suspended < Decimal::ZERO => "released",
                _ if deferring => "deferred",
                _ if suspended < Decimal::ZERO && credits.iter().any(|c| c.0.max(first) == t) => "credited",
                _ if suspended < Decimal::ZERO => "paid",
                _ if notice.is_some_and(|(on, _)| on.max(first) == t) => "bad_debt",
                _ => "unpaid",
            };
            out.push(InputVatChange { date: t, reason, box9, box10, suspended, cost });
        }
        out
    }
}

/// `SELECT` list of a stored expense, with the day its company moved to recorded bill payments (`upgrade`).
const COLUMNS: &str = "id, data, attachment_type, approval, ever_booked, submitted_by, approval_enc, imported_cutover, \
    created_at, updated_at, (SELECT bills_open_from FROM companies c WHERE c.id = expenses.company_id) AS bills_open_from, \
    (SELECT ledger_rules2_from FROM companies c WHERE c.id = expenses.company_id) AS rules_from";

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<StoredExpense> {
    let id: Uuid = r.get("id");
    let imported: Option<Date> = r.get("imported_cutover");
    let mut data: ExpenseData = open_doc(&ctx.dek, "expenses", id, r.get::<Vec<u8>, _>("data").as_slice())?;
    data.upgrade(id, imported.is_some(), r.get("bills_open_from"));
    Ok(StoredExpense {
        id,
        data,
        attachment_type: r.get("attachment_type"),
        approval: r.get("approval"),
        ever_booked: r.get("ever_booked"),
        submitted_by: r.get("submitted_by"),
        decision: r
            .get::<Option<Vec<u8>>, _>("approval_enc")
            .map(|b| open_doc(&ctx.dek, "expenses-approval", id, &b))
            .transpose()?,
        imported,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
        deferral: None,
        rules_from: r.get("rules_from"),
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
    let mut list = load(&st.db, ctx, from, to, false, None).await?;
    date_advances(&st.db, ctx, &mut list).await?;
    date_cheques(&st.db, ctx, &mut list).await?;
    Ok(list)
}

/// Lock selected purchases in a stable order before checking their billing links.
pub(crate) async fn lock_for_billing(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
) -> AppResult<Vec<StoredExpense>> {
    sqlx::query("SELECT id FROM expenses WHERE company_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
    load(tx, ctx, None, None, false, Some(ids)).await
}

/// Booked expenses with these ids, whatever their date (the purchases behind fixed assets).
pub async fn load_ids(st: &AppState, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<Vec<StoredExpense>> {
    let mut list = load_ids_in(&st.db, ctx, ids).await?;
    date_advances(&st.db, ctx, &mut list).await?;
    date_cheques(&st.db, ctx, &mut list).await?;
    Ok(list)
}

/// An advance applied before its day was kept with the application (`BillPayment::paid_on`) says it itself.
pub(crate) async fn date_advances(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    bills: &mut [StoredExpense],
) -> AppResult<()> {
    let undated = bills.iter().flat_map(|e| e.data.paid()).filter(|p| p.method == "advance" && p.paid_on.is_none());
    let ids: Vec<Uuid> = undated.filter_map(|p| p.applied_with).collect();
    if !ids.is_empty() {
        take_days(bills, &load(db, ctx, None, None, true, Some(&ids)).await?);
    }
    Ok(())
}

/// The date on the register's cheque for a payment recorded before payments kept it (`BillPayment::cheque_date`), where
/// the bill's own six months end on an open day: a closed one keeps what it reported.
async fn date_cheques(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, bills: &mut [StoredExpense]) -> AppResult<()> {
    let mut undated = Vec::new();
    for e in bills {
        let end = e.data.due_date.as_deref().and_then(v::parse_date).map(unpaid_reduced_on);
        if end.is_some_and(|end| e.rules_from.is_none_or(|from| end >= from)) {
            let payments = e.data.payments.iter_mut().flatten();
            undated.extend(
                payments.filter(|p| p.cheque.is_some() && p.cheque_date.is_none() && !p.amount.is_sign_negative()),
            );
        }
    }
    if undated.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = undated.iter().filter_map(|p| p.cheque).collect();
    let dates: Vec<(Uuid, Date)> =
        sqlx::query_as("SELECT id, cheque_date FROM cheques WHERE company_id = $1 AND id = ANY($2)")
            .bind(ctx.id)
            .bind(&ids)
            .fetch_all(db)
            .await?;
    for p in undated {
        p.cheque_date = dates.iter().find(|x| Some(x.0) == p.cheque).map(|x| x.1.to_string());
    }
    Ok(())
}

/// `date_advances` from the advances read.
pub(crate) fn take_days(bills: &mut [StoredExpense], advances: &[StoredExpense]) {
    let payments = bills.iter_mut().flat_map(|e| e.data.payments.iter_mut().flatten());
    for p in payments.filter(|p| p.method == "advance" && p.paid_on.is_none()) {
        let advance = advances.iter().find(|a| p.applied_with == Some(a.id));
        p.paid_on = advance.and_then(|a| a.data.paid_date()).map(|d| d.to_string());
    }
}

/// `load_ids` as the caller's connection (or open transaction) sees them.
pub(crate) async fn load_ids_in(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    ids: &[Uuid],
) -> AppResult<Vec<StoredExpense>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    load(db, ctx, None, None, false, Some(ids)).await
}

/// `load_range` up to `to` for rules that look back over older purchases (`filings::vat_inputs`): one that cannot be
/// read (a wrong key, damaged data) does not stop them; its id is returned beside the others.
pub async fn load_readable(st: &AppState, ctx: &CompanyCtx, to: Date) -> AppResult<(Vec<StoredExpense>, Vec<Uuid>)> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval IS NULL AND date <= $2 \
         ORDER BY date DESC, created_at DESC"
    )))
    .bind(ctx.id)
    .bind(to)
    .fetch_all(&st.db)
    .await?;
    let (mut read, mut unreadable) = (Vec::new(), Vec::new());
    for r in &rows {
        match decode(ctx, r) {
            Ok(e) if e.data.reversal.is_none() => read.push(e),
            Ok(_) => {}
            Err(_) => unreadable.push(r.get("id")),
        }
    }
    date_cheques(&st.db, ctx, &mut read).await?;
    Ok((read, unreadable))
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
    let mut list = load(&st.db, ctx, from, to, true, None).await?;
    date_cheques(&st.db, ctx, &mut list).await?;
    Ok(list)
}

async fn load(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    from: Option<Date>,
    to: Option<Date>,
    all: bool,
    ids: Option<&[Uuid]>,
) -> AppResult<Vec<StoredExpense>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND ($4 OR approval IS NULL) \
         AND ($2::date IS NULL OR date >= $2) AND ($3::date IS NULL OR date <= $3) AND ($5::uuid[] IS NULL OR id = ANY($5)) ORDER BY date DESC, created_at DESC"
    )))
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

/// Which of these purchases pay for the receipts linked to them, or will once approved: a deleted, reversed or rejected
/// one leaves them owed.
pub(crate) async fn standing(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    ids: &[Uuid],
) -> AppResult<std::collections::HashSet<Uuid>> {
    let list = load(db, ctx, None, None, true, Some(ids)).await?;
    let stands = |e: &StoredExpense| e.data.reversal.is_none() && e.approval.as_deref() != Some("rejected");
    Ok(list.iter().filter(|e| stands(e)).map(|e| e.id).collect())
}

/// Expenses waiting for approval or rejected, newest first (the approval queue; not expected bills).
pub async fn awaiting(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<StoredExpense>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval IN ('pending', 'rejected') \
         ORDER BY date DESC, created_at DESC LIMIT 500"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

/// A liability that falls in this period, with the input claim in a later period. The purchase itself
/// is selected by its recovery day everywhere else.
pub(crate) async fn earlier_liabilities(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
) -> AppResult<Vec<StoredExpense>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval IS NULL \
         AND liability_on BETWEEN $2 AND $3 AND date > $3 AND imported_cutover IS NULL ORDER BY liability_on, id"
    )))
    .bind(ctx.id)
    .bind(from)
    .bind(to)
    .fetch_all(&st.db)
    .await?;
    let mut due = Vec::new();
    for row in &rows {
        let e = decode(ctx, row)?;
        if e.data.reversal.is_none() {
            due.push(e);
        }
    }
    Ok(due)
}

/// Ids of expenses dated in `[from, to]` that wait for approval (a filing check).
pub async fn pending_ids(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval = 'pending' \
         AND (date BETWEEN $2 AND $3 OR liability_on BETWEEN $2 AND $3) ORDER BY date",
    )
    .bind(ctx.id)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?)
}

/// Purchases dated after `day`, in the books or waiting for approval, neither reversed nor brought over (a filing check).
pub(crate) async fn dated_after(st: &AppState, ctx: &CompanyCtx, day: Date) -> AppResult<Vec<Uuid>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND date > $2 \
         AND imported_cutover IS NULL AND (approval IS NULL OR approval = 'pending') ORDER BY date"
    )))
    .bind(ctx.id)
    .bind(day)
    .fetch_all(&st.db)
    .await?;
    Ok(rows.iter().filter_map(|r| decode(ctx, r).ok()).filter(|e| e.data.reversal.is_none()).map(|e| e.id).collect())
}

/// A bill, credit note and debit note can use separate numbering series.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Document<'a> {
    pub trn: Option<&'a str>,
    pub name: &'a str,
    pub number: Option<&'a str>,
    pub credit: bool,
    pub debit: bool,
}

/// Shared by manual entry, imports and received e-invoices (FTA checklist 2.17).
pub(crate) fn same_document(a: Document<'_>, b: Document<'_>) -> bool {
    a.credit == b.credit
        && a.debit == b.debit
        && matches!((a.number, b.number), (Some(x), Some(y)) if !x.trim().is_empty() && v::fold(x) == v::fold(y))
        && crate::suppliers::same(a.trn, a.name, b.trn, b.name)
}

pub(crate) fn document_of(d: &ExpenseData) -> Document<'_> {
    Document {
        trn: d.supplier_trn.as_deref(),
        name: &d.supplier_name,
        number: d.document_number.as_deref(),
        credit: d.credit_note,
        debit: d.debit_note,
    }
}

pub(crate) fn same_purchase(a: &ExpenseData, b: &ExpenseData) -> bool {
    same_document(document_of(a), document_of(b))
}

pub(crate) fn recorded_purchase(all: &[StoredExpense], d: &ExpenseData, except: Option<Uuid>) -> Option<Uuid> {
    all.iter().find(|e| Some(e.id) != except && e.data.reversal.is_none() && same_purchase(d, &e.data)).map(|e| e.id)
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
    if let Some(id) = recorded_purchase(&all, d, except) {
        return Err(AppError::conflict(
            "duplicate",
            format!("A purchase with this supplier and document number is already recorded: {id}"),
        ));
    }
    Ok(())
}

/// `409 document_used` naming the living purchase `other`: a received document belongs to one at a time.
pub(crate) async fn ensure_gone(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, other: Option<Uuid>) -> AppResult<()> {
    let Some(id) = other else { return Ok(()) };
    match load(tx, ctx, None, None, true, Some(&[id])).await?.first() {
        Some(e) => Err(AppError::conflict(
            "document_used",
            format!(
                "Its receipt or e-invoice belongs to another purchase now ({id}). Delete that one first: {} · {}",
                e.data.supplier_name, e.data.date
            ),
        )),
        None => Ok(()),
    }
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
    #[serde(flatten, deserialize_with = "filled")]
    pub data: ExpenseData,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub allow_duplicate: bool,
    /// A bill to pay later: without a due date it is due on the supplier's payment terms (else on its date).
    #[serde(default)]
    pub pay_later: bool,
}

/// `frozen`: corrections by adjusting entries only applies to it (posted, the setting on): only the fields
/// `ExpenseData::posted` leaves out can change.
/// `residual`: what the purchase's own VAT period recovered of its residual input tax (`vat_context`).
fn out(e: &StoredExpense, residual: (Decimal, Decimal), locked: bool, frozen: bool) -> Value {
    let mut v = serde_json::to_value(&e.data).expect("expense serialises");
    let o = v.as_object_mut().expect("object");
    o.insert("id".into(), json!(e.id));
    o.insert("has_attachment".into(), json!(e.attachment_type.is_some()));
    o.insert("attachment_type".into(), json!(e.attachment_type));
    o.insert("totals".into(), json!(e.data.totals()));
    o.insert("tax_point".into(), json!(e.data.tax_point().map(|d| d.to_string())));
    // The cash limit took its input tax at the tax point; later changes of what it recovers (`input_vat_changes`).
    o.insert("cash_blocked".into(), json!(e.data.cash_blocked()));
    o.insert("input_vat_changes".into(), json!(e.input_vat_changes_with(residual)));
    if e.is_bill() {
        // A bill's paid date is the payment that settled it, and the account it left from.
        let settled = e.settled_on();
        let last = e.data.paid().iter().rev().find(|p| p.ledger_account().is_some()).filter(|_| settled.is_some());
        o.insert("paid_at".into(), json!(settled.map(|d| d.to_string())));
        o.insert("paid_account".into(), json!(last.and_then(|p| p.account.clone())));
        // Reversed, it is out of the books: nothing is due on it.
        let open = if e.data.reversal.is_some() { round2(Decimal::ZERO) } else { e.open_balance() };
        o.insert("open_balance".into(), json!(open));
        o.insert("retention_held".into(), json!(retention_held(e))); // B151: in retention payable until released
        let today = crate::invoices::today();
        let overdue = open > Decimal::ZERO && e.due_on(open, today).is_some_and(|d| d < today);
        o.insert("overdue".into(), json!(overdue));
    } else if e.data.category == "supplier_advance" {
        o.insert("open_balance".into(), json!(e.open_balance())); // what is left to apply
    }
    o.insert("locked".into(), json!(locked));
    o.insert("adjusting_only".into(), json!(e.imported.is_some() || (frozen && e.booked())));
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
        .route("/api/companies/{cid}/expenses/{id}/confirm", post(confirm))
        .route("/api/companies/{cid}/expenses/{id}/payments", post(add_payment))
        .route("/api/companies/{cid}/expenses/{id}/retention", post(hold_retention))
        .route("/api/companies/{cid}/expenses/{id}/retention/release", post(release_retention))
        .route("/api/companies/{cid}/expenses/{id}/payments/{pid}", axum::routing::delete(delete_payment))
        .route("/api/companies/{cid}/expenses/{id}/apply-credit", post(apply_credit))
        .route("/api/companies/{cid}/expenses/{id}/bad-debt-notice", post(record_notice).delete(remove_notice))
        .route(
            "/api/companies/{cid}/expenses/{id}/late-recovery",
            post(mark_late_recovery).delete(unmark_late_recovery),
        )
        .route("/api/companies/{cid}/expenses/{id}/attachment", put(put_attachment).get(get_attachment))
        .route("/api/companies/{cid}/expenses/{id}/attachments", get(list_versions))
        .route("/api/companies/{cid}/expenses/{id}/attachments/{version}", get(get_version))
}

#[derive(Deserialize)]
struct Range {
    from: Option<String>,
    to: Option<String>,
}

// Derived from the sealed membership on the supplier's date (`vat_group::Group::internal_purchase`), so the client
// cannot set the flag.
fn tagged(mut value: Value, ctx: &CompanyCtx, data: &ExpenseData, group: Option<&crate::vat_group::Group>) -> Value {
    if let Some(g) = group
        && g.internal_purchase(ctx.id, data)
    {
        value["intra_group"] = json!(true);
    }
    value
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<Range>) -> AppResult<Json<Vec<Value>>> {
    let parse = |s: &Option<String>, f: &'static str| {
        s.as_deref().map(|d| v::parse_date(d).ok_or_else(|| AppError::field(f, "invalid_date"))).transpose()
    };
    let (from, to) = (parse(&q.from, "from")?, parse(&q.to, "to")?);
    let closed = filings::filed_vat_periods(&st.db, ctx.id).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    let mut all = load_range_all(&st, &ctx, from, to).await?;
    let residual = vat_context(&st, &ctx, &mut all).await?;
    let locked = |e: &StoredExpense| {
        let day = e.data.earlier_liability().or_else(|| e.data.tax_point());
        day.is_some_and(|d| closed.iter().any(|(a, b)| *a <= d && d <= *b))
    };
    let g = crate::vat_group::load(&st, &ctx).await?;
    let shown = |e: &StoredExpense| tagged(out(e, residual.of(e.id), locked(e), frozen), &ctx, &e.data, g.as_ref());
    Ok(Json(all.iter().map(shown).collect()))
}

pub async fn load_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<StoredExpense> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut e = decode(ctx, &r)?;
    date_advances(&st.db, ctx, std::slice::from_mut(&mut e)).await?;
    date_cheques(&st.db, ctx, std::slice::from_mut(&mut e)).await?;
    Ok(e)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    one(&st, &ctx, id).await.map(Json)
}

pub(crate) async fn one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let mut e = load_one(st, ctx, id).await?;
    let locked = filings::is_locked(&st.db, ctx.id, e.data.earlier_liability().or_else(|| e.data.tax_point())).await?;
    let v = shown(st, ctx, &mut e, locked, filings::adjusting_only(&st.db, ctx.id).await?).await?;
    Ok(tagged(v, ctx, &e.data, crate::vat_group::load(st, ctx).await?.as_ref()))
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
) -> AppResult<(StoredExpense, crate::db::Tx)> {
    ensure_enterable(st, ctx, &data, None).await?;
    crate::ledger::check_accounts(st, ctx, &mut data, None).await?;
    (data.corrects, data.corrects_version) = (None, None); // only `reverse` enters a corrected copy
    if !filings::purchase_registration(st, ctx).await?(date) {
        data.recover_nothing();
    }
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
    data.capitalize_residual = data.capitalize;
    data.stock_by_payment = true;
    data.reversal = None; // a new purchase is in the books until `reverse` takes it out
    if data.corrects.is_none() {
        data.supply_check = None; // recorded by `verification` only; a correction keeps the corrected one's (`corrected`)
    }
    data.plan_as_bill(crate::invoices::today());
    // Recorded afterwards only (`change_payments`, `record_notice`, `vouchers.rs`), never taken from a body.
    (data.payments, data.bad_debt_notice, data.voucher, data.late_recovery) = (Some(Vec::new()), None, None, None);
    data.vat_taken_back = None; // of a bill brought over only (`opening.rs`)
    crate::ledger::hold_lease(conn, ctx, &data).await?;
    crate::suppliers::link_new(&mut *conn, ctx, &mut data).await?;
    let id = Uuid::now_v7();
    // Every version of a purchase goes into the posting chain (B159).
    let sealed = crate::chain::seal(&mut *conn, ctx, "expenses", id, &data).await?;
    let r = sqlx::query(
        "INSERT INTO expenses (id, company_id, date, data, attachment_enc, attachment_type, approval, submitted_by, liability_on) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING created_at, updated_at, \
         (SELECT ledger_rules2_from FROM companies WHERE id = $2) AS rules_from",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(date)
    .bind(sealed)
    .bind(file.map(|(b, _)| crypto::encrypt(&ctx.dek, format!("expenses-file:{id}").as_bytes(), b)))
    .bind(file.map(|(_, m)| m.to_string()))
    .bind(&approval)
    .bind(submitted_by)
    .bind(data.earlier_liability())
    .fetch_one(&mut *conn)
    .await?;
    // Every new purchase, whatever made it: in the trail with it; one an accountant typed in stays out of the review
    // queue.
    ctx.audit_tx(&mut *conn, "expense.created", json!({ "expense_id": id, "approval": approval })).await?;
    crate::review::consider_in(&mut *conn, ctx, "expense", id, None).await?;
    // A corrected copy takes over the movement of what it corrects once that is reversed (`reverse_tx`).
    if data.corrects.is_none() {
        movements(conn, ctx, id, None, Some(&data)).await?;
    }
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
        deferral: None,
        rules_from: r.get("rules_from"),
    })
}

/// Webhook and approvers' notice for a committed new expense.
pub async fn inserted(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) {
    let event = json!({ "object": "expense", "id": e.id, "status": e.approval.as_deref().unwrap_or("recorded") });
    crate::webhooks::emit(st, ctx.id, "expense.created", event).await;
    if e.approval.as_deref() == Some("pending") {
        purchasing::notify_submitted(st, ctx, e).await;
    }
}

pub fn to_json(e: &StoredExpense) -> Value {
    out(e, Default::default(), false, false)
}

/// `to_json` with the company's "corrections by adjusting entries only" setting, for a purchase that may be posted.
pub async fn to_json_for(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<Value> {
    shown(st, ctx, &mut e.clone(), false, filings::adjusting_only(&st.db, ctx.id).await?).await
}

/// Sets each purchase's deferral until verified (`filings::deferrals`) and returns the residual input tax each one's
/// own VAT period recovered, so its later input VAT changes are the ones the return and the books work out: worked out
/// once per request, for the VAT periods of the purchases listed only. A VAT group member's purchases of the group's
/// approved returns show what the group recovered (`filings::residual_bills`).
async fn vat_context(
    st: &AppState,
    ctx: &CompanyCtx,
    list: &mut [StoredExpense],
) -> AppResult<crate::recovery::Residual> {
    let windows = Box::pin(filings::deferrals(st, ctx, None)).await?;
    for e in list.iter_mut() {
        e.deferral = windows.get(&e.id).cloned();
    }
    let changes = |e: &&StoredExpense| e.is_bill() || e.deferral.is_some();
    let listed: Vec<&StoredExpense> =
        list.iter().filter(changes).filter(|e| e.data.residual_by_box() != [Decimal::ZERO; 2]).collect();
    if listed.is_empty() {
        return Ok(Default::default());
    }
    Box::pin(crate::ledger::residual(st, ctx, &windows, &listed)).await
}

/// `out` with the input VAT changes the return and the books work out (`vat_context`).
async fn shown(st: &AppState, ctx: &CompanyCtx, e: &mut StoredExpense, locked: bool, frozen: bool) -> AppResult<Value> {
    let residual = vat_context(st, ctx, std::slice::from_mut(e)).await?;
    Ok(out(e, residual.of(e.id), locked, frozen))
}

/// A purchase paid from a cash float (B080, docs/BANK.md "Cash floats"): its payment leaves the float's code, in cash
/// (MD 256/2026 Art. 4(1)). A bill is paid by the payments recorded on it instead.
pub(crate) async fn paid_from_float(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &mut ExpenseData,
    code: Option<String>,
) -> AppResult<()> {
    data.paid_account = None;
    let Some(code) = code.filter(|_| data.due_date.is_none()) else { return Ok(()) };
    if !crate::bank::cash_floats(st, ctx).await?.iter().any(|(c, _)| *c == code) {
        return Err(AppError::field("paid_account", "invalid"));
    }
    (data.paid_account, data.payment_method) = (Some(code), Some("cash".into()));
    Ok(())
}

/// A member entering a new purchase, including from the document inbox. Generated bills
/// use the same defaults in `check_accounts` without requiring a member to supply missing values.
pub(crate) async fn validate_entry(st: &AppState, ctx: &CompanyCtx, data: &mut ExpenseData) -> AppResult<Date> {
    data.rate_unchecked = false;
    data.vat_rate(st, ctx).await?;
    let date = data.validate()?;
    crate::custom_fields::check(st, ctx, "expense", None, &mut data.custom_fields).await?;
    crate::ledger::purchase_dims(st, ctx, data, true, None).await?;
    Ok(date)
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(body): Input<ExpenseIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut data = body.data;
    data.drop_marks();
    data.normalize();
    let float = data.paid_account.take();
    data.payments = Some(Vec::new()); // recorded by `add_payment`, bank lines and payment batches only
    plan_bill(&st, &ctx, &mut data, body.pay_later).await?;
    paid_from_float(&st, &ctx, &mut data, float).await?;
    let date = validate_entry(&st, &ctx, &mut data).await?;
    let (mut e, tx) = insert_tx(&st, &ctx, data, date, None, body.allow_duplicate).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    let group = crate::vat_group::load(&st, &ctx).await?;
    tx.commit().await?;
    inserted(&st, &ctx, &e).await;
    let v = shown(&st, &ctx, &mut e, false, frozen).await?;
    Ok((StatusCode::CREATED, Json(tagged(v, &ctx, &e.data, group.as_ref()))).into_response())
}

// Decision 13/2026 Arts. 4 and 5(2): answers belong to the verified supply.
// Notes, cost allocations and internal tags do not change what was bought.
fn same_supply(a: &ExpenseData, b: &ExpenseData) -> bool {
    a.supplier_id == b.supplier_id
        && a.supplier_office == b.supplier_office
        && a.payment_method == b.payment_method
        && a.intended_payment_method == b.intended_payment_method
        && a.paid_account == b.paid_account
        && same_invoice_fields(a, b)
}

fn same_invoice_fields(a: &ExpenseData, b: &ExpenseData) -> bool {
    a.supplier_country == b.supplier_country
        && a.date == b.date
        && a.supply_date == b.supply_date
        && a.document_number == b.document_number
        && a.description == b.description
        && a.currency == b.currency
        && a.exchange_rate == b.exchange_rate
        && a.net_amount == b.net_amount
        && a.import_value == b.import_value
        && a.vat_amount == b.vat_amount
        && a.treatment == b.treatment
        && a.credit_note == b.credit_note
        && a.debit_note == b.debit_note
        && a.due_date == b.due_date
        && a.lines.len() == b.lines.len()
        && a.lines.iter().zip(&b.lines).all(|(x, y)| {
            x.description == y.description
                && x.net_amount == y.net_amount
                && x.import_value == y.import_value
                && x.vat_amount == y.vat_amount
                && x.treatment == y.treatment
        })
}

// An issued buyer-created invoice and its purchase are one record (Executive Regulation
// Arts. 59(9), 60(4)). Correct the document itself, or issue its linked credit note.
async fn ensure_independent(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    if crate::invoices::self_billed_expenses(st, ctx).await?.contains(&id) {
        return Err(AppError::conflict(
            "self_billed_purchase",
            "Correct the linked self-billed document or issue a self-billed credit note",
        ));
    }
    Ok(())
}

pub async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(body): Input<ExpenseIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    // A bank match claims the same document before it checks the purchase.
    // Once that claim is released its link is visible, even on the default account.
    let lease = crate::bank::try_claim(&st, id).await?.ok_or_else(changed)?;
    let result = update_claimed(st, ctx, id, body).await;
    lease.release().await;
    result
}

async fn update_claimed(st: AppState, ctx: CompanyCtx, id: Uuid, body: ExpenseIn) -> AppResult<Json<Value>> {
    let mut data = body.data;
    let default_supply = data.supply_date.is_none();
    data.normalize();
    let mut e = load_one(&st, &ctx, id).await?;
    // Its supplier profile stays with its supplier; another supplier is linked as a new bill's would be.
    let same_supplier =
        data.supplier_trn == e.data.supplier_trn && v::fold(&data.supplier_name) == v::fold(&e.data.supplier_name);
    data.supplier_id = e.data.supplier_id.filter(|_| same_supplier);
    // The date of supply its supplier's e-invoice gave (`supply_date`) stays, while before the invoice's date.
    if data.supply_date.is_none() {
        data.supply_date = e.data.supply_date.clone().filter(|d| same_supplier && *d < data.date);
    }
    data.vat_rate(&st, &ctx).await?;
    // Editing a note or an account on a legacy bill must not move VAT to a previous return.
    if default_supply
        && e.data.supply_date.is_none()
        && e.data.has_reverse_charge()
        && data.date == e.data.date
        && data.tax_point() == e.data.tax_point()
    {
        data.supply_date = None;
    }
    if e.data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    // A share recorded before stays, and Accounting > Close counts it.
    let registered = filings::purchase_registration(&st, &ctx).await?;
    if data.tax_point().is_some_and(|day| !registered(day)) {
        data.check_recovers(e.data.recovers())?;
    }
    // Payments are recorded on their own (`add_payment`, bank lines, payment batches); an edit keeps them, and a
    // supplier's bad-debt notice.
    (data.payments, data.bad_debt_notice) = (e.data.payments.clone(), e.data.bad_debt_notice.clone());
    data.stock_by_payment = e.data.stock_by_payment;
    data.rate_unchecked = false; // saving it is the check
    data.late_recovery = e.data.late_recovery.clone();
    data.vat_taken_back = e.data.vat_taken_back;
    data.document_fx = e.data.document_fx;
    if e.data.credit_note && e.data.has_reverse_charge() && data.credit_note {
        data.credit_on_receipt = e.data.credit_on_receipt;
        // A stored split credit can have an explicit liability day equal to the invoice date.
        if !data.credit_on_receipt && data.supply_date.is_none() && data.date == e.data.date && same_supplier {
            data.supply_date.clone_from(&e.data.supply_date);
        }
    }
    if e.imported.is_some() {
        data.paid_at = e.data.paid_at.clone();
    }
    let undated = body.pay_later && data.due_date.is_none() && data.paid_at.is_none();
    plan_bill(&st, &ctx, &mut data, body.pay_later).await?;
    data.due_by_terms = e.approval.as_deref() == Some("expected")
        && (undated || (e.data.due_by_terms && data.due_date == e.data.due_date));
    if !same_invoice_fields(&e.data, &data)
        || data.supplier_name != e.data.supplier_name
        || data.supplier_trn != e.data.supplier_trn
        || data.original_document != e.data.original_document
        || data.received_on != e.data.received_on
        || data.customs_release != e.data.customs_release
        || data.category == "supplier_advance"
    {
        ensure_independent(&st, &ctx, id).await?;
    }
    // A posted purchase under "adjusting entries only" keeps its dimensions as posted (B115): not filled again from
    // today's defaults, compared as sent below.
    // The opening journal holds this principal. An imported bill posts only later
    // settlements, so a change of principal could never reach the control account.
    let frozen = e.imported.is_some() || (e.approval.is_none() && filings::adjusting_only(&st.db, ctx.id).await?);
    let sent: Vec<crate::dimensions::Dims> =
        std::iter::once(data.dims.clone()).chain(data.lines.iter().map(|l| l.dims.clone())).collect();
    if !frozen {
        crate::ledger::purchase_dims(&st, &ctx, &mut data, true, Some(&e.data)).await?;
    }
    let paid: Decimal = e.data.paid().iter().map(|p| p.amount).sum();
    // With payments or credit applied (an advance: what was applied of it) it keeps what they count on: a bill stays
    // a bill (they would vanish from the books), its currency (they are amounts in it) and its kind (the other
    // document of an application, or 1450, would be left behind).
    let advance = |d: &ExpenseData| d.category == "supplier_advance";
    if !paid.is_zero() {
        if data.due_date.is_none() && e.imported.is_none() && !advance(&e.data) {
            return Err(AppError::field("due_date", "has_payments"));
        }
        if data.currency != e.data.currency {
            return Err(AppError::field("currency", "has_payments"));
        }
        if advance(&data) != advance(&e.data) || data.credit_note != e.data.credit_note {
            return Err(AppError::field("category", "has_payments"));
        }
        if (StoredExpense { data: data.clone(), ..e.clone() }).payable_amount() < paid {
            return Err(AppError::field("net_amount", "below_paid"));
        }
    }
    let date = data.validate()?;
    crate::ledger::check_accounts(&st, &ctx, &mut data, Some(&e.data)).await?;
    data.capitalize_residual = data.capitalize && (!e.data.capitalize || e.data.capitalize_residual);
    let fields_changed = crate::custom_fields::check(&st, &ctx, "expense", Some(id), &mut data.custom_fields).await?;
    (data.reversal, data.corrects, data.corrects_version) = (None, e.data.corrects, e.data.corrects_version.clone());
    // Without the client's version, at least nothing written since this request read the expense is lost.
    // Checked by the UPDATE itself, so a locked period is reported as such first.
    let version = v::version(&body.updated_at)?.unwrap_or(e.updated_at);
    let claimed = crate::claims::ensure_owed_kept(&st, &ctx, id, &e.data, Some(&mut data)).await?;
    // The bank account a reconciliation paid it from stays while the payment does; a cash float is the member's choice.
    let float = data.paid_account.take();
    let by_line = crate::bank::linked_expenses(&st, &ctx).await?.contains(&id);
    if !by_line && e.data.paid_account.as_deref().is_none_or(crate::bank::cash_code) {
        paid_from_float(&st, &ctx, &mut data, float).await?;
    } else {
        data.paid_account = e.data.paid_account.clone().filter(|_| data.paid_at == e.data.paid_at);
    }
    // A purchase paid when bought has no BillPayment row. Its document is
    // the settlement, even if it already posted to the matched bank account.
    if by_line
        && !e.is_bill()
        && (data.due_date.is_some()
            || data.currency != e.data.currency
            || data.fx() != e.data.fx()
            || data.gross() != e.data.gross()
            || data.totals().total_aed != e.data.totals().total_aed
            || data.credit_note != e.data.credit_note
            || data.paid_date() != e.data.paid_date()
            || Paid::of(&data) != Paid::of(&e.data))
    {
        return Err(AppError::conflict(
            "reconciled",
            "Reset the bank match before changing this purchase's settlement",
        ));
    }
    // Each side keeps the other's reference. Only the bill holds the rate
    // of the other side (IAS 21.28), so a change requires reapplying both.
    if e.data.has_application() {
        if data.fx() != e.data.fx() {
            return Err(AppError::field("exchange_rate", "has_payments"));
        }
        if advance(&e.data) && data.paid_date() != e.data.paid_date() {
            return Err(AppError::field("date", "has_payments"));
        }
        // The bill holds the credit's tax split as applied. Undo it before changing the credit.
        if e.data.credit_note
            && (data.original_document != e.data.original_document
                || data.gross() != e.data.gross()
                || data.credit_tax() != e.data.credit_tax())
        {
            return Err(AppError::field("vat_amount", "has_payments"));
        }
        if !same_supplier || data.supplier_country != e.data.supplier_country {
            return Err(AppError::field("supplier_name", "has_payments"));
        }
        if data.document_number != e.data.document_number {
            return Err(AppError::field("document_number", "has_payments"));
        }
    }
    // Its checks are recorded on their own (`verification`); its supplier's address is copied again only for another
    // supplier, or another office named (an edit that names none keeps it). Its voucher number stays.
    data.voucher = e.data.voucher.clone();
    crate::vouchers::keep_purchase(&e.data, &data)?;
    let office = |d: &ExpenseData| d.supplier_office.as_ref().map(|o| v::fold(&o.label)).unwrap_or_default();
    if !same_supplier {
        let all = crate::suppliers::load_all(&st, &ctx).await?;
        crate::suppliers::link_to(&all, &mut data)?;
        crate::suppliers::place(&all, &mut data)?;
    } else if data.supplier_office.is_some() && office(&data) != office(&e.data) {
        crate::suppliers::place(&crate::suppliers::load_all(&st, &ctx).await?, &mut data)?;
    } else {
        data.supplier_office = e.data.supplier_office.clone();
    }
    data.supply_check = e.data.supply_check.clone().filter(|_| same_supplier && same_supply(&e.data, &data));
    // A posted purchase is then corrected by reversing it (FTA checklist 2.23); the rest of it stays editable.
    if frozen {
        data.dims.clone_from(&sent[0]);
        for (l, dims) in data.lines.iter_mut().zip(&sent[1..]) {
            l.dims.clone_from(dims);
        }
        if data.posted() != e.data.posted() {
            ensure_not_opening(&e)?;
            return Err(filings::adjusting_entries_only("purchase"));
        }
    }
    // Neither the old nor the new version may post into a filed period. The tax invoice of a charge that recovered
    // nothing may arrive once the return of its payment is filed: the refusal says where its VAT goes (Art. 55).
    let late_invoice = e.data.recoverable_percent.is_zero()
        && !data.recoverable_percent.is_zero()
        && data.tax_point() > e.data.tax_point()
        && !filings::is_locked(&st.db, ctx.id, data.tax_point()).await?
        && filings::is_filed(&st.db, ctx.id, e.data.tax_point()).await?;
    ensure_open(&st, &ctx, &e.data, e.imported).await.map_err(|err| match err {
        AppError::Api { code: "period_locked", .. } if late_invoice => AppError::conflict(
            "late_tax_invoice",
            "The return of this purchase's period is filed: keep the purchase as it is and enter the VAT in box 9's \
             adjustment column of the return for the day its tax invoice was received",
        ),
        err => err,
    })?;
    ensure_enterable(&st, &ctx, &data, e.imported).await?;
    // A change that would need approval sends the expense (back) to the approvers; a rejected one is resubmitted.
    // Not one booked from an approved claim: out of the books, 2210 would no longer clear.
    // Nor one kept as posted: what approvers decide on did not change.
    // An expected bill stays expected until it is confirmed (`confirm`).
    let expected = e.approval.as_deref() == Some("expected");
    let resubmit = !claimed && !frozen && !expected && purchasing::approval_needed(&st, &ctx, &data).await?;
    // Pending purchases are outside the books. Never remove an approved
    // settlement by returning the only posted version to the review queue.
    if resubmit && e.booked() {
        if !e.data.paid().is_empty() {
            return Err(AppError::conflict(
                "bill_has_payments",
                "Undo payments or applied credit before resubmitting this purchase",
            ));
        }
        if by_line {
            return Err(AppError::conflict(
                "reconciled",
                "Reset the matched bank line before resubmitting this purchase",
            ));
        }
    }
    let approval = if resubmit { Some("pending".to_string()) } else { e.approval.clone() };
    let mut tx = ctx.begin(&st.db).await?;
    crate::ledger::hold_lease(&mut tx, &ctx, &data).await?;
    // Also a kept link: a bill reopened (unpaid again) must not keep, or race the delete of, a profile.
    crate::suppliers::hold(&mut tx, &ctx, std::slice::from_mut(&mut data)).await?;
    if e.data.has_application() && e.data.supplier_id != data.supplier_id {
        return Err(AppError::field("supplier_id", "has_payments"));
    }
    if !body.allow_duplicate && document_of(&data) != document_of(&e.data) {
        ensure_not_recorded(&mut tx, &ctx, &data, Some(id)).await?;
    }
    // Landed costs moved part of its cost into stock: it keeps at least that cost once approved.
    let next = StoredExpense { data: data.clone(), approval: None, ..e.clone() };
    let now = StoredExpense { approval: None, ..e.clone() };
    crate::assembly::ensure_cost_kept(&st, &ctx, &mut tx, &next, Some(&now)).await?;
    crate::revisions::track(&mut tx, &ctx, "expenses", id, &data).await?;
    crate::review::consider_in(&mut tx, &ctx, "expense", id, None).await?;
    let sealed = crate::chain::seal(&mut tx, &ctx, "expenses", id, &data).await?;
    let updated: time::OffsetDateTime = sqlx::query_scalar(
        "UPDATE expenses SET date = $3, data = $4, approval = $5, \
         submitted_by = CASE WHEN $6 THEN $7 ELSE submitted_by END, liability_on = $9, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $8 AND deleted_at IS NULL RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(date)
    .bind(sealed)
    .bind(&approval)
    .bind(resubmit)
    .bind(ctx.auth.user_id)
    .bind(version)
    .bind(data.earlier_liability())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(changed)?;
    movements(&mut tx, &ctx, id, Some(&e.data), Some(&data)).await?;
    crate::vat_records::ensure_margin_source_kept(&mut tx, &ctx, id).await?;
    if e.data.capitalize || data.capitalize {
        let kept = data.capitalize && approval.is_none();
        crate::ledger::check_purchase_asset(&mut tx, &ctx, id, kept.then_some(&next)).await?;
    }
    crate::projects::keep_billed_costs(&mut tx, &ctx, &e, &data).await?;
    let effects = crate::items::bill_effects(&mut tx, &ctx, &e).await?;
    if resubmit && e.approval.as_deref() == Some("rejected") {
        purchasing::put_on(&st, &mut tx, &ctx, &e).await?;
    }
    let matched = purchasing::rematch(&st, &mut tx, &ctx, &e, &data, id, Some(ctx.auth.user_id)).await?;
    if resubmit {
        crate::items::ensure_effects_open(&st, &ctx, &effects, &[]).await?; // out of the books until approved
    }
    let after = crate::items::bill_effects(&mut tx, &ctx, &next).await?;
    crate::items::ensure_effects_open(&st, &ctx, &effects, &after).await?;
    ctx.audit_tx(&mut tx, "expense.updated", json!({ "expense_id": id, "approval": approval })).await?;
    let group = crate::vat_group::load(&st, &ctx).await?;
    tx.commit().await?;
    if let Some(doc) = matched {
        crate::approvals::notify_submitted(&st, &ctx, "bill", &doc.label, doc.amount_aed).await;
    }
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
    let v = shown(&st, &ctx, &mut e, false, frozen).await?;
    Ok(Json(tagged(v, &ctx, &e.data, group.as_ref())))
}

/// The expense changed after the edit started: saving would undo that change (FTA checklist 2.20).
pub(crate) fn changed() -> AppError {
    AppError::conflict("expense_changed", "This purchase was changed meanwhile; reload it")
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConfirmIn {
    /// The supplier's invoice number (required: the tax invoice is what lets the input tax be recovered).
    document_number: Option<String>,
    /// The supplier's date, when it is not the expected one.
    date: Option<String>,
    /// The day it is due, when not by the supplier's payment terms.
    due_date: Option<String>,
    received_on: Option<String>,
    /// `updated_at` of the version the member confirmed.
    updated_at: Option<String>,
    allow_duplicate: bool,
}

/// An expected bill (a recurring bill made before the supplier's invoice, B090) confirmed by the supplier's invoice: it
/// gets the invoice's number (and date) and is booked, or waits for approval when the member's purchases need it. An
/// e-invoice of the supplier replaces it instead (`inbound` convert `replaces`).
async fn confirm(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ConfirmIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = load_one(&st, &ctx, id).await?;
    if e.approval.as_deref() != Some("expected") {
        return Err(AppError::conflict("not_expected", "This purchase is not an expected bill"));
    }
    let version = v::version(&req.updated_at)?.unwrap_or(e.updated_at);
    let mut data = e.data.clone();
    data.document_number = req.document_number.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if data.document_number.is_none() {
        return Err(AppError::field("document_number", "required"));
    }
    data.received_on = req.received_on.filter(|d| !d.is_empty());
    let moved = req.date.filter(|d| !d.is_empty() && *d != data.date);
    // A due date worked out from the supplier's terms follows them as they are now. An expected bill made before that was
    // kept has one when it is what the terms give.
    let mut by_terms = std::mem::take(&mut data.due_by_terms);
    if let Some(d) = &moved {
        // Its rate was the expected day's: looked up again as for a purchase of the invoice's, but for one a person typed
        // (a rate no publication gives).
        if data.supply_date.as_ref().is_none_or(|s| *s == data.date) {
            data.supply_date = None;
            if data.fx_source.is_some() {
                data.exchange_rate = None;
            }
        }
        by_terms |= data.due_date.is_none() || data.due_date == crate::suppliers::due_date(&st, &ctx, &data).await.ok();
        data.date.clone_from(d);
    }
    data.due_date = req.due_date.filter(|d| !d.is_empty()).or(data.due_date.filter(|_| !by_terms));
    data.normalize();
    data.rate_unchecked = false; // confirming it is the check
    if by_terms && data.due_date.is_none() && v::parse_date(&data.date).is_some() {
        data.due_date = Some(crate::suppliers::due_date(&st, &ctx, &data).await?);
    }
    data.vat_rate(&st, &ctx).await?;
    let date = data.validate()?;
    if !crate::filings::purchase_registration(&st, &ctx).await?(date) {
        data.recover_nothing();
    }
    ensure_enterable(&st, &ctx, &data, None).await?;
    crate::ledger::check_accounts(&st, &ctx, &mut data, Some(&e.data)).await?;
    let approval = purchasing::approval_needed(&st, &ctx, &data).await?.then(|| "pending".to_string());
    let mut tx = ctx.begin(&st.db).await?;
    crate::ledger::hold_lease(&mut tx, &ctx, &data).await?;
    if !req.allow_duplicate {
        ensure_not_recorded(&mut tx, &ctx, &data, Some(id)).await?;
    }
    crate::revisions::track(&mut tx, &ctx, "expenses", id, &data).await?;
    crate::review::consider_in(&mut tx, &ctx, "expense", id, None).await?;
    let sealed = crate::chain::seal(&mut tx, &ctx, "expenses", id, &data).await?;
    let updated: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "UPDATE expenses SET date = $3, data = $4, approval = $5, submitted_by = $6, liability_on = $8, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND approval = 'expected' AND updated_at = $7 AND deleted_at IS NULL \
         RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(date)
    .bind(sealed)
    .bind(&approval)
    .bind(ctx.auth.user_id)
    .bind(version)
    .bind(data.earlier_liability())
    .fetch_optional(&mut *tx)
    .await?;
    e.updated_at = updated
        .ok_or_else(|| AppError::conflict("expense_changed", "This purchase was changed meanwhile; reload it"))?;
    movements(&mut tx, &ctx, id, Some(&e.data), Some(&data)).await?;
    ctx.audit_tx(&mut tx, "expense.confirmed", json!({ "expense_id": id, "approval": approval })).await?;
    tx.commit().await?;
    (e.data, e.approval, e.submitted_by) = (data, approval, Some(ctx.auth.user_id));
    if e.approval.is_some() {
        purchasing::notify_submitted(&st, &ctx, &e).await;
    }
    Ok(Json(to_json_for(&st, &ctx, &e).await?))
}

/// The expected bill a supplier invoice most likely is (same supplier: `suppliers::received_from`; same currency; net
/// within 1%, at least 1.00), for the incoming e-invoice to replace, and whether it surely is that supplier's.
pub async fn expected_for(
    st: &AppState,
    ctx: &CompanyCtx,
    profiles: &[crate::suppliers::Profile],
    (trn, name): (Option<&str>, &str),
    currency: &str,
    net: Decimal,
) -> AppResult<Option<(StoredExpense, bool)>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval = 'expected' \
         ORDER BY date LIMIT 200"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let tolerance = (net.abs() / Decimal::ONE_HUNDRED).max(Decimal::ONE);
    let mut best: Option<((bool, bool, Decimal), StoredExpense)> = None;
    for r in &rows {
        let e = decode(ctx, r)?;
        let Some(sure) = e.data.received_from(profiles, (trn, name)) else { continue };
        let gap = (e.data.net_amount - net).abs();
        let rank = (!sure, v::fold(&e.data.supplier_name) != v::fold(name), gap);
        if e.data.currency == currency && gap <= tolerance && best.as_ref().is_none_or(|(b, _)| rank < *b) {
            best = Some((rank, e));
        }
    }
    Ok(best.map(|((unsure, ..), e)| (e, !unsure)))
}

/// `409 period_locked` unless every date `data` posts on is open: its date and, on either basis, its payment and
/// the months its cost is spread over (`ledger::expense_postings`). `imported`: the cut-over of a bill brought over.
pub(crate) async fn ensure_open(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &ExpenseData,
    imported: Option<Date>,
) -> AppResult<()> {
    ensure_external(st, ctx, data).await?;
    filings::ensure_unlocked_all(&st.db, ctx.id, posting_dates(data, imported)).await
}

/// A supply between members of a VAT group is out of its scope (Decree-Law Art. 14(4)).
async fn ensure_external(st: &AppState, ctx: &CompanyCtx, data: &ExpenseData) -> AppResult<()> {
    if data.supplier_trn.is_some()
        && data.parts().iter().any(|d| d.treatment != "out_of_scope")
        && crate::vat_group::load(st, ctx).await?.is_some_and(|g| g.internal_purchase(ctx.id, data))
    {
        return Err(AppError::field("treatment", "out_of_scope"));
    }
    Ok(())
}

/// [`ensure_open`] of what a member enters, with [`ensure_days_open`]'s explanation.
async fn ensure_enterable(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &ExpenseData,
    imported: Option<Date>,
) -> AppResult<()> {
    ensure_external(st, ctx, data).await?;
    ensure_days_open(st, ctx, data, imported).await
}

/// `409 period_locked` unless every day a new purchase posts on is open. Under the reverse charge the VAT falls due on
/// the date of supply (Decree-Law Arts. 25, 48), also when the invoice arrives after that period's return is filed:
/// `409 reverse_charge_filed` says what to do then, `409 reverse_charge_books_closed` when only the books are closed.
pub(crate) async fn ensure_days_open(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &ExpenseData,
    imported: Option<Date>,
) -> AppResult<()> {
    let refused = match filings::ensure_unlocked_all(&st.db, ctx.id, posting_dates(data, imported)).await {
        Err(e @ AppError::Api { code: "period_locked", .. }) => e,
        r => return r,
    };
    let declared = data.earlier_liability();
    if declared.is_none()
        || !filings::is_locked(&st.db, ctx.id, declared).await?
        || filings::is_locked(&st.db, ctx.id, data.tax_point()).await?
    {
        return Err(refused);
    }
    if !filings::is_filed(&st.db, ctx.id, declared).await? {
        return Err(AppError::conflict(
            "reverse_charge_books_closed",
            "The books are closed on the date of supply, but its VAT return is not filed: the VAT you account for on this \
             purchase belongs to it. Set the day the books are closed up to back before that date, record the purchase, \
             and close the books again",
        ));
    }
    Err(AppError::conflict(
        "reverse_charge_filed",
        "The return of the date of supply is filed, and the VAT you account for on this purchase belongs to it. First \
         declare it there: a correction of that return (box 3 for services, box 7 for goods) when it changes the tax by \
         AED 10,000 or less, else a voluntary disclosure. Then record the purchase in the open period as out of scope, \
         and enter the input tax you may recover in box 9's adjustment column of the return for the day its invoice was \
         received",
    ))
}

/// All dates a purchase reaches, shared by manual entry and imports.
pub(crate) fn posting_dates(data: &ExpenseData, imported: Option<Date>) -> Vec<Date> {
    let e = as_stored(data, imported);
    let posted = [crate::ledger::Basis::Accrual, crate::ledger::Basis::Cash]
        .into_iter()
        .flat_map(|b| crate::ledger::expense_postings(&e, b))
        .map(|p| p.date);
    posted
        .chain(e.vat_dates_at_risk().into_iter().map(|c| c.date))
        .chain(data.tax_point())
        .chain(data.earlier_liability())
        .collect()
}

/// The days the input tax of a bill brought over at `cutover` changes (`StoredExpense::input_vat_changes`).
pub(crate) fn vat_change_dates(data: &ExpenseData, cutover: Date) -> Vec<Date> {
    as_stored(data, Some(cutover)).input_vat_changes().into_iter().map(|c| c.date).collect()
}

fn as_stored(data: &ExpenseData, imported: Option<Date>) -> StoredExpense {
    let now = time::OffsetDateTime::now_utc();
    StoredExpense {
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
        deferral: None,
        rules_from: None,
    }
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
/// supplier payment batch, in the caller's transaction.
/// `undo` (a match undone) reaches a bill in the trash too, or restoring it would bring the payment back.
/// Returns whether it moved the day of an advance (`follow_advance`).
pub(crate) async fn set_paid_tx(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    paid: Paid,
    undo: bool,
    retire_voucher: bool,
) -> AppResult<bool> {
    // Read under the row lock: an edit saved meanwhile is kept, and an edit that read the bill before this
    // write fails its version check (`expense_changed`) instead of dropping the paid date.
    let (sealed, trashed): (Vec<u8>, bool) = sqlx::query_as(
        "SELECT data, deleted_at IS NOT NULL FROM expenses WHERE id = $1 AND company_id = $2 \
         AND (deleted_at IS NULL OR $3) FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(undo)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut data: ExpenseData = open_doc(&ctx.dek, "expenses", id, &sealed)?;
    let before = data.clone();
    (data.paid_at, data.payment_method, data.paid_account) = (paid.at, paid.method, paid.account);
    // A planned date restored by an undo is a bill's due date again, never a payment by the date passing.
    if data.payments.is_some() {
        data.plan_as_bill(crate::invoices::today());
    }
    // Undoing or redating a claim's reimbursement retires its voucher, just like deleting a payment.
    let retired = retire_voucher && data.paid_at != before.paid_at && data.voucher.take().is_some();
    if !retired {
        crate::vouchers::keep_purchase(&before, &data)?;
    }
    crate::revisions::track(&mut *tx, ctx, "expenses", id, &data).await?;
    let sealed = crate::chain::seal(&mut *tx, ctx, "expenses", id, &data).await?;
    sqlx::query(
        "UPDATE expenses SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(sealed)
    .execute(&mut *tx)
    .await?;
    if !trashed {
        movements(tx, ctx, id, Some(&before), Some(&data)).await?;
    }
    Ok(data.category == "supplier_advance" && data.paid_date() != before.paid_date())
}

/// The bills advance `id` is applied to take the day it is now paid on: it decides what they cost (`ledger::paid_ahead`).
pub(crate) async fn follow_advance(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
) -> AppResult<()> {
    let advance = load_locked(&mut *tx, ctx, id, true).await?;
    let on = advance.data.paid_date().map(|d| d.to_string());
    for p in advance.data.paid() {
        let Some(bill) = p.applied_with else { continue };
        change_payments(st, &mut *tx, ctx, bill, true, |_, list| {
            list.iter_mut().filter(|x| x.id == p.id).for_each(|x| x.paid_on.clone_from(&on));
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// A purchase to pay later is a bill (`StoredExpense::is_bill`): a payment date still to come makes it one due then,
/// and `pay_later` without a due date takes the supplier's payment terms, else its date (docs/SUPPLIERS.md "Payment
/// terms").
pub(crate) async fn plan_bill(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &mut ExpenseData,
    pay_later: bool,
) -> AppResult<()> {
    let today = crate::invoices::today();
    if pay_later && data.due_date.is_none() {
        data.planned_due_date(today);
        if data.due_date.is_none() {
            data.due_date = Some(crate::suppliers::due_date(st, ctx, data).await?);
            data.paid_account = None;
        }
    }
    data.plan_as_bill(today);
    Ok(())
}

/// The dates of the ledger entries (either basis) and VAT return adjustments that differ between two versions of a
/// purchase.
pub(crate) fn changed_dates(old: &StoredExpense, new: &StoredExpense) -> Vec<Date> {
    // Count each basis separately. Equal instalments on the same day are distinct ledger entries.
    let mut counts = std::collections::BTreeMap::new();
    for (e, sign) in [(old, -1), (new, 1)] {
        for (i, basis) in [crate::ledger::Basis::Accrual, crate::ledger::Basis::Cash].into_iter().enumerate() {
            for p in crate::ledger::expense_postings(e, basis) {
                *counts.entry((p.date, i, p.source, format!("{:?}", p.lines))).or_insert(0) += sign;
            }
        }
        // Check both dates even for a payment that produces no posting (credit applied).
        for p in e.data.paid() {
            if let Some(date) = v::parse_date(&p.date) {
                *counts.entry((date, 0, "payment", p.id.to_string())).or_insert(0) += sign;
            }
        }
    }
    let mut days: Vec<Date> = counts.into_iter().filter_map(|((day, ..), count)| (count != 0).then_some(day)).collect();
    days.extend(changed_vat_dates(old, new));
    days
}

/// Of `changed_dates`, the days whose VAT return the change reaches: input tax the purchase recovers or takes back.
fn changed_vat_dates(old: &StoredExpense, new: &StoredExpense) -> Vec<Date> {
    use crate::ledger::acct::{VAT_INPUT, VAT_OUTPUT};
    let mut counts = std::collections::BTreeMap::new();
    for (e, sign) in [(old, -1), (new, 1)] {
        for p in crate::ledger::expense_postings(e, crate::ledger::Basis::Accrual) {
            for l in p.lines.iter().filter(|l| [VAT_INPUT, VAT_OUTPUT].contains(&l.account.as_str())) {
                *counts.entry((p.date, format!("{} {} {}", l.account, l.debit, l.credit))).or_insert(0) += sign;
            }
        }
        for c in e.vat_dates_at_risk() {
            *counts.entry((c.date, format!("{c:?}"))).or_insert(0) += sign;
        }
    }
    counts.into_iter().filter_map(|((day, _), count)| (count != 0).then_some(day)).collect()
}

/// `409 period_locked` when a change of what was paid on a purchase, when or from where, moves an entry of closed books or
/// input tax of a filed VAT return: the payment itself is no part of that return.
pub(crate) async fn ensure_payments_open(
    st: &AppState,
    ctx: &CompanyCtx,
    old: &StoredExpense,
    new: &StoredExpense,
) -> AppResult<()> {
    filings::ensure_books_open(&st.db, ctx.id, changed_dates(old, new)).await?;
    filings::ensure_unlocked_all(&st.db, ctx.id, changed_vat_dates(old, new)).await
}

/// Takes the row locks of these purchases in one order, so two requests changing the same pair never deadlock.
pub(crate) async fn lock_rows(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<()> {
    sqlx::query("SELECT id FROM expenses WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
    Ok(())
}

/// Purchase `id` read under its row lock inside `tx` (`undo`: one in the trash too).
pub(crate) async fn load_locked(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    undo: bool,
) -> AppResult<StoredExpense> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM expenses WHERE id = $1 AND company_id = $2 AND (deleted_at IS NULL OR $3) FOR UPDATE"
    )))
    .bind(id)
    .bind(ctx.id)
    .bind(undo)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut e = decode(ctx, &r)?;
    date_advances(&mut *tx, ctx, std::slice::from_mut(&mut e)).await?;
    date_cheques(&mut *tx, ctx, std::slice::from_mut(&mut e)).await?;
    Ok(e)
}

/// Changes the payments of purchase `id` under its row lock inside `tx`: `f` edits them; nothing may be paid beyond
/// what it asks, and every ledger date the change reaches must be open. Returns it before and after.
pub(crate) async fn change_payments(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    undo: bool,
    f: impl FnOnce(&StoredExpense, &mut Vec<BillPayment>) -> AppResult<()>,
) -> AppResult<(StoredExpense, StoredExpense)> {
    change_settlement(st, tx, ctx, id, undo, |before, d| {
        let mut list = d.payments.take().unwrap_or_default();
        if !list.iter().any(|p| p.method != "retention" && p.ledger_account().is_some() && p.money_day().is_some()) {
            d.stock_by_payment = true;
        }
        f(before, &mut list)?;
        d.payments = Some(list);
        Ok(())
    })
    .await
}

/// `change_payments` for anything of a bill's settlement: `f` edits its data (payments, a supplier's notice).
pub(crate) async fn change_settlement(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    undo: bool,
    f: impl FnOnce(&StoredExpense, &mut ExpenseData) -> AppResult<()>,
) -> AppResult<(StoredExpense, StoredExpense)> {
    let before = load_locked(&mut *tx, ctx, id, undo).await?;
    let mut after = before.clone();
    f(&before, &mut after.data)?;
    crate::vouchers::keep_purchase(&before.data, &after.data)?;
    if after.open_balance() < Decimal::ZERO {
        return Err(AppError::field("amount", "amount_exceeds_due"));
    }
    // Under the row lock: two releases at once, or a hold removed under its release, never leave 2010 in debit.
    if retention_low(&after) < retention_low(&before).min(Decimal::ZERO) {
        return Err(AppError::conflict(
            "retention_released",
            "This bill would release more retention than it holds on that day: remove the release first",
        ));
    }
    ensure_payments_open(st, ctx, &before, &after).await?;
    // What an advance does to the cost of goods or of an asset changes every later cost of sales and depreciation.
    if crate::ledger::paid_ahead(&before) != crate::ledger::paid_ahead(&after) {
        let was = crate::items::bill_effects(&mut *tx, ctx, &before).await?;
        let will = crate::items::bill_effects(&mut *tx, ctx, &after).await?;
        crate::items::ensure_effects_open(st, ctx, &was, &will).await?;
        if after.data.capitalize {
            let days = crate::ledger::register_changes(st, ctx, &before, &after).await?;
            filings::ensure_unlocked_all(&st.db, ctx.id, days).await?;
        }
    }
    save_locked(&mut *tx, ctx, &mut after).await?;
    movements(tx, ctx, id, Some(&before.data), Some(&after.data)).await?;
    Ok((before, after))
}

/// Persist a purchase already held for update in this transaction.
async fn save_locked(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, after: &mut StoredExpense) -> AppResult<()> {
    let id = after.id;
    crate::revisions::track(&mut *tx, ctx, "expenses", id, &after.data).await?;
    let sealed = crate::chain::seal(&mut *tx, ctx, "expenses", id, &after.data).await?;
    after.updated_at = sqlx::query_scalar(
        "UPDATE expenses SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(sealed)
    .fetch_one(&mut *tx)
    .await?;
    Ok(())
}

fn ensure_not_opening(e: &StoredExpense) -> AppResult<()> {
    if e.imported.is_some() {
        return Err(AppError::conflict(
            "opening_balance",
            "This bill was brought over with the opening balances: delete it with a reason and import the right one",
        ));
    }
    Ok(())
}

/// `409 bill_has_payments` while payments or applied credit are recorded on it: they would leave the books with it (a
/// reversal or a deletion), the other document of an application still counting it. Remove them first.
fn ensure_no_payments(e: &StoredExpense) -> AppResult<()> {
    if e.is_bill() && !e.data.paid().is_empty() || e.data.has_application() {
        return Err(AppError::conflict(
            "bill_has_payments",
            "Payments or credit are recorded on this purchase: remove them (or undo their bank match) first",
        ));
    }
    Ok(())
}

/// `409` unless `e` is a bill in the books that a payment can settle.
pub(crate) fn ensure_payable(e: &StoredExpense) -> AppResult<()> {
    if !e.booked() {
        return Err(AppError::conflict("not_posted", "This purchase is not in the books"));
    }
    if !e.is_bill() {
        return Err(AppError::conflict("not_a_bill", "This purchase was paid when bought: it is not a bill to pay"));
    }
    Ok(())
}

/// The opening journal already includes everything paid through cutover.
/// Check this against the locked purchase for both ordinary and loan payments.
pub(crate) fn ensure_payable_on(e: &StoredExpense, date: Date) -> AppResult<()> {
    ensure_payable(e)?;
    if e.imported.is_some_and(|c| date <= c) {
        return Err(AppError::field("date", "before_cutover"));
    }
    Ok(())
}

/// Whether a payment batch not paid yet holds one of these documents: it pays (or sets off) what it froze, so a
/// payment or credit recorded beside it would pay the bill twice, or stop the batch (`Item::pays`).
pub(crate) async fn in_open_batch(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<bool> {
    // A competing batch takes the same locks before freezing its amounts. Read its
    // reservation in a separate statement after any wait for those locks.
    lock_rows(tx, ctx, ids).await?;
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM payment_batch_items i JOIN payment_batches b ON b.id = i.batch_id
         WHERE i.company_id = $1 AND i.expense_id = ANY($2) AND i.live AND b.status IN ('pending','approved','sent'))",
    )
    .bind(ctx.id)
    .bind(ids)
    .fetch_one(tx)
    .await?)
}

pub(crate) async fn lock_unbatched(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<()> {
    if in_open_batch(tx, ctx, ids).await? {
        return Err(AppError::conflict(
            "in_payment_batch",
            "A payment batch pays this purchase: wait for it, or cancel the batch first",
        ));
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PaymentIn {
    date: String,
    amount: Decimal,
    method: Option<String>,
    /// A bank account's ledger code (`bank.rs`) or 1000 cash; else the method decides.
    account: Option<String>,
    reference: Option<String>,
    /// AED per unit of a foreign-currency bill's currency (`BillPayment::rate`, B063); unsaid, the day's rate of the
    /// company's provider, else the bill's own.
    rate: Option<Decimal>,
    /// The user confirmed that a payment with the date, amount and reference of a recorded one is another one.
    allow_duplicate: bool,
}

/// What purchase `id` moved, at its AED value (docs/COMPLIANCE.md "AML"): the whole of it, on the day it was paid, when it
/// was paid when bought, else the payments recorded on it. A reversed one moved nothing.
fn moved(id: Uuid, d: &ExpenseData) -> Vec<crate::aml::Event> {
    if d.reversal.is_some() {
        return Vec::new();
    }
    let event = |kind: &str, source_id: Uuid, amount: Decimal, method: &str, day: Option<Date>| {
        Some(crate::aml::Event {
            contact_id: d.supplier_id,
            amount: round2(amount),
            method: crate::aml::money_method(method),
            source_kind: kind.into(),
            source_id,
            on: day?,
            entity: true, // unless its profile says the supplier is an individual
            foreign: d.supplier_country != "AE" && !d.supplier_country.is_empty(),
        })
    };
    let bought = d
        .payment_method
        .as_deref()
        .filter(|_| d.due_date.is_none())
        .and_then(|m| event("expense", id, d.gross() * d.fx(), m, d.paid_date()));
    // Credit applied moves no money, nor does a supplier credit note a bank line or a batch netted from its payment.
    let paid = d.paid().iter().filter(|p| p.applied_with.is_none() && !(d.credit_note && p.by.is_some()));
    let paid = paid.filter_map(|p| {
        let method = if p.in_cash() { "cash" } else { &p.method };
        event("expense_payment", p.id, p.amount * p.rate.unwrap_or_else(|| d.fx()), method, v::parse_date(&p.date))
    });
    bought.into_iter().chain(paid).collect()
}

/// Keeps the movements the AML thresholds look at in step with purchase `id`, in the transaction that writes it: every
/// way a purchase or a payment of one is entered, changed or taken away comes through here (`before`, `after`: `None`
/// while it is not there). Recorded, never refused.
pub(crate) async fn movements(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    before: Option<&ExpenseData>,
    after: Option<&ExpenseData>,
) -> AppResult<()> {
    let of = |d: Option<&ExpenseData>| d.map(|d| moved(id, d)).unwrap_or_default();
    let (old, new) = (of(before), of(after));
    for ev in old.iter().filter(|o| !new.iter().any(|n| n.source_id == o.source_id)) {
        crate::aml::forget(&mut *tx, ctx, ev.source_id).await?;
    }
    for ev in new.iter().filter(|n| !old.contains(n)) {
        crate::aml::after_save(&mut *tx, ctx, ev).await?;
    }
    Ok(())
}

/// Counts the money paid to `supplier` again, when its profile says something else about who it is.
pub(crate) async fn recount(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    supplier: Uuid,
) -> AppResult<()> {
    for e in load_range_all(st, ctx, None, None).await?.iter().filter(|e| e.data.supplier_id == Some(supplier)) {
        movements(&mut *tx, ctx, e.id, None, Some(&e.data)).await?;
    }
    Ok(())
}

/// The same payment twice (`invoices::same_payment`).
pub(crate) fn repeats(a: &BillPayment, b: &BillPayment) -> bool {
    crate::invoices::same_payment(
        (&a.date, a.amount, a.reference.as_deref()),
        (&b.date, b.amount, b.reference.as_deref()),
    )
}

/// A payment typed or read from a file as it is recorded on a purchase in `currency` at `fx`: checked, with nothing in it
/// that only the server writes. In another currency it is worth the day's rate of the company's provider unless given
/// (IAS 21.21-22); an AED one has no rate. `codes`: the bank accounts' ledger codes.
pub(crate) async fn checked_payment(
    st: &AppState,
    ctx: &CompanyCtx,
    (currency, fx): (&str, Decimal),
    codes: &[String],
    p: BillPayment,
) -> AppResult<BillPayment> {
    let mut e = Errors::default();
    let date = v::parse_date(&p.date);
    if date.is_none() {
        e.add("date", if p.date.is_empty() { "required" } else { "invalid_date" });
    }
    e.decimal("amount", p.amount, Decimal::new(1, 2), Decimal::from(1_000_000_000), 2);
    if !MONEY_METHODS.contains(&p.method.as_str()) {
        e.add("method", "invalid");
    }
    e.opt_text("reference", &p.reference, 100);
    if p.account.as_ref().is_some_and(|c| c != crate::ledger::acct::CASH && !codes.contains(c)) {
        e.add("account", "invalid");
    }
    if let Some(r) = p.rate {
        e.decimal("rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6);
    }
    e.finish()?;
    let date = date.expect("validated");
    let cash = p.account.as_deref().is_some_and(crate::bank::cash_account);
    let (rate, rate_missing) = match (p.rate, currency) {
        (Some(r), c) if c != "AED" => (Some(r), None),
        (_, c) => crate::fx::payment_rate(st, ctx, c, date).await,
    };
    Ok(BillPayment {
        id: Uuid::now_v7(),
        date: date.to_string(),
        amount: p.amount,
        method: if cash { "cash".into() } else { p.method }, // out of a float: cash (MD 256/2026 Art. 4(1))
        reference: p.reference.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()),
        account: p.account,
        rate: rate.filter(|r| *r != fx),
        rate_missing,
        ..Default::default()
    })
}

/// Records a payment of a bill made outside the bank reconciliation (a cheque handed over, cash): docs/API.md "Bill
/// payments". A part payment leaves the rest open.
async fn add_payment(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<PaymentIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let codes: Vec<String> = crate::bank::ledger_codes(&st, &ctx).await?.into_iter().map(|(c, _)| c).collect();
    let bill = load_one(&st, &ctx, id).await?;
    let new = BillPayment {
        date: req.date,
        amount: req.amount,
        method: req.method.unwrap_or_else(|| "bank_transfer".into()),
        account: req.account,
        reference: req.reference,
        rate: req.rate,
        ..Default::default()
    };
    let new = checked_payment(&st, &ctx, (&bill.data.currency, bill.data.fx()), &codes, new).await?;
    let (pid, date) = (new.id, v::parse_date(&new.date).expect("checked"));
    let mut tx = ctx.begin(&st.db).await?;
    lock_unbatched(&mut tx, &ctx, &[id]).await?;
    let (_, mut after) = change_payments(&st, &mut tx, &ctx, id, false, |b, list| {
        ensure_payable_on(b, date)?;
        if new.amount > b.open_balance() {
            return Err(AppError::field("amount", "amount_exceeds_due"));
        }
        if !req.allow_duplicate && list.iter().any(|p| repeats(p, &new)) {
            return Err(crate::invoices::repeated_payment());
        }
        list.push(new);
        Ok(())
    })
    .await?;
    ctx.audit_tx(&mut tx, "expense.payment_recorded", json!({ "expense_id": id, "payment_id": pid })).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(shown(&st, &ctx, &mut after, false, frozen).await?)).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RetentionIn {
    /// A share of the bill's net (excl. VAT), or an amount in its currency.
    percent: Option<Decimal>,
    amount: Option<Decimal>,
    /// Default: the bill's date when holding, today when releasing.
    date: Option<String>,
}

/// Retention held on a subcontractor's bill (B151): what its `retention` entries hold back now, in its currency.
pub fn retention_held(e: &StoredExpense) -> Decimal {
    e.data.paid().iter().filter(|p| p.method == "retention").map(|p| p.amount).sum()
}

/// The least retention a bill holds at the end of any day (B151), holds before releases of their day: below zero, a
/// release took more than was held.
fn retention_low(e: &StoredExpense) -> Decimal {
    let mut moves: Vec<(&str, Decimal)> =
        e.data.paid().iter().filter(|p| p.method == "retention").map(|p| (p.date.as_str(), p.amount)).collect();
    moves.sort_by(|a, b| a.0.cmp(b.0).then(b.1.cmp(&a.1)));
    let (mut held, mut low) = (Decimal::ZERO, Decimal::ZERO);
    for (_, amount) in moves {
        held += amount;
        low = low.min(held);
    }
    low
}

/// Holds back retention on a subcontractor's bill (B151, docs/PURCHASING.md "Retention"): a share of its net, or an
/// amount, moves from what is payable to retention payable (role 2010: Dr 2000 / Cr 2010) until released. It is kept
/// among the bill's settlements (`retention`; no money moves), so payment batches and statements pay only the rest.
async fn hold_retention(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RetentionIn>,
) -> AppResult<Response> {
    retention_entry(&st, &ctx, id, req, false).await
}

/// Releases retention held on a bill (default: all of it): payable again (Dr 2010 / Cr 2000), paid as usual.
async fn release_retention(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(req): InputOr<RetentionIn>,
) -> AppResult<Response> {
    retention_entry(&st, &ctx, id, req, true).await
}

async fn retention_entry(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    req: RetentionIn,
    release: bool,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let bill = load_one(st, ctx, id).await?;
    let held = retention_held(&bill);
    let mut e = Errors::default();
    let amount = match (req.percent, req.amount) {
        (Some(p), None) if !release => {
            e.decimal("percent", p, Decimal::new(1, 2), Decimal::ONE_HUNDRED, 2);
            // Saturating: a percent beyond the limit is refused above and must not overflow first.
            round2(bill.data.net_amount.saturating_mul(p) / Decimal::ONE_HUNDRED)
        }
        (None, Some(a)) => {
            e.decimal("amount", a, Decimal::new(1, 2), Decimal::from(1_000_000_000), 2);
            a
        }
        (None, None) if release => held,
        _ => {
            e.add("amount", "required");
            Decimal::ZERO
        }
    };
    if release && (amount > held || held <= Decimal::ZERO) {
        e.add("amount", "out_of_range");
    }
    let date = match req.date.as_deref() {
        Some(d) => v::parse_date(d),
        None if release => Some(crate::invoices::today()),
        None => bill.data.tax_point(),
    };
    if date.is_none() {
        e.add("date", "invalid_date");
    }
    if bill.data.credit_note {
        e.add("amount", "invalid"); // a supplier credit note gives money back: nothing to hold
    }
    e.finish()?;
    let date = date.expect("validated");
    let custom = crate::ledger::settings(st, ctx).await?.accounts;
    let account = crate::ledger::role_code_for(&custom, crate::ledger::acct::RETENTION_PAYABLE)?;
    let pid = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    lock_unbatched(&mut tx, ctx, &[id]).await?;
    let (_, mut after) = change_payments(st, &mut tx, ctx, id, false, |b, list| {
        ensure_payable(b)?;
        if b.data.tax_point().is_some_and(|t| date < t) || b.imported.is_some_and(|c| date <= c) {
            return Err(AppError::field("date", "out_of_range"));
        }
        if !release && amount > b.open_balance() {
            return Err(AppError::field("amount", "amount_exceeds_due"));
        }
        list.push(BillPayment {
            id: pid,
            date: date.to_string(),
            amount: if release { -amount } else { amount },
            method: "retention".into(),
            account: Some(account),
            ..Default::default()
        });
        Ok(())
    })
    .await?;
    let action = if release { "expense.retention_released" } else { "expense.retention_held" };
    ctx.audit_tx(&mut tx, action, json!({ "expense_id": id, "payment_id": pid })).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(shown(st, ctx, &mut after, false, frozen).await?)).into_response())
}

/// Removes a payment recorded by hand, or credit applied (from both documents). One a bank line or a payment batch
/// recorded is undone there.
async fn delete_payment(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, pid)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let other = load_one(&st, &ctx, id).await?.data.paid().iter().find(|p| p.id == pid).and_then(|p| p.applied_with);
    let mut tx = ctx.begin(&st.db).await?;
    lock_rows(&mut tx, &ctx, &[Some(id), other].into_iter().flatten().collect::<Vec<_>>()).await?;
    let (_, mut after) = change_payments(&st, &mut tx, &ctx, id, false, |_, list| {
        let p = list.iter().find(|p| p.id == pid).ok_or_else(AppError::not_found)?;
        if p.cheque.is_some() {
            return Err(AppError::conflict(
                "cheque_payment",
                "A cheque of the register is this payment: change it there",
            ));
        }
        crate::marketplaces::ensure_not_settled(&p.method, p.reference.as_deref())?;
        if p.by.is_some() {
            return Err(AppError::conflict(
                "payment_linked",
                "A bank line or a payment batch recorded this payment: undo it there",
            ));
        }
        if p.applied_with != other {
            return Err(changed());
        }
        list.retain(|p| p.id != pid);
        Ok(())
    })
    .await?;
    // Credit applied sits on both documents under one id.
    if let Some(o) = other {
        change_payments(&st, &mut tx, &ctx, o, true, |_, list| {
            list.retain(|p| p.id != pid);
            Ok(())
        })
        .await?;
    }
    ctx.audit_tx(&mut tx, "expense.payment_deleted", json!({ "expense_id": id, "payment_id": pid })).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok(Json(shown(&st, &ctx, &mut after, false, frozen).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreditIn {
    /// An open supplier credit note of the bill's supplier, or a supplier advance.
    credit_note_id: Option<Uuid>,
    /// Default: as much as both still have.
    amount: Option<Decimal>,
}

/// Applies an open supplier credit note or a supplier advance to bill `id`, today (docs/PURCHASING.md "Applying
/// credit"): the bill owes that much less and the credit has that much less left. A credit note moves no money
/// (its own entry reduced the payable); an advance's share moves from 1450 to the bill.
async fn apply_credit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CreditIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let credit_id = req.credit_note_id.ok_or_else(|| AppError::field("credit_note_id", "required"))?;
    if credit_id == id {
        return Err(AppError::field("credit_note_id", "invalid"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let (mut after, pid) = apply_in(&st, &mut tx, &ctx, id, credit_id, req.amount, false).await?;
    ctx.audit_tx(
        &mut tx,
        "expense.credit_applied",
        json!({ "expense_id": id, "credit_id": credit_id, "payment_id": pid }),
    )
    .await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok(Json(shown(&st, &ctx, &mut after, false, frozen).await?))
}

/// Also applies the recorded advance selected when converting a part-prepaid invoice.
pub(crate) async fn apply_in(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    credit_id: Uuid,
    amount: Option<Decimal>,
    advance_only: bool,
) -> AppResult<(StoredExpense, Uuid)> {
    let today = crate::invoices::today();
    let pid = Uuid::now_v7();
    lock_unbatched(tx, ctx, &[id, credit_id]).await?;
    let credit =
        load_locked(tx, ctx, credit_id, false).await.map_err(|_| AppError::field("credit_note_id", "invalid"))?;
    let advance = credit.data.category == "supplier_advance";
    let bill = load_locked(tx, ctx, id, false).await?;
    ensure_payable_on(&bill, today)?;
    let (b, c) = (&bill.data, &credit.data);
    if b.credit_note
        || !credit.booked()
        || (advance_only && !advance)
        || !(advance || (c.credit_note && credit.is_bill()))
        || !b.same_supplier(c)
        || b.currency != c.currency
    {
        return Err(AppError::field("credit_note_id", "not_applicable"));
    }
    // An ordinary advance is paid on purchase. Imported credits, like imported
    // bills, settle only after their opening journal's date.
    if !advance {
        ensure_payable_on(&credit, today)?;
    }
    let most = bill.open_balance().min(credit.open_balance());
    let amount = amount.map(round2).unwrap_or(most);
    if amount <= Decimal::ZERO || amount > most {
        return Err(AppError::field("amount", "amount_exceeds_due"));
    }
    // The advance leaves the company's supplier advances account, as the advance's own entry booked it.
    let account = if advance {
        let custom = crate::ledger::settings(st, ctx).await?.accounts;
        Some(crate::ledger::role_code_for(&custom, crate::ledger::acct::SUPPLIER_ADVANCES)?)
    } else {
        None
    };
    let on_bill = BillPayment {
        id: pid,
        date: today.to_string(),
        amount,
        method: if advance { "advance" } else { "credit_note" }.into(),
        cash_funded: advance && c.cash_share(None) > Decimal::ZERO,
        paid_on: c.paid_date().filter(|_| advance).map(|d| d.to_string()),
        credited_vat: b.credited_vat(c, amount),
        reference: c.document_number.clone(),
        account,
        applied_with: Some(credit_id),
        by: None,
        // At another exchange rate the bill keeps the credit's: the difference is booked on the bill (B063,
        // `ledger::applied_bill_fx`); an advance leaves its account at its own rate.
        rate: (c.fx() != b.fx()).then(|| c.fx()),
        rate_missing: None,
        cheque: None,
        cheque_date: None,
        reverse_settlement: false,
        cleared: None,
        voucher: None,
    };
    let on_credit = BillPayment {
        method: "applied".into(),
        cash_funded: false,
        paid_on: None,
        reference: b.document_number.clone(),
        account: None,
        applied_with: Some(id),
        rate: None,
        ..on_bill.clone()
    };
    let (_, after) = change_payments(st, tx, ctx, id, false, |_, list| {
        list.push(on_bill);
        Ok(())
    })
    .await?;
    change_payments(st, tx, ctx, credit_id, false, |_, list| {
        list.push(on_credit);
        Ok(())
    })
    .await?;
    Ok((after, pid))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NoticeIn {
    date: String,
    /// The consideration the supplier wrote off, VAT included, in the bill's currency.
    amount: Decimal,
}

/// Records a supplier's notice that it wrote off what bill `id` still owes as a bad debt (Decree-Law Art. 64(1)(d)):
/// the input tax on that amount is taken back in the return of the notice's day, and recovered again as the bill is
/// paid (Art. 64(2)-(3); `StoredExpense::input_vat_changes`). docs/API.md "Bill payments".
async fn record_notice(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<NoticeIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    let date = v::parse_date(&req.date);
    if date.is_none() {
        e.add("date", if req.date.is_empty() { "required" } else { "invalid_date" });
    }
    e.decimal("amount", req.amount, Decimal::new(1, 2), Decimal::from(1_000_000_000), 2);
    e.finish()?;
    let date = date.expect("validated");
    let custom = crate::ledger::settings(&st, &ctx).await?.accounts;
    crate::ledger::role_code_for(&custom, crate::ledger::acct::VAT_SUSPENDED)?;
    let mut tx = ctx.begin(&st.db).await?;
    let (_, mut after) = change_settlement(&st, &mut tx, &ctx, id, false, |b, d| {
        ensure_payable(b)?;
        // A bill brought over: once its input tax is known, for a notice of after the cut-over.
        let unknown = b.imported.is_some() && d.vat_amount.is_zero();
        if d.credit_note || unknown || d.category == "supplier_advance" {
            return Err(AppError::conflict("not_applicable", "Only a bill with its VAT here takes a bad-debt notice"));
        }
        if b.imported.is_some_and(|cut| date <= cut) {
            return Err(AppError::field("date", "before_cutover"));
        }
        // Art. 64(1)(c): the supplier writes off more than six months after the date of supply; the input tax was
        // claimed first (64(2)(b)).
        let supplied = d.supply_day().ok_or_else(|| AppError::field("date", "invalid_date"))?;
        if date <= add_months(supplied, 6) {
            return Err(AppError::field("date", "too_early"));
        }
        if d.tax_point().is_some_and(|tp| date < tp) {
            return Err(AppError::field("date", "out_of_range"));
        }
        let paid: Decimal =
            d.paid().iter().filter(|p| v::parse_date(&p.date).is_some_and(|x| x <= date)).map(|p| p.amount).sum();
        if req.amount > b.payable_amount() - paid {
            return Err(AppError::field("amount", "amount_exceeds_due"));
        }
        d.bad_debt_notice = Some(BadDebtNotice { date: date.to_string(), amount: req.amount });
        Ok(())
    })
    .await?;
    ctx.audit_tx(&mut tx, "expense.bad_debt_notice_recorded", json!({ "expense_id": id })).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok(Json(shown(&st, &ctx, &mut after, false, frozen).await?))
}

/// Removes a supplier's bad-debt notice recorded by mistake; its day must still be open.
async fn remove_notice(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let (_, mut after) = change_settlement(&st, &mut tx, &ctx, id, false, |_, d| {
        d.bad_debt_notice.take().map(|_| ()).ok_or_else(AppError::not_found)
    })
    .await?;
    ctx.audit_tx(&mut tx, "expense.bad_debt_notice_removed", json!({ "expense_id": id })).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok(Json(shown(&st, &ctx, &mut after, false, frozen).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LateRecoveryIn {
    reason: String,
}

/// Marks the input tax of purchase `id`, deferred until verified past the last return that could recover it, as dealt
/// with: by a voluntary disclosure (its reference in `reason`) or given up. No figure changes, so a filed period's
/// purchase takes it too; the VAT returns stop listing it under `input_tax_recovered_late`.
async fn mark_late_recovery(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<LateRecoveryIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    e.text("reason", req.reason.trim(), 1, 500);
    e.finish()?;
    let mark = LateRecovery {
        reason: req.reason.trim().into(),
        by: ctx.auth.name.clone(),
        on: crate::invoices::today().to_string(),
    };
    let mut tx = ctx.begin(&st.db).await?;
    let (_, mut after) = change_settlement(&st, &mut tx, &ctx, id, false, |_, d| {
        d.late_recovery = Some(mark);
        Ok(())
    })
    .await?;
    ctx.audit_tx(&mut tx, "expense.late_recovery_handled", json!({ "expense_id": id })).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok(Json(shown(&st, &ctx, &mut after, false, frozen).await?))
}

/// Takes the mark back: the returns list the purchase again.
async fn unmark_late_recovery(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let (_, mut after) = change_settlement(&st, &mut tx, &ctx, id, false, |_, d| {
        d.late_recovery.take().map(|_| ()).ok_or_else(AppError::not_found)
    })
    .await?;
    ctx.audit_tx(&mut tx, "expense.late_recovery_reopened", json!({ "expense_id": id })).await?;
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    Ok(Json(shown(&st, &ctx, &mut after, false, frozen).await?))
}

/// Links the expense to supplier profile `supplier` if it is still the version read at `version`; returns whether
/// it did (`suppliers`: the first link of an older bill, or an admin's change).
pub(crate) async fn set_supplier(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    supplier: Option<Uuid>,
    version: time::OffsetDateTime,
    trail: (&str, Value),
) -> AppResult<bool> {
    amend(st, ctx, id, version, trail, |d| d.supplier_id = supplier).await
}

/// Changes what never posts on a stored purchase (its supplier profile, the checks of its supply), with its history,
/// if it is still the version read at `version` and not reversed; returns whether it did. `trail`: its audit entry.
pub(crate) async fn amend(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    version: time::OffsetDateTime,
    (action, details): (&str, Value),
    change: impl FnOnce(&mut ExpenseData),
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
    let before = data.clone();
    change(&mut data);
    crate::revisions::track(&mut tx, ctx, "expenses", id, &data).await?;
    let sealed = crate::chain::seal(&mut tx, ctx, "expenses", id, &data).await?;
    sqlx::query(
        "UPDATE expenses SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(sealed)
    .execute(&mut *tx)
    .await?;
    movements(&mut tx, ctx, id, Some(&before), Some(&data)).await?;
    ctx.audit_tx(&mut tx, action, details).await?;
    tx.commit().await?;
    Ok(true)
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    remove_shown(&st, &ctx, id, shown.updated_at).await
}

/// Moves a purchase to the trash; `shown`: the version a person confirmed, `409` if it is another one by now.
pub(crate) async fn remove_shown(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    shown: Option<String>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let e = load_one(st, ctx, id).await?;
    if v::version(&shown)?.is_some_and(|shown| shown != e.updated_at) {
        return Err(changed());
    }
    if e.data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    crate::claims::ensure_owed_kept(st, ctx, e.id, &e.data, None).await?;
    ensure_removable(st, ctx, &e).await?;
    // The payment and deletion must observe each other. A payment that won
    // this lock stays in the books. An edit also invalidates the checks above.
    let mut tx = ctx.begin(&st.db).await?;
    trash_in(st, &mut tx, ctx, &e).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn ensure_removable(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<()> {
    ensure_independent(st, ctx, e.id).await?;
    ensure_not_opening(e)?;
    if reversed_only(st, ctx, e).await? {
        return Err(filings::adjusting_entries_only("purchase"));
    }
    ensure_no_payments(e)?;
    ensure_open(st, ctx, &e.data, e.imported).await
}

/// Moves `e`, still the version checked (`ensure_removable`), to the trash in the caller's transaction.
pub(crate) async fn trash_in(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    e: &StoredExpense,
) -> AppResult<()> {
    // As a reversal: landed costs took part of its cost into stock and are cancelled first. Before its row is locked, as a
    // landed cost being created locks them (`assembly::reserve_cost`).
    let out_of_books = StoredExpense { approval: Some("deleted".into()), ..e.clone() };
    crate::assembly::ensure_cost_kept(st, ctx, &mut *tx, &out_of_books, None).await?;
    let current = load_locked(&mut *tx, ctx, e.id, false).await?;
    ensure_no_payments(&current)?;
    if e.updated_at != current.updated_at {
        return Err(changed());
    }
    let effects = crate::items::bill_effects(&mut *tx, ctx, &current).await?;
    crate::items::ensure_effects_open(st, ctx, &effects, &[]).await?;
    purchasing::take_off(st, &mut *tx, ctx, e.id).await?;
    crate::trash::move_in(tx, ctx, "expense", e.id).await
}

/// Whether a purchase in the books can only be reversed, not deleted ("corrections by adjusting entries only").
pub(crate) async fn reversed_only(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<bool> {
    Ok(e.approval.is_none() && filings::adjusting_only(&st.db, ctx.id).await?)
}

/// Whether purchase `e`, which a bank line created, can go with the undo of that line (`take_back_in`): checked before
/// the transaction, holding its lease (`bank::claim`).
pub(crate) async fn ensure_taken_back(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<()> {
    crate::claims::ensure_owed_kept(st, ctx, e.id, &e.data, None).await?;
    ensure_out(st, ctx, e).await
}

async fn ensure_out(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<()> {
    if reversed_only(st, ctx, e).await? {
        ensure_reversible_as(st, ctx, e, true).await
    } else {
        ensure_removable(st, ctx, e).await
    }
}

/// [`ensure_taken_back`] for the purchase of an approved claim, which goes with that approval (`claims::reopen`): the
/// Corporate Tax return that counted it must be open too, as for the approval of a pay run.
pub(crate) async fn ensure_claim_taken_back(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<()> {
    ensure_out(st, ctx, e).await?;
    let days: Vec<_> = posting_dates(&e.data, e.imported).into_iter().map(|d| (d, d)).collect();
    filings::ensure_ct_open(st, ctx, &days).await
}

/// Takes purchase `e` out of the books in the transaction that undoes the bank line which created it: to the trash, or
/// reversed where a purchase in the books may no longer be deleted.
pub(crate) async fn take_back_in(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    e: &StoredExpense,
) -> AppResult<()> {
    if !reversed_only(st, ctx, e).await? {
        return trash_in(st, tx, ctx, e).await;
    }
    let current = load_locked(&mut *tx, ctx, e.id, false).await?;
    if e.updated_at != current.updated_at {
        return Err(changed());
    }
    ensure_no_pending_correction(&mut *tx, ctx, e.id).await?;
    reverse_tx(st, ctx, &mut *tx, e, e.updated_at, None).await?;
    ctx.audit_tx(tx, "expense.reversed", json!({ "expense_id": e.id, "replaced_by": null })).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReverseIn {
    /// `updated_at` of the version the reversal started from.
    updated_at: Option<String>,
    /// The corrected purchase, entered with the reversal.
    replacement: Option<ExpenseIn>,
    /// A purchase a bank line is matched to: the match moves to the corrected copy in the same transaction (same
    /// amount and supplier; docs/LEDGER.md "Corrections by adjusting entries").
    rematch: bool,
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
    if body.rematch {
        // Moving the bank match writes the bank line too.
        ctx.need(crate::access::Area::Bank, true)?;
    }
    crate::claims::ensure_owed_kept(&st, &ctx, e.id, &e.data, None).await?;
    ensure_reversible_as(&st, &ctx, &e, body.rematch).await?;
    let version = v::version(&body.updated_at)?.unwrap_or(e.updated_at);
    if version != e.updated_at {
        return Err(changed());
    }
    let replacement = match body.replacement {
        Some(r) => Some(corrected(&st, &ctx, &e, r).await?),
        None => None,
    };
    // The bank line paid this amount to this supplier: the copy it moves to must say the same, and be in the books now.
    let lines = if body.rematch {
        let Some((data, _, approval, _)) = &replacement else {
            return Err(AppError::field("replacement", "required"));
        };
        let same_payee =
            data.supplier_trn == e.data.supplier_trn && v::fold(&data.supplier_name) == v::fold(&e.data.supplier_name);
        // Paid as the line paid it: the same day (so from the same account, `corrected`), not turned into a bill.
        if !same_payee
            || data.currency != e.data.currency
            || crate::bank::to_supplier(data) != crate::bank::to_supplier(&e.data)
            || data.paid_at != e.data.paid_at
            || data.due_date != e.data.due_date
        {
            return Err(AppError::field("replacement", "rematch_mismatch"));
        }
        if approval.is_some() {
            return Err(AppError::conflict(
                "approval_pending",
                "The corrected copy needs approval: reset the bank line first",
            ));
        }
        Some(crate::bank::lines_paying(&st, &ctx, e.id).await?)
    } else {
        None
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
        _ => Some(reverse_tx(&st, &ctx, &mut tx, &e, version, copy.as_ref()).await?),
    };
    let (reversed, held) = reversed.map_or((None, None), |(r, held)| (Some(r), held));
    if let (Some(c), Some(lines)) = (copy.as_ref(), lines) {
        let label = format!("{} · {}", c.data.supplier_name, c.data.date);
        crate::bank::move_expense_link(&mut tx, &ctx, lines, e.id, c.id, &label).await?;
    }
    if reversed.is_some() {
        let replaced_by = copy.as_ref().map(|c| c.id);
        let rematched = body.rematch.then_some(true);
        ctx.audit_tx(
            &mut tx,
            "expense.reversed",
            json!({ "expense_id": id, "replaced_by": replaced_by, "rematched": rematched }),
        )
        .await?;
    }
    let frozen = filings::adjusting_only(&st.db, ctx.id).await?;
    tx.commit().await?;
    if let Some(c) = &copy {
        inserted(&st, &ctx, c).await;
    }
    if let Some(doc) = held {
        crate::approvals::notify_submitted(&st, &ctx, "bill", &doc.label, doc.amount_aed).await;
    }
    let none = Default::default();
    let body = json!({ "reversed": out(reversed.as_ref().unwrap_or(&e), none, false, frozen),
                       "replacement": copy.as_ref().map(|c| out(c, none, false, frozen)) });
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
    crate::claims::ensure_owed_kept(st, ctx, e.id, &e.data, None).await?;
    ensure_reversible_as(st, ctx, e, false).await
}

/// `ensure_reversible`; with `rematch`, a bank line matched to it is no obstacle (the match moves to the copy).
async fn ensure_reversible_as(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense, rematch: bool) -> AppResult<()> {
    ensure_independent(st, ctx, e.id).await?;
    if e.data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    if e.approval.is_some() {
        return Err(AppError::conflict("not_posted", "This purchase is not in the books: edit or delete it instead"));
    }
    ensure_not_opening(e)?;
    ensure_no_payments(e)?;
    // A matched purchase is reversed with its corrected copy, the match moving to it (`rematch`), or after the line is
    // reset.
    if !rematch && crate::bank::linked_expenses(st, ctx).await?.contains(&e.id) {
        return Err(AppError::conflict(
            "reconciled",
            "A bank line is matched to this purchase: reverse and re-enter it (the match moves), or reset that line first",
        ));
    }
    // The reversal is dated as the entries it reverses, a capital purchase's register entries included.
    ensure_open(st, ctx, &e.data, None).await?;
    if e.data.capitalize {
        filings::ensure_unlocked_all(&st.db, ctx.id, crate::ledger::register_dates(st, ctx, e).await?).await?;
        crate::ledger::ensure_scheme_kept(st, ctx, e.id, None).await?;
    }
    Ok(())
}

/// Reverses `e`, still the version read at `version`, inside the caller's transaction; `copy`, its corrected copy,
/// takes over its receipts and its order (`purchasing::replace_bill`), with the hold submitted again if it has one.
/// Call `ensure_reversible` first.
pub(crate) async fn reverse_tx(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    e: &StoredExpense,
    version: time::OffsetDateTime,
    copy: Option<&StoredExpense>,
) -> AppResult<(StoredExpense, Option<crate::approvals::Submitted>)> {
    // Landed costs took part of its cost into stock: they are cancelled first.
    let out_of_books = StoredExpense { approval: Some("reversed".into()), ..e.clone() };
    crate::assembly::ensure_cost_kept(st, ctx, &mut *tx, &out_of_books, None).await?;
    let effects = crate::items::bill_effects(&mut *tx, ctx, e).await?;
    let (held, after) = match copy {
        Some(c) => {
            // The copy must cover the receipts as an edit of the bill would.
            let next = StoredExpense { data: c.data.clone(), approval: None, ..e.clone() };
            crate::assembly::ensure_cost_kept(st, ctx, &mut *tx, &next, Some(e)).await?;
            let held = purchasing::replace_bill(st, &mut *tx, ctx, e, c).await?;
            let booked = StoredExpense { approval: None, ..c.clone() };
            (held, crate::items::bill_effects(&mut *tx, ctx, &booked).await?)
        }
        None => {
            purchasing::take_off(st, &mut *tx, ctx, e.id).await?;
            (None, Vec::new())
        }
    };
    crate::items::ensure_effects_open(st, ctx, &effects, &after).await?;
    let mut reversed = e.clone();
    reversed.data.reversal = Some(crate::ledger::Reversal::now(ctx, copy.map(|c| c.id)));
    crate::revisions::track(&mut *tx, ctx, "expenses", e.id, &reversed.data).await?;
    let sealed = crate::chain::seal(&mut *tx, ctx, "expenses", e.id, &reversed.data).await?;
    reversed.updated_at = sqlx::query_scalar(
        "UPDATE expenses SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $4 AND deleted_at IS NULL AND approval IS NULL \
         RETURNING updated_at",
    )
    .bind(e.id)
    .bind(ctx.id)
    .bind(sealed)
    .bind(version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(changed)?;
    crate::vat_records::ensure_margin_source_kept(tx, ctx, e.id).await?;
    if e.data.capitalize {
        crate::ledger::ensure_not_sold_id(&mut *tx, ctx, e.id).await?;
    }
    match copy {
        Some(c) => {
            crate::aml::follow(&mut *tx, ctx, e.id, c.id).await?;
            movements(tx, ctx, c.id, Some(&e.data), Some(&c.data)).await?;
        }
        None => movements(tx, ctx, e.id, Some(&e.data), None).await?,
    }
    Ok((reversed, held))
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
    data.rate_unchecked = false;
    data.vat_rate(st, ctx).await?;
    let date = data.validate()?;
    if !filings::purchase_registration(st, ctx).await?(date) {
        data.recover_nothing();
    }
    crate::custom_fields::check(st, ctx, "expense", Some(e.id), &mut data.custom_fields).await?;
    data.paid_account = e.data.paid_account.clone().filter(|_| data.paid_at == e.data.paid_at);
    let same_supplier =
        data.supplier_trn == e.data.supplier_trn && v::fold(&data.supplier_name) == v::fold(&e.data.supplier_name);
    data.supplier_id = e.data.supplier_id.filter(|_| same_supplier);
    (data.reversal, data.corrects, data.corrects_version) = (None, Some(e.id), Some(rfc3339(e.updated_at)));
    data.payments = Some(Vec::new());
    plan_bill(st, ctx, &mut data, body.pay_later).await?;
    crate::ledger::check_accounts(st, ctx, &mut data, Some(&e.data)).await?;
    data.supply_check = e.data.supply_check.clone().filter(|_| same_supplier && same_supply(&e.data, &data));
    ensure_enterable(st, ctx, &data, None).await?;
    let approval = purchasing::approval_needed(st, ctx, &data).await?.then(|| "pending".to_string());
    Ok((data, date, approval, body.allow_duplicate))
}

/// The purchase's file and its type, decrypted.
pub(crate) async fn attachment(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Option<(Vec<u8>, String)>> {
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
    if let Some(d) = e.data.earlier_liability().or_else(|| e.data.tax_point()) {
        filings::ensure_unlocked(&st.db, ctx.id, d).await?;
    }
    ensure_independent(&st, &ctx, id).await?;
    let file = req.file.as_deref().map(parse_file).transpose()?;
    if file.is_none() && e.approval.is_none() && filings::adjusting_only(&st.db, ctx.id).await? {
        return Err(AppError::conflict(
            "adjusting_entries_only",
            "Corrections by adjusting entries only is on: a booked purchase keeps its file; add a new version instead",
        ));
    }
    let mut tx = ctx.begin(&st.db).await?;
    replace_attachment(&mut tx, &ctx, &e, file).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn replace_attachment(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    e: &StoredExpense,
    file: Option<(Vec<u8>, &'static str)>,
) -> AppResult<()> {
    let id = e.id;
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
        return Ok(()); // the same file again: nothing to keep
    }
    if let Some((bytes, mime)) = &old {
        retire_version(tx, ctx, e, bytes, mime).await?;
    }
    if let Some((bytes, mime)) = &file {
        add_version(tx, ctx, id, bytes, mime, None).await?;
    }
    sqlx::query("UPDATE expenses SET attachment_enc = $3, attachment_type = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(file.as_ref().map(|(b, _)| crypto::encrypt(&ctx.dek, format!("expenses-file:{id}").as_bytes(), b)))
        .bind(file.as_ref().map(|(_, m)| *m))
        .execute(&mut *tx)
        .await?;
    let side = |h: &Option<String>, m: Option<&str>| h.as_ref().map(|h| json!({ "sha256": h, "type": m }));
    let before = json!({ "attachment": side(&old_hash, old.as_ref().map(|(_, m)| m.as_str())) });
    let after = json!({ "attachment": side(&new_hash, file.as_ref().map(|(_, m)| *m)) });
    crate::revisions::record(tx, ctx, "expenses", id, Some(&before), &after).await?;
    let details = json!({ "expense_id": id, "old_sha256": old_hash, "new_sha256": new_hash });
    ctx.audit_tx(tx, "expense.attachment_updated", details).await?;
    Ok(())
}

/// Correct a refused self-bill and its purchase together. The supplier comes from the corrected
/// XML. Payments, tax attribution and cost allocations belong to the purchase and stay with it.
pub(crate) async fn correct_self_billed(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    xml: &str,
) -> AppResult<()> {
    let parsed = crate::inbound::parse_ubl(xml).map_err(AppError::internal)?;
    let issued = crate::inbound::expense_from(&parsed, None, None, None, None);
    crate::inbound::reconcile(&parsed, &issued)?;
    let mut e = load_locked(tx, ctx, id, false).await?;
    let data = &mut e.data;
    if data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    if data.document_number != issued.document_number
        || data.date != issued.date
        || data.currency != issued.currency
        || data.exchange_rate != issued.exchange_rate
        || data.credit_note != issued.credit_note
        || data.net_amount != issued.net_amount
        || data.vat_amount != issued.vat_amount
        || data.gross() != issued.gross()
    {
        return Err(AppError::conflict(
            "self_billed_purchase",
            "The purchase no longer matches the self-billed document",
        ));
    }
    ensure_open(st, ctx, data, e.imported).await?;
    if data.supplier_name != issued.supplier_name
        || data.supplier_trn != issued.supplier_trn
        || data.supplier_country != issued.supplier_country
    {
        lock_unbatched(tx, ctx, &[id]).await?;
        data.supplier_name = issued.supplier_name;
        data.supplier_trn = issued.supplier_trn;
        data.supplier_country = issued.supplier_country;
        data.supplier_id = None;
        data.supplier_office = None;
        data.supply_check = None;
        crate::suppliers::link_new(tx, ctx, data).await?;
        ensure_open(st, ctx, data, e.imported).await?;
        save_locked(tx, ctx, &mut e).await?;
        ctx.audit_tx(tx, "expense.updated", json!({"expense_id":id})).await?;
    }
    replace_attachment(tx, ctx, &e, Some((xml.as_bytes().to_vec(), "application/xml"))).await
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
                     "currency", "net_amount", "vat_amount", "total_amount", "treatment", "category", "lines", "confidence",
                     "notes"],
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
            "lines": {
                "type": "array",
                "description": "The document's lines when they differ in VAT treatment or kind of cost (e.g. a standard-rated and an exempt line); otherwise empty",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["description", "net_amount", "vat_amount", "treatment", "category"],
                    "properties": {
                        "description": nullable("What the line is for"),
                        "net_amount": nullable("Line total excluding VAT as a plain decimal"),
                        "vat_amount": nullable("VAT on the line as a plain decimal; 0.00 if none"),
                        "treatment": { "type": "string", "enum": TREATMENTS },
                        "category": { "type": "string", "enum": CATEGORIES },
                    }
                }
            },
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
Category 'entertainment' covers hospitality for clients or staff (meals, events), whose input VAT is usually blocked; \
'employee_benefits' covers what staff use for their own benefit (accommodation, transport, phones, gym, insurance). \
When lines differ in VAT treatment or kind of cost, list each line; otherwise leave lines empty. \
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
    let currency = s("currency").map(|x| x.to_ascii_uppercase()).filter(|x| v::is_currency(x));
    put("currency", currency.as_ref().map(|x| json!(x)));
    let treatment = s("treatment").filter(|x| TREATMENTS.contains(&x.as_str()));
    put("treatment", treatment.as_ref().map(|x| json!(x)));
    // A foreign seller does not charge the buyer's reverse charge. Use the price paid and
    // suggest the buyer's tax separately, including on each line of a mixed purchase.
    let amounts = |kind: &str, net: Option<Decimal>, vat: Option<Decimal>, total: Option<Decimal>| {
        if matches!(kind, "reverse_charge" | "import_goods") {
            let paid = net.or(total);
            (paid, paid.map(|n| self_assessed_vat(n, currency.as_deref().unwrap_or("AED"))))
        } else {
            (net.or_else(|| total.zip(vat).map(|(t, v)| t - v)), vat)
        }
    };
    let (net, vat) =
        amounts(treatment.as_deref().unwrap_or_default(), dec("net_amount"), dec("vat_amount"), dec("total_amount"));
    put("net_amount", net.map(|x| json!(x)));
    put("vat_amount", vat.map(|x| json!(x)));
    let category = s("category").filter(|x| CATEGORIES.contains(&x.as_str()));
    if category.as_deref().is_some_and(|c| BLOCKED_CATEGORIES.contains(&c)) {
        put("recoverable_percent", Some(json!("0"))); // blocked input tax by default; the accountant can change it
    }
    put("category", category.map(|x| json!(x)));
    // Lines only when the document mixes treatments or costs: each with its net and an allowed treatment.
    let lines: Vec<Value> = raw["lines"]
        .as_array()
        .map(|a| {
            a.iter()
                .take(MAX_LINES)
                .filter_map(|l| {
                    let t = |k: &str| l[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
                    let amount = |k: &str| {
                        t(k).and_then(|x| x.replace(',', "").parse::<Decimal>().ok())
                            .filter(|d| *d >= Decimal::ZERO && *d <= Decimal::from(1_000_000_000))
                            .map(round2)
                    };
                    let category =
                        t("category").filter(|x| CATEGORIES.contains(&x.as_str()) && x != "supplier_advance");
                    let category = category.unwrap_or_else(|| "other".into());
                    let blocked = BLOCKED_CATEGORIES.contains(&category.as_str());
                    let treatment = t("treatment")
                        .filter(|x| TREATMENTS.contains(&x.as_str()))
                        .unwrap_or_else(|| "standard".into());
                    let (net, vat) = amounts(&treatment, amount("net_amount"), amount("vat_amount"), None);
                    Some(json!({
                        "description": t("description").unwrap_or_default().chars().take(500).collect::<String>(),
                        "net_amount": net?,
                        "vat_amount": vat.unwrap_or_default(),
                        "treatment": treatment,
                        "category": category,
                        "recoverable_percent": if blocked { "0" } else { "100" },
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    if lines.len() > 1 {
        put("lines", Some(json!(lines)));
    }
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

    /// VAT and recovery a request leaves out are those the purchase form fills in: the table its test reads too.
    #[test]
    fn vat_left_out_is_worked_out_as_the_form_does() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../tests/fixtures/purchase_vat.json")).unwrap();
        assert!(cases.len() > 15);
        for c in &cases {
            let mut asked = json!({ "net_amount": c["net"] });
            for k in ["treatment", "customs", "currency", "category", "import_value"] {
                asked.as_object_mut().unwrap().extend(c.get(k).map(|v| (k.to_string(), v.clone())));
            }
            let expected = (d(c["vat"].as_str().unwrap()), d(c["recoverable"].as_str().unwrap()));
            let e = ExpenseData::asked(&asked).unwrap();
            assert_eq!((e.vat_amount, e.recoverable_percent), expected, "{c}");
            // The same on a line of a document, and through the API's request.
            let mut lines =
                json!({ "currency": asked["currency"], "lines": [asked, { "net_amount": "1", "vat_amount": "0" }] });
            lines.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            let e = ExpenseData::asked(&lines).unwrap();
            assert_eq!((e.lines[0].vat_amount, e.lines[0].recoverable_percent), expected, "{c}");
            assert_eq!((e.lines[1].vat_amount, e.lines[1].recoverable_percent), (d("0"), d("100")));
            let mut body = lines["lines"][0].clone();
            body["updated_at"] = json!("x");
            let body: ExpenseIn = serde_json::from_value(body).unwrap();
            assert_eq!((body.data.vat_amount, body.data.recoverable_percent), expected, "{c}");
            assert_eq!(body.updated_at.as_deref(), Some("x"));
        }
        // A supplier abroad without a TRN: a purchase that names neither its treatment nor its VAT is not guessed.
        let hosting = json!({ "supplier_name": "Hetzner", "supplier_country": "DE", "description": "Hosting", "date": "2026-11-02",
                              "category": "software", "currency": "EUR", "exchange_rate": "4.2", "net_amount": "500" });
        let refused = |asked: &Value| match ExpenseData::asked(asked).unwrap().validate() {
            Err(AppError::Validation(fields)) => fields,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(&hosting), [("treatment".to_string(), "required")]);
        let mut lines = hosting.clone();
        lines["lines"] = json!([{ "description": "Hosting", "net_amount": "500" },
                                { "description": "Domain", "net_amount": "10", "treatment": "reverse_charge" }]);
        assert_eq!(refused(&lines), [("lines.0.treatment".to_string(), "required")]);
        for (field, value) in
            [("treatment", "reverse_charge"), ("vat_amount", "0"), ("supplier_trn", "100123456700003")]
        {
            let mut said = hosting.clone();
            said[field] = json!(value);
            assert!(ExpenseData::asked(&said).unwrap().validate().is_ok(), "{field}");
        }
        // What is said stays, zero included; a benefit with its exception recovers.
        let said = json!({ "net_amount": "1000", "category": "entertainment", "vat_amount": "0", "recoverable_percent": "40" });
        let e = ExpenseData::asked(&said).unwrap();
        assert_eq!((e.vat_amount, e.recoverable_percent), (d("0"), d("40")));
        let insured = json!({ "net_amount": "1000", "category": "employee_benefits",
                              "employee_benefit": { "exception": "health_insurance", "children": 2 } });
        assert_eq!(ExpenseData::asked(&insured).unwrap().recoverable_percent, d("100"));
    }

    /// A change by the assistant: VAT and recovery follow what they are worked out from, unless given; VAT somebody typed
    /// is asked for, not guessed.
    #[test]
    fn a_change_moves_the_vat_with_its_basis() {
        let plain =
            ExpenseData::asked(&json!({ "net_amount": "1000", "category": "office", "description": "Paper" })).unwrap();
        let change = |e: &ExpenseData, c: Value| e.changed(&c, &[], true);
        let figures = |e: AppResult<ExpenseData>| e.map(|e| (e.vat_amount, e.recoverable_percent)).unwrap();
        assert_eq!(figures(change(&plain, json!({ "net_amount": "2000" }))), (d("100"), d("100")));
        assert_eq!(figures(change(&plain, json!({ "net_amount": "2000", "vat_amount": "7" }))), (d("7"), d("100")));
        assert_eq!(figures(change(&plain, json!({ "category": "entertainment" }))), (d("50"), d("0")));
        assert_eq!(figures(change(&plain, json!({ "category": "rent", "notes": "x" }))), (d("50"), d("100")));
        assert_eq!(figures(change(&plain, json!({ "treatment": "exempt" }))), (d("0"), d("100")));
        let party = change(&plain, json!({ "category": "entertainment" })).unwrap();
        assert_eq!(figures(change(&party, json!({ "category": "office" }))), (d("50"), d("100")));
        assert_eq!(
            figures(party.changed(&json!({ "category": "office" }), &[], false)),
            (d("50"), d("0")),
            "not registered"
        );
        // Imported goods for 10,000 worth 12,000 at customs, then 15,000: 750.
        let goods = json!({ "net_amount": "10000", "treatment": "import_goods", "import_value": "12000" });
        let goods = ExpenseData::asked(&goods).unwrap();
        assert_eq!(figures(change(&goods, json!({ "import_value": "15000" }))).0, d("750"));
        let typed = ExpenseData { vat_amount: d("45"), ..plain.clone() };
        assert!(matches!(change(&typed, json!({ "net_amount": "2000" })),
            Err(AppError::Validation(f)) if f == [("vat_amount".to_string(), "required")]));
        assert_eq!(figures(change(&typed, json!({ "notes": "kept" }))).0, d("45"));

        // Two lines, 100 + 5 and 200 + 10: the second becomes a dinner and keeps its account; a third is new.
        let two = json!({ "lines": [
            { "description": "A", "net_amount": "100", "category": "office" },
            { "description": "B", "net_amount": "200", "category": "office", "account": "6200" }] });
        let two = ExpenseData::asked(&two).unwrap();
        let lines = json!({ "lines": [{ "description": "A" }, { "category": "entertainment" }, { "description": "C", "net_amount": "10" }] });
        let e = two.changed(&lines, &[Some(0), Some(1), None], true).unwrap();
        let shown: Vec<_> = e.lines.iter().map(|l| (l.net_amount, l.vat_amount, l.recoverable_percent)).collect();
        assert_eq!(shown, [(d("100"), d("5"), d("100")), (d("200"), d("10"), d("0")), (d("10"), d("0.50"), d("100"))]);
        assert_eq!((e.lines[1].description.as_str(), e.lines[1].account.as_deref()), ("B", Some("6200")));

        // A line added to a purchase from a supplier abroad without a TRN is asked for its treatment, as a new purchase is.
        let hosting = json!({ "supplier_name": "Hetzner", "supplier_country": "DE", "description": "Hosting", "date": "2026-11-02",
            "category": "software", "currency": "EUR", "exchange_rate": "4", "net_amount": "500", "treatment": "reverse_charge" });
        let hosting = ExpenseData::asked(&hosting).unwrap();
        let add = |line: Value| {
            let lines = json!({ "lines": [{ "description": "Hosting" }, line] });
            hosting.changed(&lines, &[Some(0), None], true).unwrap()
        };
        let support = json!({ "description": "Support", "category": "software", "net_amount": "100", "new": true });
        assert!(matches!(add(support.clone()).validate(),
            Err(AppError::Validation(f)) if f == [("lines.1.treatment".to_string(), "required")]));
        let mut said = support;
        said["treatment"] = json!("reverse_charge");
        let e = add(said);
        assert!(e.validate().is_ok());
        assert_eq!(e.totals().total_aed, d("2400"), "EUR 600 owed at 4.00, no VAT to the supplier");
    }

    /// One number under two suppliers of one name, each with its profile: the credit note is for the bill of its own. A bill
    /// linked to none is found by name.
    #[test]
    fn a_credit_note_is_for_the_bill_of_its_own_supplier() {
        let of = |supplier: Option<u128>, credit_note: bool| ExpenseData {
            supplier_name: "Gulf Timber".into(),
            supplier_id: supplier.map(Uuid::from_u128),
            document_number: Some(if credit_note { "CN-1" } else { "INV1" }.into()),
            original_document: credit_note.then(|| "inv1".into()),
            credit_note,
            ..Default::default()
        };
        let note = of(Some(1), true);
        assert!(of(Some(1), false).corrected_by(&note));
        assert!(!of(Some(2), false).corrected_by(&note));
        assert!(of(None, false).corrected_by(&note));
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
    fn a_multi_line_purchase_claims_each_lines_share() {
        let line = |net: &str, vat: &str, treatment: &str, percent: &str| PurchaseLine {
            net_amount: d(net),
            vat_amount: d(vat),
            treatment: treatment.into(),
            recoverable_percent: d(percent),
            ..Default::default()
        };
        // USD at 3.6725: 50 of VAT in full, 20 of it half blocked (Executive Regulation Art. 53), none on an exempt line.
        let mut e = ExpenseData {
            currency: "USD".into(),
            exchange_rate: Some(d("3.6725")),
            lines: vec![
                line("1000", "50", "standard", "100"),
                line("400", "20", "standard", "50"),
                line("300", "0", "exempt", "100"),
            ],
            ..Default::default()
        };
        assert_eq!(e.claimable_vat_aed(), d("183.63") + d("36.73"), "each line rounded on its own");
        e.credit_note = true;
        assert_eq!(e.claimable_vat_aed(), -(d("183.63") + d("36.73")));
        // A line's project, deductibility and benefit record are tags: they do not change what posts.
        let mut tagged = e.clone();
        tagged.lines[0].project_id = Some(Uuid::now_v7());
        tagged.lines[0].deductibility = Some("entertainment".into());
        assert_eq!(e.posted(), tagged.posted());
        tagged.lines[0].vat_amount = d("51");
        assert_ne!(e.posted(), tagged.posted());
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
            ExpenseData { dims: [(Uuid::now_v7(), d("100"))].into(), ..base.clone() },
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

    fn line(treatment: &str, net: &str, vat: &str) -> PurchaseLine {
        PurchaseLine {
            description: format!("{treatment} line"),
            treatment: treatment.into(),
            net_amount: d(net),
            vat_amount: d(vat),
            ..Default::default()
        }
    }

    fn bill(lines: Vec<PurchaseLine>) -> ExpenseData {
        let mut e = ExpenseData {
            date: "2027-01-20".into(),
            supplier_name: "Gulf Supplies".into(),
            description: "Bill".into(),
            lines,
            ..Default::default()
        };
        e.normalize();
        e
    }

    /// B001: a bill mixing treatments is the sum of its lines, each in its own box; the header carries the totals.
    #[test]
    fn lines_add_up_by_treatment() {
        let e = bill(vec![line("standard", "1000", "50"), line("exempt", "500", "0")]);
        assert_eq!((e.net_amount, e.vat_amount, e.treatment.as_str()), (d("1500"), d("50"), "standard"));
        let t = e.totals();
        assert_eq!(
            (t.net_aed, t.vat_aed, t.recoverable_vat_aed, t.total_aed),
            (d("1500"), d("50"), d("50"), d("1550"))
        );
        assert_eq!(e.gross(), d("1550"));
        assert!(e.validate().is_ok());
        let parts = e.parts();
        assert_eq!(parts.iter().map(|p| p.treatment.as_str()).collect::<Vec<_>>(), ["standard", "exempt"]);
        // Abroad: reverse-charge VAT on the services line only, nothing paid to the supplier for it.
        let mut abroad = bill(vec![line("reverse_charge", "1000", "50"), line("zero", "1000", "0")]);
        abroad.supplier_country = "DE".into();
        let t = abroad.totals();
        assert_eq!((t.vat_aed, t.total_aed, abroad.gross()), (d("50"), d("2000"), d("2000")));
        // Every line is checked on its own; a deduction line may be negative while the document stays positive.
        let bad = bill(vec![line("standard", "1000", "50"), line("exempt", "500", "25")]);
        assert!(bad.validate().is_err(), "an exempt line carries no VAT");
        let deduction = bill(vec![line("standard", "8000", "400"), line("standard", "-5000", "-250")]);
        assert!(deduction.validate().is_ok());
        let over = bill(vec![line("standard", "1000", "50"), line("standard", "-5000", "-250")]);
        assert!(over.validate().is_err(), "the document never goes negative");
        let sign = bill(vec![line("standard", "1000", "-50"), line("zero", "10", "0")]);
        assert!(sign.validate().is_err(), "VAT goes the line's way");
        let lines = (0..=MAX_LINES).map(|_| line("zero", "1", "0")).collect();
        assert!(bill(lines).validate().is_err(), "at most {MAX_LINES} lines");
    }

    /// B039: input tax is recovered from the day the tax invoice is received (or a later VAT date the user picks),
    /// never before; a credit note reduces it when received, with no choice.
    #[test]
    fn tax_point_follows_receipt() {
        let mut e = ExpenseData {
            date: "2027-01-20".into(),
            supplier_name: "Gulf Supplies".into(),
            description: "Bill".into(),
            net_amount: d("100"),
            vat_amount: d("5"),
            ..Default::default()
        };
        assert_eq!(e.tax_point(), v::parse_date("2027-01-20"));
        e.received_on = Some("2027-03-05".into());
        assert_eq!(e.validate().ok(), v::parse_date("2027-03-05"), "the stored date is the tax point");
        e.vat_date = Some("2027-04-01".into());
        assert_eq!(e.validate().ok(), v::parse_date("2027-04-01"));
        e.vat_date = Some("2027-03-04".into());
        assert!(e.validate().is_err(), "not before it was received");
        e.vat_date = None;
        e.received_on = Some("2027-01-19".into());
        assert!(e.validate().is_err(), "not received before it was issued");
        let mut credit = ExpenseData { credit_note: true, received_on: Some("2027-04-02".into()), ..e.clone() };
        credit.date = "2027-03-31".into();
        assert_eq!(credit.validate().ok(), v::parse_date("2027-04-02"));
        credit.treatment = "reverse_charge".into();
        credit.supply_date = Some("2027-03-15".into());
        assert_eq!(credit.liability_day(), v::parse_date("2027-03-15"), "stored credit without receipt marker");
        credit.normalize();
        assert_eq!(credit.liability_day(), v::parse_date("2027-04-02"));
        credit.vat_date = Some("2027-05-01".into());
        assert!(credit.validate().is_err(), "a credit note reduces input tax when received");
        // Received on its date, or claimed when received: nothing is kept, the purchase is as before.
        let mut same = ExpenseData { received_on: Some("2027-01-20".into()), ..e.clone() };
        same.normalize();
        assert_eq!(same.received_on, None);
    }

    /// B006: a purchase stored before bills had payments is read as it was booked: a payment date on or before the day
    /// the company moved (`cut`) stays its payment; one after it is the bill's due date and it stays owed.
    #[test]
    fn purchases_from_before_payments() {
        let id = Uuid::now_v7();
        let cut = v::parse_date("2026-12-14");
        let legacy = |paid_at: Option<&str>, method: Option<&str>| ExpenseData {
            date: "2026-11-01".into(),
            net_amount: d("1000"),
            vat_amount: d("50"),
            paid_at: paid_at.map(str::to_string),
            payment_method: method.map(str::to_string),
            ..Default::default()
        };
        let mut past = legacy(Some("2026-11-15"), Some("bank_transfer"));
        let stored = |d: &ExpenseData, imported: Option<Date>| StoredExpense {
            id,
            data: d.clone(),
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
            deferral: None,
            rules_from: None,
        };
        let entries = |d: &ExpenseData| -> Vec<_> {
            [crate::ledger::Basis::Accrual, crate::ledger::Basis::Cash]
                .into_iter()
                .flat_map(|b| crate::ledger::expense_postings(&stored(d, None), b))
                .map(|p| (p.date, p.source, p.lines))
                .collect()
        };
        let before = entries(&past);
        past.upgrade(id, false, cut);
        assert_eq!((past.due_date.as_deref(), past.paid_at.as_deref()), (None, Some("2026-11-15")), "paid then");
        assert_eq!(entries(&past), before, "re-derived, the closed months post as they did");
        let mut future = legacy(Some("2026-12-20"), Some("bank_transfer"));
        future.upgrade(id, false, cut);
        assert_eq!((future.due_date.as_deref(), future.paid_at.as_deref()), (Some("2026-12-20"), None), "owed");
        // Paid (a bank line or a batch set-off) on the very day the company moved: paid then, as the books posted it.
        let mut on_cut = legacy(Some("2026-12-14"), Some("bank_transfer"));
        on_cut.paid_account = Some("1011".into());
        let before = entries(&on_cut);
        on_cut.upgrade(id, false, cut);
        assert_eq!((on_cut.due_date.as_deref(), entries(&on_cut)), (None, before), "never owed again");
        let mut planned = legacy(Some("2026-12-14"), None);
        planned.upgrade(id, false, cut);
        assert_eq!(planned.due_date.as_deref(), Some("2026-12-14"), "only planned for that day: still owed");
        let mut card = legacy(Some("2026-12-20"), Some("credit_card"));
        card.upgrade(id, false, cut);
        assert_eq!(card.due_date, None, "paid by card when bought");
        let mut unknown = legacy(Some("2026-12-20"), None);
        unknown.upgrade(id, false, None);
        assert_eq!(unknown.due_date, None, "no cut (a company created later): kept as it was");
        // An imported bill a bank line paid: that payment, under the purchase's own id.
        let mut imported = legacy(Some("2026-12-02"), Some("bank_transfer"));
        imported.paid_account = Some("1011".into());
        imported.upgrade(id, true, cut);
        let p = &imported.paid()[0];
        assert_eq!(
            (p.id, p.date.as_str(), p.amount, p.account.as_deref()),
            (id, "2026-12-02", d("1050"), Some("1011"))
        );
        // One paid in cash by hand after its cut-over stays paid out of 1000 Cash, as the books posted it.
        let mut cash = legacy(Some("2026-12-03"), Some("cash"));
        cash.upgrade(id, true, cut);
        let lines: Vec<_> =
            crate::ledger::expense_postings(&stored(&cash, v::parse_date("2026-11-30")), crate::ledger::Basis::Accrual)
                .into_iter()
                .flat_map(|p| p.lines.into_iter().map(move |l| (p.date.to_string(), l.account, l.debit, l.credit)))
                .collect();
        let row = |code: &str, dr: &str, cr: &str| ("2026-12-03".to_string(), code.to_string(), d(dr), d(cr));
        assert_eq!(lines, [row("2000", "1050", "0"), row("1000", "0", "1050")]);
        // Upgraded once: a stored list is never read again.
        let mut again = future.clone();
        again.paid_at = Some("2026-12-30".into());
        again.upgrade(id, false, cut);
        assert_eq!(again.due_date.as_deref(), Some("2026-12-20"));
        // Saved now: a payment date still to come is a bill due then, never a payment by the date passing.
        let mut plan = legacy(Some("2026-12-20"), Some("cheque"));
        plan.plan_as_bill(v::parse_date("2026-12-14").unwrap());
        assert_eq!((plan.due_date.as_deref(), plan.paid_at.as_deref()), (Some("2026-12-20"), None));
        // An advance is money paid to the supplier, never a bill to pay later.
        let mut advance = ExpenseData {
            date: "2026-12-14".into(),
            supplier_name: "Gulf Supplies".into(),
            description: "Advance".into(),
            category: "supplier_advance".into(),
            treatment: "out_of_scope".into(),
            net_amount: d("5000"),
            paid_at: Some("2026-12-20".into()),
            ..Default::default()
        };
        advance.plan_as_bill(v::parse_date("2026-12-14").unwrap());
        assert_eq!((advance.due_date.as_deref(), advance.paid_at.as_deref()), (None, Some("2026-12-20")));
        assert!(advance.validate().is_ok());
        let project = Uuid::now_v7();
        advance.project_id = Some(project);
        assert_eq!(advance.project_net_aed(project), None, "money held, not a cost of the project");
        advance.due_date = Some("2026-12-20".into());
        assert!(advance.validate().is_err(), "an advance to pay later");
    }

    /// B003: Executive Regulation Art. 53(1)(c) as amended by Cabinet Decision 149/2026 from 1 October 2026.
    #[test]
    fn employee_benefit_exceptions() {
        let (before, from) = (v::parse_date("2026-09-30").unwrap(), v::parse_date("2026-10-01").unwrap());
        let b = |exception: &str, case: Option<&str>, tick: bool, file: bool| EmployeeBenefit {
            exception: exception.into(),
            policy_case: case.map(str::to_string),
            no_cash_alternative: tick,
            policy_file: file.then(|| "HR-POL-7".into()),
            ..Default::default()
        };
        assert!(b("none", None, false, false).assess(from, None).is_err());
        assert!(b("none", None, false, false).assess(before, None).is_err(), "blocked under the old rule too");
        assert_eq!(b("labour_law", None, false, false).assess(from, None), Ok(None));
        // A contract or policy: any before the decision, only an FTA Decision 17/2026 case and its conditions after.
        assert_eq!(b("contract_or_policy", None, false, true).assess(before, None), Ok(None));
        assert!(b("contract_or_policy", None, false, true).assess(from, None).is_err());
        assert_eq!(b("contract_or_policy", Some("transport"), true, false).assess(from, None), Ok(None));
        assert!(b("contract_or_policy", Some("transport"), false, false).assess(from, None).is_err());
        assert_eq!(b("contract_or_policy", Some("phone_internet"), false, true).assess(from, None), Ok(None));
        assert!(b("contract_or_policy", Some("phone_internet"), false, false).assess(from, None).is_err());
        let hire = b("contract_or_policy", Some("new_hire_accommodation"), false, false);
        assert_eq!(hire.assess(from, Some(30)), Ok(None));
        assert_eq!(hire.assess(from, Some(31)), Ok(Some("over_30_days")));
        // Health insurance: the employee, one spouse and three children under 18.
        let family = |spouses: u8, children: u8| EmployeeBenefit {
            spouses,
            children,
            ..b("health_insurance", None, false, false)
        };
        assert_eq!(family(1, 3).assess(from, None), Ok(None));
        assert_eq!(family(1, 4).assess(from, None), Ok(Some("family_beyond_limit")));
        // Without a valid exception the share recovered is nil, whatever was entered.
        let mut staff = ExpenseData {
            date: "2026-10-01".into(),
            category: "employee_benefits".into(),
            recoverable_percent: d("100"),
            employee_benefit: Some(b("contract_or_policy", Some("transport"), false, false)),
            ..Default::default()
        };
        staff.normalize();
        assert_eq!(staff.recoverable_percent, d("0"));
        staff.employee_benefit = Some(b("contract_or_policy", Some("transport"), true, false));
        staff.recoverable_percent = d("100");
        staff.normalize();
        assert_eq!(staff.recoverable_percent, d("100"));
        let mut other =
            ExpenseData { employee_benefit: Some(b("labour_law", None, false, false)), ..Default::default() };
        other.normalize();
        assert_eq!(other.employee_benefit, None, "only employee benefits carry the record");
    }

    #[test]
    fn suggested_lines_are_sanitized() {
        let raw = json!({
            "category": "office",
            "lines": [
                { "description": "Paper", "net_amount": "1,000.00", "vat_amount": "50", "treatment": "standard", "category": "office" },
                { "description": "Insurance", "net_amount": "500", "vat_amount": null, "treatment": "bogus", "category": "employee_benefits" },
                { "description": "No amount", "net_amount": null, "vat_amount": "1", "treatment": "zero", "category": "other" },
                { "description": "Negative", "net_amount": "-5", "vat_amount": "0", "treatment": "zero", "category": "other" }
            ]
        });
        let lines = sanitize(&raw)["suggestion"]["lines"].clone();
        assert_eq!(lines.as_array().unwrap().len(), 2, "{lines}");
        assert_eq!(
            (lines[0]["net_amount"].as_str(), lines[1]["treatment"].as_str()),
            (Some("1000.00"), Some("standard"))
        );
        assert_eq!(lines[1]["recoverable_percent"], "0", "a staff benefit is blocked by default");
        let one = json!({ "lines": [{ "description": "Paper", "net_amount": "10", "vat_amount": "0.5", "treatment": "standard", "category": "office" }] });
        assert!(sanitize(&one)["suggestion"].get("lines").is_none(), "one line is the purchase itself");
    }

    fn day(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }

    /// A bill of `net` + 5% VAT dated 10 January 2027, due `due`, with `payments` as `(date, amount, method)`.
    fn unpaid_bill(net: &str, due: &str, payments: &[(&str, &str, &str)]) -> StoredExpense {
        let now = time::OffsetDateTime::now_utc();
        let data = ExpenseData {
            date: "2027-01-10".into(),
            supplier_name: "Gulf Supplies".into(),
            description: "Bill".into(),
            net_amount: d(net),
            vat_amount: round2(d(net) * d("0.05")),
            due_date: Some(due.into()),
            payments: Some(
                payments
                    .iter()
                    .map(|(on, amount, method)| BillPayment {
                        id: Uuid::now_v7(),
                        date: (*on).into(),
                        amount: d(amount),
                        method: (*method).into(),
                        ..Default::default()
                    })
                    .collect(),
            ),
            ..Default::default()
        };
        StoredExpense {
            id: Uuid::now_v7(),
            data,
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: now,
            updated_at: now,
            deferral: None,
            rules_from: None,
        }
    }

    fn changes(e: &StoredExpense) -> Vec<(String, &'static str, Decimal)> {
        e.input_vat_changes().into_iter().map(|c| (c.date.to_string(), c.reason, c.box9)).collect()
    }

    #[test]
    fn customs_vat_is_not_deferred() {
        let mut e = unpaid_bill("12000", "2027-02-01", &[]);
        e.data.lines = vec![
            PurchaseLine {
                net_amount: d("12000"),
                vat_amount: d("600"),
                treatment: "standard".into(),
                recoverable_percent: d("100"),
                ..Default::default()
            },
            PurchaseLine {
                net_amount: d("4000"),
                vat_amount: d("200"),
                treatment: "import_goods".into(),
                customs: "paid_at_customs".into(),
                recoverable_percent: d("100"),
                ..Default::default()
            },
        ];
        let until = Some(day("2027-04-01"));
        e.deferral = Some(Deferral { from: day("2027-01-10"), until, amount: None, credits: Vec::new() });
        let c = changes(&e);
        assert_eq!((c[0].2, c[1].2), (d("-600"), d("600")));
    }

    /// B040: "the tax period following the expiry" (VATP017) is the one holding the first day after the six months.
    #[test]
    fn six_months_after_the_due_date() {
        assert_eq!(add_months(day("2026-12-31"), 6), day("2027-06-30"), "the shorter month's last day");
        assert_eq!(add_months(day("2027-08-31"), 6), day("2028-02-29"));
        assert_eq!(add_months(day("2027-03-15"), -12), day("2026-03-15"));
        assert_eq!(unpaid_reduced_on(day("2026-12-31")), day("2027-07-01"));
        // Mid-period expiry pins the reading: due 31 January, the six months end on 31 July, and the return holding
        // 1 August (Q3 2027 for calendar quarters) takes the reduction, not Q4.
        let reduced = unpaid_reduced_on(day("2027-01-31"));
        assert_eq!(reduced, day("2027-08-01"));
        let quarters = crate::filings::Settings {
            vat_months: 3,
            vat_anchor: day("2027-01-01"),
            vat_first_end: None,
            vat_changes: vec![],
            vat_final: None,
            ct_year_end_month: 12,
            reminders: false,
            ct_first: None,
            ct_uae_formation: false,
            ct_transitions: vec![],
            tourist_refunds: false,
            rc_declarations: String::new(),
            holidays: Default::default(),
        };
        assert_eq!(crate::filings::vat_period(&quarters, reduced).start, day("2027-07-01"));
    }

    #[test]
    fn rent_instalments_have_their_own_six_months() {
        let due = "2026-01-01";
        let mut bill = unpaid_bill("12000", due, &[]);
        bill.data.date = due.into();
        let payment = |day: &str| BillPayment {
            id: Uuid::now_v7(),
            date: due.into(),
            amount: d("3150"),
            method: "cheque".into(),
            cheque: Some(Uuid::now_v7()),
            cheque_date: Some(day.into()),
            cleared: Some(crate::invoices::Deposit { date: day.into(), ..Default::default() }),
            ..Default::default()
        };
        bill.data.payments = Some([due, "2026-04-01", "2026-07-01", "2026-10-01"].map(payment).to_vec());
        assert!(changes(&bill).is_empty());
        let last = |e: &mut StoredExpense, on: &str| {
            e.data.payments.as_mut().unwrap()[3].cleared.as_mut().unwrap().date = on.into();
        };
        last(&mut bill, "2026-10-15");
        assert!(changes(&bill).is_empty());
        last(&mut bill, "2027-04-15");
        assert_eq!(
            changes(&bill),
            [("2027-04-02".into(), "unpaid", d("-150")), ("2027-04-15".into(), "paid", d("150"))]
        );
        let payments = bill.data.payments.as_mut().unwrap();
        payments[3].cleared = None;
        let cheque = payments[3].cheque;
        let mut undated = bill.clone();
        undated.data.payments.as_mut().unwrap()[3].cheque_date = None;
        let reduced = [("2026-07-02".into(), "unpaid", d("-150"))];
        assert_eq!(changes(&undated), reduced);
        bill.data.payments.as_mut().unwrap().push(BillPayment {
            cheque,
            date: "2026-10-01".into(),
            amount: d("-3150"),
            method: "cheque".into(),
            ..Default::default()
        });
        assert_eq!(changes(&bill), [("2026-10-01".into(), "unpaid", d("-150"))]);
    }

    fn rent_cheque(net: &str, handed: &str, dated: &str) -> StoredExpense {
        let due = "2026-01-01";
        let mut bill = unpaid_bill(net, due, &[]);
        bill.data.date = due.into();
        bill.data.payments = Some(vec![BillPayment {
            id: Uuid::now_v7(),
            date: handed.into(),
            amount: bill.payable_amount(),
            method: "cheque".into(),
            cheque: Some(Uuid::now_v7()),
            cheque_date: Some(dated.into()),
            ..Default::default()
        }]);
        bill
    }

    #[test]
    fn correcting_a_cheque_date_changes_the_instalments_deadline() {
        let mut bill = rent_cheque("3000", "2026-01-01", "2026-01-01");
        assert_eq!(changes(&bill), [("2026-07-02".into(), "unpaid", d("-150"))]);
        let original = bill.clone();
        bill.data.payments.as_mut().unwrap()[0].cheque_date = Some("2026-10-01".into());
        assert!(changed_vat_dates(&original, &bill).contains(&day("2026-07-02")));
        assert_eq!(changes(&bill), [("2027-04-02".into(), "unpaid", d("-150"))]);
        bill.data.payments.as_mut().unwrap()[0].cleared =
            Some(crate::invoices::Deposit { date: "2026-10-01".into(), ..Default::default() });
        assert!(changes(&bill).is_empty());
    }

    #[test]
    fn a_cheque_extends_the_terms_only_until_it_comes_back() {
        for (back, reduced) in
            [("2026-05-01", "2026-07-02"), ("2026-11-03", "2026-11-03"), ("2027-05-10", "2027-05-02")]
        {
            let mut bill = rent_cheque("12000", "2026-01-01", "2026-11-01");
            let payments = bill.data.payments.as_mut().unwrap();
            payments.push(BillPayment {
                cheque: payments[0].cheque,
                date: back.into(),
                amount: d("-12600"),
                method: "cheque".into(),
                ..Default::default()
            });
            assert_eq!(changes(&bill), [(reduced.into(), "unpaid", d("-600"))]);
        }
    }

    #[test]
    fn a_cheque_given_after_six_months_recovers_tax_only_on_clearance() {
        let mut bill = rent_cheque("3000", "2026-11-01", "2026-11-01");
        let reduction = ("2026-07-02".into(), "unpaid", d("-150"));
        assert_eq!(changes(&bill), std::slice::from_ref(&reduction));
        bill.data.payments.as_mut().unwrap()[0].cleared =
            Some(crate::invoices::Deposit { date: "2026-11-05".into(), ..Default::default() });
        assert_eq!(changes(&bill), [reduction, ("2026-11-05".into(), "paid", d("150"))]);
    }

    /// B040 (Executive Regulation Art. 54(2); VATP017; Decree-Law Art. 64(2)-(3)): input tax on what a bill still owes
    /// six months after its due date is taken back the day after, and recovered again as it is paid.
    #[test]
    fn unpaid_bills_give_back_their_input_tax() {
        // Due 31 December 2026, unpaid when the six months end on 30 June 2027: -50 on 1 July, +50 when paid.
        let late = unpaid_bill("1000", "2026-12-31", &[("2027-11-15", "1050", "bank_transfer")]);
        assert_eq!(
            changes(&late),
            [("2027-07-01".into(), "unpaid", d("-50.00")), ("2027-11-15".into(), "paid", d("50.00"))]
        );
        // Paid on the last day of the six months: nothing.
        assert!(changes(&unpaid_bill("1000", "2026-12-31", &[("2027-06-30", "1050", "cash")])).is_empty());
        // Paid the first day after: taken back and recovered the same day, so nothing either.
        assert!(changes(&unpaid_bill("1000", "2026-12-31", &[("2027-07-01", "1050", "cheque")])).is_empty());
        // Brought over from another app: its input tax comes back here only when the six months end after the cut-over.
        let mut old = unpaid_bill("1000", "2026-12-31", &[]);
        old.imported = Some(day("2027-06-30"));
        assert_eq!(changes(&old), [("2027-07-01".into(), "unpaid", d("-50.00"))]);
        old.imported = Some(day("2027-07-01"));
        assert!(changes(&old).is_empty());
        // Taken back there, it is recovered here as the bill is paid, and a supplier's notice takes nothing more.
        let halves: &[_] = &[("2027-08-10", "525", "bank_transfer"), ("2027-11-01", "525", "bank_transfer")];
        let recovered = [("2027-08-10".into(), "paid", d("25.00")), ("2027-11-01".into(), "paid", d("25.00"))];
        let mut old = unpaid_bill("1000", "2026-12-31", halves);
        old.imported = Some(day("2027-07-31"));
        assert_eq!(changes(&old), recovered);
        // On days closed before that rule started nothing moved: the first half stays out, the second comes back.
        for (from, moved) in [("2027-08-01", &recovered[..]), ("2027-10-01", &recovered[1..]), ("2028-01-01", &[])] {
            old.rules_from = Some(day(from));
            assert_eq!(changes(&old), moved, "{from}");
        }
        old.rules_from = None;
        old.data.bad_debt_notice = Some(BadDebtNotice { date: "2027-08-05".into(), amount: d("1050") });
        assert_eq!(changes(&old), recovered);
        // The old app says it took nothing back: it goes back on the first day here.
        (old.data.bad_debt_notice, old.data.vat_taken_back) = (None, Some(Decimal::ZERO));
        assert_eq!(changes(&old)[0], ("2027-08-01".into(), "unpaid", d("-50.00")));
        assert_eq!(changes(&old)[1..], recovered);
        // It took all of it on a notice before the six months, or 20 of the 50: the last to be paid.
        let mut old = unpaid_bill("1000", "2027-06-30", halves);
        (old.imported, old.data.vat_taken_back) = (Some(day("2027-07-31")), Some(d("50")));
        assert_eq!(changes(&old), recovered);
        old.data.vat_taken_back = Some(d("20"));
        assert_eq!(changes(&old), [("2027-11-01".into(), "paid", d("20.00"))]);
        // Half paid before: only the unpaid half; the later payment restores exactly that half.
        let half = unpaid_bill(
            "1000",
            "2027-01-31",
            &[("2027-03-01", "525", "bank_transfer"), ("2027-10-02", "525", "cheque")],
        );
        assert_eq!(
            changes(&half),
            [("2027-08-01".into(), "unpaid", d("-25.00")), ("2027-10-02".into(), "paid", d("25.00"))]
        );
        // Thirds round on the running state: the pieces add up to the whole and back to nothing.
        let thirds =
            unpaid_bill("100", "2027-01-31", &[("2027-09-01", "35", "cheque"), ("2027-09-02", "35", "cheque")]);
        let c = thirds.input_vat_changes();
        assert_eq!(c.iter().map(|c| c.box9).collect::<Vec<_>>(), [d("-5.00"), d("1.67"), d("1.66")]);
        assert_eq!(c.iter().map(|c| c.suspended + c.box9).sum::<Decimal>(), Decimal::ZERO, "1300 against 1310");
        // A supplier's write-off notice: -VAT on the notice's day, +VAT when paid, never twice with the six months.
        let mut noticed = unpaid_bill("1000", "2027-02-09", &[("2027-11-20", "1050", "bank_transfer")]);
        noticed.data.bad_debt_notice = Some(BadDebtNotice { date: "2027-07-15".into(), amount: d("1050") });
        assert_eq!(
            changes(&noticed),
            [("2027-07-15".into(), "bad_debt", d("-50.00")), ("2027-11-20".into(), "paid", d("50.00"))]
        );
        // Recomputing gives the same changes; a purchase paid when bought has none.
        assert_eq!(noticed.input_vat_changes(), noticed.input_vat_changes());
        let mut bought = unpaid_bill("1000", "2027-01-31", &[]);
        (bought.data.due_date, bought.data.payment_method) = (None, Some("card".into()));
        assert!(bought.input_vat_changes().is_empty());
        // A tax invoice received after the six months: recovered and taken back in the same return.
        let mut received = unpaid_bill("1000", "2027-01-31", &[]);
        received.data.received_on = Some("2027-09-10".into());
        assert_eq!(changes(&received), [("2027-09-10".into(), "unpaid", d("-50.00"))]);
    }

    #[test]
    fn only_a_linked_credit_reduces_the_unpaid_tax_base() {
        let mut bill = unpaid_bill("2000", "2027-01-31", &[("2027-09-01", "1050", "credit_note")]);
        bill.data.document_number = Some("B".into());
        bill.data.vat_amount = d("50");
        bill.data.net_amount = d("2050");
        let mut credit = ExpenseData {
            credit_note: true,
            original_document: Some("A".into()),
            net_amount: d("1050"),
            treatment: "zero".into(),
            ..Default::default()
        };
        assert_eq!(bill.data.credited_vat(&credit, d("1050")), None);
        // Unmarked applications, including historical ones, settle half.
        assert_eq!(changes(&bill)[1].2, d("25"));
        credit.original_document = Some("B".into());
        // A cancellation of the zero-rated line leaves all 50 outstanding.
        let tax = bill.data.credited_vat(&credit, d("1050"));
        bill.data.payments.as_mut().unwrap()[0].credited_vat = tax;
        assert_eq!(changes(&bill), [("2027-08-01".into(), "unpaid", d("-50"))]);
    }

    /// B151: retention held back on a bill is not due until released, so the six months run from its release.
    #[test]
    fn retention_is_unpaid_six_months_after_its_release() {
        // 10% held from the bill's date, the rest paid; released on 10 March 2028 and paid on 20 March: nothing.
        let bill = |paid: &[(&str, &str, &str)]| {
            let mut all = vec![("2027-01-01", "105", "retention"), ("2027-01-20", "945", "bank_transfer")];
            all.extend_from_slice(paid);
            unpaid_bill("1000", "2027-01-31", &all)
        };
        assert!(
            changes(&bill(&[("2028-03-10", "-105", "retention"), ("2028-03-20", "105", "bank_transfer")])).is_empty()
        );
        // Unpaid on 10 September 2028, the day after six months from its release: its share taken back then.
        let late = bill(&[("2028-03-10", "-105", "retention"), ("2028-12-01", "105", "bank_transfer")]);
        assert_eq!(
            changes(&late),
            [("2028-09-11".into(), "unpaid", d("-5.00")), ("2028-12-01".into(), "paid", d("5.00"))]
        );
    }

    /// 20 of a fee's 50 of deferred input tax given back: the credit takes back its 20 itself, so 20 less is held from its
    /// day and the release finds 30; given back after the release, nothing is held any more.
    #[test]
    fn a_credited_fee_holds_less() {
        let mut fee = unpaid_bill("1000", "2027-01-31", &[]);
        (fee.data.due_date, fee.data.treatment) = (None, "standard".into());
        let held = |until: Option<&str>, on: &str| {
            let credits = vec![(day(on), d("20"))];
            Some(Deferral { from: day("2027-01-10"), until: until.map(day), amount: None, credits })
        };
        fee.deferral = held(Some("2027-04-01"), "2027-02-10");
        assert_eq!(
            changes(&fee),
            [
                ("2027-01-10".into(), "deferred", d("-50.00")),
                ("2027-02-10".into(), "credited", d("20.00")),
                ("2027-04-01".into(), "released", d("30.00"))
            ]
        );
        assert!(fee.input_vat_changes().iter().all(|c| c.cost.is_zero()), "between 1300 and 1310 only");
        fee.deferral = held(Some("2027-04-01"), "2027-05-10");
        assert_eq!(changes(&fee)[1..], [("2027-04-01".into(), "released", d("50.00"))]);
        // Never released, and given back on the day of the fee itself: 30 are held from the start.
        fee.deferral = held(None, "2027-01-10");
        assert_eq!(changes(&fee), [("2027-01-10".into(), "deferred", d("-30.00"))]);
    }

    /// Decree-Law Art. 64(2): a supplier's write-off takes back the input tax on what it wrote off, retention released
    /// before its notice included; the six months from a release are Executive Regulation Art. 54(2)'s only.
    #[test]
    fn a_bad_debt_notice_counts_retention_released_before_it() {
        let mut bill = unpaid_bill(
            "1000",
            "2027-01-31",
            &[("2027-01-15", "105", "retention"), ("2027-05-01", "-105", "retention")],
        );
        bill.data.bad_debt_notice = Some(BadDebtNotice { date: "2027-09-01".into(), amount: d("1050") });
        assert_eq!(
            changes(&bill),
            [("2027-08-01".into(), "unpaid", d("-45.00")), ("2027-09-01".into(), "bad_debt", d("-5.00"))]
        );
    }

    /// B177 with Executive Regulation Art. 54(2): a purchase whose input tax is all residual, held back until its supplier
    /// is verified (the 25 its period recovers of the 50), still unpaid when its six months end on 31 July. Verified only
    /// after that, the take-back moves nothing already held and the verification releases nothing (it is unpaid): the
    /// payment recovers the 25 once. Verified before, it is released, taken back unpaid, and recovered when paid.
    #[test]
    fn residual_input_tax_verified_after_its_six_months() {
        let mut bill = unpaid_bill("1000", "2027-01-31", &[("2027-11-20", "1050", "bank_transfer")]);
        (bill.data.attribution, bill.data.treatment) = ("residual".into(), "standard".into());
        let deferred = |until: &str| {
            Some(Deferral { from: day("2027-01-10"), until: Some(day(until)), amount: None, credits: Vec::new() })
        };
        let changes = |e: &StoredExpense| -> Vec<(String, &'static str, Decimal, Decimal)> {
            let all = e.input_vat_changes_with((d("25"), Decimal::ZERO));
            all.into_iter().map(|c| (c.date.to_string(), c.reason, c.box9, c.suspended)).collect()
        };
        bill.deferral = deferred("2027-10-15");
        assert_eq!(
            changes(&bill),
            [("2027-01-10".into(), "deferred", d("-25"), d("25")), ("2027-11-20".into(), "paid", d("25"), d("-25"))]
        );
        bill.deferral = deferred("2027-05-15");
        assert_eq!(
            changes(&bill),
            [
                ("2027-01-10".into(), "deferred", d("-25"), d("25")),
                ("2027-05-15".into(), "released", d("25"), d("-25")),
                ("2027-08-01".into(), "unpaid", d("-25"), d("25")),
                ("2027-11-20".into(), "paid", d("25"), d("-25"))
            ]
        );
    }

    /// Two equal transfers of AED 100 on one day against a VAT-free bill are two entries on each basis: deleting one
    /// changes that day's bank and payables, so its period must be open.
    #[test]
    fn removing_one_of_two_equal_payments_changes_their_day() {
        let mut both = unpaid_bill(
            "1000",
            "2027-03-31",
            &[("2027-02-01", "100", "bank_transfer"), ("2027-02-01", "100", "bank_transfer")],
        );
        both.data.vat_amount = Decimal::ZERO;
        let mut one = both.clone();
        one.data.payments.as_mut().unwrap().pop();
        let days: std::collections::BTreeSet<Date> = changed_dates(&both, &one).into_iter().collect();
        assert_eq!(days, [day("2027-02-01")].into());
        assert!(changed_dates(&one, &both).contains(&day("2027-02-01")));
        assert!(changed_dates(&both, &both.clone()).is_empty());
    }

    /// B151: on no day may a bill release more retention than it holds (`change_settlement`): a hold counts before a
    /// release of its day; a release before its hold, or the same retention released twice, goes below nothing.
    #[test]
    fn retention_released_never_exceeds_what_is_held() {
        let low = |entries: &[(&str, &str, &str)]| retention_low(&unpaid_bill("1000", "2027-01-31", entries));
        let (hold, release) = (("2027-01-01", "100", "retention"), ("2027-02-01", "-100", "retention"));
        assert_eq!(low(&[release, ("2027-02-01", "100", "retention")]), Decimal::ZERO, "held first on its day");
        assert_eq!(low(&[hold, release]), Decimal::ZERO);
        assert_eq!(low(&[("2027-02-02", "100", "retention"), release]), d("-100"), "released before it was held");
        assert_eq!(low(&[hold, release, release]), d("-100"), "released twice");
        assert_eq!(low(&[("2027-01-20", "945", "bank_transfer")]), Decimal::ZERO, "a payment holds nothing");
    }

    /// B041 (Executive Regulation Art. 54(3); MD 256/2026 Art. 3-5): the VAT-exclusive value of a supply dated from 1
    /// January 2027 paid, or to be paid, in cash above AED 100,000.00 recovers no input tax.
    #[test]
    fn the_cash_limit() {
        let cash = |date: &str, net: &str| ExpenseData {
            date: date.into(),
            net_amount: d(net),
            vat_amount: round2(d(net) * d("0.05")),
            payment_method: Some("cash".into()),
            payments: Some(Vec::new()),
            ..Default::default()
        };
        let recovered = |e: &ExpenseData| e.totals().recoverable_vat_aed;
        assert_eq!(recovered(&cash("2027-01-01", "100000.00")), d("5000.00"));
        assert_eq!(recovered(&cash("2027-01-01", "100000.01")), d("0.00"));
        assert_eq!(cash("2027-01-01", "100000.01").cash_blocked_vat(), d("5000.00"));
        assert_eq!(recovered(&cash("2026-12-31", "150000")), d("7500.00"), "before the decision applies");
        let card = ExpenseData { payment_method: Some("card".into()), ..cash("2027-01-01", "500000") };
        assert_eq!(recovered(&card), d("25000.00"));
        // How it is paid is settlement, unless the cash limit then takes the input tax: "adjusting entries only" keeps
        // that (`posted`).
        let transfer = ExpenseData { payment_method: Some("bank_transfer".into()), ..card.clone() };
        assert_eq!(card.posted(), transfer.posted());
        assert_ne!(card.posted(), cash("2027-01-01", "500000").posted());
        // An employee's cash, and a bill to be paid in cash; the cost takes the VAT.
        let claim =
            ExpenseData { payment_method: Some("employee".into()), paid_in_cash: true, ..cash("2027-02-01", "120000") };
        assert!(claim.cash_blocked());
        let mut to_pay = unpaid_bill("120000", "2027-02-28", &[]).data;
        assert!(!to_pay.cash_blocked());
        to_pay.intended_payment_method = Some("cash".into());
        assert!(to_pay.cash_blocked());
        assert_eq!(
            crate::ledger::expense_cost(&StoredExpense { data: to_pay.clone(), ..unpaid_bill("1", "2027-02-28", &[]) }),
            d("126000.00")
        );
        // Lines: the document's value counts, and every line loses its recovery.
        let mut lined = bill(vec![line("standard", "60000", "3000"), line("reverse_charge", "50000", "2500")]);
        (lined.payment_method, lined.payments) = (Some("cash".into()), Some(Vec::new()));
        assert!(lined.parts().iter().all(|p| p.recoverable_percent.is_zero()));
        assert_eq!((lined.totals().recoverable_vat_aed, lined.cash_blocked_vat()), (d("0.00"), d("5500.00")));
        // Part paid in cash: value × cash paid ÷ the consideration. 150,000 + VAT, 105,000 of 157,500 in cash is
        // 100,000.00 of value: recovered, and the adviser is asked; a cent more is not.
        let part = |cash_paid: &str, bank: &str| {
            unpaid_bill(
                "150000",
                "2027-02-28",
                &[("2027-01-10", cash_paid, "cash"), ("2027-01-10", bank, "bank_transfer")],
            )
            .data
        };
        assert_eq!(part("105000", "52500").cash_value_aed(None), d("100000.00"));
        assert!(!part("105000", "52500").cash_blocked() && part("105000", "52500").cash_part_paid());
        assert!(part("105000.02", "52499.98").cash_blocked());
    }

    /// B041: a bill to be paid in cash and paid by bank after its period gets its input tax back on the day it is paid;
    /// one paid in cash after its tax point gives it back then.
    #[test]
    fn payments_after_the_tax_point_move_the_cash_limit() {
        let mut intended = unpaid_bill("200000", "2027-02-28", &[("2027-04-10", "210000", "bank_transfer")]);
        intended.data.intended_payment_method = Some("cash".into());
        assert!(intended.data.cash_blocked(), "at its tax point it was to be paid in cash");
        let c = intended.input_vat_changes();
        assert_eq!((c.len(), c[0].reason, c[0].box9, c[0].cost), (1, "cash", d("10000.00"), d("10000.00")));
        let in_cash = unpaid_bill("200000", "2027-02-28", &[("2027-05-02", "210000", "cash")]);
        assert_eq!(changes(&in_cash), [("2027-05-02".into(), "cash", d("-10000.00"))]);
        // A capital purchase's change goes to its expense account: the register keeps its tax point's cost, so 1500
        // stays equal to it.
        let mut van = in_cash.clone();
        (van.data.capitalize, van.data.useful_life_months, van.data.category) = (true, Some(60), "vehicles".into());
        let entry = crate::ledger::input_vat_postings(&van, crate::ledger::acct::VAT_SUSPENDED);
        let accounts: Vec<&str> = entry[0].lines.iter().map(|l| l.account.as_str()).collect();
        assert!(accounts.contains(&crate::ledger::acct::VEHICLES), "{accounts:?}");
        assert!(!accounts.contains(&crate::ledger::acct::FIXED_ASSETS), "{accounts:?}");
        // Unpaid six months after the due date while the cash limit holds it: nothing more to take back.
        assert!(
            changes(&{
                let mut e = unpaid_bill("200000", "2027-02-28", &[]);
                e.data.intended_payment_method = Some("cash".into());
                e
            })
            .is_empty()
        );
    }

    fn cash_purchase(date: &str, net: &str, supplier: &str) -> StoredExpense {
        let mut e = unpaid_bill(net, "2027-12-31", &[]);
        (e.data.date, e.data.due_date, e.data.payment_method) = (date.into(), None, Some("cash".into()));
        e.data.supplier_name = supplier.into();
        e
    }

    /// B041: AED 1,000,000 of cash supplies in 12 consecutive months names the supplies that cross it; two cash
    /// purchases from one supplier close together above AED 100,000 look split (MD 256/2026 Art. 3(2), 4(2)).
    #[test]
    fn cash_over_twelve_months_and_split_supplies() {
        let all_time = |_| (time::Date::MIN, time::Date::MAX);
        let cash_over_year = |all: &[StoredExpense], of: &[StoredExpense]| cash_review(all, of, all_time).aggregate;
        let cash_split = |all: &[StoredExpense], of: &[StoredExpense]| cash_review(all, of, all_time).split;
        let all: Vec<StoredExpense> =
            (1..=11).map(|m| cash_purchase(&format!("2027-{m:02}-01"), "99000", "A")).collect();
        assert_eq!(cash_over_year(&all, &all), vec![all[10].id], "the eleventh reaches 1,089,000");
        // Once older purchases leave the window, recovery resumes.
        let mut later = all.clone();
        later.push(cash_purchase("2028-02-02", "99000", "A"));
        assert!(cash_over_year(&later, &later[11..]).is_empty(), "9 × 99,000 + 99,000 is 990,000");
        let pair = [cash_purchase("2027-03-01", "600000", "B"), cash_purchase("2027-06-01", "400000.01", "C")];
        assert_eq!(cash_over_year(&pair, &pair), vec![pair[1].id], "the supply that crosses");
        let split = [cash_purchase("2027-03-01", "60000", "D"), cash_purchase("2027-03-11", "60000", "D")];
        assert_eq!(cash_split(&split, &split), vec![split[0].id, split[1].id]);
        let apart = [cash_purchase("2027-03-01", "60000", "D"), cash_purchase("2027-04-01", "60000", "D")];
        assert!(cash_split(&apart, &apart).is_empty(), "31 days apart");
        let others = [cash_purchase("2027-03-01", "60000", "D"), cash_purchase("2027-03-02", "60000", "E")];
        assert!(cash_split(&others, &others).is_empty(), "two suppliers");
    }

    #[test]
    fn sniffing() {
        assert_eq!(file_type(b"%PDF-1.7 ..."), Some("application/pdf"));
        assert_eq!(file_type(b"<svg/>"), None);
    }
}
