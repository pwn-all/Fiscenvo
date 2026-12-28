//! Employee expense claims (docs/EXPENSE-CLAIMS.md).
//!
//! A member puts out-of-pocket receipts into a claim and submits it; an admin or the owner approves or
//! rejects it, with the expense-approval roles (nobody but the owner decides on their own claim).
//! Approval books each receipt as an expense paid by the employee (`payment_method: "employee"`): the
//! cost and any recoverable input VAT against 2210 Employee reimbursements payable. The claim is then
//! reimbursed by a bank payment matched in reconciliation, or with a payroll run outside the WPS file;
//! either clears 2210 against the account the money left from and dates the expenses' payment, which
//! is when the cash basis counts them.
use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, ExpenseData};
use crate::ledger::{Basis, PostLine, Posting, acct};
use crate::mail;
use crate::registry::{Access, Rotated, Tool, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto, filings, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "expense_claims.data",
        aad: "expense_claims",
        select: "SELECT id, data FROM expense_claims WHERE company_id = $1",
        update: "UPDATE expense_claims SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "expense_claim_receipts.data",
        aad: "expense_claim_receipts",
        select: "SELECT id, data FROM expense_claim_receipts WHERE company_id = $1",
        update: "UPDATE expense_claim_receipts SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "expense_claim_receipts.file_enc",
        aad: "expense_claim_receipts-file",
        select: "SELECT id, file_enc AS data FROM expense_claim_receipts WHERE company_id = $1 AND file_enc IS NOT NULL",
        update: "UPDATE expense_claim_receipts SET file_enc = $2 WHERE id = $1",
    },
];

/// The tax document a receipt is: a full tax invoice addressed to the company, a simplified tax
/// invoice, or neither (a till slip, a foreign receipt).
pub const VAT_DOCUMENTS: [&str; 3] = ["full", "simplified", "none"];
/// A Registrant may receive a simplified tax invoice only for a supply of up to AED 10,000
/// (Executive Regulation, Cabinet Decision No. 52 of 2017 as amended, Art. 59(5)(b)).
const SIMPLIFIED_MAX_AED: i64 = 10_000;
const MAX_RECEIPTS: usize = 50;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Receipt {
    pub date: String,
    /// The merchant.
    pub supplier_name: String,
    pub supplier_trn: Option<String>,
    pub supplier_country: String,
    pub document_number: Option<String>,
    pub category: String,
    pub currency: String,
    /// AED per unit as the employee's card was charged: what they are reimbursed.
    pub exchange_rate: Option<Decimal>,
    /// The rate a tax invoice in another currency states for its VAT in AED: the Central Bank rate on
    /// the supply date (Decree-Law Art. 69, Executive Regulation Art. 59(1)(k)). The expense is booked at it.
    pub tax_exchange_rate: Option<Decimal>,
    /// What the employee paid, VAT included.
    pub amount: Decimal,
    pub vat_amount: Decimal,
    /// One of `VAT_DOCUMENTS`.
    pub vat_document: String,
    /// Explicit standard-rate self-assessment. Ordinary receipts keep their original treatment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub treatment: Option<String>,
    pub project_id: Option<Uuid>,
    /// What it was for.
    pub notes: Option<String>,
    /// Category `employee_benefits`: the exception that lets the company recover its VAT (`expenses::EmployeeBenefit`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub employee_benefit: Option<expenses::EmployeeBenefit>,
    /// The employee paid the merchant in cash (banknotes, coins or any means a licensed financial institution cannot
    /// verify): it counts for the cash limit of input tax (`expenses::CASH_LIMIT`; MD 256/2026).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paid_in_cash: bool,
    /// Tracking dimensions of its cost (B115), as the purchase booked from it carries them.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
}

impl Default for Receipt {
    fn default() -> Self {
        Self {
            date: String::new(),
            supplier_name: String::new(),
            supplier_trn: None,
            supplier_country: "AE".into(),
            document_number: None,
            category: "other".into(),
            currency: "AED".into(),
            exchange_rate: None,
            tax_exchange_rate: None,
            amount: Decimal::ZERO,
            vat_amount: Decimal::ZERO,
            vat_document: "none".into(),
            treatment: None,
            project_id: None,
            notes: None,
            employee_benefit: None,
            paid_in_cash: false,
            dims: Default::default(),
        }
    }
}

