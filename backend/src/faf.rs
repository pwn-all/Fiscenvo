//! FTA Audit File (FAF) for VAT, in the layout of Appendix 5 of the FTA "Requirements Document for Tax
//! Accounting Software" (October 2017): one CSV with the Company Information, Purchase Listing, Supply
//! Listing and General Ledger tables, each between its start and end marker rows, the end rows carrying
//! the totals. Purchases and supplies are the documents the VAT return of the same dates uses, so the
//! two reconcile. Sources and open points: docs/FAF.md.
use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Query, State};
use axum::{Json, Router, routing::get};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use time::Date;
use uuid::Uuid;

use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::filings::{self, VatSnapshot};
use crate::ledger::{self, Books};
use crate::validate as v;
use crate::{excise, invoices, items};

pub const FAF_VERSION: &str = "FAFv1.0.0";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/faf/check", get(check))
        .route("/api/companies/{cid}/faf", get(export))
        .route("/api/companies/{cid}/faf/master-files", get(master_files))
        .route("/api/companies/{cid}/faf/excise/check", get(excise_check))
        .route("/api/companies/{cid}/faf/excise", get(excise_export))
}

#[derive(Deserialize)]
struct RangeIn {
    from: String,
    to: String,
}

/// A String[n] field: no commas (the separator) or line breaks, at most `max` characters, never a spreadsheet
/// formula (`filings::formula_safe`).
fn text(s: &str, max: usize) -> String {
    let s = s.chars().map(|c| if c == ',' || c.is_control() { ' ' } else { c }).collect::<String>();
    crate::filings::formula_safe(s.trim().to_string()).chars().take(max).collect::<String>().trim().to_string()
}

/// Dates are DD-MM-YYYY.
fn date(d: Date) -> String {
    format!("{:02}-{:02}-{:04}", d.day(), u8::from(d.month()), d.year())
}

fn money(d: Decimal) -> String {
    let d = round2(d);
    // A negated zero (a credit note line without VAT) would print "-0.00".
    format!("{:.2}", if d.is_zero() { Decimal::ZERO } else { d })
}

/// Every VAT tax code the FAF writes (RD Appendix 3, `OS` ours: docs/FAF.md), as docs/fta/checklist.md 2.6 lists them
/// (`tests/fta_pack.rs` keeps the two equal).
pub const TAX_CODES: [&str; 7] = ["SR", "ZR", "EX", "RC", "OS", "OA", "IA"];
/// Every Excise tax code the Excise FAF writes (`excise_code`).
pub const EXCISE_CODES: [&str; 4] = ["T", "D", "S", "P"];

/// FTA tax codes (Appendix 3). "OS" (out of scope) is not in the FTA list: see docs/FAF.md.
fn supply_code(category: &str) -> &'static str {
    match category {
        // A margin-scheme sale is standard rated, taxed on its margin (Executive Regulation Art. 29).
        "S" | "N" => "SR",
        "Z" => "ZR",
        "E" => "EX",
        "AE" => "RC",
        _ => "OS",
    }
}

/// Imported goods by how their VAT is met: reverse charge `RC`; paid at customs `SR`, an input tax paid like a
/// standard-rated purchase (RD Appendix 8, box 9: "other purchases for which VAT has been paid"); under a customs
/// suspension or in a designated zone `OS`, not imported for VAT yet (Executive Regulation Art. 47(1)).
fn purchase_code(d: &crate::expenses::ExpenseData) -> &'static str {
    match (d.treatment.as_str(), d.customs.as_str()) {
        // Goods bought for the margin scheme are reported in box 9, standard-rated expenses (VATGPM1 6.3).
        ("standard" | "margin_goods", _) | ("import_goods", "paid_at_customs") => "SR",
        ("zero", _) => "ZR",
        ("exempt", _) => "EX",
        ("reverse_charge", _) | ("import_goods", "reverse_charge") => "RC",
        _ => "OS",
    }
}

/// SourceType of a GL line (Appendix 1 "Source type", String[20]). A supplier credit note (`supplier_credit`)
/// is AP, flipped: its payment is money coming back.
fn source_type(source: &str, supplier_credit: bool) -> &'static str {
    match (source, supplier_credit) {
        ("invoice" | "bad_debt_recovered", _) => "AR",
        // A receivable written off as a bad debt (RD Appendix 1 "AR cancel").
        ("bad_debt", _) => "AR Cancel",
        ("credit_note", _) => "AR Credit Note",
        ("payment", _) | ("expense_payment", true) => "Cash Receipt",
        ("refund", _) | ("expense_payment", false) => "Cash Disbursement",
        ("expense", true) => "AP Credit Note",
        ("expense", false) => "AP",
        ("stock" | "delivery", _) => "Inventory",
        ("excise", _) => "Excise",
        ("bank", _) => "Cash Book",
        ("payroll", _) => "Payroll",
        ("depreciation" | "disposal" | "fixed_asset", _) => "Fixed Assets",
        _ => "General Journal", // journals, revenue and cost recognised over a period
    }
}

/// Makes `parts` (each already rounded) add up to `target`, the total the VAT return reports: the
/// rounding difference moves one cent at a time onto the largest lines, and a cent never turns a line's
/// sign (a sale never shows negative VAT). Only when no line can take a cent does the last one.
fn allocate(target: Decimal, parts: &[Decimal]) -> Vec<Decimal> {
    let mut out: Vec<Decimal> = parts.to_vec();
    let mut order: Vec<usize> = (0..out.len()).collect();
    order.sort_by(|&a, &b| out[b].abs().cmp(&out[a].abs()).then(b.cmp(&a))); // ties: the later line, as before
    let mut diff = target - out.iter().sum::<Decimal>();
    while diff.abs() >= Decimal::new(1, 2) {
        let step = if diff.is_sign_positive() { Decimal::new(1, 2) } else { Decimal::new(-1, 2) };
        let mut moved = false;
        for &k in &order {
            let next = out[k] + step;
            if diff.abs() >= step.abs()
                && !out[k].is_zero()
                && (next.is_zero() || next.is_sign_negative() == out[k].is_sign_negative())
            {
                out[k] = next;
                diff -= step;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    if let Some(last) = out.last_mut() {
        *last += diff; // whatever no line could take, or a sub-cent rest
    }
    out
}

/// Appendix 5 data types: String[n], Date (DD-MM-YYYY), Decimal[14,2] and Long.
#[derive(Clone, Copy)]
enum Ty {
    S(usize),
    D,
    N,
    L,
}
use Ty::{D, L, N, S};

type Fields = &'static [(&'static str, Ty)];
type Table = (&'static str, &'static str, Fields, Fields, &'static [usize]);

/// Each table: its start and end markers, the body fields, the fields after the end marker, and which
/// body columns the footer's first totals add up.
const TABLES: [Table; 4] = [
    (
        "CompInfoStart",
        "CompInfoEnd",
        &[
            ("TaxablePersonNameEn", S(100)),
            ("TaxablePersonNameAr", S(100)),
            ("TRN", S(15)),
            ("TaxAgencyName", S(100)),
            ("TAN", S(20)),
            ("TaxAgentName", S(100)),
            ("TAAN", S(20)),
            ("PeriodStart", D),
            ("PeriodEnd", D),
            ("FAFCreationDate", D),
            ("ProductVersion", S(100)),
            ("FAFVersion", S(20)),
        ],
        &[],
        &[],
    ),
    (
        "PurcDataStart",
        "PurcDataEnd",
        &[
            ("SupplierName", S(100)),
            ("SupplierTRN", S(15)),
            ("InvoiceDate", D),
            ("InvoiceNo", S(50)),
            ("PermitNo", S(20)),
            ("LineNo", L),
            ("ProductDescription", S(250)),
            ("PurchaseValueAED", N),
            ("VATValueAED", N),
            ("TaxCode", S(2)),
            ("FCYCode", S(3)),
            ("PurchaseFCY", N),
            ("VATFCY", N),
        ],
        &[("PurchaseTotalAED", N), ("VATTotalAED", N), ("TransactionCountTotal", L)],
        &[7, 8],
    ),
    (
        "SuppDataStart",
        "SuppDataEnd",
        &[
            ("CustomerName", S(100)),
            ("CustomerTRN", S(15)),
            ("InvoiceDate", D),
            ("InvoiceNo", S(50)),
            ("LineNo", L),
            ("ProductDescription", S(250)),
            ("SupplyValueAED", N),
            ("VATValueAED", N),
            ("TaxCode", S(20)),
            ("Country", S(50)),
            ("FCYCode", S(3)),
            ("SupplyFCY", N),
            ("VATFCY", N),
        ],
        &[("SupplyTotalAED", N), ("VATTotalAED", N), ("TransactionCountTotal", L)],
        &[6, 7],
    ),
    (
        "GLDataStart",
        "GLDataEnd",
        &[
            ("TransactionDate", D),
            ("AccountID", S(20)),
            ("AccountName", S(100)),
            ("TransactionDescription", S(250)),
            ("Name", S(100)),
            ("TransactionID", S(50)),
            ("SourceDocumentID", S(50)),
            ("SourceType", S(20)),
            ("Debit", N),
            ("Credit", N),
            ("Balance", N),
        ],
        &[("TotalDebit", N), ("TotalCredit", N), ("TransactionCountTotal", L), ("GLTCurrency", S(3))],
        &[8, 9],
    ),
];

/// The Excise file (RD Appendix 6): the same company information and general ledger, the excise purchase and supply
/// listings, and the stock file (no totals in its footer).
const EXCISE_TABLES: [Table; 5] = [
    TABLES[0],
    (
        "PurcDataStart",
        "PurcDataEnd",
        &[
            ("SupplierName", S(100)),
            ("SupplierTIN/TRN", S(15)),
            ("InvoiceDate", D),
            ("InvoiceNo", S(50)),
            ("PermitNo", S(20)),
            ("LineNo", L),
            ("ProductDescription", S(250)),
            ("PurchaseValueAED", N),
            ("ExciseTaxValueAED", N),
            ("TaxCode", S(20)),
            ("FCYCode", S(3)),
            ("PurchaseFCY", N),
            ("ExciseTaxFCY", N),
        ],
        &[("PurchaseTotalAED", N), ("ExciseTaxTotalAED", N), ("TransactionCountTotal", L)],
        &[7, 8],
    ),
    (
        "SuppDataStart",
        "SuppDataEnd",
        &[
            ("CustomerName", S(100)),
            ("CustomerTIN/TRN", S(15)),
            ("InvoiceDate", D),
            ("InvoiceNo", S(50)),
            ("LineNo", L),
            ("ProductDescription", S(250)),
            ("SupplyValueAED", N),
            ("ExciseTaxValueAED", N),
            ("TaxCode", S(2)),
            ("Country", S(50)),
            ("FCYCode", S(3)),
            ("SupplyFCY", N),
            ("ExciseTaxFCY", N),
        ],
        &[("SupplyTotalAED", N), ("ExciseTaxTotalAED", N), ("TransactionCountTotal", L)],
        &[6, 7],
    ),
    TABLES[3],
    (
        "SFStart",
        "SFEnd",
        &[
            ("WarehouseID", S(20)),
            ("ProductCode", S(20)),
            ("ExciseRate", N),
            ("TransactionType", S(250)),
            ("MovementDetails", S(250)),
            ("TransferID", S(50)),
            ("TransactionDate", D),
            ("TaxPaymentDate", D),
            ("StockDutyStatus", S(100)),
            ("StockAdjustment", S(250)),
            ("GoodsLocation", S(50)),
        ],
        &[],
        &[],
    ),
];

/// The companion file (B047): the master files of RD Appendix 1 section 2 that the Appendix 5 layout has no table for
/// (suppliers, customers and products of the period's listings, with their internal ids and locations) and the
/// cross-reference of every listing row of the FAF to its document, party, product and general ledger transactions.
/// Same conventions: start and end markers, no header row, CRLF, String[n]; the end rows count the rows.
const COMPANION_TABLES: [Table; 5] = [
    TABLES[0],
    (
        "SuppMasterStart",
        "SuppMasterEnd",
        &[
            ("SupplierID", S(50)),
            ("SupplierName", S(100)),
            ("SupplierTRN", S(15)),
            ("Country", S(50)),
            ("Emirate", S(3)),
            ("Address", S(250)),
            ("OfficesTransacting", S(250)),
            ("ReverseCharge", S(1)),
        ],
        &[("TransactionCountTotal", L)],
        &[],
    ),
    (
        "CustMasterStart",
        "CustMasterEnd",
        &[
            ("CustomerID", S(50)),
            ("CustomerName", S(100)),
            ("CustomerTRN", S(15)),
            ("Country", S(50)),
            ("Emirate", S(3)),
            ("Address", S(250)),
            ("ZeroRatedOrOutOfScope", S(5)),
        ],
        &[("TransactionCountTotal", L)],
        &[],
    ),
    (
        "ProdMasterStart",
        "ProdMasterEnd",
        &[("ProductID", S(50)), ("ProductCode", S(50)), ("ProductDescription", S(250)), ("TaxCode", S(2))],
        &[("TransactionCountTotal", L)],
        &[],
    ),
    (
        "XRefStart",
        "XRefEnd",
        &[
            ("Listing", S(4)),
            ("InvoiceNo", S(50)),
            ("LineNo", L),
            ("SourceDocumentID", S(50)),
            ("PartyID", S(50)),
            ("ProductID", S(50)),
            ("GLTransactionIDs", S(250)),
        ],
        &[("TransactionCountTotal", L)],
        &[],
    ),
];

/// The problem with one value, if any.
fn bad(ty: Ty, v: &str) -> Option<&'static str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match ty {
        S(n) => (v.chars().count() > n).then_some("too_long"),
        D => Date::parse(v, time::macros::format_description!("[day]-[month]-[year]")).is_err().then_some("invalid"),
        // [14,2]: at most 12 digits before the point and exactly 2 after it.
        N => match v.strip_prefix('-').unwrap_or(v).split_once('.') {
            Some((i, f)) if digits(i) && f.len() == 2 && digits(f) => (i.len() > 12).then_some("too_long"),
            _ => Some("invalid"),
        },
        L => (!digits(v)).then_some("invalid"),
    }
}

