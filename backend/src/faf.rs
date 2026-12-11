//! FTA Audit File (FAF) for VAT, in the layout of Appendix 5 of the FTA "Requirements Document for Tax
//! Accounting Software" (October 2017): one CSV with the Company Information, Purchase Listing, Supply
//! Listing and General Ledger tables, each between its start and end marker rows, the end rows carrying
//! the totals. Purchases and supplies are the documents the VAT return of the same dates uses, so the
//! two reconcile. Sources and open points: docs/FAF.md.
use std::collections::{BTreeMap, HashMap};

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

pub const FAF_VERSION: &str = "FAFv1.0.0";

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/faf/check", get(check)).route("/api/companies/{cid}/faf", get(export))
}

#[derive(Deserialize)]
struct RangeIn {
    from: String,
    to: String,
}

/// A String[n] field: no commas (the separator) or line breaks, at most `max` characters.
fn text(s: &str, max: usize) -> String {
    s.chars().map(|c| if c == ',' || c.is_control() { ' ' } else { c }).take(max).collect::<String>().trim().to_string()
}

/// Dates are DD-MM-YYYY.
fn date(d: Date) -> String {
    format!("{:02}-{:02}-{:04}", d.day(), u8::from(d.month()), d.year())
}

fn money(d: Decimal) -> String {
    format!("{:.2}", round2(d))
}

/// FTA tax codes (Appendix 3). "OS" (out of scope) is not in the FTA list: see docs/FAF.md.
fn supply_code(category: &str) -> &'static str {
    match category {
        "S" => "SR",
        "Z" => "ZR",
        "E" => "EX",
        "AE" => "RC",
        _ => "OS",
    }
}

fn purchase_code(treatment: &str) -> &'static str {
    match treatment {
        "standard" => "SR",
        "zero" => "ZR",
        "exempt" => "EX",
        "reverse_charge" | "import_goods" => "RC",
        _ => "OS",
    }
}