impl Receipt {
    fn normalize(&mut self) {
        self.supplier_name = self.supplier_name.trim().to_string();
        self.supplier_trn = self.supplier_trn.take().map(|t| v::compact_upper(&t)).filter(|t| !t.is_empty());
        self.supplier_country = self.supplier_country.trim().to_ascii_uppercase();
        self.currency = self.currency.trim().to_ascii_uppercase();
        if self.currency == "AED" {
            (self.exchange_rate, self.tax_exchange_rate) = (None, None);
        }
        self.document_number = self.document_number.take().map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
        self.notes = self.notes.take().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if v::parse_date(&self.date).is_none() {
            e.add("date", if self.date.is_empty() { "required" } else { "invalid_date" });
        }
        e.text("supplier_name", &self.supplier_name, 1, 200);
        e.opt("supplier_trn", &self.supplier_trn, v::is_trn, "invalid_trn");
        if !v::is_country(&self.supplier_country) {
            e.add("supplier_country", "invalid");
        }
        e.opt_text("document_number", &self.document_number, 100);
        if !expenses::CATEGORIES.contains(&self.category.as_str()) || self.category == "supplier_advance" {
            e.add("category", "invalid");
        }
        if let Some(b) = &self.employee_benefit {
            if !expenses::BENEFIT_EXCEPTIONS.contains(&b.exception.as_str()) {
                e.add("employee_benefit.exception", "invalid");
            }
            if b.policy_case.as_deref().is_some_and(|c| !expenses::POLICY_CASES.contains(&c)) {
                e.add("employee_benefit.policy_case", "invalid");
            }
            e.opt_text("employee_benefit.policy_file", &b.policy_file, 200);
            if b.spouses > 4 || b.children > 30 {
                e.add("employee_benefit.children", "out_of_range"); // as on a purchase: refused at approval otherwise
            }
        }
        if !v::is_currency(&self.currency) {
            e.add("currency", "invalid");
        }
        match self.exchange_rate {
            None if self.currency != "AED" => e.add("exchange_rate", "required"),
            Some(r) => e.decimal("exchange_rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
            None => {}
        }
        if let Some(r) = self.tax_exchange_rate {
            e.decimal("tax_exchange_rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6);
        }
        e.decimal("amount", self.amount, Decimal::new(1, 2), Decimal::from(10_000_000), 2);
        e.decimal("vat_amount", self.vat_amount, Decimal::ZERO, self.amount.max(Decimal::ZERO), 2);
        if !VAT_DOCUMENTS.contains(&self.vat_document.as_str()) {
            e.add("vat_document", "invalid");
        }
        if let Some(treatment) = &self.treatment {
            if !matches!(treatment.as_str(), "reverse_charge" | "import_goods") {
                e.add("treatment", "invalid");
            }
            if self.currency != "AED" && self.tax_exchange_rate.is_none() {
                e.add("tax_exchange_rate", "required");
            }
            if !self.vat_amount.is_zero() {
                e.add("vat_amount", "out_of_range");
            }
            if self.vat_document == "simplified" {
                e.add("vat_document", "invalid");
            }
        }
        e.opt_text("notes", &self.notes, 500);
        e.finish()
    }

    fn check_registration(&self, registered: bool) -> AppResult<()> {
        if self.treatment.is_some() && !registered {
            return Err(AppError::field("treatment", "vat_registration_required"));
        }
        Ok(())
    }

    fn fx(&self) -> Decimal {
        if self.currency == "AED" { Decimal::ONE } else { self.exchange_rate.unwrap_or(Decimal::ONE) }
    }

    /// Whether the company can recover the VAT on it (`registered`: the company is VAT registered).
    /// Input tax needs a tax invoice (Federal Decree-Law No. 8 of 2017, Art. 55(1)): a full one, which
    /// names the company as recipient (Executive Regulation Art. 59(1)), or a simplified one
    /// (Art. 59(2)), which a Registrant may only receive up to AED 10,000 (Art. 59(5)(b); the amount
    /// paid, VAT included, is compared). Both carry the seller's TRN. Only a UAE seller charges UAE VAT.
    /// A simplified invoice states its total and tax in AED (Art. 59(2), as amended by Cabinet Decision
    /// No. 100 of 2024), so only an AED one counts; a full one in another currency counts with the rate
    /// it states for the AED tax (`tax_exchange_rate`).
    /// Entertainment and motor vehicles stay blocked (Executive Regulation Art. 53(1)(a)-(b)) as for
    /// any expense; an accountant can change the booked expense where an exception applies. An employee
    /// benefit only under an exception of Art. 53(1)(c) (`expenses::EmployeeBenefit`).
    pub fn recoverable(&self, registered: bool) -> bool {
        let benefit_ok = || {
            let (b, on) = (self.employee_benefit.clone().unwrap_or_default(), v::parse_date(&self.date));
            on.is_some_and(|on| b.assess(on, None).is_ok())
        };
        // VAT Decree-Law Art. 55(1)(a)(2)–(3): the retained import documents or service invoice
        // support recovery, even when the foreign supplier has no UAE TRN.
        let evidence = if self.treatment.is_some() {
            self.vat_document == "full" && (self.currency == "AED" || self.tax_exchange_rate.is_some())
        } else {
            self.vat_amount > Decimal::ZERO
                && self.supplier_country == "AE"
                && self.supplier_trn.is_some()
                && match self.vat_document.as_str() {
                    "full" => self.currency == "AED" || self.tax_exchange_rate.is_some(),
                    "simplified" => self.currency == "AED" && self.amount <= Decimal::from(SIMPLIFIED_MAX_AED),
                    _ => false,
                }
        };
        registered
            && evidence
            && match self.category.as_str() {
                "entertainment" | "vehicles" => false,
                "employee_benefits" => benefit_ok(),
                _ => true,
            }
    }

    /// The expense the receipt is booked as once its claim is approved: paid by the employee, so owed
    /// to them (2210) until reimbursed. VAT that cannot be recovered is part of the cost; a foreign
    /// seller's VAT is never UAE VAT, so it stays in the amount.
    pub fn expense(&self, number: &str, claimant: &str, registered: bool) -> ExpenseData {
        let (net, vat, treatment) = if let Some(kind) = &self.treatment {
            // Decree-Law Arts. 3, 30 and 48: the registrant accounts for this tax separately.
            (self.amount, expenses::self_assessed_vat(self.amount, &self.currency), kind.as_str())
        } else if self.supplier_country == "AE" && self.vat_amount > Decimal::ZERO {
            (self.amount - self.vat_amount, self.vat_amount, "standard")
        } else {
            (self.amount, Decimal::ZERO, "out_of_scope")
        };
        let purpose = self.notes.as_deref().unwrap_or(&self.supplier_name);
        ExpenseData {
            date: self.date.clone(),
            supplier_name: self.supplier_name.clone(),
            supplier_trn: self.supplier_trn.clone(),
            supplier_country: self.supplier_country.clone(),
            document_number: self.document_number.clone(),
            description: format!("{number}: {purpose}").chars().take(500).collect(),
            category: self.category.clone(),
            currency: self.currency.clone(),
            // The invoice's rate, when it states one: the card's spread is an exchange difference (`fx_aed`).
            exchange_rate: self.tax_exchange_rate.or(self.exchange_rate),
            net_amount: net,
            vat_amount: vat,
            treatment: treatment.into(),
            recoverable_percent: if self.recoverable(registered) { Decimal::ONE_HUNDRED } else { Decimal::ZERO },
            notes: Some(format!("Expense claim {number} by {claimant}")),
            payment_method: Some("employee".into()),
            paid_in_cash: self.paid_in_cash,
            project_id: self.project_id,
            employee_benefit: self.employee_benefit.clone().filter(|_| self.category == "employee_benefits"),
            dims: self.dims.clone(),
            ..Default::default()
        }
    }

    /// What the company owes for it in AED: the amount at the rate the card was charged.
    pub fn total_aed(&self) -> Decimal {
        round2(self.amount * self.fx())
    }
}

/// Who decided, when and why (the same shape as an expense approval decision).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Decision {
    pub status: String,
    pub by: Uuid,
    pub by_name: String,
    pub at: String,
    pub comment: Option<String>,
}

impl Decision {
    /// New decisions carry the Gulf offset. Keep the date already posted for older UTC decisions.
    fn day(&self) -> Option<Date> {
        self.at.get(..10).and_then(v::parse_date)
    }
}

/// How the claim was paid back.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Reimbursement {
    /// "bank" (a matched bank line) or "payroll" (a paid payroll run).
    pub via: String,
    pub date: String,
    /// Ledger account the money left from.
    pub account: String,
    /// The bank line or payroll run.
    pub source_id: Uuid,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ClaimDoc {
    pub title: String,
    pub submitted_at: Option<String>,
    pub decision: Option<Decision>,
    /// What the company owes the claimant in AED, frozen at approval (the receipts at their card rates).
    pub total_aed: Option<Decimal>,
    /// `total_aed` less the booked expenses' totals: the card rates against the rates booked (and
    /// rounding), an exchange difference (7300) owed to the claimant too.
    pub fx_aed: Decimal,
    /// The payroll employee it is paid to with a payroll run.
    pub employee_id: Option<Uuid>,
    pub reimbursement: Option<Reimbursement>,
}

struct StoredReceipt {
    id: Uuid,
    data: Receipt,
    file_type: Option<String>,
    expense_id: Option<Uuid>,
}

struct Claim {
    id: Uuid,
    number: String,
    claimant: Option<Uuid>,
    claimant_name: Option<String>,
    status: String,
    payroll_run_id: Option<Uuid>,
    in_draft: bool,
    doc: ClaimDoc,
    receipts: Vec<StoredReceipt>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl Claim {
    fn total(&self) -> Decimal {
        self.doc.total_aed.unwrap_or_else(|| self.receipts.iter().map(|r| r.data.total_aed()).sum())
    }

    fn mine(&self, ctx: &CompanyCtx) -> bool {
        self.claimant == Some(ctx.auth.user_id)
    }

    /// The day it was submitted, when the company got its receipts (UAE time).
    fn submitted_on(&self) -> AppResult<Option<Date>> {
        Ok(v::version(&self.doc.submitted_at)?.map(|t| t.to_offset(time::macros::offset!(+4)).date()))
    }

    fn to_json(&self, ctx: &CompanyCtx, registered: &impl Fn(Date) -> bool) -> Value {
        let handed_in = self.submitted_on().ok().flatten().unwrap_or_else(crate::invoices::today);
        let receipts: Vec<Value> = self
            .receipts
            .iter()
            .map(|r| {
                let mut o = serde_json::to_value(&r.data).expect("receipt serialises");
                o["id"] = json!(r.id);
                o["has_file"] = json!(r.file_type.is_some());
                o["file_type"] = json!(r.file_type);
                o["expense_id"] = json!(r.expense_id);
                o["total_aed"] = json!(r.data.total_aed());
                let day = v::parse_date(&r.data.date).map(|d| d.max(handed_in));
                o["vat_recoverable"] = json!(r.data.recoverable(day.is_some_and(registered)));
                o
            })
            .collect();
        json!({
            "id": self.id, "number": self.number, "status": self.status, "title": self.doc.title,
            "claimant": self.claimant, "claimant_name": self.claimant_name, "mine": self.mine(ctx),
            "can_decide": self.status == "submitted" && can_decide(ctx, self),
            "total_aed": self.total(), "receipts": receipts,
            "submitted_at": self.doc.submitted_at, "decision": self.doc.decision,
            "payroll_run_id": self.payroll_run_id, "employee_id": self.doc.employee_id,
            "reimbursement": self.doc.reimbursement,
            "created_at": rfc3339(self.created_at), "updated_at": rfc3339(self.updated_at),
        })
    }
}

/// Admins and the owner decide; nobody but the owner decides on their own claim (as for expenses).
fn can_decide(ctx: &CompanyCtx, c: &Claim) -> bool {
    ctx.role >= Role::Admin && (ctx.role == Role::Owner || !c.mine(ctx))
}

/// Approvers see every claim; everyone else only their own.
fn sees_all(ctx: &CompanyCtx) -> bool {
    ctx.role >= Role::Admin
}

fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// Which claims to load.
#[derive(Default)]
struct Filter<'a> {
    id: Option<Uuid>,
    run: Option<Uuid>,
    status: Option<&'a str>,
}

/// Claims of the company matching `f`, newest first; only the member's own unless `all`.
// shortcut: lists stop at the newest 500 claims; page them when a company keeps more.
async fn load(st: &AppState, ctx: &CompanyCtx, f: Filter<'_>, all: bool) -> AppResult<Vec<Claim>> {
    let rows = sqlx::query(
        "SELECT c.id, c.number, c.claimant, u.name AS claimant_name, c.status, c.payroll_run_id, c.data, c.created_at, c.updated_at, \
                COALESCE(r.status = 'draft', false) AS in_draft \
         FROM expense_claims c LEFT JOIN users u ON u.id = c.claimant \
         LEFT JOIN payroll_runs r ON r.id = c.payroll_run_id AND r.company_id = c.company_id \
         WHERE c.company_id = $1 AND ($2::uuid IS NULL OR c.id = $2) AND ($3 OR c.claimant = $4) \
         AND ($5::uuid IS NULL OR c.payroll_run_id = $5) AND ($6::text IS NULL OR c.status = $6) \
         ORDER BY c.created_at DESC LIMIT 500",
    )
    .bind(ctx.id)
    .bind(f.id)
    .bind(all)
    .bind(ctx.auth.user_id)
    .bind(f.run)
    .bind(f.status)
    .fetch_all(&st.db)
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.get("id")).collect();
    let mut receipts: HashMap<Uuid, Vec<StoredReceipt>> = HashMap::new();
    for r in sqlx::query(
        "SELECT id, claim_id, data, file_type, expense_id FROM expense_claim_receipts \
         WHERE company_id = $1 AND claim_id = ANY($2) ORDER BY created_at, id",
    )
    .bind(ctx.id)
    .bind(&ids)
    .fetch_all(&st.db)
    .await?
    {
        let rid: Uuid = r.get("id");
        receipts.entry(r.get("claim_id")).or_default().push(StoredReceipt {
            id: rid,
            data: open_doc(&ctx.dek, "expense_claim_receipts", rid, r.get::<Vec<u8>, _>("data").as_slice())?,
            file_type: r.get("file_type"),
            expense_id: r.get("expense_id"),
        });
    }
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Claim {
                id,
                number: r.get("number"),
                claimant: r.get("claimant"),
                claimant_name: r.get("claimant_name"),
                status: r.get("status"),
                payroll_run_id: r.get("payroll_run_id"),
                in_draft: r.get("in_draft"),
                doc: open_doc(&ctx.dek, "expense_claims", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                receipts: receipts.remove(&id).unwrap_or_default(),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
        })
        .collect()
}