/// Reads a generated file back against Appendix 5: markers in order, field counts, data types and the
/// footer totals. This is the output control that tells the user the FAF was not generated correctly
/// (FTA Certification Guidelines, Appendix 2 "Output Controls"). Each problem names the file line.
pub fn verify(csv: &str) -> Vec<Value> {
    verify_tables(csv, &TABLES)
}

/// `verify` for the companion file (`COMPANION_TABLES`).
pub fn verify_companion(csv: &str) -> Vec<Value> {
    verify_tables(csv, &COMPANION_TABLES)
}

/// `verify` for the Excise file (Appendix 6), its stock file included.
pub fn verify_excise(csv: &str) -> Vec<Value> {
    verify_tables(csv, &EXCISE_TABLES)
}

fn verify_tables(csv: &str, tables: &[Table]) -> Vec<Value> {
    let lines: Vec<&str> = csv.strip_suffix("\r\n").unwrap_or(csv).split("\r\n").collect();
    let mut errors = Vec::new();
    let mut err = |line: usize, field: &str, error: &str| {
        errors.push(json!({ "line": line + 1, "field": field, "error": error }));
    };
    let mut at = 0;
    for &(start, end, body, footer, sums) in tables {
        if lines.get(at) != Some(&start) {
            err(at, start, "missing");
            return errors; // the rest cannot be located
        }
        at += 1;
        let first = at;
        let mut totals = vec![Decimal::ZERO; sums.len()];
        while at < lines.len() {
            let cells: Vec<&str> = lines[at].split(',').collect();
            // A counterparty literally named e.g. "PurcDataEnd" writes a full body row; only a non-body row starting
            // with `end` terminates the table (so malformed footers still report `end: field_count`).
            if cells.first().copied() == Some(end) && cells.len() != body.len() {
                break;
            }
            if cells.len() != body.len() {
                err(at, start, "field_count");
            } else {
                for ((name, ty), v) in body.iter().zip(&cells) {
                    if let Some(e) = bad(*ty, v) {
                        err(at, name, e);
                    }
                }
                for (t, &c) in totals.iter_mut().zip(sums) {
                    *t += cells[c].parse::<Decimal>().unwrap_or_default();
                }
            }
            at += 1;
        }
        let Some(row) = lines.get(at) else {
            err(at, end, "missing");
            return errors;
        };
        let cells: Vec<&str> = row.split(',').skip(1).collect();
        if cells.len() != footer.len() {
            err(at, end, "field_count");
        } else {
            for ((name, ty), v) in footer.iter().zip(&cells) {
                if let Some(e) = bad(*ty, v) {
                    err(at, name, e);
                }
            }
            for (k, t) in totals.iter().enumerate() {
                if cells[k].parse::<Decimal>().ok() != Some(*t) {
                    err(at, footer[k].0, "total_mismatch");
                }
            }
            if let Some(i) = footer.iter().position(|f| f.0 == "TransactionCountTotal") {
                if cells[i].parse::<usize>().ok() != Some(at - first) {
                    err(at, footer[i].0, "total_mismatch");
                }
            }
        }
        at += 1;
    }
    if at != lines.len() {
        err(at, tables.last().map_or("", |t| t.1), "field_count"); // rows after the last table
    }
    errors
}

struct Built {
    csv: String,
    summary: Value,
    /// What the companion file reads (`master_files`): the documents, every listing row in file order, and the
    /// postings whose enumeration numbers the general ledger's transactions.
    snap: Option<VatSnapshot>,
    rows: Vec<Listed>,
    postings: Vec<ledger::Posting>,
    /// A VAT group's file: every member whose documents it lists (`vat_group::participants`), else none.
    members: Vec<CompanyCtx>,
}

/// A row of the purchase or supply listing: its listing (`PURC`, `SUPP`), invoice number and line as written, and its
/// source (a purchase, an invoice with its line, a bank line; none for a correction of an earlier return).
struct Listed {
    listing: &'static str,
    number: String,
    line: usize,
    source: Option<Uuid>,
    invoice_line: Option<usize>,
}

fn row(cells: Vec<String>) -> String {
    cells.join(",") + "\r\n"
}

/// The period of a request: both dates valid, `to` not before `from`, at most five years.
fn range(q: &RangeIn) -> AppResult<(Date, Date)> {
    let from = v::parse_date(&q.from).ok_or_else(|| AppError::field("from", "invalid_date"))?;
    let to = v::parse_date(&q.to).ok_or_else(|| AppError::field("to", "invalid_date"))?;
    if to < from || (to - from).whole_days() > 5 * 366 {
        return Err(AppError::field("to", "out_of_range"));
    }
    Ok((from, to))
}

