//! The cash-flow forecast (B152, docs/REPORTS.md "Cash-flow forecast"): from today's cash and bank balances, the money
//! expected in and out week by week (13 weeks) or month by month (6 months): open invoices by their due date (or moved
//! by the customer's average days late), open bills by theirs, recurring invoices and bills, approved payroll and the
//! months to come at the last run's net, VAT, excise and Corporate Tax assessed and the VAT of periods not filed yet,
//! loan instalments, cheques waiting to clear, what the books already hold for a coming day, and what-if items of the
//! user's (optionally a named scenario). It names the first period that ends below zero or below the low-balance alert.
//! Nothing here posts to the books.

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, invoices};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "forecast_items.data",
        aad: "forecast_items",
        select: "SELECT id, data FROM forecast_items WHERE company_id = $1",
        update: "UPDATE forecast_items SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "forecast_settings.data",
        aad: "forecast_settings",
        select: "SELECT company_id AS id, data FROM forecast_settings WHERE company_id = $1",
        update: "UPDATE forecast_settings SET data = $2 WHERE company_id = $1",
    },
];

/// A what-if entry of the forecast: money expected in (positive) or out (negative) on `date`, optionally only in a named
/// scenario; or, with `document_id`, the date an open invoice or bill is now expected to be paid instead of its due date.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ItemData {
    pub date: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<Decimal>,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scenario: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<Uuid>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Alert when a period closes below this balance (AED).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_balance: Option<Decimal>,
}

/// One expected movement of cash in AED (money in positive).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Flow {
    #[serde(serialize_with = "ymd")]
    pub date: Date,
    pub amount: Decimal,
    /// `receivable`, `payable`, `recurring`, `payroll`, `tax`, `loan`, `cheque`, `booked` or `manual`.
    pub source: &'static str,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
}

fn ymd<S: serde::Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(d)
}

/// A week or month of the forecast.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Period {
    #[serde(serialize_with = "ymd")]
    pub start: Date,
    #[serde(serialize_with = "ymd")]
    pub end: Date,
    pub opening: Decimal,
    pub inflows: Decimal,
    pub outflows: Decimal,
    pub closing: Decimal,
    /// In and out by source.
    pub by_source: BTreeMap<&'static str, Decimal>,
}

/// The periods from `today`: `weeks` of seven days, or `months` calendar months (the first from today to its end).
pub fn periods(today: Date, weeks: Option<u32>, months: Option<u32>) -> Vec<(Date, Date)> {
    match months {
        Some(n) => {
            let mut out = Vec::new();
            let mut start = today;
            for _ in 0..n {
                let (_, end) = crate::payroll::month_bounds(start);
                out.push((start, end));
                start = end + Duration::DAY;
            }
            out
        }
        None => (0..weeks.unwrap_or(13))
            .map(|k| (today + Duration::days(7 * k as i64), today + Duration::days(7 * k as i64 + 6)))
            .collect(),
    }
}

/// Puts the flows in their periods (anything before the first in the first) from `opening`: each period's in, out and
/// closing balance.
pub fn roll(opening: Decimal, periods: &[(Date, Date)], flows: &[Flow]) -> Vec<Period> {
    let mut balance = opening;
    periods
        .iter()
        .enumerate()
        .map(|(k, (start, end))| {
            let mine = flows.iter().filter(|f| (k == 0 || f.date >= *start) && f.date <= *end);
            let (mut inflows, mut outflows, mut by_source) = (Decimal::ZERO, Decimal::ZERO, BTreeMap::new());
            for f in mine {
                if f.amount >= Decimal::ZERO {
                    inflows += f.amount;
                } else {
                    outflows -= f.amount;
                }
                *by_source.entry(f.source).or_insert(Decimal::ZERO) += f.amount;
            }
            let p = Period {
                start: *start,
                end: *end,
                opening: balance,
                inflows,
                outflows,
                closing: balance + inflows - outflows,
                by_source,
            };
            balance = p.closing;
            p
        })
        .collect()
}