/// One claim this member may see (`404` otherwise, so other people's claims stay invisible).
async fn load_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Claim> {
    load(st, ctx, Filter { id: Some(id), ..Default::default() }, sees_all(ctx))
        .await?
        .pop()
        .ok_or_else(AppError::not_found)
}

/// Saves the claim document and status if the claim is still in `from` (a parallel decision or
/// edit gets a conflict instead of being overwritten).
async fn save(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, c: &Claim, from: &str) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE expense_claims SET status = $3, data = $4, payroll_run_id = $5, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND status = $6 AND updated_at = $7",
    )
    .bind(c.id)
    .bind(ctx.id)
    .bind(&c.status)
    .bind(seal_doc(&ctx.dek, "expense_claims", c.id, &c.doc))
    .bind(c.payroll_run_id)
    .bind(from)
    .bind(c.updated_at)
    .execute(conn)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("claim_changed", "This claim was changed meanwhile; reload it"));
    }
    Ok(())
}

async fn reply(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Json<Value>> {
    let c = load_one(st, ctx, id).await?;
    Ok(Json(c.to_json(ctx, &filings::purchase_registration(st, ctx).await?)))
}

// ---------------------------------------------------------------------------
// Claimant: drafts and receipts
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct TitleIn {
    title: String,
}

fn checked_title(t: &str) -> AppResult<String> {
    let title = t.trim().to_string();
    let mut e = Errors::default();
    e.text("title", &title, 0, 120);
    e.finish()?;
    Ok(title)
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<TitleIn>) -> AppResult<Response> {
    // Any member: a claim touches no books until an approver approves it.
    let doc = ClaimDoc { title: checked_title(&req.title)?, ..Default::default() };
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let seq: i64 =
        sqlx::query_scalar("UPDATE companies SET claim_seq = claim_seq + 1 WHERE id = $1 RETURNING claim_seq")
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    let number = format!("EC-{seq:05}");
    sqlx::query("INSERT INTO expense_claims (id, company_id, number, claimant, data) VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(ctx.id)
        .bind(&number)
        .bind(ctx.auth.user_id)
        .bind(seal_doc(&ctx.dek, "expense_claims", id, &doc))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "claim.created", json!({ "claim_id": id, "number": number })).await;
    Ok((StatusCode::CREATED, reply(&st, &ctx, id).await?).into_response())
}

/// The claim, if this member is its claimant and may still change it (a draft or a rejected claim).
async fn editable(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Claim> {
    let c = load_one(st, ctx, id).await?;
    if !c.mine(ctx) {
        return Err(AppError::forbidden());
    }
    if c.status != "draft" && c.status != "rejected" {
        return Err(AppError::conflict("not_editable", "Only a draft or a rejected claim can be changed"));
    }
    Ok(c)
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<TitleIn>,
) -> AppResult<Json<Value>> {
    let mut c = editable(&st, &ctx, id).await?;
    c.doc.title = checked_title(&req.title)?;
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, &ctx, &c, &c.status.clone()).await?;
    tx.commit().await?;
    reply(&st, &ctx, id).await
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    let c = editable(&st, &ctx, id).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let done =
        sqlx::query("DELETE FROM expense_claims WHERE id = $1 AND company_id = $2 AND status = $3 AND updated_at = $4")
            .bind(id)
            .bind(ctx.id)
            .bind(&c.status)
            .bind(v::version(&shown.updated_at)?.unwrap_or(c.updated_at))
            .execute(&mut *tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("claim_changed", "This claim was changed meanwhile; reload it"));
    }
    tx.commit().await?;
    ctx.audit(&st.db, "claim.deleted", json!({ "claim_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Locks a claim its claimant may still change for this transaction, so a receipt never slips into a
/// claim that was submitted meanwhile.
async fn lock_editable(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE expense_claims SET updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2 AND status IN ('draft', 'rejected')",
    )
    .bind(id)
    .bind(ctx.id)
    .execute(conn)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("not_editable", "Only a draft or a rejected claim can be changed"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct ReceiptIn {
    #[serde(flatten)]
    receipt: Receipt,
    /// A receipt photo or PDF as a data URL (5 MiB); left out, the stored file stays.
    file: Option<String>,
}

async fn checked_receipt(st: &AppState, ctx: &CompanyCtx, mut r: Receipt) -> AppResult<Receipt> {
    r.normalize();
    r.validate()?;
    if r.treatment.is_some() {
        r.check_registration(v::parse_date(&r.date).is_some_and(filings::purchase_registration(st, ctx).await?))?;
    }
    // Active values only; none is required of the claimant (the purchase booked on approval checks them again).
    let mut e = Errors::default();
    crate::dimensions::check(&crate::dimensions::load(st, ctx).await?, &r.dims, "dims", None, &mut e);
    e.finish()?;
    Ok(r)
}

async fn add_receipt(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ReceiptIn>,
) -> AppResult<Response> {
    let c = editable(&st, &ctx, id).await?;
    if c.receipts.len() >= MAX_RECEIPTS {
        return Err(AppError::field("receipts", "too_many"));
    }
    let data = checked_receipt(&st, &ctx, req.receipt).await?;
    let file = req.file.as_deref().map(expenses::parse_file).transpose()?;
    let rid = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    lock_editable(&mut tx, &ctx, id).await?;
    sqlx::query(
        "INSERT INTO expense_claim_receipts (id, claim_id, company_id, data, file_enc, file_type) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(rid)
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "expense_claim_receipts", rid, &data))
    .bind(file.as_ref().map(|(b, _)| crypto::encrypt(&ctx.dek, format!("expense_claim_receipts-file:{rid}").as_bytes(), b)))
    .bind(file.as_ref().map(|(_, m)| *m))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, reply(&st, &ctx, id).await?).into_response())
}

async fn update_receipt(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, rid)): Path<(Uuid, Uuid, Uuid)>,
    Input(req): Input<ReceiptIn>,
) -> AppResult<Json<Value>> {
    let c = editable(&st, &ctx, id).await?;
    if !c.receipts.iter().any(|r| r.id == rid) {
        return Err(AppError::not_found());
    }
    let data = checked_receipt(&st, &ctx, req.receipt).await?;
    let file = req.file.as_deref().map(expenses::parse_file).transpose()?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_editable(&mut tx, &ctx, id).await?;
    sqlx::query(
        "UPDATE expense_claim_receipts SET data = $3, file_enc = COALESCE($4, file_enc), file_type = COALESCE($5, file_type) \
         WHERE id = $1 AND claim_id = $2",
    )
    .bind(rid)
    .bind(id)
    .bind(seal_doc(&ctx.dek, "expense_claim_receipts", rid, &data))
    .bind(file.as_ref().map(|(b, _)| crypto::encrypt(&ctx.dek, format!("expense_claim_receipts-file:{rid}").as_bytes(), b)))
    .bind(file.as_ref().map(|(_, m)| *m))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    reply(&st, &ctx, id).await
}