async fn build(st: &AppState, ctx: &CompanyCtx, q: &RangeIn) -> AppResult<Built> {
    ctx.require(Role::Accountant)?;
    let (from, to) = range(q)?;
    let group = crate::vat_group::participants_whole(st, ctx, from, to).await?;
    let mut summaries = Vec::new();
    if let Some((_, members)) = &group {
        for (i, c) in members.iter().enumerate() {
            let part = Box::pin(build_for(st, c, from, to, None)).await?;
            summaries.push(json!({ "company": c.id, "prefix": format!("M{}-", i + 1), "summary": part.summary }));
        }
    }
    let mut result = build_for(st, ctx, from, to, group.as_ref()).await?;
    if let Some((g, members)) = group {
        result.summary["group_trn"] = json!(g.trn);
        if summaries.iter().any(|m| m["summary"]["ok"] != true) {
            result.summary["ok"] = json!(false)
        }
        result.summary["members"] = json!(summaries);
        result.members = members;
    }
    Ok(result)
}
async fn build_for(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
    group: Option<&(crate::vat_group::Group, Vec<CompanyCtx>)>,
) -> AppResult<Built> {
    let profile = ctx.profile(&st.db).await?;
    let snap = filings::snapshot(st, ctx, from, to, group).await?;
    let trn = group.map(|(g, _)| g.trn.as_str()).or(profile.trn.as_deref());
    let mut out = company_table(&profile, trn, from, to);

    // 2. Purchase listing: one line per purchase document line (RD Appendix 5 `LineNo`), by invoice date: the
    // supplier's date, whichever return claims it (`received_on`). An advance to a supplier is no purchase.
    // List an RC line once, in the period of the import. Reconcile its input VAT on the recovery date.
    let due: HashSet<_> = snap.liabilities.iter().map(|e| e.id).collect();
    let claimed: HashSet<_> = snap.expenses.iter().map(|e| e.id).collect();
    let mut expenses: Vec<_> = snap
        .expenses
        .iter()
        .filter(|e| e.data.category != "supplier_advance")
        .chain(snap.liabilities.iter().filter(|e| !claimed.contains(&e.id)))
        .collect();
    expenses.sort_by(|a, b| (&a.data.date, &a.data.document_number).cmp(&(&b.data.date, &b.data.document_number)));
    let (mut p_net, mut p_vat, mut p_recoverable) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    // The reverse charge listed (RC rows and corrections of boxes 3 and 6), against boxes 3 and 6.
    let mut rc_vat = Decimal::ZERO;
    let mut p_count = 0;
    let mut listed = Vec::new();
    out += "PurcDataStart\r\n";
    for e in &expenses {
        for (n, d) in e.data.parts().iter().enumerate() {
            if claimed.contains(&e.id) {
                p_recoverable += d.totals().recoverable_vat_aed;
            }
            let listing = if d.self_assessed() { &due } else { &claimed };
            if !listing.contains(&e.id) {
                continue;
            }
            listed.push(Listed {
                listing: "PURC",
                number: text(d.document_number.as_deref().unwrap_or(""), 50),
                line: n + 1,
                source: Some(e.id),
                invoice_line: None,
            });
            let t = d.totals();
            let foreign = d.currency != "AED";
            let sign = if d.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
            (p_net, p_vat) = (p_net + t.net_aed, p_vat + t.vat_aed);
            p_count += 1;
            if purchase_code(d) == "RC" {
                rc_vat += t.vat_aed;
            }
            out += &row(vec![
                text(&d.supplier_name, 100),
                text(d.supplier_trn.as_deref().unwrap_or(""), 15),
                v::parse_date(&d.date).map(date).unwrap_or_else(|| "31-12-9999".into()),
                text(d.document_number.as_deref().unwrap_or(""), 50),
                text(d.permit_no.as_deref().unwrap_or(""), 20),
                (n + 1).to_string(),
                text(&d.description, 250),
                money(t.net_aed),
                money(t.vat_aed),
                purchase_code(d).into(),
                if foreign { text(&d.currency, 3) } else { "XXX".into() },
                money(if foreign { sign * d.net_amount } else { Decimal::ZERO }),
                money(if foreign { sign * d.vat_amount } else { Decimal::ZERO }),
            ]);
        }
    }
    // Corrections of earlier returns reported in these returns: input tax (`IA`, boxes 9 and 10) and the output tax of
    // the reverse charge (`OA`, boxes 3 and 6), dated on the last day of the return reporting them.
    for (i, (reported, c)) in
        snap.corrections.iter().enumerate().filter(|(_, (_, c))| ["3", "6", "9", "10"].contains(&c.box_id.as_str()))
    {
        (p_net, p_vat, p_count) = (p_net + c.amount, p_vat + c.vat, p_count + 1);
        if ["9", "10"].contains(&c.box_id.as_str()) {
            p_recoverable += c.vat;
        } else {
            rc_vat += c.vat;
        }
        let number = text(&format!("Correction {}", c.period), 50);
        listed.push(Listed { listing: "PURC", number, line: i + 1, source: None, invoice_line: None });
        out += &correction_row(*reported, c, i, true);
    }
    out += &row(vec!["PurcDataEnd".into(), money(p_net), money(p_vat), p_count.to_string()]);

    // 3. Supply listing: every invoice and credit note line, by invoice (tax) date. Each line's AED
    // value is its share of its tax category's total, rounded as the VAT return rounds it.
    let mut invoices: Vec<_> = snap.invoices.iter().collect();
    invoices.sort_by_key(|s| (filings::tax_date(s), s.number.clone()));
    let (mut s_net, mut s_vat, mut s_count) = (Decimal::ZERO, Decimal::ZERO, 0usize);
    let (mut reported_net, mut reported_vat) = (Decimal::ZERO, Decimal::ZERO);
    out += "SuppDataStart\r\n";
    for s in &invoices {
        let doc = &s.doc;
        let t = doc.totals();
        let fx = doc.fx();
        let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let foreign = doc.input.currency != "AED";
        let customer = doc.customer.as_ref().map(|c| &c.data);
        // Rows: the lines, then the document-level allowances and charges (each its own row, after the lines, an
        // allowance negative), all of one category sharing out its total as the return rounds it.
        let n = doc.input.lines.len();
        let mut by_category: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, l) in doc.input.lines.iter().enumerate() {
            by_category.entry(l.tax_category.as_str()).or_default().push(i);
        }
        for (k, a) in doc.input.adjustments.iter().enumerate() {
            by_category.entry(a.tax_category.as_str()).or_default().push(n + k);
        }
        let adjustment = |k: usize| -> (Decimal, Decimal) {
            let (a, at) = (&doc.input.adjustments[k], &t.adjustments[k]);
            let signed = if a.charge { at.amount } else { -at.amount };
            let vat = round2(signed * crate::calc::charged_rate(&a.tax_category) / Decimal::ONE_HUNDRED);
            (signed, vat)
        };
        let estimate = |i: usize| match i.checked_sub(n) {
            None => (t.lines[i].net_aed, t.lines[i].tax_aed),
            Some(k) => (round2(adjustment(k).0 * fx), round2(adjustment(k).1 * fx)),
        };
        let original = |i: usize| match i.checked_sub(n) {
            None => (t.lines[i].net, t.lines[i].tax),
            Some(k) => adjustment(k),
        };
        let mut cells = BTreeMap::new();
        for (category, idx) in &by_category {
            let (taxable, tax) = t
                .breakdown
                .iter()
                .filter(|b| b.category == *category)
                .fold((Decimal::ZERO, Decimal::ZERO), |(a, b), x| (a + x.taxable, b + x.tax));
            let nets = allocate(round2(taxable * fx), &idx.iter().map(|&i| estimate(i).0).collect::<Vec<_>>());
            let vats = allocate(round2(tax * fx), &idx.iter().map(|&i| estimate(i).1).collect::<Vec<_>>());
            let fcy_nets = allocate(taxable, &idx.iter().map(|&i| original(i).0).collect::<Vec<_>>());
            let fcy_vats = allocate(tax, &idx.iter().map(|&i| original(i).1).collect::<Vec<_>>());
            for (k, &i) in idx.iter().enumerate() {
                cells.insert(i, (sign * nets[k], sign * vats[k], sign * fcy_nets[k], sign * fcy_vats[k]));
            }
        }
        let mut extra: Vec<(Listed, String)> = Vec::new();
        for (k, a) in doc.input.adjustments.iter().enumerate() {
            let (net, vat, fcy_net, fcy_vat) = cells.get(&(n + k)).copied().unwrap_or_default();
            (s_net, s_vat, s_count) = (s_net + net, s_vat + vat, s_count + 1);
            if ["S", "Z", "E"].contains(&a.tax_category.as_str()) {
                reported_net += net;
            }
            if a.tax_category == "S" {
                reported_vat += vat;
            }
            let number = text(s.number.as_deref().unwrap_or(""), 50);
            let listing = Listed { listing: "SUPP", number, line: n + k + 1, source: Some(s.id), invoice_line: None };
            let what = a.reason.clone().unwrap_or_else(|| (if a.charge { "Charge" } else { "Discount" }).into());
            extra.push((
                listing,
                row(vec![
                    text(customer.map_or("", |c| c.legal_name.as_deref().unwrap_or(&c.name)), 100),
                    text(customer.and_then(|c| c.trn.as_deref()).unwrap_or(""), 15),
                    filings::tax_date(s).map(date).unwrap_or_else(|| "31-12-9999".into()),
                    text(s.number.as_deref().unwrap_or(""), 50),
                    (n + k + 1).to_string(),
                    text(&what, 250),
                    money(net),
                    money(vat),
                    supply_code(&a.tax_category).into(),
                    String::new(),
                    if foreign { text(&doc.input.currency, 3) } else { "XXX".into() },
                    money(if foreign { fcy_net } else { Decimal::ZERO }),
                    money(if foreign { fcy_vat } else { Decimal::ZERO }),
                ]),
            ));
        }
        for (i, l) in doc.input.lines.iter().enumerate() {
            let (mut net, mut vat, mut fcy_net, mut fcy_vat) = cells.get(&i).copied().unwrap_or_default();
            // The VAT on a margin-scheme line is on its margin, as in box 1 (selling price less that VAT).
            if l.tax_category == crate::calc::MARGIN {
                (net, vat) = (net - sign * t.lines[i].margin_vat_aed, sign * t.lines[i].margin_vat_aed);
                (fcy_net, fcy_vat) = (fcy_net - sign * t.lines[i].margin_vat, sign * t.lines[i].margin_vat);
            }
            (s_net, s_vat, s_count) = (s_net + net, s_vat + vat, s_count + 1);
            if ["S", "Z", "E", "N"].contains(&l.tax_category.as_str()) {
                reported_net += net;
            }
            if ["S", "N"].contains(&l.tax_category.as_str()) {
                reported_vat += vat;
            }
            let export = l.tax_category == "Z" && customer.is_some_and(|c| c.address.country != "AE");
            let number = text(s.number.as_deref().unwrap_or(""), 50);
            listed.push(Listed { listing: "SUPP", number, line: i + 1, source: Some(s.id), invoice_line: Some(i) });
            out += &row(vec![
                text(customer.map_or("", |c| c.legal_name.as_deref().unwrap_or(&c.name)), 100),
                text(customer.and_then(|c| c.trn.as_deref()).unwrap_or(""), 15),
                filings::tax_date(s).map(date).unwrap_or_else(|| "31-12-9999".into()),
                text(s.number.as_deref().unwrap_or(""), 50),
                (i + 1).to_string(),
                text(l.name.as_deref().unwrap_or(&l.description), 250),
                money(net),
                money(vat),
                supply_code(&l.tax_category).into(),
                if export { text(customer.map_or("", |c| c.address.country.as_str()), 50) } else { String::new() },
                if foreign { text(&doc.input.currency, 3) } else { "XXX".into() },
                money(if foreign { fcy_net } else { Decimal::ZERO }),
                money(if foreign { fcy_vat } else { Decimal::ZERO }),
            ]);
        }
        for (listing, r) in extra {
            listed.push(listing);
            out += &r;
        }
    }
    // Income booked straight from bank lines, by its treatment (docs/TAX-FILING.md "Income outside invoices").
    for i in &snap.income {
        let code = match i.treatment.as_str() {
            "zero" => "ZR",
            "exempt" => "EX",
            _ => "OS",
        };
        if code != "OS" {
            reported_net += i.aed;
        }
        (s_net, s_count) = (s_net + i.aed, s_count + 1);
        let foreign = i.currency != "AED";
        let id = i.id.to_string();
        let number = text(if i.reference.is_empty() { &id } else { &i.reference }, 50);
        listed.push(Listed { listing: "SUPP", number, line: i.part as usize, source: Some(i.id), invoice_line: None });
        out += &row(vec![
            text(&i.counterparty, 100),
            String::new(),
            date(i.date),
            text(if i.reference.is_empty() { &id } else { &i.reference }, 50),
            i.part.to_string(),
            text(&i.description, 250),
            money(i.aed),
            money(Decimal::ZERO),
            code.into(),
            String::new(),
            if foreign { text(&i.currency, 3) } else { "XXX".into() },
            money(if foreign { i.amount } else { Decimal::ZERO }),
            money(Decimal::ZERO),
        ]);
    }
    // Corrections of earlier returns to output figures (`OA`, boxes 1a-1g, 4 and 5).
    for (i, (reported, c)) in
        snap.corrections.iter().enumerate().filter(|(_, (_, c))| !["3", "6", "9", "10"].contains(&c.box_id.as_str()))
    {
        reported_net += c.amount;
        if c.box_id.starts_with('1') {
            reported_vat += c.vat;
        }
        (s_net, s_vat, s_count) = (s_net + c.amount, s_vat + c.vat, s_count + 1);
        let number = text(&format!("Correction {}", c.period), 50);
        listed.push(Listed { listing: "SUPP", number, line: i + 1, source: None, invoice_line: None });
        out += &correction_row(*reported, c, i, false);
    }
    // VAT due again on bad debts recovered (docs/TAX-FILING.md "Bad debt relief"): a standard-rated row of VAT only, in
    // box 1 like the return. The relief itself is the return's adjustment column, which the listing does not carry.
    for r in snap.bad_debts.iter().filter(|r| !r.event.written_off) {
        (reported_vat, s_vat, s_count) = (reported_vat + r.event.vat, s_vat + r.event.vat, s_count + 1);
        let number = text(&r.number, 50);
        listed.push(Listed { listing: "SUPP", number, line: 1, source: Some(r.invoice), invoice_line: None });
        out += &row(vec![
            text(&r.customer, 100),
            text(r.trn.as_deref().unwrap_or(""), 15),
            date(r.event.date),
            text(&r.number, 50),
            "1".into(),
            "Bad debt recovered: VAT due again".into(),
            money(Decimal::ZERO),
            money(r.event.vat),
            "SR".into(),
            String::new(),
            "XXX".into(),
            money(Decimal::ZERO),
            money(Decimal::ZERO),
        ]);
    }
    out += &row(vec!["SuppDataEnd".into(), money(s_net), money(s_vat), s_count.to_string()]);

    // 4. General ledger.
    let (gl, ledger, [accrual, postings], accrual_expenses) =
        gl_table(st, ctx, from, to, group.map(|(g, members)| (g, members.as_slice(), &snap.residual))).await?;
    out += &gl;

    // Reconciliation with the VAT return of the same dates and with the trial balance.
    let boxes = snap.figures["boxes"].as_array().cloned().unwrap_or_default();
    let box_sum = |pick: &dyn Fn(&str) -> bool, field: &str| -> Decimal {
        boxes
            .iter()
            .filter(|b| b["box"].as_str().is_some_and(pick))
            .filter_map(|b| b[field].as_str().and_then(|x| x.parse::<Decimal>().ok()))
            .sum()
    };
    let output_box = |b: &str| b.len() == 2 && b.starts_with('1') && b.ends_with(|c: char| c.is_ascii_lowercase()); // 1a–1g
    let return_net = box_sum(&|b| output_box(b) || b == "4" || b == "5", "amount");
    let return_vat = box_sum(&output_box, "vat");
    let return_recoverable = box_sum(&|b| b == "9" || b == "10", "vat");
    // Independently total the allocations the books use. The return side sums
    // the boxes of each period. A cash-blocked bill's later release is an adjustment.
    for e in snap.expenses.iter().filter(|e| !e.data.cash_blocked()) {
        if let Some((a, b)) = snap.residual.recovered.get(&e.id) {
            p_recoverable += *a + *b;
        }
    }
    let mut warnings = Vec::new();
    if crate::payroll::hidden(st, ctx).await? {
        warnings.push("payroll_not_included");
    }
    if snap.drafts > 0 {
        warnings.push("drafts_in_period");
    }
    if snap.pending > 0 {
        warnings.push("expenses_pending_approval");
    }
    if profile.trn.is_none() {
        warnings.push("company_trn_missing");
    }
    // Box 7 adjusts imports without a document: no row of the file carries it.
    if snap.box7 {
        warnings.push("box7_not_in_faf");
    }
    let return_rc = box_sum(&|b| b == "3" || b == "6", "vat");
    // What the return has from the app before the company's cut-over: in its boxes, with no document here to list.
    let previous = |column: &str, of: &dyn Fn(&str) -> bool| filings::previous_sum(&snap.figures, column, of);
    let rc_previous = previous("vat", &|b| b == "3" || b == "6");
    let reverse_charge = json!({ "listed": round2(rc_vat), "return": round2(return_rc),
                                 "ok": round2(rc_vat + rc_previous) == round2(return_rc) });
    let previous_net = previous("amount", &|b| output_box(b) || b == "4" || b == "5");
    let previous_vat = previous("vat", &output_box);
    let previous_recoverable = previous("vat", &|b| b == "9" || b == "10");
    let previous_app = snap.figures["previous_app"].is_array().then(|| {
        json!({ "supplies_net": round2(previous_net), "supplies_vat": round2(previous_vat),
                "reverse_charge_vat": round2(rc_previous), "recoverable_vat": round2(previous_recoverable),
                "rows": snap.figures["previous_app"] })
    });
    if previous_app.is_some() {
        warnings.push("previous_app_not_in_faf");
    }
    let ids = snap.invoices.iter().map(|s| s.id).chain(snap.expenses.iter().map(|e| e.id)).collect();
    let corrections: Vec<filings::Correction> = snap.corrections.iter().map(|(_, c)| c.clone()).collect();
    let basis = ledger::settings(st, ctx).await?.basis;
    let entered =
        filings::entered(&snap.figures, &corrections, basis, snap.members_adjustment, accrual_expenses.as_ref());
    let cut = snap.cuts.iter().map(|c| c.timing(&accrual, (from, to))).sum();
    let vat_accounts = filings::vat_accounts(
        (&accrual, &postings, basis),
        (from, to),
        &ids,
        &snap.figures,
        entered,
        cut,
        &snap.cutovers,
    );
    let file_errors = verify(&out);
    let file_ok = file_errors.is_empty();
    let supplies_ok = round2(reported_net + previous_net) == round2(return_net)
        && round2(reported_vat + previous_vat) == round2(return_vat);
    let purchases_ok = round2(p_recoverable + previous_recoverable) == round2(return_recoverable);
    let ledger_ok = ledger["ok"] == true;
    let mut summary = json!({
        "from": from.to_string(), "to": to.to_string(), "version": FAF_VERSION,
        "supplies": { "lines": s_count, "net": round2(s_net), "vat": round2(s_vat),
                      "reported_net": round2(reported_net), "reported_vat": round2(reported_vat),
                      "return_net": round2(return_net), "return_vat": round2(return_vat), "ok": supplies_ok },
        "purchases": { "lines": p_count, "net": round2(p_net), "vat": round2(p_vat),
                       "recoverable_vat": round2(p_recoverable), "return_recoverable_vat": round2(return_recoverable),
                       "ok": purchases_ok },
        "ledger": ledger,
        "reverse_charge": reverse_charge,
        "vat_accounts": vat_accounts,
        "file": { "ok": file_ok, "problems": file_errors.len(),
                  "errors": file_errors.into_iter().take(50).collect::<Vec<_>>() },
        "ok": supplies_ok && purchases_ok && ledger_ok && file_ok && reverse_charge["ok"] == true,
        "warnings": warnings,
    });
    if let Some(x) = previous_app {
        summary["previous_app"] = x;
    }
    Ok(Built { csv: out, summary, snap: Some(snap), rows: listed, postings, members: Vec::new() })
}