fn source_type(source: &str) -> &str {
    match source {
        "invoice" => "AR",
        "payment" => "Cash Receipt",
        "refund" => "Cash Disbursement",
        "expense" => "AP",
        "journal" => "General Journal",
        "stock" => "Inventory",
        "bank" => "Cash Book",
        "payroll" => "Payroll",
        "depreciation" | "disposal" => "Fixed Assets",
        other => other,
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

struct Built {
    csv: String,
    summary: Value,
}

fn row(cells: Vec<String>) -> String {
    cells.join(",") + "\r\n"
}

async fn build(st: &AppState, ctx: &CompanyCtx, q: &RangeIn) -> AppResult<Built> {
    ctx.require(Role::Accountant)?;
    let from = v::parse_date(&q.from).ok_or_else(|| AppError::field("from", "invalid_date"))?;
    let to = v::parse_date(&q.to).ok_or_else(|| AppError::field("to", "invalid_date"))?;
    if to < from || (to - from).whole_days() > 5 * 366 {
        return Err(AppError::field("to", "out_of_range"));
    }
    let profile = ctx.profile(&st.db).await?;
    let snap: VatSnapshot = filings::vat_snapshot(st, ctx, from, to).await?;
    let mut out = String::new();

    // 1. Company information.
    out += "CompInfoStart\r\n";
    out += &row(vec![
        text(&profile.legal_name, 100),
        text(profile.legal_name_ar.as_deref().unwrap_or(""), 100),
        text(profile.trn.as_deref().unwrap_or(""), 15),
        String::new(), // TaxAgencyName
        String::new(), // TAN
        String::new(), // TaxAgentName
        String::new(), // TAAN
        date(from),
        date(to),
        date(filings::today()),
        text(concat!("Fiscenvo ", env!("CARGO_PKG_VERSION")), 100),
        FAF_VERSION.into(),
    ]);
    out += "CompInfoEnd\r\n";

    // 2. Purchase listing: one line per purchase document, by invoice date.
    let mut expenses: Vec<_> = snap.expenses.iter().collect();
    expenses.sort_by(|a, b| a.data.date.cmp(&b.data.date));
    let (mut p_net, mut p_vat, mut p_recoverable) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    out += "PurcDataStart\r\n";
    for e in &expenses {
        let d = &e.data;
        let t = d.totals();
        let foreign = d.currency != "AED";
        let sign = if d.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        (p_net, p_vat, p_recoverable) = (p_net + t.net_aed, p_vat + t.vat_aed, p_recoverable + t.recoverable_vat_aed);
        out += &row(vec![
            text(&d.supplier_name, 100),
            text(d.supplier_trn.as_deref().unwrap_or(""), 15),
            v::parse_date(&d.date).map(date).unwrap_or_else(|| "31-12-9999".into()),
            text(d.document_number.as_deref().unwrap_or(""), 50),
            String::new(), // PermitNo: customs permits are not recorded
            "1".into(),
            text(&d.description, 250),
            money(t.net_aed),
            money(t.vat_aed),
            purchase_code(&d.treatment).into(),
            if foreign { text(&d.currency, 3) } else { "XXX".into() },
            money(if foreign { sign * d.net_amount } else { Decimal::ZERO }),
            money(if foreign { sign * d.vat_amount } else { Decimal::ZERO }),
        ]);
    }
    out += &row(vec!["PurcDataEnd".into(), money(p_net), money(p_vat), expenses.len().to_string()]);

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
        let mut by_category: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, l) in doc.input.lines.iter().enumerate() {
            by_category.entry(l.tax_category.as_str()).or_default().push(i);
        }
        let mut cells: BTreeMap<usize, (Decimal, Decimal)> = BTreeMap::new();
        for (category, idx) in &by_category {
            let (taxable, tax) = t
                .breakdown
                .iter()
                .filter(|b| b.category == *category)
                .fold((Decimal::ZERO, Decimal::ZERO), |(a, b), x| (a + x.taxable, b + x.tax));
            let nets = allocate(round2(taxable * fx), &idx.iter().map(|&i| t.lines[i].net_aed).collect::<Vec<_>>());
            let vats = allocate(round2(tax * fx), &idx.iter().map(|&i| t.lines[i].tax_aed).collect::<Vec<_>>());
            for (k, &i) in idx.iter().enumerate() {
                cells.insert(i, (sign * nets[k], sign * vats[k]));
            }
        }
        for (i, l) in doc.input.lines.iter().enumerate() {
            let (net, vat) = cells.get(&i).copied().unwrap_or_default();
            (s_net, s_vat, s_count) = (s_net + net, s_vat + vat, s_count + 1);
            if ["S", "Z", "E"].contains(&l.tax_category.as_str()) {
                reported_net += net;
            }
            if l.tax_category == "S" {
                reported_vat += vat;
            }
            let export = l.tax_category == "Z" && customer.is_some_and(|c| c.address.country != "AE");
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
                money(if foreign { sign * t.lines[i].net } else { Decimal::ZERO }),
                money(if foreign { sign * t.lines[i].tax } else { Decimal::ZERO }),
            ]);
        }
    }
    out += &row(vec!["SuppDataEnd".into(), money(s_net), money(s_vat), s_count.to_string()]);

    // 4. General ledger: every posting line dated in the period, with the running balance of its
    // account (debit minus credit, opening balance included). A posting is one transaction.
    let books = Books::load(st, ctx).await?;
    let basis = ledger::settings(st, ctx).await?.basis;
    let postings = books.postings(basis);
    let names: HashMap<Uuid, String> = books
        .invoices()
        .iter()
        .filter_map(|s| Some((s.id, s.doc.customer.as_ref()?.data.name.clone())))
        .chain(books.expenses().iter().map(|e| (e.id, e.data.supplier_name.clone())))
        .collect();
    let mut balance: BTreeMap<String, Decimal> = BTreeMap::new();
    let (mut g_debit, mut g_credit, mut g_count) = (Decimal::ZERO, Decimal::ZERO, 0usize);
    let mut gl = Vec::new();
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
                    text(&l.account, 20),
                    text(&books.account(&l.account).name, 100),
                    text(&p.memo, 250),
                    text(name, 100),
                    format!("T{:06}", n + 1),
                    text(&p.reference, 50),
                    text(source_type(p.source), 20),
                    money(l.debit),
                    money(l.credit),
                    money(*b),
                ]),
            ));
        }
    }
    gl.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
    out += "GLDataStart\r\n";
    for (_, _, _, r) in &gl {
        out += r;
    }
    out += &row(vec!["GLDataEnd".into(), money(g_debit), money(g_credit), g_count.to_string(), "AED".into()]);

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
    let trial: BTreeMap<String, Decimal> =
        postings.iter().filter(|p| p.date <= to).flat_map(|p| p.lines.iter()).fold(BTreeMap::new(), |mut m, l| {
            *m.entry(l.account.clone()).or_default() += l.debit - l.credit;
            m
        });
    let payroll_hidden = ctx.role < Role::Admin
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM payroll_runs WHERE company_id = $1 AND status <> 'draft')",
        )
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    let mut warnings = Vec::new();
    if payroll_hidden {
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
    let supplies_ok = round2(reported_net) == round2(return_net) && round2(reported_vat) == round2(return_vat);
    let purchases_ok = round2(p_recoverable) == round2(return_recoverable);
    let ledger_ok = g_debit == g_credit && balance == trial;
    let summary = json!({
        "from": from.to_string(), "to": to.to_string(), "version": FAF_VERSION,
        "supplies": { "lines": s_count, "net": round2(s_net), "vat": round2(s_vat),
                      "reported_net": round2(reported_net), "reported_vat": round2(reported_vat),
                      "return_net": round2(return_net), "return_vat": round2(return_vat), "ok": supplies_ok },
        "purchases": { "lines": expenses.len(), "net": round2(p_net), "vat": round2(p_vat),
                       "recoverable_vat": round2(p_recoverable), "return_recoverable_vat": round2(return_recoverable),
                       "ok": purchases_ok },
        "ledger": { "lines": g_count, "debit": round2(g_debit), "credit": round2(g_credit), "ok": ledger_ok },
        "ok": supplies_ok && purchases_ok && ledger_ok,
        "warnings": warnings,
    });
    Ok(Built { csv: out, summary })
}