async fn delete_receipt(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, rid)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    editable(&st, &ctx, id).await?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_editable(&mut tx, &ctx, id).await?;
    sqlx::query("DELETE FROM expense_claim_receipts WHERE id = $1 AND claim_id = $2")
        .bind(rid)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    reply(&st, &ctx, id).await
}

/// The receipt photo: its own until approval, then the booked expense's attachment.
async fn receipt_file(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, rid)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Response> {
    load_one(&st, &ctx, id).await?; // visibility
    let r = sqlx::query(
        "SELECT r.file_enc, r.file_type, r.expense_id, e.attachment_enc, e.attachment_type FROM expense_claim_receipts r \
         LEFT JOIN expenses e ON e.id = r.expense_id WHERE r.id = $1 AND r.claim_id = $2 AND r.company_id = $3",
    )
    .bind(rid)
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let (aad, enc, mime) = match (r.get::<Option<Vec<u8>>, _>("file_enc"), r.get::<Option<Uuid>, _>("expense_id")) {
        (Some(enc), _) => (format!("expense_claim_receipts-file:{rid}"), enc, r.get::<Option<String>, _>("file_type")),
        (None, Some(eid)) => match r.get::<Option<Vec<u8>>, _>("attachment_enc") {
            Some(enc) => (format!("expenses-file:{eid}"), enc, r.get("attachment_type")),
            None => return Err(AppError::not_found()),
        },
        (None, None) => return Err(AppError::not_found()),
    };
    let bytes = crypto::decrypt(&ctx.dek, aad.as_bytes(), &enc)?.to_vec();
    Ok((
        [
            (header::CONTENT_TYPE, mime.unwrap_or_else(|| "application/octet-stream".into())),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileIn {
    file: Option<String>,
}

/// Reads a receipt with the company's AI provider (members from viewer up, as for their own claims).
async fn extract(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<FileIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?; // employees read receipts on their device only
    let (bytes, mime) = expenses::parse_file(req.file.as_deref().ok_or_else(|| AppError::field("file", "required"))?)?;
    Ok(Json(expenses::suggest(&st, &ctx, bytes, mime).await?))
}

async fn submit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let mut c = editable(&st, &ctx, id).await?;
    let from = std::mem::replace(&mut c.status, "submitted".into());
    c.doc.submitted_at = Some(now());
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("SELECT id FROM expense_claims WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    // Counted under the claim's lock: a receipt deleted meanwhile is not counted.
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM expense_claim_receipts WHERE claim_id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if receipts == 0 {
        return Err(AppError::field("receipts", "required"));
    }
    save(&mut tx, &ctx, &c, &from).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "claim.submitted", json!({ "claim_id": id, "receipts": receipts })).await;
    notify_submitted(&st, &ctx, &load_one(&st, &ctx, id).await?).await;
    reply(&st, &ctx, id).await
}

// ---------------------------------------------------------------------------
// Approvers
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecisionIn {
    updated_at: Option<String>,
    comment: Option<String>,
    allow_duplicates: Vec<Uuid>,
}

/// The claim an approver decides on now: submitted (approved, to `reopen` it), and not their own (unless they are the
/// owner). Only an approval needs no reason.
async fn decidable(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    decision: &str,
    updated_at: Option<&str>,
    comment: &Option<String>,
) -> AppResult<Claim> {
    ctx.require(Role::Admin)?;
    let c = load_one(st, ctx, id).await?;
    match (decision, c.status.as_str()) {
        ("reopen", "approved") => {}
        ("reopen", "reimbursed") => {
            let paid = c.doc.reimbursement.as_ref();
            let message = match paid.map(|p| (p.via.as_str(), p.date.as_str())) {
                Some(("payroll", on)) => format!("This claim was reimbursed with a pay run: {on}"),
                Some((_, on)) => format!("This claim was reimbursed by a bank payment: {on}"),
                None => "This claim was reimbursed".into(),
            };
            let by_run = paid.is_some_and(|p| p.via == "payroll");
            return Err(AppError::conflict(if by_run { "claim_paid_by_run" } else { "claim_paid_by_bank" }, message));
        }
        ("reopen", _) => {
            return Err(AppError::conflict("claim_not_approved", "Only an approved claim can be taken back"));
        }
        (_, "submitted") => {}
        _ => return Err(AppError::conflict("not_submitted", "This claim is not waiting for approval")),
    }
    if !can_decide(ctx, &c) {
        return Err(AppError::conflict("own_claim", "Another admin or the owner must decide on your own claim"));
    }
    let seen = updated_at.ok_or_else(|| AppError::field("updated_at", "required"))?;
    if seen != rfc3339(c.updated_at) {
        return Err(AppError::conflict("claim_changed", "Reload the claim and review the current submission"));
    }
    let mut e = Errors::default();
    if decision == "approve" {
        e.opt_text("comment", comment, 500);
    } else {
        e.text("comment", comment.as_deref().unwrap_or(""), 1, 500);
    }
    e.finish()?;
    Ok(c)
}

fn decision_time(at: OffsetDateTime) -> String {
    rfc3339(at.to_offset(time::macros::offset!(+4)))
}

fn decision(ctx: &CompanyCtx, approve: bool, comment: Option<String>) -> Decision {
    Decision {
        status: if approve { "approved" } else { "rejected" }.into(),
        by: ctx.auth.user_id,
        by_name: ctx.auth.name.clone(),
        at: decision_time(OffsetDateTime::now_utc()),
        comment,
    }
}

fn comment_of(req: &DecisionIn) -> Option<String> {
    req.comment.as_ref().map(|c| c.trim().to_string()).filter(|c| !c.is_empty())
}

/// Books every receipt as an approved expense paid by the employee, moving its photo onto the
/// expense, all in one transaction with the claim's approval.
async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut req): Input<DecisionIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let confirmed = std::mem::take(&mut req.allow_duplicates);
    let comment = comment_of(&req);
    let mut c = decidable(&st, &ctx, id, "approve", req.updated_at.as_deref(), &comment).await?;
    let registration = filings::purchase_registration(&st, &ctx).await?;
    let claimant = c.claimant_name.clone().unwrap_or_default();
    let submitted = c.submitted_on()?;
    let mut booked = Vec::new();
    for r in &c.receipts {
        // A receipt keeps its date and counts from the day it was handed in, when the company has it (Decree-Law Art. 55(1));
        // that day closed, its input tax is claimed in the next return (Art. 55(2)), from the day of approval. Its recovery
        // follows the registration on the day it counts, as any purchase's.
        let day = v::parse_date(&r.data.date);
        let received = submitted.filter(|on| day.is_some_and(|d| d < *on));
        let mut counts = received.or(day);
        let locked = filings::is_locked(&st.db, ctx.id, counts).await?;
        if locked {
            counts = Some(crate::invoices::today());
        }
        r.data.check_registration(day.is_some_and(&registration))?;
        let mut data = r.data.expense(&c.number, &claimant, counts.is_some_and(&registration));
        data.received_on = received.map(|on| on.to_string());
        data.vat_date = counts.filter(|_| locked).map(|on| on.to_string());
        data.normalize();
        let date = data.validate()?;
        crate::ledger::check_accounts(&st, &ctx, &mut data, None).await?;
        // Like an expense approval: never into a filed VAT period.
        expenses::ensure_days_open(&st, &ctx, &data, None).await?;
        booked.push((r.id, data, date));
    }
    let total: Decimal = c.receipts.iter().map(|r| r.data.total_aed()).sum();
    c.doc.fx_aed = total - booked.iter().map(|(_, d, _)| d.totals().total_aed).sum::<Decimal>();
    c.doc.total_aed = Some(total);
    let approval = decision(&ctx, true, comment.clone());
    if !c.doc.fx_aed.is_zero() {
        let day = approval.day().ok_or_else(|| AppError::field("date", "invalid"))?;
        filings::ensure_books_open(&st.db, ctx.id, [day]).await?;
    }
    c.doc.decision = Some(approval);
    c.status = "approved".into();
    let mut tx = ctx.begin(&st.db).await?;
    if booked.iter().any(|(_, d, _)| d.document_number.is_some()) {
        // Check the whole claim on one read of the company's sealed purchases, including earlier
        // receipts in this approval. Only receipt IDs from this claim go back to the approver.
        let all = expenses::documents_locked(&mut tx, &ctx).await?;
        let mut duplicates = Vec::new();
        for (i, (rid, data, _)) in booked.iter().enumerate() {
            if data.document_number.is_some()
                && !confirmed.contains(rid)
                && (expenses::recorded_purchase(&all, data, None).is_some()
                    || booked[..i].iter().any(|(_, prior, _)| expenses::same_purchase(data, prior)))
            {
                duplicates.push(*rid);
            }
        }
        if !duplicates.is_empty() {
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({ "error": "duplicate",
                "message": "Confirm each repeated supplier document before approving the claim",
                "duplicates": duplicates })),
            ));
        }
    }
    save(&mut tx, &ctx, &c, "submitted").await?;
    let mut expenses = Vec::new();
    for (rid, data, date) in booked {
        let f = sqlx::query("SELECT file_enc, file_type FROM expense_claim_receipts WHERE id = $1")
            .bind(rid)
            .fetch_one(&mut *tx)
            .await?;
        let file = match (f.get::<Option<Vec<u8>>, _>("file_enc"), f.get::<Option<String>, _>("file_type")) {
            (Some(enc), Some(mime)) => Some((
                crypto::decrypt(&ctx.dek, format!("expense_claim_receipts-file:{rid}").as_bytes(), &enc)?.to_vec(),
                mime,
            )),
            _ => None,
        };
        let file = file.as_ref().map(|(b, m)| (b.as_slice(), m.as_str()));
        let e = expenses::insert_row(&mut tx, &ctx, data, date, file, None, c.claimant).await?;
        sqlx::query("UPDATE expense_claim_receipts SET file_enc = NULL, expense_id = $2 WHERE id = $1")
            .bind(rid)
            .bind(e.id)
            .execute(&mut *tx)
            .await?;
        expenses.push(e);
    }
    ctx.audit_tx(&mut tx, "claim.approved", json!({ "claim_id": id, "expenses": expenses.len() })).await?;
    tx.commit().await?;
    for e in &expenses {
        expenses::inserted(&st, &ctx, e).await;
    }
    notify_decided(&st, &ctx, &c, true, comment.as_deref()).await;
    Ok((StatusCode::OK, reply(&st, &ctx, id).await?))
}

