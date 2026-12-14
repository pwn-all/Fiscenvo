//! Inbound supplier e-invoices (PINT AE / UBL 2.1): import, the sealed company inbox, conversion to
//! purchases.
//!
//! - Upload: a member posts the XML; it is parsed, checked and stored encrypted with the company key.
//! - Inbox: providers and integrators deliver XML to a secret URL without a logged-in user. The
//!   server seals each document to the company's inbox public key at once, so it cannot read stored
//!   deliveries. The inbox secret key is encrypted with the company key; the next member request
//!   opens the deliveries and re-encrypts them like any other record.
//! - Convert: a parsed invoice becomes an expense (supplier, TRN, amounts, VAT treatment) with the
//!   XML attached. Duplicates (same supplier and number) are flagged and need confirmation.
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use roxmltree::Node;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, ExpenseData};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Input};
use crate::{AppState, auth, crypto, rfc3339};

const XML_MAX: usize = 2 * 1024 * 1024;
const CBC: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2";
const CAC: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2";

// ---------------------------------------------------------------------------
// UBL parsing
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PartyInfo {
    pub name: String,
    pub trn: Option<String>,
    pub country: Option<String>,
    pub endpoint: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ParsedLine {
    pub description: String,
    pub quantity: Decimal,
    pub unit_code: Option<String>,
    pub unit_price: Option<Decimal>,
    pub net: Decimal,
    pub tax_category: Option<String>,
    pub tax_percent: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TaxLine {
    pub category: String,
    pub percent: Option<Decimal>,
    pub taxable: Decimal,
    pub tax: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Parsed {
    /// "invoice" or "credit_note".
    pub kind: String,
    pub type_code: Option<String>,
    pub number: String,
    /// The earlier invoice it refers to (IBG-03): what a credit note corrects or a debit note adds to.
    pub preceding: Option<String>,
    pub issue_date: String,
    pub due_date: Option<String>,
    pub currency: String,
    /// Document currency to AED, when stated.
    pub exchange_rate: Option<Decimal>,
    pub supplier: PartyInfo,
    pub buyer: PartyInfo,
    pub lines: Vec<ParsedLine>,
    pub taxes: Vec<TaxLine>,
    pub line_total: Decimal,
    pub allowances: Decimal,
    pub charges: Decimal,
    pub tax_exclusive: Decimal,
    pub tax: Decimal,
    /// VAT in AED for foreign-currency invoices (PINT AE requires it).
    pub tax_aed: Option<Decimal>,
    pub tax_inclusive: Decimal,
    pub prepaid: Decimal,
    pub payable: Decimal,
    /// Arithmetic and identity problems, as codes.
    pub checks: Vec<String>,
}

fn el<'a, 'i>(n: Node<'a, 'i>, ns: &str, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name && c.tag_name().namespace() == Some(ns))
}

fn els<'a, 'i: 'a>(n: Node<'a, 'i>, ns: &'a str, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children().filter(move |c| c.is_element() && c.tag_name().name() == name && c.tag_name().namespace() == Some(ns))
}

/// Follows `cac:`/`cbc:` steps such as "cac:Party/cbc:Name".
fn at<'a, 'i>(n: Node<'a, 'i>, path: &str) -> Option<Node<'a, 'i>> {
    path.split('/').try_fold(n, |node, step| {
        let (prefix, name) = step.split_once(':')?;
        el(node, if prefix == "cac" { CAC } else { CBC }, name)
    })
}

fn text(n: Option<Node>) -> Option<String> {
    n.and_then(|n| n.text()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// An amount, rate or quantity; beyond 10^13 (no real invoice) it counts as unreadable, so the checks'
/// arithmetic on a hostile document cannot overflow.
fn amount(n: Option<Node>) -> Option<Decimal> {
    text(n).and_then(|s| s.parse::<Decimal>().ok()).filter(|d| d.abs() <= Decimal::from(10_000_000_000_000_i64))
}

fn party(n: Option<Node>) -> PartyInfo {
    let Some(p) = n else { return PartyInfo::default() };
    let tax_ids: Vec<String> = els(p, CAC, "PartyTaxScheme").filter_map(|t| text(at(t, "cbc:CompanyID"))).collect();
    let vat_id = els(p, CAC, "PartyTaxScheme")
        .find(|t| text(at(*t, "cac:TaxScheme/cbc:ID")).as_deref() == Some("VAT"))
        .and_then(|t| text(at(t, "cbc:CompanyID")));
    PartyInfo {
        name: text(at(p, "cac:PartyLegalEntity/cbc:RegistrationName"))
            .or_else(|| text(at(p, "cac:PartyName/cbc:Name")))
            .unwrap_or_default(),
        trn: vat_id.or_else(|| tax_ids.into_iter().next()).map(|t| v::compact_upper(&t)),
        country: text(at(p, "cac:PostalAddress/cac:Country/cbc:IdentificationCode")).map(|c| c.to_ascii_uppercase()),
        endpoint: text(at(p, "cbc:EndpointID")),
    }
}

/// Parses a UBL 2.1 invoice or credit note (PINT AE or any UBL profile) and checks its arithmetic.
/// The XML parser refuses DTDs, so external entities can never be fetched.
pub fn parse_ubl(xml: &str) -> Result<Parsed, String> {
    let doc = v::xml(xml).map_err(|e| format!("Not well-formed XML: {e}"))?;
    let root = doc.root_element();
    let (kind, line_tag, qty_tag, type_tag) = match (root.tag_name().name(), root.tag_name().namespace()) {
        ("Invoice", Some("urn:oasis:names:specification:ubl:schema:xsd:Invoice-2")) => {
            ("invoice", "InvoiceLine", "InvoicedQuantity", "InvoiceTypeCode")
        }
        ("CreditNote", Some("urn:oasis:names:specification:ubl:schema:xsd:CreditNote-2")) => {
            ("credit_note", "CreditNoteLine", "CreditedQuantity", "CreditNoteTypeCode")
        }
        _ => return Err("Not a UBL 2.1 Invoice or CreditNote".into()),
    };
    let number = text(at(root, "cbc:ID")).ok_or("The invoice number (cbc:ID) is missing")?;
    let issue_date = text(at(root, "cbc:IssueDate"))
        .filter(|d| v::parse_date(d).is_some())
        .ok_or("The issue date is missing or invalid")?;
    let currency =
        text(at(root, "cbc:DocumentCurrencyCode")).map(|c| c.to_ascii_uppercase()).unwrap_or_else(|| "AED".into());
    let supplier = party(at(root, "cac:AccountingSupplierParty/cac:Party"));
    if supplier.name.is_empty() {
        return Err("The supplier name is missing".into());
    }
    let buyer = party(at(root, "cac:AccountingCustomerParty/cac:Party"));
    let lines: Vec<ParsedLine> = els(root, CAC, line_tag)
        .map(|l| {
            let tax = at(l, "cac:Item/cac:ClassifiedTaxCategory");
            ParsedLine {
                description: text(at(l, "cac:Item/cbc:Name"))
                    .or_else(|| text(at(l, "cac:Item/cbc:Description")))
                    .unwrap_or_default(),
                quantity: amount(el(l, CBC, qty_tag)).unwrap_or(Decimal::ONE),
                unit_code: el(l, CBC, qty_tag).and_then(|q| q.attribute("unitCode")).map(str::to_string),
                unit_price: amount(at(l, "cac:Price/cbc:PriceAmount")),
                net: amount(at(l, "cbc:LineExtensionAmount")).unwrap_or_default(),
                tax_category: tax.and_then(|t| text(at(t, "cbc:ID"))),
                tax_percent: tax.and_then(|t| amount(at(t, "cbc:Percent"))),
            }
        })
        .collect();
    // PINT AE carries VAT twice for foreign-currency invoices: in the document currency and in AED.
    let mut tax = None;
    let mut tax_aed = None;
    let mut taxes = Vec::new();
    for t in els(root, CAC, "TaxTotal") {
        let total = el(t, CBC, "TaxAmount");
        let cur = total.and_then(|a| a.attribute("currencyID")).unwrap_or(&currency).to_ascii_uppercase();
        if cur == currency && tax.is_none() {
            tax = amount(total);
            taxes = els(t, CAC, "TaxSubtotal")
                .map(|s| TaxLine {
                    category: text(at(s, "cac:TaxCategory/cbc:ID")).unwrap_or_default(),
                    percent: amount(at(s, "cac:TaxCategory/cbc:Percent")),
                    taxable: amount(at(s, "cbc:TaxableAmount")).unwrap_or_default(),
                    tax: amount(at(s, "cbc:TaxAmount")).unwrap_or_default(),
                })
                .collect();
        } else if cur == "AED" {
            tax_aed = amount(total);
        }
    }
    let m = |name: &str| amount(at(root, &format!("cac:LegalMonetaryTotal/cbc:{name}")));
    let tax = tax.unwrap_or_default();
    let line_total = m("LineExtensionAmount").unwrap_or_else(|| lines.iter().map(|l| l.net).sum());
    let (allowances, charges) =
        (m("AllowanceTotalAmount").unwrap_or_default(), m("ChargeTotalAmount").unwrap_or_default());
    let tax_exclusive = m("TaxExclusiveAmount").unwrap_or(line_total - allowances + charges);
    let tax_inclusive = m("TaxInclusiveAmount").unwrap_or(tax_exclusive + tax);
    let prepaid = m("PrepaidAmount").unwrap_or_default();
    let payable = m("PayableAmount").unwrap_or(tax_inclusive - prepaid);
    let rounding = m("PayableRoundingAmount").unwrap_or_default();
    let exchange_rate = amount(at(root, "cac:TaxExchangeRate/cbc:CalculationRate"))
        .or_else(|| tax_aed.and_then(|aed| aed.checked_div(tax)).map(|r| r.round_dp(6)));

    let off = |a: Decimal, b: Decimal| (a - b).abs() > Decimal::new(1, 2);
    let mut checks = Vec::new();
    let mut flag = |cond: bool, code: &str| {
        if cond {
            checks.push(code.to_string());
        }
    };
    flag(off(lines.iter().map(|l| l.net).sum(), line_total), "lines_total");
    flag(off(line_total - allowances + charges, tax_exclusive), "tax_exclusive");
    flag(!taxes.is_empty() && off(taxes.iter().map(|t| t.tax).sum(), tax), "tax_subtotals");
    flag(
        taxes.iter().any(|t| t.percent.is_some_and(|p| off(round2(t.taxable * p / Decimal::ONE_HUNDRED), t.tax))),
        "tax_rate",
    );
    flag(off(tax_exclusive + tax, tax_inclusive), "tax_inclusive");
    flag(off(tax_inclusive - prepaid + rounding, payable), "payable");
    flag(supplier.trn.as_deref().is_some_and(|t| !v::is_trn(t)), "supplier_trn_invalid");
    flag(supplier.trn.is_none() && tax > Decimal::ZERO, "supplier_trn_missing");
    flag(currency != "AED" && exchange_rate.is_none(), "exchange_rate_missing");
    Ok(Parsed {
        kind: kind.into(),
        type_code: text(el(root, CBC, type_tag)),
        number,
        preceding: text(at(root, "cac:BillingReference/cac:InvoiceDocumentReference/cbc:ID")),
        issue_date,
        due_date: text(at(root, "cbc:DueDate")).or_else(|| text(at(root, "cac:PaymentMeans/cbc:PaymentDueDate"))),
        currency,
        exchange_rate,
        supplier,
        buyer,
        lines,
        taxes,
        line_total,
        allowances,
        charges,
        tax_exclusive,
        tax,
        tax_aed,
        tax_inclusive,
        prepaid,
        payable,
        checks,
    })
}

/// VAT treatment for the expense: reverse charge, standard when VAT is charged, else the category.
pub fn suggest_treatment(p: &Parsed) -> &'static str {
    let cats: Vec<&str> = p
        .taxes
        .iter()
        .map(|t| t.category.as_str())
        .chain(p.lines.iter().filter_map(|l| l.tax_category.as_deref()))
        .collect();
    if cats.contains(&"AE") {
        "reverse_charge"
    } else if p.tax > Decimal::ZERO {
        "standard"
    } else if cats.contains(&"Z") {
        "zero"
    } else if cats.contains(&"E") {
        "exempt"
    } else if cats.contains(&"O") {
        "out_of_scope"
    } else {
        "standard"
    }
}

/// Expense category from the line descriptions (keyword match; the accountant can change it).
pub fn suggest_category(p: &Parsed) -> &'static str {
    let words = p.lines.iter().map(|l| l.description.to_lowercase()).collect::<Vec<_>>().join(" ");
    const RULES: [(&str, &[&str]); 9] = [
        ("rent", &["rent", "lease", "tenancy"]),
        ("utilities", &["electricity", "water", "dewa", "sewa", "addc", "internet", "telecom", "etisalat", "du "]),
        ("software", &["software", "subscription", "licence", "license", "saas", "cloud", "hosting"]),
        ("professional_fees", &["consult", "legal", "audit", "accounting", "advisory"]),
        ("marketing", &["advertis", "marketing", "campaign", "printing"]),
        ("travel", &["hotel", "flight", "airfare", "travel", "taxi"]),
        ("vehicles", &["fuel", "petrol", "car ", "vehicle", "salik"]),
        ("office", &["stationery", "office", "furniture", "supplies"]),
        ("bank_charges", &["bank charge", "commission", "transfer fee"]),
    ];
    RULES.iter().find(|(_, keys)| keys.iter().any(|k| words.contains(k))).map_or("other", |(c, _)| c)
}

/// The purchase a parsed supplier e-invoice records: supplier, TRN, number, amounts and VAT treatment, with the
/// category and treatment suggested unless given. Also books the self-billed invoices the company raises for
/// its suppliers (`invoices::issue_in_series`).
pub fn expense_from(
    p: &Parsed,
    treatment: Option<String>,
    category: Option<String>,
    recoverable_percent: Option<Decimal>,
    exchange_rate: Option<Decimal>,
) -> ExpenseData {
    let treatment = treatment.unwrap_or_else(|| suggest_treatment(p).into());
    let category = category.unwrap_or_else(|| suggest_category(p).into());
    let blocked = crate::expenses::BLOCKED_CATEGORIES.contains(&category.as_str());
    let mut data = ExpenseData {
        date: p.issue_date.clone(),
        supplier_name: p.supplier.name.chars().take(200).collect(),
        supplier_trn: p.supplier.trn.clone().filter(|t| v::is_trn(t)),
        supplier_country: p.supplier.country.clone().filter(|c| v::is_country(c)).unwrap_or_else(|| "AE".into()),
        document_number: Some(p.number.chars().take(100).collect()),
        description: p
            .lines
            .iter()
            .map(|l| l.description.as_str())
            .collect::<Vec<_>>()
            .join("; ")
            .chars()
            .take(500)
            .collect(),
        category,
        currency: p.currency.clone(),
        exchange_rate: if p.currency == "AED" { None } else { exchange_rate.or(p.exchange_rate) },
        net_amount: round2(p.tax_exclusive),
        vat_amount: round2(p.tax),
        treatment,
        recoverable_percent: recoverable_percent.unwrap_or(if blocked { Decimal::ZERO } else { Decimal::ONE_HUNDRED }),
        notes: Some(format!(
            "Imported from supplier {} {}",
            if p.kind == "credit_note" { "credit note" } else { "e-invoice" },
            p.number
        )),
        credit_note: p.kind == "credit_note",
        // PINT AE has no debit-note type: an invoice that refers to an earlier one is the supplier's debit note.
        debit_note: p.kind == "invoice" && p.preceding.is_some(),
        original_document: p.preceding.clone().map(|n| n.chars().take(100).collect()),
        ..Default::default()
    };
    if !data.claims_vat() {
        data.vat_amount = Decimal::ZERO;
    }
    data.normalize();
    data
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct InboundDoc {
    filename: Option<String>,
    xml: String,
    parsed: Option<Parsed>,
    error: Option<String>,
    /// The purchase order a supplier sent it against in its portal (docs/SUPPLIERS.md).
    #[serde(skip_serializing_if = "Option::is_none")]
    purchase_order_id: Option<Uuid>,
}

impl InboundDoc {
    fn new(xml: String, filename: Option<String>) -> Self {
        match parse_ubl(&xml) {
            Ok(p) => Self { filename, xml, parsed: Some(p), error: None, purchase_order_id: None },
            Err(e) => Self { filename, xml, parsed: None, error: Some(e), purchase_order_id: None },
        }
    }

    fn status(&self) -> &'static str {
        if self.parsed.is_some() { "ready" } else { "invalid" }
    }
}

struct Stored {
    id: Uuid,
    source: String,
    status: String,
    expense_id: Option<Uuid>,
    received_at: time::OffsetDateTime,
    doc: InboundDoc,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
struct Duplicate {
    kind: &'static str,
    id: Uuid,
}

/// The rule a purchase entered by hand is checked with (`expenses::same_document`).
fn same_document(p: &Parsed, trn: Option<&str>, name: &str, number: Option<&str>) -> bool {
    expenses::same_document((p.supplier.trn.as_deref(), &p.supplier.name, Some(&p.number)), (trn, name, number))
}

impl Stored {
    fn duplicate(&self, all: &[Stored], expenses: &[expenses::StoredExpense]) -> Option<Duplicate> {
        let p = self.doc.parsed.as_ref()?;
        if let Some(e) = expenses.iter().filter(|e| Some(e.id) != self.expense_id).find(|e| {
            same_document(p, e.data.supplier_trn.as_deref(), &e.data.supplier_name, e.data.document_number.as_deref())
        }) {
            return Some(Duplicate { kind: "expense", id: e.id });
        }
        // The earliest delivery is the original; later copies are duplicates of it.
        all.iter()
            .filter(|o| o.id != self.id && o.received_at < self.received_at && o.status != "dismissed")
            .find(|o| {
                o.doc
                    .parsed
                    .as_ref()
                    .is_some_and(|q| same_document(p, q.supplier.trn.as_deref(), &q.supplier.name, Some(&q.number)))
            })
            .map(|o| Duplicate { kind: "inbound", id: o.id })
    }

    fn summary(&self, dup: Option<Duplicate>) -> Value {
        let p = self.doc.parsed.as_ref();
        json!({
            "id": self.id, "source": self.source, "status": self.status, "received_at": rfc3339(self.received_at),
            "expense_id": self.expense_id, "filename": self.doc.filename, "error": self.doc.error,
            "kind": p.map(|p| p.kind.clone()), "number": p.map(|p| p.number.clone()), "issue_date": p.map(|p| p.issue_date.clone()),
            "supplier_name": p.map(|p| p.supplier.name.clone()), "supplier_trn": p.and_then(|p| p.supplier.trn.clone()),
            "currency": p.map(|p| p.currency.clone()), "total": p.map(|p| p.payable), "checks": p.map(|p| p.checks.clone()),
            "duplicate_of": dup,
        })
    }

    fn detail(&self, dup: Option<Duplicate>) -> Value {
        let mut o = self.summary(dup);
        o["parsed"] = json!(self.doc.parsed);
        if let Some(p) = &self.doc.parsed {
            o["suggestion"] = json!({ "treatment": suggest_treatment(p), "category": suggest_category(p) });
        }
        o
    }
}

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    open_pending(st, ctx).await?;
    let rows = sqlx::query(
        "SELECT id, source, status, expense_id, received_at, data FROM inbound_invoices \
         WHERE company_id = $1 AND data IS NOT NULL ORDER BY received_at DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Stored {
                id,
                source: r.get("source"),
                status: r.get("status"),
                expense_id: r.get("expense_id"),
                received_at: r.get("received_at"),
                doc: open_doc(&ctx.dek, "inbound_invoices", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect()
}

async fn with_duplicates(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Vec<Stored>, Vec<expenses::StoredExpense>)> {
    Ok((load_all(st, ctx).await?, expenses::load_range(st, ctx, None, None).await?))
}

fn inbox_aad(cid: Uuid) -> Vec<u8> {
    format!("inboxes:{cid}").into_bytes()
}

fn sealed_aad(cid: Uuid, id: Uuid) -> Vec<u8> {
    format!("inbound-sealed:{cid}:{id}").into_bytes()
}

/// Opens deliveries sealed to the inbox key and re-encrypts them with the company key.
async fn open_pending(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let rows = sqlx::query("SELECT id, sealed FROM inbound_invoices WHERE company_id = $1 AND sealed IS NOT NULL")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let enc: Vec<u8> = sqlx::query_scalar("SELECT secret_enc FROM inboxes WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| AppError::internal("sealed deliveries without an inbox key"))?;
    let secret = crypto::decrypt_key(&ctx.dek, &inbox_aad(ctx.id), &enc)?;
    let mut tx = ctx.begin(&st.db).await?;
    for r in &rows {
        let id: Uuid = r.get("id");
        let plain = crypto::open_sealed(&secret, &sealed_aad(ctx.id, id), r.get::<Vec<u8>, _>("sealed").as_slice())?;
        let doc = InboundDoc::new(String::from_utf8_lossy(&plain).into_owned(), None);
        // Still sealed: another request may have opened it (and someone converted it) since the read above.
        sqlx::query(
            "UPDATE inbound_invoices SET data = $3, sealed = NULL, status = $4, updated_at = now() \
             WHERE id = $1 AND company_id = $2 AND sealed IS NOT NULL",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
        .bind(doc.status())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(rows.len())
}

/// An invoice a supplier sent in its portal, against one of its orders: stored like a delivery to the inbox
/// (`source` "supplier"), in the caller's transaction.
pub(crate) async fn insert_from_supplier(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    xml: String,
    filename: Option<String>,
    po: Option<Uuid>,
) -> AppResult<Uuid> {
    let doc = InboundDoc { purchase_order_id: po, ..InboundDoc::new(xml, filename) };
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO inbound_invoices (id, company_id, source, status, data) VALUES ($1, $2, 'supplier', $3, $4)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(doc.status())
    .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
    .execute(db)
    .await?;
    Ok(id)
}

async fn store(st: &AppState, ctx: &CompanyCtx, xml: String, filename: Option<String>) -> AppResult<Stored> {
    let doc = InboundDoc::new(xml, filename);
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let received_at: time::OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO inbound_invoices (id, company_id, source, status, data) VALUES ($1, $2, 'upload', $3, $4) RETURNING received_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(doc.status())
    .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "inbound.uploaded", json!({ "inbound_id": id })).await;
    Ok(Stored { id, source: "upload".into(), status: doc.status().into(), expense_id: None, received_at, doc })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConvertIn {
    category: Option<String>,
    treatment: Option<String>,
    exchange_rate: Option<Decimal>,
    recoverable_percent: Option<Decimal>,
    allow_duplicate: bool,
    /// The open purchase order this invoice bills (see `purchasing::match_for`).
    purchase_order_id: Option<Uuid>,
}

async fn convert(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    opts: ConvertIn,
    mut po: Option<crate::purchasing::Po>,
) -> AppResult<(Stored, expenses::StoredExpense)> {
    ctx.require(Role::Accountant)?;
    let (all, expenses_list) = with_duplicates(st, ctx).await?;
    let pos = all.iter().position(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let item = &all[pos];
    if item.status != "ready" {
        return Err(AppError::conflict(
            "not_ready",
            "Only a readable invoice that is not converted yet can become an expense",
        ));
    }
    let p = item.doc.parsed.as_ref().expect("ready documents are parsed");
    if !opts.allow_duplicate && item.duplicate(&all, &expenses_list).is_some() {
        return Err(AppError::conflict("duplicate", "This invoice looks like one that is already recorded"));
    }
    let mut data = expense_from(p, opts.treatment, opts.category, opts.recoverable_percent, opts.exchange_rate);
    // A credit note reduces input tax in the period it is received (Decree-Law Art. 63(2)): one dated in a period
    // already filed counts on the day it reached us, never back in the filed return.
    let received = item.received_at.to_offset(time::macros::offset!(+4)).date();
    if data.credit_note
        && v::parse_date(&data.date).is_some_and(|d| d < received)
        && crate::filings::is_locked(&st.db, ctx.id, v::parse_date(&data.date)).await?
    {
        data.notes = Some(format!("Supplier credit note {} dated {}, received {received}", p.number, data.date));
        data.date = received.to_string();
    }
    let date = data.validate()?;
    // One commit for the expense and the converted mark, and only from `ready`: a retry or a second tab
    // gets a 409 and its expense is rolled back.
    let file = Some((item.doc.xml.as_bytes(), "application/xml"));
    let (expense, mut tx) = expenses::insert_tx(st, ctx, data, date, file, opts.allow_duplicate).await?;
    let done = sqlx::query(
        "UPDATE inbound_invoices SET status = 'converted', expense_id = $3, updated_at = now() \
         WHERE id = $1 AND company_id = $2 AND status = 'ready'",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(expense.id)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("not_ready", "This invoice was converted or dismissed meanwhile"));
    }
    // The purchase order it bills is marked in the same commit: billed meanwhile, nothing is recorded.
    if let Some(po) = po.as_mut() {
        crate::purchasing::claim_bill(&mut tx, ctx, po, expense.id).await?;
    }
    tx.commit().await?;
    expenses::inserted(st, ctx, &expense).await;
    if let Some(po) = &po {
        crate::purchasing::billed(st, ctx, po, &expense).await?;
    }
    ctx.audit(&st.db, "inbound.converted", json!({ "inbound_id": id, "expense_id": expense.id })).await;
    let mut item = all.into_iter().nth(pos).expect("position is valid");
    item.status = "converted".into();
    item.expense_id = Some(expense.id);
    Ok((item, expense))
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/inbound", get(list).post(upload))
        .route("/api/companies/{cid}/inbound/{id}", get(read))
        .route("/api/companies/{cid}/inbound/{id}/xml", get(download))
        .route("/api/companies/{cid}/inbound/{id}/convert", post(post_convert))
        .route("/api/companies/{cid}/inbound/{id}/dismiss", post(dismiss))
        .route("/api/companies/{cid}/inbox", get(inbox_status).post(inbox_create).delete(inbox_delete))
}

pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/inbound/{token}", post(receive))
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    crate::supplier_portal::open_uploads(&st, &ctx).await?; // invoices suppliers sent in their portal
    let (all, exp) = with_duplicates(&st, &ctx).await?;
    Ok(Json(all.iter().map(|s| s.summary(s.duplicate(&all, &exp))).collect()))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let (all, exp) = with_duplicates(&st, &ctx).await?;
    let s = all.iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let mut out = s.detail(s.duplicate(&all, &exp));
    let named = match s.doc.purchase_order_id.filter(|_| s.status == "ready") {
        Some(po) => {
            crate::purchasing::load(&st, &ctx, po).await.ok().filter(|p| crate::purchasing::allowed(&p.status, "bill"))
        }
        None => None,
    };
    if let Some(p) = named {
        // The order the supplier named in its portal (it was one of its own open orders then).
        out["purchase_order"] =
            json!({ "id": p.id, "number": p.number, "total": p.doc.totals().total, "status": p.status });
    } else if let Some(p) = s.doc.parsed.as_ref().filter(|_| s.status == "ready") {
        out["purchase_order"] = json!(
            crate::purchasing::match_for(
                &st,
                &ctx,
                p.supplier.trn.as_deref(),
                &p.supplier.name,
                &p.currency,
                p.tax_exclusive
            )
            .await?
        );
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct UploadIn {
    xml: String,
    filename: Option<String>,
}

async fn upload(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<UploadIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    if req.xml.len() > XML_MAX {
        return Err(AppError::field("xml", "too_large"));
    }
    let filename = req.filename.as_deref().map(crate::files::base_name).filter(|f| !f.is_empty());
    let stored = store(&st, &ctx, req.xml, filename).await?;
    let (all, exp) = with_duplicates(&st, &ctx).await?;
    Ok((StatusCode::CREATED, Json(stored.detail(stored.duplicate(&all, &exp)))).into_response())
}

async fn download(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let s = load_all(&st, &ctx).await?.into_iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let name = s
        .doc
        .parsed
        .as_ref()
        // The supplier's number, as a header-safe name: printable ASCII only.
        .map_or_else(
            || format!("{id}.xml"),
            |p| {
                let safe = |c: char| c.is_ascii_graphic() && !matches!(c, '"' | '/' | '\\');
                format!("{}.xml", p.number.chars().map(|c| if safe(c) { c } else { '_' }).collect::<String>())
            },
        );
    Ok((
        [
            (header::CONTENT_TYPE, "application/xml".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::CACHE_CONTROL, "private, no-store".into()),
        ],
        s.doc.xml,
    )
        .into_response())
}

async fn post_convert(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(opts): Input<ConvertIn>,
) -> AppResult<Json<Value>> {
    let po = match opts.purchase_order_id {
        Some(po) => {
            let po = crate::purchasing::load(&st, &ctx, po).await?;
            if !crate::purchasing::allowed(&po.status, "bill") {
                return Err(AppError::field("purchase_order_id", "invalid")); // checked before the expense exists
            }
            Some(po)
        }
        None => None,
    };
    let (item, expense) = convert(&st, &ctx, id, opts, po).await?;
    Ok(Json(json!({ "inbound": item.detail(None), "expense": expenses::to_json_for(&st, &ctx, &expense).await? })))
}

async fn dismiss(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    open_pending(&st, &ctx).await?;
    let done = sqlx::query(
        "UPDATE inbound_invoices SET status = 'dismissed', updated_at = now() WHERE id = $1 AND company_id = $2 AND status IN ('ready', 'invalid')",
    )
    .bind(id)
    .bind(ctx.id)
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "inbound.dismissed", json!({ "inbound_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

// --- The sealed inbox --------------------------------------------------------------------------

async fn inbox_status(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let created: Option<time::OffsetDateTime> =
        sqlx::query_scalar("SELECT created_at FROM inboxes WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    Ok(Json(json!({ "enabled": created.is_some(), "created_at": created.map(rfc3339) })))
}

/// Creates the inbox, or replaces its URL. The key pair is kept, so pending deliveries stay readable.
/// The URL is shown once; only its hash is stored.
async fn inbox_create(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let token = crypto::b64u(&crypto::random_bytes::<32>());
    let hash = crypto::sha256(token.as_bytes()).to_vec();
    let (secret, public) = crypto::keypair();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO inboxes (company_id, public_key, secret_enc, token_hash) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id) DO UPDATE SET token_hash = EXCLUDED.token_hash, created_at = now()",
    )
    .bind(ctx.id)
    .bind(public.to_vec())
    .bind(crypto::encrypt(&ctx.dek, &inbox_aad(ctx.id), secret.as_ref()))
    .bind(hash)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "inbound.inbox_url_created", json!({})).await;
    Ok(Json(json!({ "url": format!("{}/api/inbound/{token}", st.cfg.public_url.trim_end_matches('/')) })))
}

async fn inbox_delete(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    open_pending(&st, &ctx).await?; // nothing sealed may be left without its key
    let mut tx = st.db.begin().await?;
    // Deliveries hold the inbox `FOR KEY SHARE` while they store: once locked here, any that got the key
    // has stored its document, and later ones find no inbox.
    sqlx::query("SELECT 1 FROM inboxes WHERE company_id = $1 FOR UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    let sealed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM inbound_invoices WHERE company_id = $1 AND sealed IS NOT NULL)",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    if sealed {
        return Err(AppError::conflict("conflict", "A document arrived meanwhile, try again"));
    }
    sqlx::query("DELETE FROM inboxes WHERE company_id = $1").bind(ctx.id).execute(&mut *tx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "inbound.inbox_disabled", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Public delivery endpoint: no session, so the document is sealed to the inbox key immediately.
async fn receive(State(st): State<AppState>, Path(token): Path<String>, req: Request) -> AppResult<Response> {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let ip = auth::client_ip(req.headers(), peer, &st.cfg);
    st.guard.hit(&format!("inbox-ip:{ip}"), 120, 3600).await?;
    let row = sqlx::query("SELECT company_id, public_key FROM inboxes WHERE token_hash = $1")
        .bind(crypto::sha256(token.as_bytes()).to_vec())
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let company: Uuid = row.get("company_id");
    st.guard.hit(&format!("inbox:{company}"), 1000, 86_400).await?;
    let bytes = axum::body::to_bytes(req.into_body(), XML_MAX)
        .await
        .map_err(|_| AppError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "The document is larger than 2 MB"))?;
    let xml = std::str::from_utf8(&bytes).map_err(|_| AppError::bad_request("The document is not UTF-8 text"))?;
    // Refuse anything that is not a UBL invoice before storing it; the content stays sealed.
    parse_ubl(xml).map_err(|e| AppError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_document", e))?;
    let public: [u8; 32] =
        row.get::<Vec<u8>, _>("public_key").try_into().map_err(|_| AppError::internal("bad inbox key"))?;
    let id = Uuid::now_v7();
    let mut tx = st.db.begin().await?;
    // The inbox (with this key) must still exist when the document is stored: see `inbox_delete`.
    sqlx::query("SELECT 1 FROM inboxes WHERE company_id = $1 AND public_key = $2 FOR KEY SHARE")
        .bind(company)
        .bind(public.as_slice())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    sqlx::query("INSERT INTO inbound_invoices (id, company_id, source, status, sealed) VALUES ($1, $2, 'inbox', 'received', $3)")
        .bind(id)
        .bind(company)
        .bind(crypto::seal(&public, &sealed_aad(company, id), &bytes)?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id, "status": "received" }))).into_response())
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_inbound_invoices",
        description: "Supplier e-invoices received or uploaded (PINT AE / UBL): number, supplier, total, status, arithmetic checks, duplicates.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || json!({ "type": "object", "properties": { "status": { "type": "string", "enum": ["ready", "invalid", "converted", "dismissed"] } }, "required": [] }),
    },
    Tool {
        name: "import_inbound_invoice",
        description: "Turn a received supplier e-invoice into an expense with the XML attached. VAT treatment and category are suggested unless given.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "invoice": { "type": "string", "description": "Inbound id or the supplier's invoice number" },
                    "category": { "type": "string", "enum": expenses::CATEGORIES },
                    "treatment": { "type": "string", "enum": expenses::TREATMENTS }
                },
                "required": ["invoice"]
            })
        },
    },
];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "inbound_invoices.data",
        aad: "inbound_invoices",
        select: "SELECT id, data FROM inbound_invoices WHERE company_id = $1 AND data IS NOT NULL",
        update: "UPDATE inbound_invoices SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "inboxes.secret_enc",
        aad: "inboxes",
        select: "SELECT company_id AS id, secret_enc AS data FROM inboxes WHERE company_id = $1",
        update: "UPDATE inboxes SET secret_enc = $2 WHERE company_id = $1",
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    let tool = TOOLS.iter().find(|t| t.name == name)?;
    if let Err(e) = ctx.require(tool.min_role) {
        return Some(Err(e));
    }
    Some(run_tool(st, ctx, name, input).await)
}

async fn run_tool(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> AppResult<ToolOutput> {
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    match name {
        "list_inbound_invoices" => {
            let (all, exp) = with_duplicates(st, ctx).await?;
            let want = s("status");
            let list: Vec<Value> = all
                .iter()
                .filter(|x| want.as_deref().is_none_or(|w| x.status == w))
                .take(50)
                .map(|x| x.summary(x.duplicate(&all, &exp)))
                .collect();
            Ok((json!({ "inbound_invoices": list }), None))
        }
        "import_inbound_invoice" => {
            let key = s("invoice").unwrap_or_default();
            let all = load_all(st, ctx).await?;
            let id = all
                .iter()
                .find(|x| {
                    x.id.to_string() == key
                        || x.doc.parsed.as_ref().is_some_and(|p| p.number.eq_ignore_ascii_case(&key))
                })
                .map(|x| x.id)
                .ok_or_else(AppError::not_found)?;
            let opts = ConvertIn { category: s("category"), treatment: s("treatment"), ..Default::default() };
            let (item, expense) = convert(st, ctx, id, opts, None).await?;
            let summary = format!(
                "Expense from {} invoice {}: {} {}",
                expense.data.supplier_name,
                expense.data.document_number.clone().unwrap_or_default(),
                expense.data.currency,
                expense.data.totals().total_aed
            );
            let card = ChatAction {
                tool: name.into(),
                ok: true,
                summary,
                link: Some(format!("/c/{}/expenses?open={}", ctx.id, expense.id)),
            };
            Ok((json!({ "inbound": item.summary(None), "expense_id": expense.id }), Some(card)))
        }
        _ => Ok((json!({ "error": "unknown tool" }), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:CustomizationID>urn:peppol:pint:billing-1@ae-1</cbc:CustomizationID>
  <cbc:ID>SUP-001</cbc:ID>
  <cbc:IssueDate>2026-11-20</cbc:IssueDate>
  <cbc:DueDate>2026-12-20</cbc:DueDate>
  <cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode>
  <cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode>
  <cac:AccountingSupplierParty><cac:Party>
    <cbc:EndpointID schemeID="0235">1001112223</cbc:EndpointID>
    <cac:PostalAddress><cac:Country><cbc:IdentificationCode>AE</cbc:IdentificationCode></cac:Country></cac:PostalAddress>
    <cac:PartyTaxScheme><cbc:CompanyID>100111222333003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>
    <cac:PartyLegalEntity><cbc:RegistrationName>Cloud Hosting FZ LLC</cbc:RegistrationName></cac:PartyLegalEntity>
  </cac:Party></cac:AccountingSupplierParty>
  <cac:AccountingCustomerParty><cac:Party><cac:PartyLegalEntity><cbc:RegistrationName>Falcon</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingCustomerParty>
  <cac:TaxTotal><cbc:TaxAmount currencyID="AED">60.00</cbc:TaxAmount>
    <cac:TaxSubtotal><cbc:TaxableAmount currencyID="AED">1200.00</cbc:TaxableAmount><cbc:TaxAmount currencyID="AED">60.00</cbc:TaxAmount>
      <cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:TaxCategory></cac:TaxSubtotal>
  </cac:TaxTotal>
  <cac:LegalMonetaryTotal>
    <cbc:LineExtensionAmount currencyID="AED">1200.00</cbc:LineExtensionAmount>
    <cbc:TaxExclusiveAmount currencyID="AED">1200.00</cbc:TaxExclusiveAmount>
    <cbc:TaxInclusiveAmount currencyID="AED">1260.00</cbc:TaxInclusiveAmount>
    <cbc:PayableAmount currencyID="AED">1260.00</cbc:PayableAmount>
  </cac:LegalMonetaryTotal>
  <cac:InvoiceLine><cbc:ID>1</cbc:ID><cbc:InvoicedQuantity unitCode="MON">12</cbc:InvoicedQuantity>
    <cbc:LineExtensionAmount currencyID="AED">1200.00</cbc:LineExtensionAmount>
    <cac:Item><cbc:Name>Cloud hosting subscription</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item>
    <cac:Price><cbc:PriceAmount currencyID="AED">100.00</cbc:PriceAmount></cac:Price>
  </cac:InvoiceLine>
</Invoice>"#;

    #[test]
    fn parses_and_checks_a_pint_ae_invoice() {
        let p = parse_ubl(SAMPLE).unwrap();
        assert_eq!((p.number.as_str(), p.kind.as_str(), p.issue_date.as_str()), ("SUP-001", "invoice", "2026-11-20"));
        assert_eq!(p.supplier.trn.as_deref(), Some("100111222333003"));
        assert_eq!(
            (p.lines.len(), p.lines[0].quantity, p.lines[0].unit_code.as_deref()),
            (1, Decimal::from(12), Some("MON"))
        );
        assert_eq!(
            (p.tax_exclusive, p.tax, p.payable),
            (Decimal::new(120000, 2), Decimal::new(6000, 2), Decimal::new(126000, 2))
        );
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        assert_eq!((suggest_treatment(&p), suggest_category(&p)), ("standard", "software"));
        assert_eq!(p.preceding, None);
        // An invoice that names an earlier one (IBG-03) is the supplier's debit note.
        let debit = SAMPLE.replacen(
            "<cbc:DocumentCurrencyCode>",
            "<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>SUP-000</cbc:ID></cac:InvoiceDocumentReference></cac:BillingReference><cbc:DocumentCurrencyCode>",
            1,
        );
        assert_eq!(parse_ubl(&debit).unwrap().preceding.as_deref(), Some("SUP-000"));
    }

    #[test]
    fn arithmetic_errors_are_flagged() {
        let bad = SAMPLE.replace(
            "<cbc:TaxInclusiveAmount currencyID=\"AED\">1260.00",
            "<cbc:TaxInclusiveAmount currencyID=\"AED\">1290.00",
        );
        let p = parse_ubl(&bad).unwrap();
        assert!(p.checks.contains(&"tax_inclusive".to_string()), "{:?}", p.checks);
    }

    #[test]
    fn extreme_amounts_are_unreadable_not_a_panic() {
        let max = "79228162514264337593543950335";
        let bad = SAMPLE
            .replace(
                "<cbc:TaxableAmount currencyID=\"AED\">1200.00",
                &format!("<cbc:TaxableAmount currencyID=\"AED\">{max}"),
            )
            .replace(
                "<cbc:Percent>5</cbc:Percent><cac:TaxScheme>",
                &format!("<cbc:Percent>{max}</cbc:Percent><cac:TaxScheme>"),
            );
        let p = parse_ubl(&bad).unwrap(); // the rate check multiplied the two
        assert_eq!(p.taxes[0].taxable, Decimal::ZERO);
    }

    #[test]
    fn refuses_non_invoices_and_entities() {
        assert!(parse_ubl("<Order xmlns=\"urn:x\"/>").is_err());
        let xxe = "<?xml version=\"1.0\"?><!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]><Invoice xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:Invoice-2\">&e;</Invoice>";
        assert!(parse_ubl(xxe).is_err(), "DTDs are refused");
    }
}