/// The average days a customer paid its invoices after their due date, from those paid in full.
fn days_late(all: &[invoices::Stored], today: Date) -> HashMap<Uuid, i64> {
    let mut sums: HashMap<Uuid, (i64, i64)> = HashMap::new();
    for s in all.iter().filter(|s| s.issued() && s.kind == "invoice" && s.imported.is_none()) {
        let t = s.doc.totals();
        // The last fils: retention released since the invoice was due is not paid late against the invoice's own date.
        let (Some(c), Some(due)) = (s.doc.input.customer_id, s.doc.due_on(Decimal::new(1, 2), today)) else {
            continue;
        };
        let paid = s.doc.payments.iter().filter_map(|p| v::parse_date(&p.date)).max();
        if let (true, Some(paid)) = (t.due.is_zero() && !t.paid.is_zero(), paid.filter(|d| *d <= today)) {
            let e = sums.entry(c).or_default();
            *e = (e.0 + (paid - due).whole_days().max(0), e.1 + 1);
        }
    }
    sums.into_iter().map(|(c, (days, n))| (c, days / n)).collect()
}

/// What an invoice asks for and since when: what is due today, then each release of its retention on its later day.
pub(crate) fn asked(s: &invoices::Stored, today: Date) -> Vec<(Option<Date>, Decimal)> {
    let due = s.doc.totals_on(today).due;
    let mut out = vec![(s.doc.due_on(due, today), due)];
    let releases = s.doc.retention_events.iter().filter(|e| e.kind == "release");
    let mut later: Vec<Date> = releases.filter_map(|e| v::parse_date(&e.date)).filter(|d| *d > today).collect();
    later.sort();
    later.dedup();
    let mut before = due;
    for day in later {
        let due = s.doc.totals_on(day).due;
        out.push((Some(day), due - before));
        before = due;
    }
    out.retain(|(_, amount)| !amount.is_zero());
    out
}

/// What bank lines and journals already entered for coming days pay, by the plan it is of (`give_way`): `payroll`, `loan`
/// or the tax's kind.
type Ahead = HashMap<&'static str, Decimal>;

/// The same cash accounts as the cash-flow statement. Recorded future payments
/// reduce the document's open amount, so include their cash legs on their own dates.
/// `linked`: the bank lines whose loan or tax return already counts them as paid.
fn recorded_cash(
    ctx: &CompanyCtx,
    books: &crate::ledger::Books,
    linked: &HashSet<Uuid>,
    (today, to): (Date, Date),
) -> (Decimal, Vec<Flow>, Ahead) {
    use crate::access::Area;
    use crate::ledger::acct;
    let (mut opening, mut recorded, mut ahead) = (Decimal::ZERO, Vec::new(), Ahead::new());
    let seen = |area| ctx.reaches(area, false);
    for p in books.postings(crate::ledger::Basis::Accrual).into_iter().filter(|p| p.date <= to) {
        let accounts: Vec<_> = p.lines.iter().map(|l| (books.account(&l.account), l.debit - l.credit)).collect();
        let amount: Decimal = accounts.iter().filter(|(a, _)| a.is_cash()).map(|x| x.1).sum();
        if p.date <= today {
            opening += amount;
        } else if !amount.is_zero() {
            let source = match p.source {
                "payment" | "refund" | "deposit" => seen(Area::Sales).then_some("receivable"),
                "expense" | "expense_payment" => seen(Area::Purchases).then_some("payable"),
                "payroll" => ctx.payroll_totals.then_some("payroll"),
                "bank" => seen(Area::Bank).then_some("booked"),
                // The reversal of today's closing rates moves no money.
                "fx_revaluation" => None,
                _ => seen(Area::Accounting).then_some("booked"),
            };
            let Some(source) = source else { continue };
            if source == "booked" && !p.source_id.is_some_and(|id| linked.contains(&id)) {
                let debt =
                    |a: &crate::ledger::Account| matches!(a.role, Some(acct::BORROWINGS | acct::ACCRUED_INTEREST));
                let loan = accounts.iter().any(|(a, x)| debt(a) && *x > Decimal::ZERO);
                for (a, x) in &accounts {
                    let plan = match a.code.as_str() {
                        acct::SALARIES_PAYABLE => "payroll",
                        acct::VAT_OUTPUT => "vat",
                        acct::EXCISE_PAYABLE => "excise",
                        acct::CORPORATE_TAX_PAYABLE => "ct",
                        _ if loan && (debt(a) || a.role == Some(acct::INTEREST_EXPENSE)) => "loan",
                        _ => continue,
                    };
                    *ahead.entry(plan).or_default() += *x;
                }
            }
            // Only a remaining open balance can be moved to a promised date.
            recorded.push(Flow { date: p.date, amount, source, label: p.memo, id: None });
        }
    }
    (opening, recorded, ahead)
}