async fn reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    let comment = comment_of(&req);
    let mut c = decidable(&st, &ctx, id, "reject", req.updated_at.as_deref(), &comment).await?;
    c.doc.decision = Some(decision(&ctx, false, comment.clone()));
    c.status = "rejected".into();
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, &ctx, &c, "submitted").await?;
    ctx.audit_tx(&mut tx, "claim.rejected", json!({ "claim_id": id })).await?;
    tx.commit().await?;
    notify_decided(&st, &ctx, &c, false, comment.as_deref()).await;
    reply(&st, &ctx, id).await
}

/// Takes the approval of a claim not reimbursed yet back: the purchases it booked leave the books, on days that are still
/// open, their photos return to the receipts, and the claim is the claimant's again, rejected with the reason.
async fn reopen(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    let comment = comment_of(&req);
    let mut c = decidable(&st, &ctx, id, "reopen", req.updated_at.as_deref(), &comment).await?;
    if let Some(run) = c.payroll_run_id.filter(|_| !c.in_draft) {
        let run = crate::payroll::run_month(&st, &ctx, run).await?;
        return Err(AppError::conflict("claim_in_run", format!("This claim is in an approved pay run: {run}")));
    }
    if !c.doc.fx_aed.is_zero()
        && let Some(day) = c.doc.decision.as_ref().and_then(Decision::day)
    {
        filings::ensure_books_open(&st.db, ctx.id, [day]).await?;
    }
    if c.payroll_run_id.is_some() {
        ctx.need(crate::access::Area::Payroll, true)?; // it leaves that draft, as in `put_payroll`
    }
    let mut booked = Vec::new();
    for r in &c.receipts {
        let Some(eid) = r.expense_id else { continue };
        let e = match expenses::load_one(&st, &ctx, eid).await {
            // Deleted while that was still possible: nothing of it is in the books.
            Err(AppError::Api { code: "not_found", .. }) => {
                booked.push((r.id, None, None));
                continue;
            }
            e => e?,
        };
        expenses::ensure_claim_taken_back(&st, &ctx, &e).await?;
        booked.push((r.id, expenses::attachment(&st, &ctx, eid).await?, Some(e)));
    }
    booked.sort_by_key(|(_, _, e)| e.as_ref().map(|e| e.id)); // the order `settle` locks them in
    c.doc.decision = Some(decision(&ctx, false, comment.clone()));
    let run = c.payroll_run_id.take();
    (c.doc.total_aed, c.doc.fx_aed, c.doc.employee_id) = (None, Decimal::ZERO, None);
    c.status = "rejected".into();
    let mut tx = ctx.begin(&st.db).await?;
    crate::payroll::change_reimbursement(&mut tx, &ctx, run, None).await?;
    save(&mut tx, &ctx, &c, "approved").await?;
    let purchases: Vec<Uuid> = booked.iter().filter_map(|(_, _, e)| Some(e.as_ref()?.id)).collect();
    for (rid, file, e) in booked {
        if let Some(e) = e {
            expenses::take_back_in(&st, &mut tx, &ctx, &e).await?;
        }
        let sealed = file.as_ref().map(|(bytes, _)| {
            crypto::encrypt(&ctx.dek, format!("expense_claim_receipts-file:{rid}").as_bytes(), bytes)
        });
        sqlx::query("UPDATE expense_claim_receipts SET expense_id = NULL, file_enc = $2, file_type = $3 WHERE id = $1")
            .bind(rid)
            .bind(sealed)
            .bind(file.map(|(_, mime)| mime))
            .execute(&mut *tx)
            .await?;
    }
    ctx.audit_tx(&mut tx, "claim.reopened", json!({ "claim_id": id, "expenses": purchases })).await?;
    tx.commit().await?;
    notify_decided(&st, &ctx, &c, false, comment.as_deref()).await;
    reply(&st, &ctx, id).await
}

fn link(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> String {
    format!("{}/c/{}/claims?open={id}", st.cfg.public_url, ctx.id)
}

/// Emails the approvers about a submitted claim (in the background).
async fn notify_submitted(st: &AppState, ctx: &CompanyCtx, c: &Claim) {
    let rows: Result<Vec<String>, _> = sqlx::query_scalar(
        "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) \
         AND m.role IN ('owner', 'admin') AND m.user_id <> $2",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_all(&st.db)
    .await;
    let Ok(to) = rows else { return };
    if to.is_empty() {
        return;
    }
    let (who, number, total, link) = (&ctx.auth.name, &c.number, grouped(c.total()), link(st, ctx, c.id));
    let subject = format!("Expense claim to approve: {number}, AED {total} / مطالبة مصروفات بانتظار الموافقة");
    let body = format!(
        "{who} submitted expense claim {number} for AED {total} ({n} receipts). Review it here:\n{link}\n\n\
         أرسل {who} مطالبة المصروفات {number} بمبلغ {total} درهم ({n} إيصالات). راجعها هنا:\n{link}{footer}",
        n = c.receipts.len(),
        footer = mail::FOOTER,
    );
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), to, subject, body);
}