/// A correction of an earlier return as a listing row (purchase listing when `purchase`), coded `OA` or `IA`.
fn correction_row(reported: Date, c: &filings::Correction, i: usize, purchase: bool) -> String {
    let what = text(&format!("Correction of the VAT return of {}: {}", c.period, c.note), 250);
    let number = text(&format!("Correction {}", c.period), 50);
    let mut cells = vec![String::new(), String::new(), date(reported), number];
    if purchase {
        cells.push(String::new()); // PermitNo
    }
    cells.extend([(i + 1).to_string(), what, money(c.amount), money(c.vat), c.code().into()]);
    if !purchase {
        cells.push(String::new()); // Country
    }
    cells.extend(["XXX".into(), money(Decimal::ZERO), money(Decimal::ZERO)]);
    row(cells)
}

/// Table 1, Company Information, the same in the VAT and the Excise file (`trn`: the TRN of that tax).
fn company_table(profile: &crate::company::CompanyProfile, trn: Option<&str>, from: Date, to: Date) -> String {
    let mut out = "CompInfoStart\r\n".to_string();
    out += &row(vec![
        text(&profile.legal_name, 100),
        text(profile.legal_name_ar.as_deref().unwrap_or(""), 100),
        text(trn.unwrap_or(""), 15),
        text(profile.tax_agency_name.as_deref().unwrap_or(""), 100),
        text(profile.tan.as_deref().unwrap_or(""), 20),
        text(profile.tax_agent_name.as_deref().unwrap_or(""), 100),
        text(profile.taan.as_deref().unwrap_or(""), 20),
        date(from),
        date(to),
        date(filings::today()),
        text(&crate::version::product(), 100),
        FAF_VERSION.into(),
    ]);
    out + "CompInfoEnd\r\n"
}

/// The General Ledger table: every posting line dated in the period, with the running balance of its
/// account (debit minus credit, opening balance included); a posting is one transaction. Returns the
/// table and its check: debits equal credits and every closing balance equals the trial balance.
/// The general ledger table, its check against the trial balance, and the postings it was built from with the same
/// books on the accrual basis (`filings::vat_accounts`).
async fn gl_table(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
    group: Option<(&crate::vat_group::Group, &[CompanyCtx], &crate::recovery::Residual)>,
) -> AppResult<(String, Value, [Vec<ledger::Posting>; 2], Option<HashSet<Uuid>>)> {
    let (mut g_debit, mut g_credit, mut g_count) = (Decimal::ZERO, Decimal::ZERO, 0usize);
    let mut gl = Vec::new();
    let (mut all, mut held, mut balanced) = (vec![], vec![], true);
    let rep_basis = ledger::settings(st, ctx).await?.basis;
    let (mut mixed, mut accrual_expenses) = (false, HashSet::new());
    let list = group.map_or(std::slice::from_ref(ctx), |(_, members, _)| members);
    for (i, c) in list.iter().enumerate() {
        let prefix = if group.is_some() { format!("M{}-", i + 1) } else { String::new() };
        let in_group = group.and_then(|(g, _, residual)| Some((ctx, g.member(c.id)?, residual)));
        let books = Books::load_in_group(st, c, in_group).await?;
        let basis = ledger::settings(st, c).await?.basis;
        if basis != rep_basis {
            mixed = true;
        }
        if basis == ledger::Basis::Accrual {
            accrual_expenses.extend(books.expenses().iter().map(|e| e.id));
        }
        let postings = books.postings(basis);
        // Reversed purchases too: the General Ledger keeps their entries and the reversal.
        let purchases = || books.expenses().iter().chain(books.reversed());
        let supplier_credits: HashSet<Uuid> = purchases().filter(|e| e.data.credit_note).map(|e| e.id).collect();
        let names: HashMap<Uuid, String> = books
            .invoices()
            .iter()
            .filter_map(|s| Some((s.id, s.doc.customer.as_ref()?.data.name.clone())))
            .chain(purchases().map(|e| (e.id, e.data.supplier_name.clone())))
            .collect();
        let mut balance: BTreeMap<String, Decimal> = BTreeMap::new();
        for (n, p) in postings.iter().enumerate().filter(|(_, p)| p.date <= to) {
            for l in &p.lines {
                let b = balance.entry(l.account.clone()).or_default();
                *b += l.debit - l.credit;
                if p.date < from {
                    continue;
                }
                (g_debit, g_credit, g_count) = (g_debit + l.debit, g_credit + l.credit, g_count + 1);
                let name = p.source_id.and_then(|id| names.get(&id)).map_or("", String::as_str);
                gl.push((
                    p.date,
                    l.account.clone(),
                    n,
                    row(vec![
                        date(p.date),
                        text(&format!("{prefix}{}", l.account), 20),
                        text(&books.account(&l.account).name, 100),
                        text(&p.memo, 250),
                        text(name, 100),
                        format!("T{:06}", held.len() + n + 1),
                        text(&p.reference, 50),
                        source_type(p.source, p.source_id.is_some_and(|id| supplier_credits.contains(&id))).into(),
                        money(l.debit),
                        money(l.credit),
                        money(*b),
                    ]),
                ));
            }
        }
        let trial: BTreeMap<String, Decimal> =
            postings.iter().filter(|p| p.date <= to).flat_map(|p| p.lines.iter()).fold(BTreeMap::new(), |mut m, l| {
                *m.entry(l.account.clone()).or_default() += l.debit - l.credit;
                m
            });
        balanced &= balance == trial;
        let accrual =
            if basis == ledger::Basis::Accrual { postings.clone() } else { books.postings(ledger::Basis::Accrual) };
        all.extend(accrual);
        held.extend(postings);
    }
    gl.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
    let mut out = "GLDataStart\r\n".to_string();
    for (_, _, _, r) in &gl {
        out += r;
    }
    out += &row(vec!["GLDataEnd".into(), money(g_debit), money(g_credit), g_count.to_string(), "AED".into()]);
    let ok = g_debit == g_credit && balanced;
    Ok((
        out,
        json!({ "lines": g_count, "debit": round2(g_debit), "credit": round2(g_credit), "ok": ok }),
        [all, held],
        mixed.then_some(accrual_expenses),
    ))
}