/// The planned payments a payment already entered for a coming day (`paid`) stands for, earliest first: it has its own
/// flow, so they keep only what it leaves of them.
fn give_way(plan: &mut [Flow], paid: Option<&Decimal>) {
    let mut left = paid.copied().unwrap_or_default().max(Decimal::ZERO);
    plan.sort_by_key(|f| f.date);
    for f in plan.iter_mut().filter(|f| f.amount < Decimal::ZERO) {
        let covered = left.min(-f.amount);
        f.amount += covered;
        left -= covered;
    }
}

/// A cheque recorded without its document (`amount`, signed) is the money of the open documents of its party, earliest
/// first, then of its recurring ones not made yet, nearest to the cheque's day (`on`; none for a cheque after the
/// forecast, whose run is after it too): they keep only what it does not cover, or the same money would count twice.
/// `parties` has the flows' parties by their place in `flows`.
fn cover(
    flows: &mut [Flow],
    parties: &HashMap<usize, (Option<Uuid>, String)>,
    (contact, name): (Option<Uuid>, &str),
    on: Option<Date>,
    amount: Decimal,
) {
    let source = if amount > Decimal::ZERO { "receivable" } else { "payable" };
    let mut open: Vec<&mut Flow> = flows
        .iter_mut()
        .enumerate()
        .filter(|(_, f)| f.source == source || (f.source == "recurring" && on.is_some()))
        .filter(|(_, f)| f.amount.is_sign_positive() == amount.is_sign_positive())
        .filter(|(i, _)| {
            parties.get(i).is_some_and(|(c, n)| match (contact, c) {
                (Some(a), Some(b)) => a == *b,
                _ => n == name,
            })
        })
        .map(|(_, f)| f)
        .collect();
    open.sort_by_key(|f| {
        let away = on.filter(|_| f.source == "recurring").map(|d| (f.date - d).whole_days().abs());
        (away, f.date)
    });
    let mut left = amount.abs();
    for f in open {
        let covered = left.min(f.amount.abs());
        left -= covered;
        f.amount -= if amount > Decimal::ZERO { covered } else { -covered };
    }
}