/// Tells the claimant about the decision (not when they decided themselves, as the owner).
async fn notify_decided(st: &AppState, ctx: &CompanyCtx, c: &Claim, approved: bool, comment: Option<&str>) {
    let Some(uid) = c.claimant.filter(|u| *u != ctx.auth.user_id) else { return };
    let Ok(Some(email)) = mail::member_email(&st.db, ctx.id, uid).await else { return };
    let (who, number, total, link) = (&ctx.auth.name, &c.number, grouped(c.total()), link(st, ctx, c.id));
    let why = comment.map(|c| format!("\n“{c}”\n")).unwrap_or_default();
    let (subject, en, ar) = if approved {
        (
            format!("Expense claim approved: {number}, AED {total} / تمت الموافقة"),
            format!("{who} approved your expense claim {number} for AED {total}. It will be reimbursed."),
            format!("وافق {who} على مطالبة المصروفات {number} بمبلغ {total} درهم، وسيتم ردّ المبلغ إليك."),
        )
    } else {
        (
            format!("Expense claim rejected: {number}, AED {total} / تم الرفض"),
            format!("{who} rejected your expense claim {number}. Change it and submit it again."),
            format!("رفض {who} مطالبة المصروفات {number}. عدّلها وأرسلها مرة أخرى."),
        )
    };
    let body = format!("{en}{why}\n{link}\n\n{ar}\n{link}{}", mail::FOOTER);
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), vec![email], subject, body);
}

fn grouped(d: Decimal) -> String {
    crate::purchasing::grouped(d)
}

// ---------------------------------------------------------------------------
// Reimbursement
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PayrollIn {
    /// A draft payroll run; `null` takes the claim out of its run again.
    run_id: Option<Uuid>,
    employee_id: Option<Uuid>,
}