/// The VAT (or Excise) audit file of `[from, to]`, its name and its seal, for the tax archive (`return_file::archive`).
/// `own_books`: the company's own documents and ledger, a VAT group member's too (closing its books), rather than its
/// group's return's (filing it: `build`).
pub(crate) async fn file(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
    excise: bool,
    own_books: bool,
) -> AppResult<(String, String, String)> {
    let q = RangeIn { from: from.to_string(), to: to.to_string() };
    let b = match (excise, own_books) {
        (true, _) => build_excise(st, ctx, &q).await?,
        (false, true) => build_for(st, ctx, from, to, None).await?,
        (false, false) => build(st, ctx, &q).await?,
    };
    let trn = if excise {
        excise::load_profile(st, ctx).await?.trn
    } else {
        b.summary["group_trn"].as_str().map(String::from)
    }
    .or(ctx.profile(&st.db).await?.trn)
    .unwrap_or_else(|| if excise { "EXCISE".into() } else { "FAF".into() });
    let name = format!("{trn}_{}_{from}_{to}.csv", if excise { "ExciseFAF" } else { "FAF" });
    let seal = crate::return_file::faf_seal(&crate::return_file::key(&st.db).await?, b.csv.as_bytes());
    Ok((name, b.csv, seal))
}

/// The validation summary only (nothing is exported).
async fn check(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RangeIn>) -> AppResult<Json<Value>> {
    Ok(Json(build(&st, &ctx, &q).await?.summary))
}

/// The file and its summary. JSON (like the WPS file) so the browser gets the name with the content.
async fn export(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RangeIn>) -> AppResult<Json<Value>> {
    let b = build(&st, &ctx, &q).await?;
    let trn = b.summary["group_trn"]
        .as_str()
        .map(String::from)
        .or(ctx.profile(&st.db).await?.trn)
        .unwrap_or_else(|| "FAF".into());
    let name = format!("{trn}_FAF_{}_{}.csv", q.from.trim(), q.to.trim());
    ctx.audit(&st.db, "faf.exported", json!({ "from": q.from, "to": q.to, "ok": b.summary["ok"] })).await;
    let seal = crate::return_file::faf_seal(&crate::return_file::key(&st.db).await?, b.csv.as_bytes());
    let mut summary = b.summary;
    summary["integrity"] = crate::chain::heads(&st.db, ctx.id).await?; // B159: the chains' heads as exported
    Ok(Json(json!({ "name": name, "content": b.csv, "summary": summary, "seal": seal })))
}

/// The companion file (`COMPANION_TABLES`) of the FAF of the same dates, its check and its seal. The FAF itself is the
/// same file byte for byte: the companion only reads what built it.
/// `ids` joined by spaces in pieces of at most `max` characters, at least one (empty without ids).
fn id_chunks(ids: &[String], max: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for id in ids {
        let last = out.last_mut().expect("one piece");
        if !last.is_empty() && last.len() + 1 + id.len() > max {
            out.push(String::new());
        }
        let last = out.last_mut().expect("one piece");
        if !last.is_empty() {
            last.push(' ');
        }
        last.push_str(id);
    }
    out
}

async fn master_files(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RangeIn>) -> AppResult<Json<Value>> {
    let b = build(&st, &ctx, &q).await?;
    let (from, to) = range(&q)?;
    let snap = b.snap.as_ref().expect("the VAT file");
    let profile = ctx.profile(&st.db).await?;
    // A VAT group's file lists every member's documents: their suppliers and items too, under the group's TRN.
    let (mut profiles, mut all_items) = (Vec::new(), HashMap::new());
    for c in if b.members.is_empty() { std::slice::from_ref(&ctx) } else { b.members.as_slice() } {
        profiles.extend(crate::suppliers::load_all(&st, c).await?);
        all_items.extend(items::load_items(&st, c).await?.into_iter().map(|i| (i.id, i)));
    }
    let trn = b.summary["group_trn"].as_str().map(String::from).or(profile.trn.clone());
    // The general ledger's transaction ids as `gl_table` numbers them: every posting in order, from 1.
    let mut gl: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (n, p) in b.postings.iter().enumerate() {
        if let Some(id) = p.source_id.filter(|_| from <= p.date && p.date <= to) {
            gl.entry(id).or_default().push(format!("T{:06}", n + 1));
        }
    }
    let expenses: HashMap<Uuid, &crate::expenses::StoredExpense> =
        snap.expenses.iter().chain(&snap.liabilities).map(|e| (e.id, e)).collect();
    let invoices: HashMap<Uuid, &invoices::Stored> = snap.invoices.iter().map(|s| (s.id, s)).collect();
    // Master rows by id (each party and product once), and each listing row's party and product.
    let (mut suppliers, mut customers, mut products) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let mut xref = Vec::new();
    for r in &b.rows {
        let (mut party, mut product) = (String::new(), String::new());
        if let Some(e) = r.source.and_then(|id| expenses.get(&id)) {
            let d = &e.data;
            let p = crate::verification::profile_of(&profiles, d);
            // A supplier without a profile: an id made from its TRN, else its name, the same in every export.
            let who = d.supplier_trn.clone().unwrap_or_else(|| v::fold(&d.supplier_name));
            party = p.map_or_else(
                || format!("S-{}", &crate::crypto::hex(&crate::crypto::sha256(who.as_bytes()))[..16]),
                |p| p.id.to_string(),
            );
            let row: &mut Vec<String> = suppliers.entry(party.clone()).or_insert_with(|| {
                let address = p.and_then(|p| p.data.address.as_ref());
                vec![
                    text(p.map_or(&d.supplier_name, |p| &p.data.name), 100),
                    text(p.and_then(|p| p.data.trn.as_deref()).or(d.supplier_trn.as_deref()).unwrap_or(""), 15),
                    text(p.map_or(&d.supplier_country, |p| &p.data.country), 50),
                    text(address.and_then(|a| a.emirate.as_deref()).unwrap_or(""), 3),
                    text(&address.map(crate::pdf::address).unwrap_or_default(), 250),
                    String::new(),
                    "N".into(),
                ]
            });
            if let Some(o) = &d.supplier_office {
                let place = format!(
                    "{}{}",
                    if o.label.is_empty() { String::new() } else { format!("{}: ", o.label) },
                    crate::pdf::address(&o.address)
                );
                if !row[5].split("; ").any(|x| x == text(&place, 250)) {
                    let joined = if row[5].is_empty() { place } else { format!("{}; {place}", row[5]) };
                    row[5] = text(&joined, 250);
                }
            }
            if d.parts().iter().any(|x| purchase_code(x) == "RC") {
                row[6] = "Y".into();
            }
        } else if let Some(s) = r.source.and_then(|id| invoices.get(&id)) {
            if let Some(c) = &s.doc.customer {
                party = c.id.to_string();
                let row: &mut Vec<String> = customers.entry(party.clone()).or_insert_with(|| {
                    let a = &c.data.address;
                    vec![
                        text(c.data.legal_name(), 100),
                        text(c.data.trn.as_deref().unwrap_or(""), 15),
                        text(&a.country, 50),
                        text(a.emirate.as_deref().unwrap_or(""), 3),
                        text(&crate::pdf::address(a), 250),
                        String::new(),
                    ]
                });
                let code = r.invoice_line.and_then(|i| s.doc.input.lines.get(i)).map(|l| supply_code(&l.tax_category));
                if let Some(code @ ("ZR" | "OS")) = code {
                    if !row[5].split(' ').any(|x| x == code) {
                        row[5] = [row[5].as_str(), code]
                            .iter()
                            .filter(|x| !x.is_empty())
                            .copied()
                            .collect::<Vec<_>>()
                            .join(" ");
                    }
                }
            }
            if let Some(l) = r.invoice_line.and_then(|i| s.doc.input.lines.get(i)) {
                if let Some(id) = l.item_id {
                    product = id.to_string();
                    let item = all_items.get(&id).map(|i| &i.data);
                    products.entry(product.clone()).or_insert_with(|| {
                        vec![
                            text(item.and_then(|i| i.sku.as_deref()).unwrap_or(""), 50),
                            text(item.map_or(l.name.as_deref().unwrap_or(&l.description), |i| &i.name), 250),
                            supply_code(item.map_or(&l.tax_category, |i| &i.tax_category)).into(),
                        ]
                    });
                }
            }
        }
        let source = r.source.map(|id| id.to_string()).unwrap_or_default();
        // A document with more general ledger transactions than one field holds (String[250]) continues on rows of the
        // same listing row, so none is cut off.
        for entries in id_chunks(r.source.and_then(|id| gl.get(&id)).map_or(&[][..], Vec::as_slice), 250) {
            xref.push(row(vec![
                r.listing.into(),
                r.number.clone(),
                r.line.to_string(),
                source.clone(),
                party.clone(),
                product.clone(),
                entries,
            ]));
        }
    }
    let mut out = company_table(&profile, trn.as_deref(), from, to);
    // Parties by name, then id; products by code, then id.
    let mut table = |start: &str, end: &str, rows: BTreeMap<String, Vec<String>>, sort: usize| {
        let mut rows: Vec<(String, Vec<String>)> = rows.into_iter().collect();
        rows.sort_by(|a, b| (a.1[sort].to_lowercase(), &a.0).cmp(&(b.1[sort].to_lowercase(), &b.0)));
        out += &format!("{start}\r\n");
        for (id, cells) in &rows {
            out += &row(std::iter::once(text(id, 50)).chain(cells.iter().cloned()).collect());
        }
        out += &row(vec![end.into(), rows.len().to_string()]);
        rows.len()
    };
    let counts = [
        table("SuppMasterStart", "SuppMasterEnd", suppliers, 0),
        table("CustMasterStart", "CustMasterEnd", customers, 0),
        table("ProdMasterStart", "ProdMasterEnd", products, 0),
    ];
    out += "XRefStart\r\n";
    out += &xref.concat();
    out += &row(vec!["XRefEnd".into(), xref.len().to_string()]);
    let errors = verify_companion(&out);
    let summary = json!({
        "from": from.to_string(), "to": to.to_string(),
        "suppliers": counts[0], "customers": counts[1], "products": counts[2], "rows": xref.len(),
        "file": { "ok": errors.is_empty(), "problems": errors.len(), "errors": errors.into_iter().take(50).collect::<Vec<_>>() },
    });
    let trn = trn.unwrap_or_else(|| "FAF".into());
    let name = format!("{trn}_FAF_master_{}_{}.csv", q.from.trim(), q.to.trim());
    ctx.audit(&st.db, "faf.master_files_exported", json!({ "from": q.from, "to": q.to })).await;
    let seal = crate::return_file::faf_seal(&crate::return_file::key(&st.db).await?, out.as_bytes());
    Ok(Json(json!({ "name": name, "content": out, "summary": summary, "seal": seal })))
}