/// Every expected movement from `today` to `to` (what is overdue comes in or goes out today).
async fn flows(
    st: &AppState,
    ctx: &CompanyCtx,
    q: &ForecastQuery,
    today: Date,
    to: Date,
) -> AppResult<(Decimal, Vec<Flow>)> {
    let books = crate::ledger::Books::load(st, ctx).await?;
    let bank = ctx.reaches(crate::access::Area::Bank, false);
    let tax = ctx.reaches(crate::access::Area::Tax, false);
    let returns = if tax { crate::tax_account::load(&st.db, ctx).await? } else { Vec::new() };
    let mut linked = if bank { crate::bank::facility_line_ids(st, ctx).await? } else { HashSet::new() };
    linked.extend(returns.iter().filter_map(|e| e.bank_tx_id));
    let (opening, mut out, ahead) = recorded_cash(ctx, &books, &linked, (today, to));
    // Whose AED document each flow is (contact and name, by its place in `out`), for the cheques recorded without one.
    let mut parties: HashMap<usize, (Option<Uuid>, String)> = HashMap::new();
    let items = load_items(st, ctx).await?;
    let moved: HashMap<Uuid, Date> =
        items.iter().filter_map(|(_, i)| Some((i.document_id?, v::parse_date(&i.date)?))).collect();
    let at = |id: Uuid, due: Option<Date>, late: i64| {
        moved.get(&id).copied().unwrap_or_else(|| due.map_or(today, |d| d + Duration::days(late))).max(today)
    };
    if ctx.reaches(crate::access::Area::Sales, false) {
        let all = books.invoices();
        let late = if q.delay { days_late(all, today) } else { HashMap::new() };
        for s in all.iter().filter(|s| s.issued() && ["invoice", "credit_note"].contains(&s.kind.as_str())) {
            let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
            let lateness = s.doc.input.customer_id.and_then(|c| late.get(&c)).copied().unwrap_or(0);
            let who = s.doc.customer.as_ref().map(|c| c.data.name.clone()).unwrap_or_default();
            for (due, amount) in asked(s, today) {
                if s.doc.input.currency == "AED" {
                    parties.insert(out.len(), (s.doc.input.customer_id, v::fold(&who)));
                }
                out.push(Flow {
                    date: at(s.id, due, lateness),
                    amount: sign * round2(amount * s.doc.fx()),
                    source: "receivable",
                    label: format!("{} {who}", s.number.clone().unwrap_or_default()),
                    id: Some(s.id),
                });
            }
        }
    }
    if ctx.reaches(crate::access::Area::Purchases, false) {
        // Count each sent transfer once, net of its credits. The open balances already
        // exclude allocations settled by earlier bank matches and non-cash set-offs.
        let mut sent = std::collections::HashSet::new();
        if ctx.reaches(crate::access::Area::Bank, false) {
            let open: HashMap<_, _> = books
                .expenses()
                .iter()
                .filter(|e| e.booked() && e.is_bill())
                .map(|e| (e.id, e.open_balance().max(Decimal::ZERO)))
                .collect();
            for batch in crate::supplier_payments::sent_batches(st, ctx).await? {
                if batch.data.method == "cheque" {
                    continue;
                }
                let date = v::parse_date(&batch.data.execution_date).unwrap_or(today).max(today);
                for transfer in crate::supplier_payments::transfers(&batch.data.items) {
                    if transfer.amount.is_zero() {
                        continue;
                    }
                    let mut net = Decimal::ZERO;
                    for item in &transfer.items {
                        let amount = open.get(&item.expense_id).copied().unwrap_or_default().min(item.amount.abs());
                        if item.amount.is_sign_negative() {
                            net -= amount;
                        } else {
                            sent.insert(item.expense_id);
                            net += amount;
                        }
                    }
                    if net > Decimal::ZERO {
                        out.push(Flow {
                            date,
                            amount: -round2(net * batch.data.rate),
                            source: "payable",
                            label: format!("{} {}", batch.number, transfer.items[0].supplier_name),
                            id: None,
                        });
                    }
                }
            }
        }
        for e in books.expenses() {
            if sent.contains(&e.id) || !e.is_bill() || !e.booked() || e.data.credit_note {
                continue;
            }
            let open = e.open_balance();
            if open <= Decimal::ZERO {
                continue;
            }
            let due = e.data.due_date.as_deref().and_then(v::parse_date);
            if e.data.currency == "AED" {
                parties.insert(out.len(), (e.data.supplier_id, v::fold(&e.data.supplier_name)));
            }
            out.push(Flow {
                date: at(e.id, due, 0),
                amount: -round2(open * e.data.fx()),
                source: "payable",
                label: format!("{} {}", e.data.supplier_name, e.data.document_number.clone().unwrap_or_default()),
                id: Some(e.id),
            });
        }
    }
    if ctx.reaches(crate::access::Area::Sales, false) && ctx.reaches(crate::access::Area::Purchases, false) {
        let terms = ctx.profile(&st.db).await?.payment_terms_days;
        for (date, amount, label, party) in crate::sales::forecast(st, ctx, to, terms).await? {
            if let Some((contact, name)) = party {
                parties.insert(out.len(), (contact, v::fold(&name)));
            }
            out.push(Flow { date: date.max(today), amount, source: "recurring", label, id: None });
        }
    }
    let (runs, last) = crate::payroll::forecast(st, ctx).await?;
    let plan = |(date, net, label): (Date, Decimal, String), source| Flow {
        date: date.max(today),
        amount: -net,
        source,
        label,
        id: None,
    };
    let mut pay: Vec<Flow> = runs.into_iter().map(|x| plan(x, "payroll")).collect();
    // The months to come at the latest run's net, paid on the 1st of the next month (Ministerial Resolution 340/2026).
    // Only months after the latest approved or paid regular run: none of them has a run of its own to count twice.
    if let Some((month, net)) = last {
        let mut m = crate::sales::add_months(month, 1).unwrap_or(to);
        while let Some(day) = crate::payroll::month_bounds(m).1.next_day().filter(|d| *d <= to) {
            if day >= today {
                pay.push(plan((day, net, format!("Payroll {} (estimate)", &m.to_string()[..7])), "payroll"));
            }
            m = crate::sales::add_months(m, 1).unwrap_or(to);
        }
    }
    give_way(&mut pay, ahead.get("payroll"));
    out.extend(pay);
    if tax {
        out.extend(taxes(st, ctx, &returns, &ahead, today, to).await?);
    }
    if bank {
        let instalments = crate::facilities::instalments(st, ctx, today, to).await?;
        let mut loans: Vec<Flow> = instalments.into_iter().map(|x| plan(x, "loan")).collect();
        give_way(&mut loans, ahead.get("loan"));
        out.extend(loans);
        // shortcut: cheques in another currency are left out (their AED depends on the documents they pay); count them
        // in AED when such cheques become common.
        for c in
            crate::cheques::open_for_forecast(st, ctx).await?.into_iter().filter(|c| !c.by_hand && c.currency == "AED")
        {
            let amount = if c.incoming { c.amount } else { -c.amount };
            if c.unallocated {
                let on = Some(c.cheque_date.max(today)).filter(|d| *d <= to);
                cover(&mut out, &parties, (c.contact_id, &v::fold(&c.party)), on, amount);
            }
            let label = format!("Cheque {} {}", c.number, c.party);
            out.push(Flow { date: c.cheque_date.max(today), amount, source: "cheque", label, id: Some(c.id) });
        }
    }
    for (id, i) in items.iter().filter(|(_, i)| i.document_id.is_none()) {
        let in_scenario = i.scenario.as_ref().is_none_or(|s| q.scenario.as_ref() == Some(s));
        if let (true, Some(date), Some(amount)) = (in_scenario, v::parse_date(&i.date), i.amount) {
            out.push(Flow {
                date: date.max(today),
                amount,
                source: "manual",
                label: i.description.clone(),
                id: Some(*id),
            });
        }
    }
    out.retain(|f| f.date <= to && !f.amount.is_zero());
    out.sort_by(|a, b| a.date.cmp(&b.date).then(b.amount.cmp(&a.amount)));
    Ok((opening, out))
}