/// The validation summary only (nothing is exported).
async fn check(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RangeIn>) -> AppResult<Json<Value>> {
    Ok(Json(build(&st, &ctx, &q).await?.summary))
}

/// The file and its summary. JSON (like the WPS file) so the browser gets the name with the content.
async fn export(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RangeIn>) -> AppResult<Json<Value>> {
    let b = build(&st, &ctx, &q).await?;
    let trn = ctx.profile(&st.db).await?.trn.unwrap_or_else(|| "FAF".into());
    let name = format!("{trn}_FAF_{}_{}.csv", q.from.trim(), q.to.trim());
    ctx.audit(&st.db, "faf.exported", json!({ "from": q.from, "to": q.to, "ok": b.summary["ok"] })).await;
    Ok(Json(json!({ "name": name, "content": b.csv, "summary": b.summary })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_follow_the_format() {
        assert_eq!(text("Oasis, Retail\nLLC", 100), "Oasis  Retail LLC");
        assert_eq!(text("abcdef", 3), "abc");
        assert_eq!(date(Date::from_calendar_date(2026, time::Month::March, 5).unwrap()), "05-03-2026");
        assert_eq!(money(Decimal::new(12345, 3)), "12.35");
        assert_eq!(supply_code("S"), "SR");
        assert_eq!(purchase_code("import_goods"), "RC");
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
