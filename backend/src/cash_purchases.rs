//! The cash payments report (docs/TAX-FILING.md "Cash payments"): the purchases dated in a range, each with how it was
//! paid and the records that show it (bank lines, payment batches, the cash account: MD 256/2026 Art. 4(3), "evidence
//! of the method of payment whenever requested by the Authority"), the value paid, or to be paid, in cash against the
//! limit of Executive Regulation Art. 54(3) and MD 256/2026 Art. 3(1), and the cash supplies of the 12 consecutive
//! months ending on the range's last day against Art. 3(2).

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::calc::round2;
use crate::company::CompanyCtx;
use crate::error::{AppError, AppResult};
use crate::expenses::{self, CASH_LIMIT, CASH_LIMIT_YEAR, StoredExpense};
use crate::io::{self, Sheet};
use crate::validate as v;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/reports/cash-purchases", get(report))
}

#[derive(Deserialize)]
struct RangeIn {
    from: String,
    to: String,
    /// `json` (default), `csv`, `xlsx` or `pdf`.
    format: Option<String>,
}

/// How a purchase was paid, from its own records: the means of a purchase paid when bought (and the bank account a
/// bank line paid it from), each payment of a bill (its day, means, amount, bank or batch reference and account), and
/// what a bill still owes and how it is to be paid.
fn evidence(e: &StoredExpense) -> String {
    let d = &e.data;
    if !e.is_bill() {
        let mut out = d.payment_method.clone().unwrap_or_else(|| "bank_transfer".into());
        if d.paid_in_cash {
            out += ", in cash";
        }
        if let Some(on) = &d.paid_at {
            out += &format!(" {on}");
        }
        if let Some(account) = &d.paid_account {
            out += &format!(" ({account})");
        }
        return out;
    }
    let mut parts: Vec<String> = d
        .paid()
        .iter()
        .map(|p| {
            let mut s = format!("{} {} {}", p.date, p.method, p.amount);
            if p.cash_funded {
                s += " (cash)";
            }
            if let Some(r) = &p.reference {
                s += &format!(" ref {r}");
            }
            if let Some(a) = p.ledger_account() {
                s += &format!(" ({a})");
            }
            s
        })
        .collect();
    let open = e.open_balance();
    if open > Decimal::ZERO {
        let how = d.intended_payment_method.as_deref().unwrap_or("not set");
        parts.push(format!("open {open}, to be paid by {how}"));
    }
    parts.join("; ")
}

/// `over_limit`: the cash limit takes its input tax; `part_cash`: the value is above the limit, the part paid in cash
/// is not (the adviser decides); `cash`: paid in cash under the limit; empty: not cash.
fn status(e: &StoredExpense) -> &'static str {
    let d = &e.data;
    if d.cash_value_aed(None) > CASH_LIMIT {
        "over_limit"
    } else if d.cash_part_paid() {
        "part_cash"
    } else if d.cash_value_aed(None) > Decimal::ZERO {
        "cash"
    } else {
        ""
    }
}