/// Tax the FTA will collect: what assessed returns still owe by their due dates (VAT, excise, Corporate Tax), and the
/// VAT of the periods not filed yet whose return falls due in the horizon (VAT Executive Regulation Art. 64:
/// payable 28 days after the period).
async fn taxes(
    st: &AppState,
    ctx: &CompanyCtx,
    returns: &[crate::tax_account::Entry],
    ahead: &Ahead,
    today: Date,
    to: Date,
) -> AppResult<Vec<Flow>> {
    let account = crate::tax_account::compute(returns, today);
    let mut owed: HashMap<&str, Vec<Flow>> = HashMap::new();
    for o in account.obligations.iter().filter(|o| o.outstanding > Decimal::ZERO) {
        let label = format!("{} return to {}", o.kind.to_uppercase(), o.period_end);
        let flow = Flow { date: o.due.max(today), amount: -o.outstanding, source: "tax", label, id: None };
        owed.entry(&o.kind).or_default().push(flow);
    }
    let left = |owed: HashMap<&str, Vec<Flow>>| {
        let each = owed.into_iter().flat_map(|(kind, mut flows)| {
            give_way(&mut flows, ahead.get(kind));
            flows
        });
        each.collect()
    };
    let Some(cal) = crate::filings::settings(&st.db, ctx.id).await? else { return Ok(left(owed)) };
    // VAT ER Art. 12: only the representative pays for a full group period. A member that
    // joined or left within the period still has a return of its own for the remaining days (`filings::own_days`).
    let membership = crate::vat_group::Membership::load(st, ctx).await?;
    let mut day = crate::filings::vat_period(&cal, today - Duration::days(120)).start;
    while day <= to {
        let p = crate::filings::vat_period(&cal, day);
        let assessed = account.obligation("vat", p.start).is_some();
        if let Some(days) = membership.own(&p, &cal.holidays)?
            && days.due >= today
            && days.due <= to
            && !assessed
            && p.start <= today
            && cal.registered(p.start)
        {
            let payable = crate::filings::forecast_vat(st, ctx, p).await?;
            if payable > Decimal::ZERO {
                let label = format!("VAT return to {} (as it stands)", days.end);
                let flow = Flow { date: days.due, amount: -payable, source: "tax", label, id: None };
                owed.entry("vat").or_default().push(flow);
            }
        }
        day = p.end + Duration::DAY;
    }
    Ok(left(owed))
}

async fn load_items(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, ItemData)>> {
    let rows = sqlx::query("SELECT id, data FROM forecast_items WHERE company_id = $1 ORDER BY created_at")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok((id, open_doc(&ctx.dek, "forecast_items", id, r.get::<Vec<u8>, _>("data").as_slice())?))
        })
        .collect()
}