/// Pays an approved claim with a draft payroll run, to one of its employees, outside the WPS file.
async fn put_payroll(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<PayrollIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut c = load_one(&st, &ctx, id).await?;
    if c.status != "approved" {
        return Err(AppError::conflict("not_payable", "Only an approved claim that is not reimbursed yet can be paid"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let target = match req.run_id {
        Some(run) => Some((run, req.employee_id.ok_or_else(|| AppError::field("employee_id", "required"))?)),
        None => None,
    };
    crate::payroll::change_reimbursement(&mut tx, &ctx, c.payroll_run_id, target).await?;
    (c.payroll_run_id, c.doc.employee_id) = target.unzip();
    save(&mut tx, &ctx, &c, "approved").await?;
    ctx.audit_tx(&mut tx, "claim.payroll_set", json!({ "claim_id": id, "run_id": c.payroll_run_id })).await?;
    tx.commit().await?;
    reply(&st, &ctx, id).await
}

/// An approved claim a bank line can reimburse: its label and what it owes, in AED.
pub(crate) async fn payable(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<(String, Decimal)> {
    let c = load(st, ctx, Filter { id: Some(id), ..Default::default() }, true)
        .await?
        .pop()
        .ok_or_else(AppError::not_found)?;
    if c.status != "approved" || c.in_draft {
        return Err(AppError::field("links", "claim_not_payable"));
    }
    Ok((label(&c), c.total()))
}

fn label(c: &Claim) -> String {
    format!("{} · {}", c.number, c.claimant_name.as_deref().unwrap_or(""))
}

/// Approved claims waiting for a bank payment (bank suggestions): id, claimant, number, amount, approval day.
pub(crate) async fn open_for_bank(
    st: &AppState,
    ctx: &CompanyCtx,
) -> AppResult<Vec<(Uuid, String, String, Decimal, Date)>> {
    Ok(load(st, ctx, Filter { status: Some("approved"), ..Default::default() }, true)
        .await?
        .into_iter()
        .filter(|c| !c.in_draft)
        .map(|c| {
            let day = c.doc.decision.as_ref().and_then(Decision::day).unwrap_or(Date::MIN);
            (c.id, c.claimant_name.clone().unwrap_or_default(), c.number.clone(), c.total(), day)
        })
        .collect())
}

/// Which of these claims are approved and not reimbursed.
pub(crate) async fn owed(st: &AppState, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM expense_claims WHERE company_id = $1 AND id = ANY($2) AND status = 'approved'",
    )
    .bind(ctx.id)
    .bind(ids)
    .fetch_all(&st.db)
    .await?)
}

/// Marks approved claims reimbursed (`paid`), or with `None` approved again (only those `source`
/// paid), and dates their expenses' payment for the cash basis. Runs inside the caller's transaction.
async fn settle(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
    paid: Option<&Reimbursement>,
    source: Uuid,
) -> AppResult<()> {
    let (from, to) = if paid.is_some() { ("approved", "reimbursed") } else { ("reimbursed", "approved") };
    // A draft reserves its claims. After approval a separate transfer can pay them.
    let rows = sqlx::query(
        "SELECT id, data FROM expense_claims WHERE company_id = $1 AND id = ANY($2) AND status = $3 \
         AND (payroll_run_id IS NULL OR payroll_run_id = $4 OR EXISTS ( \
             SELECT 1 FROM payroll_runs r WHERE r.company_id = $1 AND r.id = expense_claims.payroll_run_id \
             AND r.status IN ('approved', 'paid'))) ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(ids)
    .bind(from)
    .bind(source)
    .fetch_all(&mut *conn)
    .await?;
    if paid.is_some() && rows.len() != ids.len() {
        return Err(AppError::field("links", "claim_not_payable"));
    }
    for r in rows {
        let id: Uuid = r.get("id");
        let mut doc: ClaimDoc = open_doc(&ctx.dek, "expense_claims", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        if paid.is_none() && doc.reimbursement.as_ref().is_none_or(|p| p.source_id != source) {
            continue; // paid by another line, e.g. one matched at the same moment: not this undo's
        }
        doc.reimbursement = paid.cloned();
        sqlx::query(
            "UPDATE expense_claims SET status = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(to)
        .bind(seal_doc(&ctx.dek, "expense_claims", id, &doc))
        .execute(&mut *conn)
        .await?;
        // Expenses in the trash too, so restoring one brings back the right payment date.
        let booked: Vec<Uuid> = sqlx::query_scalar(
            "SELECT expense_id FROM expense_claim_receipts \
             WHERE company_id = $1 AND claim_id = $2 AND expense_id IS NOT NULL ORDER BY expense_id",
        )
        .bind(ctx.id)
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        for eid in booked {
            let payment =
                expenses::Paid { at: paid.map(|p| p.date.clone()), method: Some("employee".into()), account: None };
            expenses::set_paid_tx(conn, ctx, eid, payment, true, true).await?;
        }
    }
    Ok(())
}

/// Bank `line` reimbursed these claims out of the bank account with ledger code `account`, or (with
/// `None`) its match was undone, in the transaction that saves the line.
pub(crate) async fn settle_bank(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
    line: Uuid,
    paid: Option<(Date, &str)>,
) -> AppResult<()> {
    let paid = paid.map(|(date, account)| Reimbursement {
        via: "bank".into(),
        date: date.to_string(),
        account: account.into(),
        source_id: line,
    });
    settle(&mut *tx, ctx, ids, paid.as_ref(), line).await?;
    let details = json!({ "claims": ids.len(), "via": "bank", "undone": paid.is_none() });
    ctx.audit_tx(tx, "claim.reimbursed", details).await
}

/// A payroll run was paid on `date` from `account`: the claims paid with it are reimbursed too.
pub(crate) async fn settle_run(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    run: Uuid,
    date: Date,
    account: &str,
) -> AppResult<usize> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM expense_claims WHERE company_id = $1 AND payroll_run_id = $2 AND status = 'approved'",
    )
    .bind(ctx.id)
    .bind(run)
    .fetch_all(&mut *conn)
    .await?;
    let paid = Reimbursement { via: "payroll".into(), date: date.to_string(), account: account.into(), source_id: run };
    settle(conn, ctx, &ids, Some(&paid), run).await?;
    Ok(ids.len())
}

/// Undo the claim payments made by a legacy salary match. Keep independent bank payments intact.
pub(crate) async fn unsettle_run(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, run: Uuid) -> AppResult<usize> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM expense_claims WHERE company_id = $1 AND payroll_run_id = $2 AND status = 'reimbursed'",
    )
    .bind(ctx.id)
    .bind(run)
    .fetch_all(&mut *conn)
    .await?;
    settle(conn, ctx, &ids, None, run).await?;
    Ok(ids.len())
}

/// Takes claims off a payroll run that no longer pays them: those `stays`, given the status and the employee, does not
/// keep.
pub(crate) async fn leave_run(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    run: Uuid,
    stays: impl Fn(&str, Option<Uuid>) -> bool,
) -> AppResult<()> {
    let rows = sqlx::query(
        "SELECT id, status, data FROM expense_claims WHERE company_id = $1 AND payroll_run_id = $2 ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(run)
    .fetch_all(&mut *conn)
    .await?;
    let mut gone: Vec<Uuid> = Vec::new();
    for r in rows {
        let id: Uuid = r.get("id");
        let doc: ClaimDoc = open_doc(&ctx.dek, "expense_claims", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        if !stays(r.get("status"), doc.employee_id) {
            gone.push(id);
        }
    }
    sqlx::query(
        "UPDATE expense_claims SET payroll_run_id = NULL, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE company_id = $1 AND id = ANY($2)",
    )
    .bind(ctx.id)
    .bind(&gone)
    .execute(conn)
    .await?;
    Ok(())
}

/// The claims a payroll run pays (outside the WPS file), for the run's page.
pub(crate) async fn for_run(st: &AppState, ctx: &CompanyCtx, run: Uuid) -> AppResult<Vec<Value>> {
    Ok(load(st, ctx, Filter { run: Some(run), ..Default::default() }, true)
        .await?
        .into_iter()
        .map(|c| {
            json!({ "claim_id": c.id, "number": c.number, "claimant_name": c.claimant_name,
                    "employee_id": c.doc.employee_id, "amount": c.total(), "status": c.status })
        })
        .collect())
}

/// An approved claim's total, frozen at approval, is what reimbursement pays out of 2210, so a booked
/// expense of it keeps its total and employee payment and is never deleted (`new: None`); its payment
/// date stays the reimbursement's. Anything else on it stays editable. `true`: it is such an expense.
pub(crate) async fn ensure_owed_kept(
    st: &AppState,
    ctx: &CompanyCtx,
    expense: Uuid,
    old: &ExpenseData,
    new: Option<&mut ExpenseData>,
) -> AppResult<bool> {
    let booked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM expense_claim_receipts WHERE company_id = $1 AND expense_id = $2)",
    )
    .bind(ctx.id)
    .bind(expense)
    .fetch_one(&st.db)
    .await?;
    let owed = |d: &ExpenseData| (d.totals().total_aed, d.payment_method.clone());
    match new {
        _ if !booked => Ok(false),
        Some(n) if owed(n) == owed(old) => {
            n.paid_at = old.paid_at.clone(); // a form drops a paid date equal to the expense date
            Ok(true)
        }
        _ => Err(AppError::conflict(
            "claim_expense",
            "This expense was booked from an approved expense claim, which fixes what the employee is owed: \
             its amount, payment and deletion follow the claim. Take the approval of the claim back to correct it.",
        )),
    }
}

/// Split the posted claim difference by receipt currency, using the expenses booked on approval.
pub(crate) async fn fx_parts(
    st: &AppState,
    ctx: &CompanyCtx,
    books: &crate::ledger::Books,
) -> AppResult<HashMap<Uuid, Vec<(crate::ledger::Fcy, Decimal)>>> {
    let expenses: HashMap<_, _> = books.expenses().iter().map(|e| (e.id, e)).collect();
    let mut out: HashMap<Uuid, Vec<_>> = HashMap::new();
    for row in sqlx::query("SELECT id,claim_id,expense_id,data FROM expense_claim_receipts WHERE company_id=$1 AND expense_id IS NOT NULL ORDER BY id")
        .bind(ctx.id).fetch_all(&st.db).await? {
        let Some(e)=expenses.get(&row.get::<Uuid,_>("expense_id")) else {continue};
        if e.data.currency=="AED" {continue;}
        let receipt:Receipt=open_doc(&ctx.dek,"expense_claim_receipts",row.get("id"),&row.get::<Vec<u8>,_>("data"))?;
        let gain=e.data.totals().total_aed-receipt.total_aed();
        if !gain.is_zero() {
            out.entry(row.get("claim_id")).or_default().push((crate::ledger::Fcy{currency:receipt.currency,amount:receipt.amount},gain));
        }
    }
    Ok(out)
}

/// Reimbursements clear what the claims' expenses left owed to the employees (2210), on both bases;
/// a claim's exchange difference is owed from its approval (accrual) or paid with it (cash).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Option<Basis>, Posting)>> {
    let rows = sqlx::query(
        "SELECT id, number, status, data FROM expense_claims WHERE company_id = $1 AND status IN ('approved', 'reimbursed')",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let id: Uuid = r.get("id");
        let doc: ClaimDoc = open_doc(&ctx.dek, "expense_claims", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        let posting = |date, memo: &str, lines| Posting {
            date,
            source: "expense_claim",
            source_id: Some(id),
            reference: r.get("number"),
            memo: memo.into(),
            lines,
        };
        let paid = doc.reimbursement.as_ref().and_then(|p| Some((v::parse_date(&p.date)?, p.account.as_str())));
        if let (Some((date, account)), Some(total)) = (paid, doc.total_aed) {
            let lines = vec![PostLine::debit(acct::EMPLOYEE_CLAIMS, total), PostLine::credit(account, total)];
            out.push((None, posting(date, "Expense claim reimbursed", lines)));
        }
        if !doc.fx_aed.is_zero() {
            let fx = doc.fx_aed.abs();
            let (debit, credit) = if doc.fx_aed > Decimal::ZERO {
                (acct::FX_DIFFERENCES, acct::EMPLOYEE_CLAIMS)
            } else {
                (acct::EMPLOYEE_CLAIMS, acct::FX_DIFFERENCES)
            };
            let lines = || vec![PostLine::debit(debit, fx), PostLine::credit(credit, fx)];
            let approved = doc.decision.as_ref().and_then(Decision::day);
            for (basis, date) in [(Basis::Accrual, approved), (Basis::Cash, paid.map(|p| p.0))] {
                if let Some(date) = date {
                    out.push((Some(basis), posting(date, "Expense claim: card exchange difference", lines())));
                }
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let registered = filings::purchase_registration(&st, &ctx).await?;
    Ok(Json(
        load(&st, &ctx, Filter::default(), sees_all(&ctx))
            .await?
            .iter()
            .map(|c| c.to_json(&ctx, &registered))
            .collect(),
    ))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    reply(&st, &ctx, id).await
}

/// For the navigation badge: claims this member can decide, and their own rejected ones.
async fn count(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let r = sqlx::query(
        "SELECT count(*) FILTER (WHERE status = 'submitted' AND ($2 OR claimant IS DISTINCT FROM $3)) AS to_decide, \
                count(*) FILTER (WHERE status = 'rejected' AND claimant = $3) AS rejected \
         FROM expense_claims WHERE company_id = $1 AND status IN ('submitted', 'rejected')",
    )
    .bind(ctx.id)
    .bind(ctx.role == Role::Owner)
    .bind(ctx.auth.user_id)
    .fetch_one(&st.db)
    .await?;
    let to_decide: i64 = if sees_all(&ctx) { r.get("to_decide") } else { 0 };
    Ok(Json(json!({ "to_decide": to_decide, "rejected": r.get::<i64, _>("rejected") })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/claims", get(list).post(create))
        .route("/api/companies/{cid}/claims/count", get(count))
        .route("/api/companies/{cid}/claims/extract", post(extract))
        .route("/api/companies/{cid}/claims/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/claims/{id}/receipts", post(add_receipt))
        .route("/api/companies/{cid}/claims/{id}/receipts/{rid}", put(update_receipt).delete(delete_receipt))
        .route("/api/companies/{cid}/claims/{id}/receipts/{rid}/file", get(receipt_file))
        .route("/api/companies/{cid}/claims/{id}/submit", post(submit))
        .route("/api/companies/{cid}/claims/{id}/approve", post(approve))
        .route("/api/companies/{cid}/claims/{id}/reject", post(reject))
        .route("/api/companies/{cid}/claims/{id}/reopen", post(reopen))
        .route("/api/companies/{cid}/claims/{id}/payroll", put(put_payroll))
}

// ---------------------------------------------------------------------------
// AI tools
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[Tool {
    name: "list_expense_claims",
    description: "Employee expense claims with status, claimant, total in AED and receipts. Owners and admins see \
                  every claim, other members only their own. Approving or rejecting is a human decision in the app.",
    access: Access::Read,
    min_role: Role::Viewer,
    schema: || {
        json!({ "type": "object", "properties": { "status": { "type": "string",
        "enum": ["draft", "submitted", "rejected", "approved", "reimbursed"] } } })
    },
}];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if name != "list_expense_claims" {
        return None;
    }
    Some(
        async {
            let registered = filings::purchase_registration(st, ctx).await?;
            let f = Filter { status: input["status"].as_str(), ..Default::default() };
            let list: Vec<Value> =
                load(st, ctx, f, sees_all(ctx)).await?.iter().map(|c| c.to_json(ctx, &registered)).collect();
            Ok((json!({ "claims": list }), None))
        }
        .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn receipt(amount: &str, vat: &str, doc: &str) -> Receipt {
        Receipt {
            date: "2026-11-10".into(),
            supplier_name: "Carrefour".into(),
            supplier_trn: Some("100111222333003".into()),
            amount: d(amount),
            vat_amount: d(vat),
            vat_document: doc.into(),
            category: "office".into(),
            ..Default::default()
        }
    }

    #[test]
    fn input_vat_needs_a_tax_invoice() {
        assert!(receipt("105", "5", "full").recoverable(true));
        assert!(receipt("105", "5", "simplified").recoverable(true));
        assert!(!receipt("105", "5", "none").recoverable(true), "a till slip is no tax invoice");
        assert!(!receipt("105", "5", "full").recoverable(false), "an unregistered company recovers nothing");
        assert!(!Receipt { supplier_trn: None, ..receipt("105", "5", "full") }.recoverable(true), "no seller TRN");
        assert!(!Receipt { category: "entertainment".into(), ..receipt("105", "5", "full") }.recoverable(true));
        // An employee's mobile under a usage policy with monitoring (FTA Decision 17/2026): recoverable from 1 October
        // 2026 with the policy on file; without an exception, blocked (Executive Regulation Art. 53(1)(c)).
        let phone = |file: Option<&str>| Receipt {
            date: "2026-10-15".into(),
            category: "employee_benefits".into(),
            employee_benefit: Some(expenses::EmployeeBenefit {
                exception: "contract_or_policy".into(),
                policy_case: Some("phone_internet".into()),
                policy_file: file.map(str::to_string),
                ..Default::default()
            }),
            ..receipt("105", "5", "full")
        };
        assert!(phone(Some("HR-POL-9")).recoverable(true));
        assert!(!phone(None).recoverable(true), "no usage policy on file");
        let booked = phone(Some("HR-POL-9")).expense("EC-7", "Omar", true);
        assert_eq!((booked.recoverable_percent, booked.employee_benefit.is_some()), (d("100"), true));
        assert!(!Receipt { category: "employee_benefits".into(), ..receipt("105", "5", "full") }.recoverable(true));
        // Art. 59(5)(b): a simplified tax invoice only up to AED 10,000 for a registered recipient.
        assert!(receipt("10000", "476.19", "simplified").recoverable(true));
        assert!(!receipt("10000.01", "476.19", "simplified").recoverable(true));
        assert!(receipt("10500", "500", "full").recoverable(true));
        assert!(!Receipt { supplier_country: "GB".into(), ..receipt("120", "20", "full") }.recoverable(true));
        // Art. 59(2): a simplified invoice states its tax in AED; a full one in another currency counts
        // with the rate it states for the AED tax (Decree-Law Art. 69).
        let usd = |doc| Receipt { currency: "USD".into(), exchange_rate: Some(d("3.78")), ..receipt("105", "5", doc) };
        assert!(!usd("simplified").recoverable(true), "a foreign-currency simplified invoice");
        assert!(!usd("full").recoverable(true), "no AED tax stated");
        assert!(Receipt { tax_exchange_rate: Some(d("3.6725")), ..usd("full") }.recoverable(true));
    }

    #[test]
    fn approval_uses_the_uae_calendar_day() {
        use time::macros::datetime;
        let before = decision_time(datetime!(2026-12-31 19:59:59 UTC));
        let after = decision_time(datetime!(2026-12-31 20:00 UTC));
        assert_eq!(before, "2026-12-31T23:59:59+04:00");
        assert_eq!(after, "2027-01-01T00:00:00+04:00");
    }

    #[test]
    fn foreign_vat_at_the_invoice_rate_and_the_card_spread_apart() {
        let r = Receipt {
            currency: "USD".into(),
            exchange_rate: Some(d("3.78")),
            tax_exchange_rate: Some(d("3.6725")),
            ..receipt("1050", "50", "full")
        };
        let t = r.expense("EC-1", "Omar", true).totals();
        assert_eq!((t.vat_aed, t.recoverable_vat_aed, t.total_aed), (d("183.63"), d("183.63"), d("3856.13")));
        assert_eq!(r.total_aed(), d("3969.00"), "reimbursed at the card's rate; 112.87 is the exchange difference");
    }

    #[test]
    fn booked_as_an_expense_owed_to_the_employee() {
        let branch: crate::dimensions::Dims = [(Uuid::now_v7(), d("100"))].into();
        let e = Receipt { dims: branch.clone(), ..receipt("105", "5", "simplified") }.expense("EC-00007", "Omar", true);
        assert_eq!(e.dims, branch, "its cost keeps the receipt's dimensions");
        assert_eq!((e.net_amount, e.vat_amount, e.treatment.as_str()), (d("100"), d("5"), "standard"));
        assert_eq!((e.recoverable_percent, e.payment_method.as_deref()), (d("100"), Some("employee")));
        assert_eq!(e.description, "EC-00007: Carrefour");
        assert!(e.validate().is_ok());
        let t = e.totals();
        assert_eq!((t.total_aed, t.recoverable_vat_aed), (d("105.00"), d("5.00")));
        // No tax invoice: the VAT is part of the cost.
        let slip = receipt("105", "5", "none").expense("EC-1", "Omar", true);
        assert_eq!((slip.recoverable_percent, slip.totals().recoverable_vat_aed), (d("0"), d("0.00")));
        assert_eq!(crate::ledger::expense_cost(&stored(slip)), d("105.00"));
        // A foreign seller's VAT is no UAE VAT: all of it is the amount, out of scope.
        let uk =
            Receipt { supplier_country: "GB".into(), ..receipt("120", "20", "full") }.expense("EC-1", "Omar", true);
        assert_eq!((uk.net_amount, uk.vat_amount, uk.treatment.as_str()), (d("120"), d("0"), "out_of_scope"));
        assert!(uk.validate().is_ok());
    }

    fn stored(data: ExpenseData) -> crate::expenses::StoredExpense {
        crate::expenses::StoredExpense {
            id: Uuid::nil(),
            data,
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            deferral: None,
            rules_from: None,
        }
    }

    #[test]
    fn receipt_validation() {
        let mut r = receipt("105", "5", "full");
        r.normalize();
        assert!(r.validate().is_ok());
        assert!(Receipt { vat_amount: d("106"), ..r.clone() }.validate().is_err(), "VAT above the amount");
        assert!(Receipt { amount: d("0"), ..r.clone() }.validate().is_err());
        assert!(Receipt { vat_document: "maybe".into(), ..r.clone() }.validate().is_err());
        assert!(Receipt { currency: "EUR".into(), ..r }.validate().is_err(), "foreign currency needs a rate");
    }
}