// ---------------------------------------------------------------------------
// Excise Tax FAF (Appendix 6)
// ---------------------------------------------------------------------------

/// Excise tax codes, after Appendix 4 ("ET" tax type, "T" taxable, "D" deductible). `S` (suspended: in or
/// out of a designated zone) and `P` (duty paid earlier: nothing due now) are ours, see docs/FAF.md.
fn excise_code(kind: Option<&str>, zone: bool) -> &'static str {
    match kind {
        Some("export" | "input" | "enter_zone") => "D",
        Some(_) => "T",
        None if zone => "S",
        None => "P",
    }
}

/// The Stock File row for the stock held when the registration (or a new excise model) took effect.
const OPENING_AT_REGISTRATION: &str = "Opening stock at registration";

/// The movement types of the Stock File (TransactionType).
fn stock_type(kind: items::EventKind, tag: Option<&str>, qty: Decimal) -> &'static str {
    use items::EventKind as K;
    match (kind, tag) {
        (K::Opening, _) => "Opening stock",
        (K::Receipt, Some("import")) => "Import",
        (K::Receipt, Some("production")) => "Production",
        (K::Receipt, _) => "Purchase",
        (K::Transfer, _) if qty < Decimal::ZERO => "Transfer out",
        (K::Transfer, _) => "Transfer in",
        (K::Adjustment, Some("input")) => "Incorporated into other excise goods",
        (K::Adjustment, Some("consumed")) => "Consumed in designated zone",
        (K::Adjustment, Some("lost")) => "Loss",
        (K::Adjustment, Some("destroyed")) => "Destroyed",
        (K::Adjustment, _) => "Stock adjustment",
        (K::Sale | K::Delivery, _) => "Sale",
        (K::Return, _) => "Return",
        (K::Move, _) => "Bin move",
        (K::Assembly, _) if qty < Decimal::ZERO => "Consumed in assembly",
        (K::Assembly, _) => "Assembly",
        (K::Excise | K::Stamps | K::Value | K::Landed | K::Price, _) => "",
    }
}