pub async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let row: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM forecast_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    row.map(|d| open_doc(&ctx.dek, "forecast_settings", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ForecastQuery {
    pub weeks: Option<u32>,
    pub months: Option<u32>,
    /// Open invoices paid as late as their customer usually pays.
    pub delay: bool,
    /// Include the what-if items of this scenario.
    pub scenario: Option<String>,
    pub format: Option<String>,
}

/// A forecast: from the opening balance, each period, the flows, the scenarios there are and the alert.
pub struct Forecast {
    pub as_of: Date,
    pub opening: Decimal,
    pub periods: Vec<Period>,
    pub flows: Vec<Flow>,
    pub scenarios: Vec<String>,
    pub low_balance: Option<Decimal>,
}

impl Forecast {
    /// The first period that closes below `limit`.
    pub fn below(&self, limit: Decimal) -> Option<&Period> {
        self.periods.iter().find(|p| p.closing < limit)
    }

    /// As JSON, with the first period below zero (`shortfall`) and below the low-balance alert (`low`).
    pub fn json(&self, q: &ForecastQuery) -> Value {
        let start = |p: Option<&Period>| p.map(|p| p.start.to_string());
        json!({
            "as_of": self.as_of.to_string(), "opening": self.opening, "periods": self.periods, "flows": self.flows,
            "scenarios": self.scenarios, "scenario": q.scenario, "delay": q.delay, "low_balance": self.low_balance,
            "shortfall": start(self.below(Decimal::ZERO)), "low": start(self.low_balance.and_then(|l| self.below(l))),
            "lowest": self.periods.iter().map(|p| p.closing).min(),
        })
    }
}

pub async fn forecast(st: &AppState, ctx: &CompanyCtx, q: &ForecastQuery) -> AppResult<Forecast> {
    if q.weeks.is_some_and(|w| !(1..=26).contains(&w)) {
        return Err(AppError::field("weeks", "out_of_range"));
    }
    if q.months.is_some_and(|m| !(1..=12).contains(&m)) {
        return Err(AppError::field("months", "out_of_range"));
    }
    let today = crate::filings::today();
    let periods = periods(today, q.weeks, q.months);
    let to = periods.last().map_or(today, |p| p.1);
    let (opening, flows) = flows(st, ctx, q, today, to).await?;
    let mut scenarios: Vec<String> = load_items(st, ctx).await?.into_iter().filter_map(|(_, i)| i.scenario).collect();
    scenarios.sort();
    scenarios.dedup();
    Ok(Forecast {
        as_of: today,
        periods: roll(opening, &periods, &flows),
        opening,
        flows,
        scenarios,
        low_balance: settings(st, ctx).await?.low_balance,
    })
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/ledger/reports/cash-forecast", get(report))
        .route("/api/companies/{cid}/ledger/forecast-items", get(list_items).post(create_item))
        .route("/api/companies/{cid}/ledger/forecast-items/{id}", put(update_item).delete(delete_item))
        .route("/api/companies/{cid}/ledger/forecast-settings", get(get_settings).put(put_settings))
}

async fn report(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ForecastQuery>) -> AppResult<Response> {
    let f = forecast(&st, &ctx, &q).await?;
    let Some(format) = q.format.as_deref() else { return Ok(Json(f.json(&q)).into_response()) };
    ctx.audit(&st.db, "cash_forecast.exported", json!({ "format": format })).await;
    let payroll = crate::payroll::left_out(&st, &ctx).await?;
    crate::io::table(
        format,
        &format!("cash-forecast-{}", f.as_of),
        "Cash-flow forecast",
        vec![format!("As at {}, AED{payroll}", f.as_of), format!("Opening balance {}", round2(f.opening))],
        ["From", "To", "Opening", "In", "Out", "Closing"].map(String::from).to_vec(),
        sheet_rows(&f.periods),
    )
    .await
}

/// The forecast's periods as table rows (the downloads and the report pack's sheet).
pub fn sheet_rows(periods: &[Period]) -> Vec<Vec<String>> {
    periods
        .iter()
        .map(|p| {
            [p.start.to_string(), p.end.to_string()]
                .into_iter()
                .chain([p.opening, p.inflows, p.outflows, p.closing].map(|d| round2(d).to_string()))
                .collect()
        })
        .collect()
}

async fn list_items(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let seen = v::versions(&st.db, "forecast_items", ctx.id).await?;
    let row = |(id, i): &(Uuid, ItemData)| {
        let mut out = item_json(*id, i);
        out["updated_at"] = json!(seen.get(id));
        out
    };
    Ok(Json(load_items(&st, &ctx).await?.iter().map(row).collect()))
}

fn item_json(id: Uuid, i: &ItemData) -> Value {
    let mut v = serde_json::to_value(i).expect("item serialises");
    v["id"] = json!(id);
    v
}

fn checked(mut i: ItemData) -> AppResult<ItemData> {
    i.description = i.description.trim().to_string();
    i.scenario = i.scenario.take().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut e = Errors::default();
    if v::parse_date(&i.date).is_none() {
        e.add("date", "invalid_date");
    }
    e.text("description", &i.description, 1, 200);
    e.opt_text("scenario", &i.scenario, 60);
    match (i.amount, i.document_id) {
        (Some(a), None) => {
            if a.is_zero() {
                e.add("amount", "out_of_range");
            }
            e.decimal("amount", a.abs(), Decimal::ZERO, Decimal::from(1_000_000_000), 2);
        }
        (None, Some(_)) => {}
        _ => e.add("amount", "required"),
    }
    e.finish()?;
    Ok(i)
}

/// A moved date names one of the company's open documents: an issued invoice or credit note, or a booked bill.
async fn check_document(st: &AppState, ctx: &CompanyCtx, i: &ItemData) -> AppResult<()> {
    let Some(id) = i.document_id else { return Ok(()) };
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM invoices WHERE id = $1 AND company_id = $2 AND status = 'issued') \
         OR EXISTS (SELECT 1 FROM expenses WHERE id = $1 AND company_id = $2)",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    if exists { Ok(()) } else { Err(AppError::field("document_id", "invalid")) }
}

async fn create_item(State(st): State<AppState>, ctx: CompanyCtx, Input(i): Input<ItemData>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let i = checked(i)?;
    check_document(&st, &ctx, &i).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM forecast_items WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if count >= 500 {
        return Err(AppError::conflict("too_many", "At most 500 forecast items: delete old ones first"));
    }
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    // A document's date is moved once: the new date replaces an earlier one.
    if let Some(doc) = i.document_id {
        for (old, item) in load_items(&st, &ctx).await? {
            if item.document_id == Some(doc) {
                sqlx::query("DELETE FROM forecast_items WHERE id = $1 AND company_id = $2")
                    .bind(old)
                    .bind(ctx.id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    sqlx::query("INSERT INTO forecast_items (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "forecast_items", id, &i))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "cash_forecast.item_created", json!({ "item_id": id })).await;
    Ok((StatusCode::CREATED, Json(item_json(id, &i))).into_response())
}

async fn update_item(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(i, seen): Edit<ItemData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let i = checked(i)?;
    check_document(&st, &ctx, &i).await?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "forecast_items", ctx.id, id, seen).await?;
    sqlx::query("UPDATE forecast_items SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "forecast_items", id, &i))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "cash_forecast.item_updated", json!({ "item_id": id })).await;
    Ok(Json(item_json(id, &i)))
}

async fn delete_item(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let done = sqlx::query("DELETE FROM forecast_items WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "cash_forecast.item_deleted", json!({ "item_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    Ok(Json(settings(&st, &ctx).await?))
}

/// The low-balance alert (an owner's or admin's policy): the dashboard warns when the forecast falls below it.
async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(s): Input<Settings>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    if let Some(l) = s.low_balance {
        let mut e = Errors::default();
        e.decimal("low_balance", l, Decimal::ZERO, Decimal::from(1_000_000_000), 2);
        e.finish()?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO forecast_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "forecast_settings", ctx.id, &s))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "cash_forecast.settings_updated", json!({})).await;
    Ok(Json(s))
}

/// The dashboard's notice (`filings::overview_data`): the 13-week forecast falls below the low-balance alert, or below
/// zero, in the week named.
pub async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    if settings(st, ctx).await?.low_balance.is_none() {
        return Ok(Vec::new());
    }
    let f = forecast(st, ctx, &ForecastQuery::default()).await?;
    let Some(p) = f.low_balance.and_then(|l| f.below(l)) else { return Ok(Vec::new()) };
    let below_zero = p.closing < Decimal::ZERO;
    Ok(vec![json!({ "code": "cash_low", "date": p.start.to_string(), "n": round2(p.closing).to_string(),
                    "tone": if below_zero { "danger" } else { "warn" }, "key": format!("cash_low:{}", p.start),
                    "href": format!("/c/{}/reports/forecast", ctx.id) })])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// Rent of 10,000 on the 4th of January to March: a cheque for March takes March's run. The landlord's open bill
    /// comes before its runs, another party's never, and a cheque after the forecast takes none of them.
    #[test]
    fn a_cheque_covers_the_nearest_run_of_its_party() {
        let day = |m: time::Month, d: u8| Date::from_calendar_date(2027, m, d).unwrap();
        use time::Month::{February, January, March};
        let flow = |date: Date, source: &'static str| Flow {
            date,
            amount: d("-10000"),
            source,
            label: String::new(),
            id: None,
        };
        let covered = |open_bill: bool, party: &str, on: Option<Date>, amount: &str| {
            let mut flows: Vec<Flow> = [January, February, March].map(|m| flow(day(m, 4), "recurring")).into();
            if open_bill {
                flows.push(flow(day(February, 20), "payable"));
            }
            let parties = (0..flows.len()).map(|i| (i, (None, "marina towers".to_string()))).collect();
            cover(&mut flows, &parties, (None, party), on, d(amount));
            flows.iter().map(|f| f.amount).collect::<Vec<_>>()
        };
        let (full, none) = (d("-10000"), d("0"));
        let march = Some(day(March, 5));
        assert_eq!(covered(false, "marina towers", march, "-10000"), [full, full, none]);
        assert_eq!(covered(false, "marina towers", march, "-15000"), [full, d("-5000"), none]);
        assert_eq!(covered(true, "marina towers", march, "-10000"), [full, full, full, none]);
        assert_eq!(covered(false, "gulf supplies", march, "-10000"), [full; 3]);
        assert_eq!(covered(false, "marina towers", march, "10000"), [full; 3], "money in covers no bill");
        assert_eq!(covered(false, "marina towers", None, "-10000"), [full; 3]);
    }

    /// 1,500 entered ahead for two instalments of 1,000: the second keeps 500. Money in, or nothing entered, leaves the plan.
    #[test]
    fn a_payment_entered_ahead_takes_the_place_of_its_plan() {
        let day = |m: u8| Date::from_calendar_date(2027, time::Month::try_from(m).unwrap(), 10).unwrap();
        let left = |paid: Option<&str>| {
            let loan =
                |m: u8| Flow { date: day(m), amount: d("-1000"), source: "loan", label: String::new(), id: None };
            let mut plan = vec![loan(2), loan(1)];
            give_way(&mut plan, paid.map(d).as_ref());
            plan.into_iter().map(|f| f.amount).collect::<Vec<_>>()
        };
        assert_eq!(left(Some("1500")), [d("0"), d("-500")]);
        assert_eq!(left(Some("5000")), [d("0"), d("0")]);
        assert_eq!(left(Some("-1000")), [d("-1000"), d("-1000")]);
        assert_eq!(left(None), [d("-1000"), d("-1000")]);
    }

    #[test]
    fn a_receipt_delayed_changes_the_balances_after_it_and_names_the_shortfall() {
        // Balance 50,000; invoice 10,000 due in week 2; bill 30,000 in week 3; rent 5,000 a month; payroll 20,000 at the
        // month end (the acceptance scenario of B152).
        let today = Date::from_calendar_date(2027, time::Month::January, 4).unwrap();
        let p = periods(today, Some(13), None);
        assert_eq!((p[0], p[12].1), ((today, today + Duration::days(6)), today + Duration::days(90)));
        let flow = |days: i64, amount: &str, source: &'static str| Flow {
            date: today + Duration::days(days),
            amount: d(amount),
            source,
            label: String::new(),
            id: None,
        };
        let mut flows = vec![
            flow(8, "10000", "receivable"),
            flow(15, "-30000", "payable"),
            flow(0, "-5000", "recurring"),
            flow(28, "-5000", "recurring"),
            flow(28, "-20000", "payroll"),
        ];
        let rolled = roll(d("50000"), &p, &flows);
        let closing: Vec<Decimal> = rolled.iter().take(5).map(|r| r.closing).collect();
        assert_eq!(closing, [d("45000"), d("55000"), d("25000"), d("25000"), d("0")]);
        assert_eq!(rolled[1].by_source[&"receivable"], d("10000"));
        // The receipt three weeks later: weeks 2 to 4 are 10,000 lower, the first below zero is week 3.
        flows[0].date = today + Duration::days(29);
        let late = roll(d("50000"), &p, &flows);
        let closing: Vec<Decimal> = late.iter().take(5).map(|r| r.closing).collect();
        assert_eq!(closing, [d("45000"), d("45000"), d("15000"), d("15000"), d("0")]);
        assert_eq!(late.iter().find(|r| r.closing < d("20000")).map(|r| r.start), Some(today + Duration::days(14)));
        // Six months: the first runs from today to the month's end.
        let m = periods(today, None, Some(6));
        assert_eq!(
            (m[0].1.to_string(), m[1].0.to_string(), m[5].1.to_string()),
            ("2027-01-31".into(), "2027-02-01".into(), "2027-06-30".into())
        );
    }
}