async fn report(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RangeIn>) -> AppResult<Response> {
    let day = |s: &str, f: &'static str| v::parse_date(s).ok_or_else(|| AppError::field(f, "invalid_date"));
    let (from, to) = (day(&q.from, "from")?, day(&q.to, "to")?);
    if to < from || (to - from).whole_days() > 5 * 366 {
        return Err(AppError::field("to", "out_of_range"));
    }
    let format = q.format.as_deref().unwrap_or("json");
    if !["json", "csv", "xlsx", "pdf"].contains(&format) {
        return Err(AppError::field("format", "invalid"));
    }
    // By the date of supply, which the decision reads (MD 256/2026 Art. 5); a purchase's tax point may be later.
    // shortcut: reads every purchase; select by date of supply in SQL when companies keep years of them.
    let mut all = expenses::load_range(&st, &ctx, None, None).await?;
    all.retain(|e| e.imported.is_none() && !e.data.credit_note && e.data.category != "supplier_advance");
    let windows = Box::pin(crate::filings::deferrals(&st, &ctx, None)).await?;
    // The statement is as of its end date, including its evidence and rolling total.
    for e in &mut all {
        e.deferral = windows.get(&e.id).copied();
        if let Some(payments) = &mut e.data.payments {
            payments.retain(|p| p.money_day().is_some_and(|d| d <= to));
        }
    }
    let dated = |e: &StoredExpense, a: time::Date, b: time::Date| e.data.supply_day().is_some_and(|d| a < d && d <= b);
    let mut rows: Vec<&StoredExpense> =
        all.iter().filter(|e| from.previous_day().is_some_and(|f| dated(e, f, to))).collect();
    rows.sort_by(|a, b| {
        (a.data.supply_day(), &a.data.document_number).cmp(&(b.data.supply_day(), &b.data.document_number))
    });
    let residual = Box::pin(crate::ledger::residual(&st, &ctx, &windows, &rows)).await?;
    let year_from = expenses::add_months(to, -12);
    let year_cash: Decimal = all.iter().filter(|e| dated(e, year_from, to)).map(|e| e.data.cash_value_aed(None)).sum();
    let line = |e: &StoredExpense| {
        let (d, t) = (&e.data, e.data.totals());
        let recovered = if d.tax_point().is_some_and(|day| day <= to) {
            let (a, b) = residual.recovered.get(&e.id).copied().unwrap_or_default();
            let original = if d.cash_blocked() { Decimal::ZERO } else { t.recoverable_vat_aed + a + b };
            let changes: Decimal = e
                .input_vat_changes_with(residual.of(e.id))
                .iter()
                .filter(|c| c.date <= to)
                .map(|c| c.box9 + c.box10)
                .sum();
            round2(original + changes)
        } else {
            Decimal::ZERO
        };
        // The same as `paid` for the app to show in its language: a bill's payments and what it still owes, or the
        // means of a purchase paid when bought.
        let how = if e.is_bill() {
            json!({ "payments": d.paid().iter().map(|p| json!({ "date": p.date, "method": p.method, "amount": p.amount,
                        "reference": p.reference, "account": p.ledger_account(), "cash_funded": p.cash_funded })).collect::<Vec<_>>(),
                    "open": e.open_balance(), "intended": d.intended_payment_method })
        } else {
            json!({ "method": d.payment_method.as_deref().unwrap_or("bank_transfer"), "in_cash": d.paid_in_cash,
                    "paid_at": d.paid_at, "account": d.paid_account })
        };
        json!({
            "id": e.id, "date": d.supply_date.as_ref().unwrap_or(&d.date), "supplier_name": d.supplier_name, "supplier_trn": d.supplier_trn,
            "document_number": d.document_number, "currency": d.currency, "value_aed": t.net_aed, "vat_aed": t.vat_aed,
            "recovered_vat_aed": recovered, "cash_aed": d.cash_value_aed(None),
            "paid": evidence(e), "how": how, "status": status(e),
        })
    };
    let lines: Vec<Value> = rows.iter().map(|e| line(e)).collect();
    let sum = |k: &str| lines.iter().filter_map(|l| l[k].as_str()?.parse::<Decimal>().ok()).sum::<Decimal>();
    let body = json!({
        "from": from.to_string(), "to": to.to_string(), "limit": CASH_LIMIT, "rows": lines,
        "totals": { "value_aed": round2(sum("value_aed")), "cash_aed": round2(sum("cash_aed")),
                    "blocked_vat_aed": rows.iter().map(|e| e.data.cash_blocked_vat_at(Some(to))).sum::<Decimal>() },
        // The 12 consecutive months ending on `to` (MD 256/2026 Art. 3(2)).
        "year": { "from": year_from.next_day().map(|d| d.to_string()), "to": to.to_string(), "cash_aed": round2(year_cash),
                  "limit": CASH_LIMIT_YEAR, "over": year_cash > CASH_LIMIT_YEAR },
    });
    if format == "json" {
        return Ok(Json(body).into_response());
    }
    let header = [
        "Date",
        "Supplier",
        "TRN",
        "Document",
        "Value (AED)",
        "VAT (AED)",
        "VAT recovered (AED)",
        "Paid in cash (AED)",
        "How it was paid",
        "Cash limit",
    ];
    let text = |v: &Value| v.as_str().map(str::to_string).unwrap_or_default();
    let cells: Vec<Vec<String>> = body["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            ["date", "supplier_name", "supplier_trn", "document_number", "value_aed", "vat_aed", "recovered_vat_aed"]
                .iter()
                .chain(&["cash_aed", "paid", "status"])
                .map(|k| text(&r[*k]))
                .collect()
        })
        .collect();
    let file = format!("cash-purchases-{from}-{to}.{format}");
    Ok(match format {
        "csv" => {
            let rows = cells.into_iter().map(|r| r.into_iter().map(Value::String).collect());
            io::download("text/csv; charset=utf-8", file, io::csv(&header, rows))
        }
        _ => {
            let note = format!(
                "{from} to {to} · cash supplies of the 12 months to {to}: AED {} of {CASH_LIMIT_YEAR}",
                round2(year_cash)
            );
            let sheet = Sheet {
                title: "Purchases and how they were paid".into(),
                note,
                header: header.iter().map(|h| h.to_string()).collect(),
                numeric: (0..header.len()).map(|i| (4..8).contains(&i)).collect(),
                rows: cells,
                strong: Vec::new(),
            };
            if format == "xlsx" {
                io::download(io::XLSX_TYPE, file, io::xlsx(&[sheet]))
            } else {
                let company = ctx.profile(&st.db).await?.display_name().to_string();
                let pdf = crate::reports::render_pdf(company, "Cash payments".into(), vec![sheet]).await?;
                io::download("application/pdf", file, pdf)
            }
        }
    })
}