async fn build_excise(st: &AppState, ctx: &CompanyCtx, q: &RangeIn) -> AppResult<Built> {
    ctx.require(Role::Accountant)?;
    let (from, to) = range(q)?;
    let b = excise::Books::load(st, ctx, true)
        .await?
        .ok_or_else(|| AppError::conflict("excise_not_registered", "Set up the excise registration first"))?;
    let profile = ctx.profile(&st.db).await?;
    let trn = b.profile.trn.clone().or(profile.trn.clone());
    let events = excise::derive(&b);
    let within = |d: Date| from <= d && d <= to;
    let event = |source: Uuid, item: Uuid| events.iter().find(|e| e.source_id == source && e.item_id == item);
    let mut out = company_table(&profile, trn.as_deref(), from, to);

    // 2. Purchases: receipts of excise goods (imports and duty-paid purchases), with the excise due on
    // imports. Production is not a purchase: it is in the Stock File.
    let expenses: HashMap<Uuid, crate::expenses::StoredExpense> =
        crate::expenses::load_range(st, ctx, None, None).await?.into_iter().map(|e| (e.id, e)).collect();
    let main = b.main();
    let mut receipts: Vec<_> = b
        .movements
        .iter()
        .filter(|m| m.data.kind == "receipt" && m.data.excise.as_deref() != Some("production"))
        .filter_map(|m| Some((v::parse_date(&m.data.date)?, m, b.excise(m.item_id)?)))
        .filter(|(d, _, _)| within(*d))
        .collect();
    receipts.sort_by_key(|(d, m, _)| (*d, m.id));
    let (mut p_value, mut p_tax) = (Decimal::ZERO, Decimal::ZERO);
    let mut imports_tax = Decimal::ZERO;
    let mut p_count = 0;
    out += "PurcDataStart\r\n";
    for (d, m, (item, _)) in &receipts {
        let e = event(m.id, m.item_id);
        let value = round2(m.data.quantity * m.data.unit_cost.unwrap_or_default());
        let tax = e.map_or(Decimal::ZERO, |e| e.tax);
        p_tax += tax;
        imports_tax += tax;
        let zone = b.zone(m.data.location_id.unwrap_or(main)).is_some();
        // One row per linked bill line (FTA Requirements Document, Appendix 6).
        // Keep any unbilled units on their receipt. Round cumulative duty to preserve the footer.
        let (mut quantity, mut allocated, mut duty) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        let mut parts = Vec::new();
        for link in m.data.shares() {
            let Some(expense) = expenses.get(&link.expense_id).map(|x| &x.data) else { continue };
            if m.data.expense_id.is_none() && expense.tax_point().is_some_and(|date| date > to) {
                continue;
            }
            quantity += link.quantity;
            allocated += link.amount;
            let through = if quantity >= m.data.quantity { tax } else { round2(tax * quantity / m.data.quantity) };
            parts.push((Some(expense), link.part, link.net(expense), through - duty));
            duty = through;
        }
        if quantity < m.data.quantity || parts.is_empty() {
            parts.push((None, 0, value - allocated, tax - duty));
        }
        for (expense, part, value, tax) in parts {
            (p_count, p_value) = (p_count + 1, p_value + value);
            // Stock is recorded in AED: a receipt bought in another currency shows it at the purchase's rate.
            let fcy = expense.filter(|x| x.currency != "AED");
            let in_fcy = |aed: Decimal| fcy.map_or(Decimal::ZERO, |x| aed / x.fx());
            out += &row(vec![
                text(expense.map_or("", |x| x.supplier_name.as_str()), 100),
                text(expense.and_then(|x| x.supplier_trn.as_deref()).unwrap_or(""), 15),
                date(*d),
                text(expense.and_then(|x| x.document_number.as_deref()).or(m.data.reason.as_deref()).unwrap_or(""), 50),
                text(m.data.permit_no.as_deref().unwrap_or(""), 20),
                (part + 1).to_string(),
                text(&item.data.name, 250),
                money(value),
                money(tax),
                excise_code(e.map(|e| e.kind), zone).into(),
                fcy.map_or_else(|| "XXX".into(), |x| text(&x.currency, 3)),
                money(in_fcy(value)),
                money(in_fcy(tax)),
            ]);
        }
    }
    // Errors of earlier months the returns of the dates corrected (B096), on the last day of the return reporting
    // each: imports (boxes 1 and 4) here, releases and deductions (3, 7) with the supplies. Production (2) is in the
    // Stock File and stockpiling (5) has no listing, so theirs are in the return only.
    let mut corrections = filings::corrections_of(st, ctx, "excise", from, to).await?;
    // Voluntary disclosures of earlier months, on the day each was submitted (B095).
    corrections.extend(crate::disclosures::submitted_corrections(st, ctx, "excise", from, to).await?);
    let correction = |reported: Date, c: &filings::Correction, tax: Decimal, code: &str, purchase: bool| {
        let what = text(&format!("Correction of the excise return of {}: {}", c.period, c.note), 250);
        let mut cells =
            vec![String::new(), String::new(), date(reported), text(&format!("Correction {}", c.period), 50)];
        if purchase {
            cells.push(String::new()); // PermitNo
        }
        cells.extend(["1".into(), what, money(c.amount), money(tax), code.into()]);
        if !purchase {
            cells.push(String::new()); // Country
        }
        cells.extend(["XXX".into(), money(Decimal::ZERO), money(Decimal::ZERO)]);
        row(cells)
    };
    let mut corrected_imports = Decimal::ZERO;
    for (reported, c) in corrections.iter().filter(|(_, c)| c.box_id == "1" || c.box_id == "4") {
        out += &correction(*reported, c, c.vat, "T", true);
        (p_value, p_tax, corrected_imports, p_count) =
            (p_value + c.amount, p_tax + c.vat, corrected_imports + c.vat, p_count + 1);
        imports_tax += c.vat;
    }
    out += &row(vec!["PurcDataEnd".into(), money(p_value), money(p_tax), p_count.to_string()]);
    let return_imports: Decimal =
        events.iter().filter(|e| within(e.date) && e.kind == "import").map(|e| e.tax).sum::<Decimal>()
            + corrected_imports;

    // 3. Supplies: invoice and credit note lines of excise goods, with the excise due on releases from a
    // designated zone (T) and the excise deducted on exports (D, negative). Read each line's tax from `events`
    // (after `excise::allocate`, Executive Regulation Art. 16 / FTA Decision 11/2025) so capped export deductions
    // match the EX200 return.
    let mut invoice_tax: HashMap<(Uuid, Uuid), std::collections::VecDeque<Decimal>> = HashMap::new();
    for e in events.iter().filter(|e| e.source == "invoice") {
        invoice_tax.entry((e.source_id, e.item_id)).or_default().push_back(e.tax);
    }
    let mut docs: Vec<&invoices::Stored> = b
        .invoices
        .iter()
        .filter(|s| v::parse_date(invoices::stock_day(s)).is_some_and(within))
        .filter(|s| s.doc.input.lines.iter().any(|l| l.item_id.is_some_and(|i| b.excise(i).is_some())))
        .collect();
    docs.sort_by_key(|s| (invoices::stock_day(s), s.number.clone()));
    let (mut s_value, mut s_tax, mut s_count) = (Decimal::ZERO, Decimal::ZERO, 0usize);
    out += "SuppDataStart\r\n";
    for s in &docs {
        let t = s.doc.totals();
        let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let day = v::parse_date(invoices::stock_day(s)).expect("filtered");
        // Before the registration there is no excise, as in `excise::derive`.
        let kind = excise::invoice_kind(&b, s).filter(|_| b.profile.active_on(day));
        let zone = b.zone(s.doc.input.location_id.unwrap_or(main)).is_some();
        let customer = s.doc.customer.as_ref().map(|c| &c.data);
        let foreign = s.doc.input.currency != "AED";
        let fx = s.doc.fx();
        for (i, l) in s.doc.input.lines.iter().enumerate() {
            let Some((item, _)) = l.item_id.and_then(|id| b.excise(id)) else { continue };
            let tax = if kind.is_some() && !l.quantity.is_zero() {
                invoice_tax.get_mut(&(s.id, item.id)).and_then(|q| q.pop_front()).unwrap_or(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            let value = sign * t.lines[i].net_aed;
            (s_value, s_tax, s_count) = (s_value + value, s_tax + tax, s_count + 1);
            out += &row(vec![
                text(customer.map_or("", |c| c.legal_name.as_deref().unwrap_or(&c.name)), 100),
                text(customer.and_then(|c| c.trn.as_deref()).unwrap_or(""), 15),
                date(day),
                text(s.number.as_deref().unwrap_or(""), 50),
                (i + 1).to_string(),
                text(&item.data.name, 250),
                money(value),
                money(tax),
                excise_code(kind, zone).into(),
                text(excise::destination(&b, s).unwrap_or_default(), 50),
                if foreign { text(&s.doc.input.currency, 3) } else { "XXX".into() },
                money(if foreign { sign * t.lines[i].net } else { Decimal::ZERO }),
                // Excise is computed in AED; shown at the document's rate too.
                money(if foreign { tax / fx } else { Decimal::ZERO }),
            ]);
        }
    }
    let mut corrected_supplies = Decimal::ZERO;
    for (reported, c) in corrections.iter().filter(|(_, c)| c.box_id == "3" || c.box_id == "7") {
        let (tax, code) = if c.box_id == "7" { (-c.vat, "D") } else { (c.vat, "T") };
        out += &correction(*reported, c, tax, code, false);
        (s_value, s_tax, s_count, corrected_supplies) =
            (s_value + c.amount, s_tax + tax, s_count + 1, corrected_supplies + tax);
    }
    out += &row(vec!["SuppDataEnd".into(), money(s_value), money(s_tax), s_count.to_string()]);
    let return_supplies: Decimal =
        events.iter().filter(|e| within(e.date) && e.source == "invoice").map(|e| e.tax).sum::<Decimal>()
            + corrected_supplies;

    // 4. General ledger.
    let (gl, ledger, _, _) = gl_table(st, ctx, from, to, None).await?;
    out += &gl;

    // 5. Stock File: per excise good and location, the balance at the start of the period, then every
    // movement in it. Duty is suspended in designated zones and paid everywhere else.
    let catalogue: Vec<items::Item> = b.items.values().cloned().collect();
    let vals = items::valuations_at(st, ctx, &catalogue, Some(to)).await?;
    let tags: HashMap<Uuid, &items::MovementData> = b.movements.iter().map(|m| (m.id, &m.data)).collect();
    // TransferID: the FTA's transfer or licence reference, else our own number (also in MovementDetails).
    let numbers: HashMap<Uuid, &str> =
        b.transfers.iter().map(|t| (t.id, t.doc.input.fta_reference.as_deref().unwrap_or(&t.number))).collect();
    // The stock held when the excise registration took effect, and when the sugar levy model started for drinks
    // (Appendix 2 "Open stock balances when Excise law implemented"), in the periods holding those days.
    let registered = b.profile.registered_from.as_deref().and_then(v::parse_date);
    let paid = filings::paid_periods(st, ctx, "excise").await?;
    // A transfer is one release on dispatch (Excise DL Art. 10, ER Art. 12).
    // Both stock lines report its settlement, even if arrival was in a later period.
    let payments: HashMap<_, _> = events
        .iter()
        .filter(|e| e.tax > Decimal::ZERO)
        .filter_map(|e| {
            let (_, _, day) = paid.iter().find(|(start, end, _)| *start <= e.date && e.date <= *end)?;
            Some(((e.source_id, e.item_id), *day))
        })
        .collect();
    let mut sorted: Vec<&items::Item> = catalogue.iter().collect();
    sorted.sort_by(|a, b| a.data.name.cmp(&b.data.name));
    let (mut sf_count, mut stock_ok) = (0usize, true);
    out += "SFStart\r\n";
    let mut products = HashSet::new();
    for item in sorted {
        let (Some(val), Some(x)) = (vals.get(&item.id), item.data.excise.as_ref()) else { continue };
        // Appendix 6 Stock File: a 20-character code at SKU level. Keep short SKUs;
        // use the random end of the item id for long ones, independently of the period.
        let sku = text(item.data.sku.as_deref().unwrap_or(""), 64);
        let product = if sku.is_empty() || sku.chars().count() > 20 {
            let prefix = if sku.is_empty() { "item" } else { &sku };
            format!("{}-{:012x}", text(prefix, 7), item.id.as_u128() & 0xffff_ffff_ffff)
        } else {
            sku
        };
        // Exact duplicates, CSV sanitisation and even a generated code matching a real SKU
        // must never merge two products into one opening balance.
        if !products.insert(product.clone()) {
            return Err(AppError::conflict(
                "excise_product_code_collision",
                "Give each excise product a distinct SKU of up to 20 characters for the stock file",
            ));
        }
        for l in &b.locations {
            let here: Vec<&items::Applied> =
                val.history.iter().filter(|a| a.location_id == l.id && a.quantity != Decimal::ZERO).collect();
            if here.is_empty() {
                continue;
            }
            let zone = l.data.designated_zone.as_deref();
            let warehouse = text(zone.or(l.data.code.as_deref()).unwrap_or(&l.label()), 20);
            let status = if zone.is_some() { "Duty suspended" } else { "Duty paid" };
            let place = text([l.label(), l.data.address.clone().unwrap_or_default()].join(" ").trim(), 50);
            let opening = here.iter().rev().find(|a| a.date < from).map_or(Decimal::ZERO, |a| a.location_on_hand);
            let drink = matches!(x.category.as_str(), "sweetened" | "carbonated");
            let mut marks: Vec<(Date, &str)> = [
                registered.map(|d| (d, "excise registration")),
                drink.then(|| (excise::sugar_model_from(), "sugar levy model (Cabinet Decision 197/2025)")),
            ]
            .into_iter()
            .flatten()
            .filter(|(d, _)| within(*d) && registered.is_some_and(|r| *d >= r))
            .collect();
            marks.sort();
            let mut balance = opening;
            let mut line =
                |kind: &str, details: String, transfer: &str, day: Date, tax_paid: Option<Date>, adjustment: &str| {
                    sf_count += 1;
                    row(vec![
                        warehouse.clone(),
                        product.clone(),
                        money(excise::rate(x, day).figure()),
                        text(kind, 250),
                        text(&details, 250),
                        text(transfer, 50),
                        date(day),
                        tax_paid.map(date).unwrap_or_else(|| "31-12-9999".into()),
                        status.into(),
                        text(adjustment, 250),
                        place.clone(),
                    ])
                };
            out += &line("Opening balance", format!("Quantity {}", opening.normalize()), "", from, None, "");
            let mark = |d: Date, what: &str, held: Decimal| {
                (OPENING_AT_REGISTRATION, format!("Quantity {} · {what}", held.normalize()), d)
            };
            let mut pending = marks.iter().peekable();
            for a in here.iter().filter(|a| within(a.date)) {
                while let Some((d, what)) = pending.next_if(|(d, _)| *d <= a.date) {
                    let (kind, details, day) = mark(*d, what, balance);
                    out += &line(kind, details, "", day, None, "");
                }
                let tag = tags.get(&a.source_id).and_then(|m| m.excise.as_deref());
                let adjustment = if a.kind == items::EventKind::Adjustment {
                    tags.get(&a.source_id).and_then(|m| m.reason.clone()).unwrap_or_default()
                } else {
                    String::new()
                };
                balance += a.quantity;
                let details = format!(
                    "Quantity {} · balance {} · {}",
                    a.quantity.normalize(),
                    a.location_on_hand.normalize(),
                    a.reference
                );
                out += &line(
                    stock_type(a.kind, tag, a.quantity),
                    details,
                    numbers.get(&a.source_id).copied().unwrap_or(""),
                    a.date,
                    payments.get(&(a.source_id, item.id)).copied(),
                    &adjustment,
                );
            }
            for (d, what) in pending {
                let (kind, details, day) = mark(*d, what, balance);
                out += &line(kind, details, "", day, None, "");
            }
            stock_ok &= balance == val.at(l.id);
        }
    }
    out += "SFEnd\r\n";

    let mut warnings = Vec::new();
    if crate::payroll::hidden(st, ctx).await? {
        warnings.push("payroll_not_included");
    }
    if trn.is_none() {
        warnings.push("excise_trn_missing");
    }
    if !b.profile.export_evidence {
        warnings.push("exports_not_deducted");
    }
    // A movement in or out of a designated zone the FTA gave no reference for: TransferID is our own number.
    let zone_moved = |t: &&crate::inventory::Stored<crate::inventory::TransferDoc>| {
        let d = &t.doc;
        let moved =
            [&d.sent_date, &d.received_date].iter().any(|x| x.as_deref().and_then(v::parse_date).is_some_and(within));
        moved && (b.zone(d.input.from_location_id).is_some() || b.zone(d.input.to_location_id).is_some())
    };
    let unreferenced: Vec<Uuid> = b
        .transfers
        .iter()
        .filter(|t| t.status == "sent" || t.status == "received")
        .filter(zone_moved)
        .filter(|t| t.doc.input.fta_reference.is_none())
        .map(|t| t.id)
        .collect();
    if !unreferenced.is_empty() {
        warnings.push("zone_transfer_reference_missing");
    }
    let file_errors = verify_excise(&out);
    let file_ok = file_errors.is_empty();
    let purchases_ok = round2(imports_tax) == round2(return_imports);
    let supplies_ok = round2(s_tax) == round2(return_supplies);
    let summary = json!({
        "from": from.to_string(), "to": to.to_string(), "version": FAF_VERSION, "tax": "excise",
        "purchases": { "lines": p_count, "value": round2(p_value), "excise": round2(p_tax),
                       "return_excise": round2(return_imports), "ok": purchases_ok },
        "supplies": { "lines": s_count, "value": round2(s_value), "excise": round2(s_tax),
                      "return_excise": round2(return_supplies), "ok": supplies_ok },
        "stock": { "lines": sf_count, "ok": stock_ok },
        "ledger": ledger,
        "file": { "ok": file_ok, "problems": file_errors.len(),
                  "errors": file_errors.into_iter().take(50).collect::<Vec<_>>() },
        "transfers_without_reference": unreferenced,
        "ok": purchases_ok && supplies_ok && stock_ok && file_ok && ledger["ok"] == true,
        "warnings": warnings,
    });
    Ok(Built { csv: out, summary, snap: None, rows: Vec::new(), postings: Vec::new(), members: Vec::new() })
}

async fn excise_check(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RangeIn>) -> AppResult<Json<Value>> {
    Ok(Json(build_excise(&st, &ctx, &q).await?.summary))
}

async fn excise_export(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<RangeIn>,
) -> AppResult<Json<Value>> {
    let b = build_excise(&st, &ctx, &q).await?;
    let trn = excise::load_profile(&st, &ctx).await?.trn.unwrap_or_else(|| "EXCISE".into());
    let name = format!("{trn}_ExciseFAF_{}_{}.csv", q.from.trim(), q.to.trim());
    ctx.audit(&st.db, "faf.exported", json!({ "tax": "excise", "from": q.from, "to": q.to, "ok": b.summary["ok"] }))
        .await;
    let seal = crate::return_file::faf_seal(&crate::return_file::key(&st.db).await?, b.csv.as_bytes());
    let mut summary = b.summary;
    summary["integrity"] = crate::chain::heads(&st.db, ctx.id).await?;
    Ok(Json(json!({ "name": name, "content": b.csv, "summary": summary, "seal": seal })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gl_ids_continue_on_more_rows_never_cut() {
        let ids: Vec<String> = (1..=40).map(|n| format!("T{n:06}")).collect();
        let pieces = id_chunks(&ids, 250);
        // 31 ids of 7 characters with their spaces fill 247 characters; the other 9 go on a second row.
        assert_eq!(pieces.iter().map(String::len).collect::<Vec<_>>(), [247, 71]);
        assert_eq!(pieces.join(" ").split(' ').collect::<Vec<_>>(), ids.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(id_chunks(&ids[..31], 247), [ids[..31].join(" ")], "exactly full stays one");
        assert_eq!(id_chunks(&[], 250), [String::new()]);
    }

    #[test]
    fn fields_follow_the_format() {
        assert_eq!(text("Oasis, Retail\nLLC", 100), "Oasis  Retail LLC");
        assert_eq!(text("abcdef", 3), "abc");
        assert_eq!(date(Date::from_calendar_date(2026, time::Month::March, 5).unwrap()), "05-03-2026");
        assert_eq!(money(Decimal::new(12345, 3)), "12.35");
        assert_eq!(money(-Decimal::ZERO), "0.00");
        assert_eq!(money(Decimal::new(-4, 3)), "0.00", "rounds to a negative zero");
        assert_eq!(supply_code("S"), "SR");
        let import = |customs: &str| crate::expenses::ExpenseData {
            treatment: "import_goods".into(),
            customs: customs.into(),
            ..Default::default()
        };
        assert_eq!(purchase_code(&import("reverse_charge")), "RC");
        assert_eq!(purchase_code(&import("paid_at_customs")), "SR");
        assert_eq!(purchase_code(&import("suspended")), "OS");
        // Every code a listing can carry is in the published list (and only those: tests/fta_pack.rs).
        let mut written: std::collections::BTreeSet<&str> = ["S", "N", "Z", "E", "AE", "O"].map(supply_code).into();
        for treatment in
            ["standard", "zero", "exempt", "out_of_scope", "reverse_charge", "margin_goods", "import_goods"]
        {
            for customs in ["reverse_charge", "paid_at_customs", "suspended"] {
                let d = crate::expenses::ExpenseData {
                    treatment: treatment.into(),
                    customs: customs.into(),
                    ..Default::default()
                };
                written.insert(purchase_code(&d));
            }
        }
        let correction = |b: &str| filings::Correction { box_id: b.into(), ..Default::default() };
        written.extend([correction("1b").code(), correction("9").code(), "ZR", "EX", "OS"]); // bank income: ZR, EX, OS
        assert_eq!(written, TAX_CODES.into());
        let excise: std::collections::BTreeSet<&str> =
            [(Some("export"), false), (Some("import"), false), (None, true), (None, false)]
                .map(|(k, z)| excise_code(k, z))
                .into();
        assert_eq!(excise, EXCISE_CODES.into());
        // Every source the ledger derives maps to an FTA source type of at most 20 characters.
        for src in [
            "invoice",
            "credit_note",
            "revenue_recognition",
            "payment",
            "refund",
            "expense",
            "expense_payment",
            "expense_recognition",
            "fixed_asset",
            "depreciation",
            "disposal",
            "journal",
            "bank",
            "stock",
            "delivery",
            "excise",
            "payroll",
            "vat_recovery",
            "bad_debt",
            "bad_debt_recovered",
        ] {
            for credit in [false, true] {
                assert!(source_type(src, credit).len() <= 20 && !source_type(src, credit).contains('_'), "{src}");
            }
        }
        assert_eq!(source_type("expense", true), "AP Credit Note");
        assert_eq!(source_type("expense_payment", true), "Cash Receipt");
        assert_eq!(source_type("revenue_recognition", false), "General Journal");
    }

    #[test]
    fn verify_reads_the_file_back() {
        let good = "CompInfoStart\r\nFalcon,,100123456700003,,,,,01-10-2026,31-12-2026,11-12-2026,Fiscenvo 1,FAFv1.0.0\r\n\
                    CompInfoEnd\r\nPurcDataStart\r\nDEWA,,05-10-2026,B1,,1,Power,100.00,5.00,SR,XXX,0.00,0.00\r\n\
                    PurcDataEnd,100.00,5.00,1\r\nSuppDataStart\r\nSuppDataEnd,0.00,0.00,0\r\nGLDataStart\r\n\
                    05-10-2026,6200,Utilities,Power,DEWA,T000001,B1,AP,100.00,0.00,100.00\r\n\
                    05-10-2026,1010,Bank,Power,DEWA,T000001,B1,AP,0.00,100.00,-100.00\r\nGLDataEnd,100.00,100.00,2,AED\r\n";
        assert!(verify(good).is_empty(), "{:?}", verify(good));
        let problems = |csv: String| -> Vec<(u64, String, String)> {
            verify(&csv)
                .iter()
                .map(|e| {
                    (
                        e["line"].as_u64().unwrap(),
                        e["field"].as_str().unwrap().into(),
                        e["error"].as_str().unwrap().into(),
                    )
                })
                .collect()
        };
        let p = |line: u64, field: &str, error: &str| (line, field.to_string(), error.to_string());
        // An amount beyond Decimal[14,2], and the footer that no longer adds up.
        assert_eq!(
            problems(good.replace("Power,100.00,5.00", "Power,1000000000000.00,5.00")),
            [p(5, "PurchaseValueAED", "too_long"), p(6, "PurchaseTotalAED", "total_mismatch")]
        );
        assert_eq!(problems(good.replace("05-10-2026,B1", "2026-10-05,B1")), [p(5, "InvoiceDate", "invalid")]);
        assert_eq!(problems(good.replace("DEWA,,", "DEWA,1001234567890123,")), [p(5, "SupplierTRN", "too_long")]);
        assert_eq!(problems(good.replace("SR,XXX,0.00", "SR,XXX,0")), [p(5, "PurchaseFCY", "invalid")]);
        assert_eq!(
            problems(good.replace(",AP,100.00,0.00,", ",AP,100.00,")),
            [p(10, "GLDataStart", "field_count"), p(12, "TotalDebit", "total_mismatch"),]
        );
        assert_eq!(
            problems(good.replace("100.00,2,AED", "100.00,3,AED")),
            [p(12, "TransactionCountTotal", "total_mismatch")]
        );
        assert_eq!(problems(good.replace("SuppDataStart\r\n", "")), [p(7, "SuppDataStart", "missing")]);
        // A counterparty literally named after a table's end marker stays a body row, not an early footer.
        assert!(verify(&good.replace("DEWA,,", "PurcDataEnd,,")).is_empty());
    }

    /// The Excise file is read back too: its listings, the stock file's dates and columns, and the footer totals.
    #[test]
    fn verify_reads_the_excise_file_back() {
        let good = "CompInfoStart\r\nFalcon,,100234567800003,,,,,01-10-2026,31-10-2026,11-12-2026,Fiscenvo 1,FAFv1.0.0\r\n\
                    CompInfoEnd\r\nPurcDataStart\r\n\
                    Gulf Imports,,02-10-2026,B1,IMP-1,1,Volt Energy,400.00,500.00,T,USD,108.92,136.15\r\n\
                    PurcDataEnd,400.00,500.00,1\r\nSuppDataStart\r\nSuppDataEnd,0.00,0.00,0\r\n\
                    GLDataStart\r\nGLDataEnd,0.00,0.00,0,AED\r\nSFStart\r\n\
                    DZ-0001,FG20,100.00,Opening stock at registration,Quantity 290,,01-01-2026,31-12-9999,Duty suspended,,JA\r\n\
                    DZ-0001,FG20,100.00,Transfer out,Quantity -200,DZ-99,06-10-2026,14-11-2026,Duty suspended,,JA\r\nSFEnd\r\n";
        assert!(verify_excise(good).is_empty(), "{:?}", verify_excise(good));
        assert!(!verify(good).is_empty(), "not a VAT file");
        let problems = |csv: String| -> Vec<(u64, String, String)> {
            verify_excise(&csv)
                .iter()
                .map(|e| {
                    (
                        e["line"].as_u64().unwrap(),
                        e["field"].as_str().unwrap().into(),
                        e["error"].as_str().unwrap().into(),
                    )
                })
                .collect()
        };
        let p = |line: u64, field: &str, error: &str| (line, field.to_string(), error.to_string());
        assert_eq!(
            problems(good.replace("DZ-99,06-10-2026", "DZ-99,2026-10-06")),
            [p(13, "TransactionDate", "invalid")]
        );
        assert_eq!(problems(good.replace(",DZ-99,", ",")), [p(13, "SFStart", "field_count")], "a missing column");
        assert_eq!(problems(good.replace("400.00,500.00,T", "400.00,500.0,T")), [p(5, "ExciseTaxValueAED", "invalid")]);
        assert_eq!(
            problems(good.replace("PurcDataEnd,400.00,500.00", "PurcDataEnd,400.00,499.99")),
            [p(6, "ExciseTaxTotalAED", "total_mismatch")]
        );
        assert_eq!(problems(good.replace("SFEnd\r\n", "")), [p(14, "SFEnd", "missing")]);
        assert_eq!(problems(good.replace(",T,USD,", ",T,USDX,")), [p(5, "FCYCode", "too_long")]);
    }

    #[test]
    fn allocation_keeps_the_reported_total() {
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        assert_eq!(allocate(d("10.01"), &[d("3.33"), d("3.33"), d("3.33")]), vec![d("3.33"), d("3.34"), d("3.34")]);
        // Four AED 0.10 lines: 0.01 VAT each when rounded per line, 0.02 on the invoice. No line goes negative.
        let four = allocate(d("0.02"), &[d("0.01"), d("0.01"), d("0.01"), d("0.01")]);
        assert_eq!(four.iter().sum::<Decimal>(), d("0.02"));
        assert!(four.iter().all(|v| !v.is_sign_negative()), "{four:?}");
        // A credit note (negative lines) keeps its sign too.
        let back = allocate(d("-0.02"), &[d("-0.01"), d("-0.01"), d("-0.01"), d("-0.01")]);
        assert!(back.iter().all(|v| !v.is_sign_positive() || v.is_zero()), "{back:?}");
        assert_eq!(allocate(d("5"), &[d("5")]), vec![d("5")]);
        assert!(allocate(d("0"), &[]).is_empty());
    }
}
