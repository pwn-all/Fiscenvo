//! Voluntary disclosures (docs/TAX-FILING.md "Voluntary disclosures"): the correction of a filed VAT, Excise or
//! Corporate Tax return, prepared from its approved figures (or the last disclosure's), approved, and recorded as
//! submitted on EmaraTax with the FTA's reference. Filing stays manual: there is no EmaraTax API.
//!
//! - Above AED 10,000 of tax difference for one return, the error goes to the FTA by disclosure within 20 Business Days
//!   of the day it was found (Executive Regulation of the Tax Procedures Law, Cabinet Decision 74/2023 as amended by
//!   17/2026, Art. 10(1)); errors with no difference in tax but supplies moved between emirates, or zero-rated or
//!   exempt supplies misreported, too (FTA Decision 8/2024).
//! - The penalty: 1% of the Tax Difference for each month or part of a month from the day after the return's due date
//!   to the disclosure; 15% more when made after the FTA notified a tax audit (Cabinet Decision 40/2017 Table 1 items
//!   11-12 as amended by Cabinet Decision 129/2025; Corporate Tax: Cabinet Decision 75/2023). The tax is due 20
//!   Business Days after the submission, then 14% a year (item 9(2)(a); `tax_account`).
//! - Submitting books the tax difference against the account the disclosure names (none: the books already hold it)
//!   and the penalty on 7370 Tax penalties (`ledger::acct::TAX_PENALTIES`, added back for Corporate Tax), and puts the
//!   tax in the FTA account. A submitted disclosure is final; a second one for the same return starts from its figures.
//! - Later VAT and Excise returns refuse a correction a disclosure already made (`already_disclosed`); another error of
//!   the same box is one of its own. What filed returns corrected of the return is in the figures a disclosure starts from
//!   (`corrections_in_returns`) and counts towards the AED 10,000. The FTA Audit File lists the disclosure's rows (`OA`/`IA`) on the day it was submitted.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::corporate_tax::LossBlock;
use crate::error::{AppError, AppResult};
use crate::filings::{self, Correction};
use crate::ledger::{self, PostLine, Posting};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input, InputOr};
use crate::{AppState, rfc3339};

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "disclosures.data",
    aad: "disclosures",
    select: "SELECT id, data FROM disclosures WHERE company_id = $1",
    update: "UPDATE disclosures SET data = $2, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1",
}];

/// Above this tax difference for one return, a disclosure is required (Art. 10(1)); `filings::CORRECTION_LIMIT` too.
const LIMIT: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);
/// VAT boxes a disclosure corrects (the totals 8, 11-14 follow from them).
const VAT_BOXES: [&str; 15] = ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "2", "3", "4", "5", "6", "7", "9", "10"];
const EXCISE_BOXES: [&str; 6] = ["1", "2", "3", "4", "5", "7"];
/// A Corporate Tax disclosure corrects taxable income before losses, the revenue Small Business Relief is tested on, and a
/// receiver the Tax Losses it received from one transferor (Art. 38): less when that transferor's own disclosure left it
/// less to give (`transfers_reduced`).
const CT_BOXES: [&str; 3] = ["taxable_income", "losses_received", "revenue"];

/// One box corrected: what it adds to the box's amount (VAT: net; Excise: value; CT: taxable income) and its tax.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Row {
    #[serde(rename = "box")]
    pub box_id: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub online: bool,
    pub amount: Decimal,
    pub vat: Decimal,
    pub note: String,
    /// `losses_received`: the transferor whose transfer it reduces (its line of return schedule 17.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub company: Option<Uuid>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Data {
    pub rows: Vec<Row>,
    /// Why the return was wrong.
    pub reason: String,
    /// The application the taxpayer confirms overstated this period's refund (TPL Art. 10(2)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund_id: Option<Uuid>,
    /// Made after the FTA notified a tax audit (Table 1 item 12).
    pub audit_notified: bool,
    /// The day the FTA's tax assessment was received after that notice: the 2021 rule's monthly penalty runs to it
    /// (`penalty`).
    pub assessment_on: Option<String>,
    /// The day `assessment_on` was recorded on a disclosure already submitted with an estimated penalty (`assess`): the
    /// submission keeps the estimate it booked, the rest is booked that day, as a change of estimate.
    pub assessed_later_on: Option<String>,
    pub notes: Option<String>,
    /// The account the tax difference is booked against on submission (an expense or asset of the chart); `None`: the
    /// books already hold it (a return filed with the approved figures although the books changed).
    pub book_to: Option<String>,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    /// The figures approved (`reviewed`), as a digest: submitted only while they are still those (`submit`).
    pub approved_figures: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax_assessment: Option<crate::disclosures::TaxAssessment>,
    pub submitted_by: Option<String>,
    /// The FTA's reference of the submission.
    pub reference: Option<String>,
    /// The figures as submitted: what a later disclosure starts from and the ledger books.
    pub figures: Option<Value>,
    /// The way it went when it was submitted, as approved (`route`); without it, worked out from its own figures.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
}

pub struct Stored {
    pub id: Uuid,
    pub kind: String,
    pub period_start: Date,
    pub status: String,
    pub aware_on: Date,
    pub submitted_on: Option<Date>,
    pub data: Data,
    pub created_at: OffsetDateTime,
    /// The version stored: a change is written only over it (`save`).
    pub updated_at: OffsetDateTime,
}

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Stored> {
    let id: Uuid = r.get("id");
    Ok(Stored {
        id,
        kind: r.get("kind"),
        period_start: r.get("period_start"),
        status: r.get("status"),
        aware_on: r.get("aware_on"),
        submitted_on: r.get("submitted_on"),
        data: open_doc(&ctx.dek, "disclosures", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

const COLUMNS: &str = "id, kind, period_start, status, aware_on, submitted_on, data, created_at, updated_at";

/// The company's disclosures, oldest first.
pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM disclosures WHERE company_id = $1 ORDER BY coalesce(submitted_on, aware_on), created_at, id"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

async fn load_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM disclosures WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// The rows submitted disclosures of `kind`'s returns corrected, each with the first day of its return: a later return
/// may not make the same correction again (`filings::update`).
pub async fn disclosed_boxes(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, kind: &str) -> AppResult<Vec<(Date, Row)>> {
    let submitted = submitted(tx, ctx, kind).await?;
    Ok(submitted.into_iter().flat_map(|d| d.data.rows.into_iter().map(move |r| (d.period_start, r))).collect())
}

/// A submitted disclosure starts from what the `kind` return ending `end` corrected (`with_returns`).
pub(crate) async fn starts_from(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    end: Date,
) -> AppResult<bool> {
    let submitted = submitted(tx, ctx, kind).await?;
    Ok(submitted.iter().filter_map(|d| d.data.figures.as_ref()).any(|f| counted(f).contains(&end.to_string())))
}

async fn submitted(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, kind: &str) -> AppResult<Vec<Stored>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM disclosures WHERE company_id = $1 AND kind = $2 AND status = 'submitted'"
    )))
    .bind(ctx.id)
    .bind(kind)
    .fetch_all(tx)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

/// Submitted `kind` disclosures in `[from, to]` as corrections reported on their submission day: the VAT FTA Audit
/// File's `OA`/`IA` rows (`filings::vat_snapshot`; boxes 2 and 7 have none) and the Excise one's (`faf::build_excise`).
pub async fn submitted_corrections(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    from: Date,
    to: Date,
) -> AppResult<Vec<(Date, Correction)>> {
    let mut out = Vec::new();
    for d in load_all(st, ctx).await?.into_iter().filter(|d| d.kind == kind && d.status == "submitted") {
        let Some(on) = d.submitted_on.filter(|on| from <= *on && *on <= to) else { continue };
        let reference = d.data.reference.clone().unwrap_or_default();
        out.extend(d.data.rows.iter().filter(|r| kind != "vat" || (r.box_id != "2" && r.box_id != "7")).map(|r| {
            (
                on,
                Correction {
                    period: d.period_start.to_string(),
                    box_id: r.box_id.clone(),
                    online: r.online,
                    amount: r.amount,
                    vat: r.vat,
                    note: format!("Voluntary disclosure {reference}"),
                    found_on: Some(d.aware_on.to_string()),
                },
            )
        }));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Figures
// ---------------------------------------------------------------------------

fn num(v: &Value) -> Decimal {
    match v {
        Value::String(s) => s.parse().unwrap_or_default(),
        Value::Number(n) => n.to_string().parse().unwrap_or_default(),
        _ => Decimal::ZERO,
    }
}

/// `figures` (a return's approved figures, or a disclosure's) with `rows` added: the boxes, the totals and the payable;
/// for Corporate Tax the losses and R&D credits too, of the period ending `end`, from those it brought in (`carried`:
/// what a disclosure of an earlier period left it, `filings::ct_carried_in`; `None`: its own).
pub fn corrected(kind: &str, figures: &Value, rows: &[Row], end: Date, carried: Option<Carried>) -> Value {
    let mut out = figures.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove("corrected_in_returns"); // the figures corrected from there on hold them
    }
    match kind {
        "vat" => {
            let mut boxes: BTreeMap<String, (Decimal, Decimal, Decimal)> = BTreeMap::new();
            for b in figures["boxes"].as_array().into_iter().flatten() {
                let id = b["box"].as_str().unwrap_or_default().to_string();
                boxes.insert(id, (num(&b["amount"]), num(&b["vat"]), num(&b["adjustment"])));
            }
            for r in rows {
                let e = boxes.entry(r.box_id.clone()).or_default();
                (e.0, e.1) = (e.0 + r.amount, e.1 + r.vat);
            }
            let at = |b: &BTreeMap<String, (Decimal, Decimal, Decimal)>, k: &str| b.get(k).copied().unwrap_or_default();
            let outputs = ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "2", "3", "4", "5", "6", "7"];
            let (a8, v8) = outputs
                .iter()
                .fold((Decimal::ZERO, Decimal::ZERO), |(a, v), k| (a + at(&boxes, k).0, v + at(&boxes, k).1));
            let adj8: Decimal = outputs[..7].iter().map(|k| at(&boxes, k).2).sum();
            let (b9, b10) = (at(&boxes, "9"), at(&boxes, "10"));
            let (a11, v11, adj11) = (b9.0 + b10.0, b9.1 + b10.1, b9.2 + b10.2);
            let (due, recoverable) = (v8 + adj8, v11 + adj11);
            boxes.insert("8".into(), (a8, v8, adj8));
            boxes.insert("11".into(), (a11, v11, adj11));
            boxes.insert("12".into(), (Decimal::ZERO, due, Decimal::ZERO));
            boxes.insert("13".into(), (Decimal::ZERO, recoverable, Decimal::ZERO));
            boxes.insert("14".into(), (Decimal::ZERO, due - recoverable, Decimal::ZERO));
            let get = |k: &str| at(&boxes, k);
            let shown: Vec<Value> = figures["boxes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|b| {
                    let id = b["box"].as_str().unwrap_or_default();
                    let (a, t, adj) = get(id);
                    let mut x = b.clone();
                    for (col, value) in [("amount", a), ("vat", t), ("adjustment", adj)] {
                        if !x[col].is_null() {
                            x[col] = json!(round2(value));
                        }
                    }
                    x
                })
                .collect();
            out["boxes"] = json!(shown);
            out["payable"] = json!(round2(due - recoverable));
            // Reconcile each split to the corrected return. Preserve the filed adjustments and labels.
            if let Some(parts) = out.get_mut("emirate_split").and_then(Value::as_array_mut) {
                for (id, (amount, vat, _)) in boxes.iter().filter(|(id, _)| filings::emirate_row(id)) {
                    let key = format!("{id}_online");
                    let Some(online) = parts.iter_mut().find(|p| p["box"] == key) else { continue };
                    let (mut a, mut v) = (num(&online["amount"]), num(&online["vat"]));
                    for r in rows.iter().filter(|r| r.online && r.box_id == *id) {
                        a += r.amount;
                        v += r.vat;
                    }
                    online["amount"] = json!(round2(a));
                    online["vat"] = json!(round2(v));
                    let key = format!("{id}_other");
                    if let Some(other) = parts.iter_mut().find(|p| p["box"] == key) {
                        other["amount"] = json!(round2(*amount - a));
                        other["vat"] = json!(round2(*vat - v));
                    }
                }
            }
        }
        "excise" => {
            let mut boxes: BTreeMap<String, (Decimal, Decimal)> = BTreeMap::new();
            for b in figures["boxes"].as_array().into_iter().flatten() {
                boxes.insert(b["box"].as_str().unwrap_or_default().into(), (num(&b["value"]), num(&b["tax"])));
            }
            for r in rows {
                let e = boxes.entry(r.box_id.clone()).or_default();
                (e.0, e.1) = (e.0 + r.amount, e.1 + r.vat);
            }
            let at = |b: &BTreeMap<String, (Decimal, Decimal)>, k: &str| b.get(k).copied().unwrap_or_default();
            let total = ["1", "2", "3", "4", "5"]
                .iter()
                .fold((Decimal::ZERO, Decimal::ZERO), |t, k| (t.0 + at(&boxes, k).0, t.1 + at(&boxes, k).1));
            let (payable, carry) = crate::excise::settlement(total.1, at(&boxes, "7").1);
            boxes.insert("6".into(), total);
            boxes.insert("8".into(), (Decimal::ZERO, payable));
            let get = |k: &str| at(&boxes, k);
            let shown: Vec<Value> = figures["boxes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|b| {
                    let (value, tax) = get(b["box"].as_str().unwrap_or_default());
                    let mut x = b.clone();
                    (x["value"], x["tax"]) = (json!(round2(value)), json!(round2(tax)));
                    x
                })
                .collect();
            out["boxes"] = json!(shown);
            out["payable"] = json!(payable);
            out["carried_forward"] = json!(carry);
        }
        _ => {
            let total = |b: &str| rows.iter().filter(|r| r.box_id == b).map(|r| r.amount).sum::<Decimal>();
            let received: Vec<(Uuid, Decimal)> = rows
                .iter()
                .filter(|r| r.box_id == "losses_received")
                .filter_map(|r| Some((r.company?, r.amount)))
                .collect();
            out = ct_corrected(figures, (total("taxable_income"), &received, total("revenue")), end, carried, None);
        }
    }
    out
}

/// CT Law Art. 3(2). A single income change cannot say which activity earned it or
/// whether the de minimis test and the following four Tax Periods still stand.
pub(crate) fn check_ct_regime(figures: &Value) -> AppResult<()> {
    if !figures["qfzp"]["tax"].is_null() {
        return Err(AppError::conflict(
            "qfzp_disclosure",
            "A Qualifying Free Zone Person needs a separate allocation and status review. Correct the return in EmaraTax.",
        ));
    }
    Ok(())
}

fn check_rows(kind: &str, figures: &Value, rows: &[Row]) -> AppResult<()> {
    if kind == "ct" {
        return check_ct_rows(figures, rows);
    }
    if kind == "excise" {
        let change = rows.iter().filter(|r| r.box_id == "7").map(|r| r.vat).sum::<Decimal>();
        if crate::excise::deductible_tax(figures) + change < Decimal::ZERO {
            let at = rows.iter().position(|r| r.box_id == "7" && r.vat < Decimal::ZERO).unwrap_or_default();
            return Err(AppError::field(format!("rows.{at}.vat"), "out_of_range"));
        }
    }
    Ok(())
}

fn check_ct_rows(figures: &Value, rows: &[Row]) -> AppResult<()> {
    check_ct_regime(figures)?;
    let total = |key| rows.iter().filter(|r| r.box_id == key).map(|r| r.amount).sum::<Decimal>();
    let delta = total("revenue");
    if let Some(r) = filings::ct_result(figures) {
        if crate::corporate_tax::missing_interest_inputs(&r, total("taxable_income")) {
            return Err(AppError::conflict(
                "ct_interest_missing",
                "The filed schedule lacks the original interest inputs needed for this correction.",
            ));
        }
        if !delta.is_zero() && r.revenue + delta < Decimal::ZERO {
            return Err(AppError::field("rows", "out_of_range"));
        }
    } else if !delta.is_zero() {
        return Err(AppError::conflict("ct_revenue_missing", "This return has no saved revenue calculation"));
    }
    Ok(())
}

/// Balances a disclosure of an earlier period left a Corporate Tax return.
#[derive(Clone)]
pub struct Carried {
    pub losses: Vec<LossBlock>,
    pub rd: crate::corporate_tax::RdCarry,
    pub interest: Vec<crate::corporate_tax::InterestBlock>,
    /// `Some(true)` adds `earlier_period_above_limit`; `Some(false)` clears a stale blocker from an authoritative
    /// replay; `None` leaves the filed blocker unchanged.
    pub prior_high: Option<bool>,
}

/// A Corporate Tax return's `figures` with taxable income before losses changed by `delta` and the Tax Losses received
/// from each transferor by its `received` amount (Art. 38; its schedule 17.2 line, never below none), and the loss
/// relief worked out again (`corporate_tax::relieve_again`) from
/// the losses it brought in (`carried`: what a disclosure of an earlier period left it; `None`: its own) and, for a Tax
/// Group, its members' pre-grouping losses usable (`None`: as filed). Correct the interest cap, then losses,
/// then credits, using what reaches this period (`corporate_tax::rd_rebase`).
pub(crate) fn ct_corrected(
    figures: &Value,
    (delta, received, revenue): (Decimal, &[(Uuid, Decimal)], Decimal),
    end: Date,
    carried: Option<Carried>,
    members: Option<&mut [crate::tax_group::MemberOut]>,
) -> Value {
    use crate::corporate_tax as ct;
    let mut out = figures.clone();
    // The filed return's lines 1-26 are not the corrected one's: the disclosure changes Taxable Income as one figure, not
    // the lines that make it up.
    if let Some(o) = out.as_object_mut() {
        o.remove("tax_summary");
        o.remove("corrected_in_returns"); // the figures corrected from there on hold them
    }
    let income = round2(num(&figures["taxable_income"]) + delta);
    out["taxable_income"] = json!(income);
    let Some(filed) = filings::ct_result(figures) else {
        let tax = num(&figures["tax_due"]);
        let corrected = round2((tax + delta * ct::RATE).max(Decimal::ZERO));
        out["tax_due"] = json!(corrected);
        out["payable"] = json!(round2((num(&figures["payable"]) + corrected - tax).max(Decimal::ZERO)));
        return out;
    };
    // Older disclosures updated only the outer figures. Apply the full change since the embedded result, then carry
    // this corrected result into the next disclosure.
    let prior_high = carried.as_ref().and_then(|c| c.prior_high);
    let (pool, rd, interest) = match carried {
        Some(c) => (c.losses, Some(c.rd), Some(c.interest)),
        None => (ct::brought_in(&filed, end), None, None),
    };
    // Each transfer received less what the rows take off it (`checked` keeps them within it); what was received in all
    // is their sum, which `relieve_again` applies, used or beyond the cap: a change of it goes with the unused part.
    let mut lines: Vec<Value> = figures["loss_transfers"]["lines"].as_array().cloned().unwrap_or_default();
    let mut taken = Decimal::ZERO;
    for l in lines.iter_mut().filter(|l| l["direction"] == "in") {
        let from = l["company"].as_str().and_then(|c| c.parse::<Uuid>().ok());
        let less: Decimal = received.iter().filter(|(c, _)| Some(*c) == from).map(|(_, a)| *a).sum();
        let was = num(&l["amount"]);
        let now = round2((was + less).max(Decimal::ZERO));
        taken += was - now;
        l["amount"] = json!(now);
    }
    let mut now = ct::Result { losses_received_unused: filed.losses_received_unused - taken, ..filed.clone() };
    ct::correct_revenue(&mut now, revenue, prior_high);
    if let (Some(ms), Some(basis)) = (members.as_deref(), &mut now.interest_inputs) {
        basis.excluded_income = ms.iter().filter(|l| l.interest_excluded).map(|l| l.contribution).sum();
    }
    let change = ct::interest_again(&mut now, income - filed.taxable_income, interest, end);
    let pre = if let Some(ms) = members {
        let (pre, joined) = crate::tax_group::attribute_interest(ms, now.interest.as_ref());
        now.joined_income = joined;
        pre
    } else {
        filed.pre_grouping_used
    };
    let mut r = ct::relieve_again(&now, change, end, pool, pre);
    r.tax = if r.sbr_applied || !r.taxable_person {
        round2(Decimal::ZERO)
    } else {
        round2((r.taxable_income - r.zero_rate_band).max(Decimal::ZERO) * ct::RATE)
    };
    if r.taxable_person {
        r.warnings.retain(|w| w != "sbr_available" && w != "sbr_forfeits_loss");
        if r.sbr_applied && r.income_before_losses < Decimal::ZERO {
            r.warnings.push("sbr_forfeits_loss".into());
        }
        if !r.sbr_applied && r.sbr_eligible && r.tax > Decimal::ZERO {
            r.warnings.push("sbr_available".into());
        }
    }
    if filed.sbr_applied != r.sbr_applied {
        ct::rd_reconsider(&mut r, rd.as_ref().unwrap_or(&filed.rd_brought_in), end);
    } else if let Some(rd) = &rd {
        ct::rd_rebase(&mut r, rd, end);
    }
    let sources = serde_json::from_value(figures["inputs"]["foreign_tax"].clone()).unwrap_or_default();
    ct::resettle(&mut r, sources);
    shown(&mut out, &r);
    // Return schedules 17.2-17.3 as corrected: the transfers made, in order, up to what the period has to give now (Art.
    // 38(2)(c)), a receiver whose transfer shrinks correcting what it received from that transferor in its own
    // disclosure (`transfers_reduced`; `losses_received`), the transfers received as reduced above.
    // shortcut: the receiver's returns are another company's (its own key): named, not changed; the receiver enters the
    // reduction itself.
    if let Some(t) = out.get_mut("loss_transfers").and_then(Value::as_object_mut) {
        let made = |l: &&mut Value| l["direction"] == "out";
        let asked: Vec<Decimal> = lines.iter_mut().filter(made).map(|l| num(&l["amount"])).collect();
        for (l, amount) in lines.iter_mut().filter(made).zip(given(&asked, &r)) {
            l["amount"] = json!(amount);
        }
        t.insert("lines".into(), json!(lines));
        t.insert("transferred".into(), json!(r.losses_transferred));
        t.insert("received_used".into(), json!(r.losses_received));
        t.insert("received_unused".into(), json!(r.losses_received_unused));
    }
    if let Some(rd) = &r.rd {
        let projects = out["rd"]["projects"].clone();
        out["rd"] = json!(rd);
        if !projects.is_null() {
            out["rd"]["projects"] = projects;
        }
    }
    out["ct_result"] = json!(r);
    out
}

/// What result `r` gives each transfer out of `asked`, in order: each has its own losses to come from
/// (`corporate_tax::Given`), unless the return kept only their total.
pub(crate) fn given(asked: &[Decimal], r: &crate::corporate_tax::Result) -> Vec<Decimal> {
    if asked.len() == r.transfers.len() {
        return r.transfers.iter().map(|t| t.amount).collect();
    }
    let mut left = r.losses_transferred;
    let mut take = |x: &Decimal| {
        let amount = (*x).min(left);
        left -= amount;
        amount
    };
    asked.iter().map(&mut take).collect()
}

/// The Tax Losses transferred (return schedule 17.3) that a Corporate Tax disclosure (`after`) reduced from `before`:
/// each receiver used more than it was given and needs its own disclosure (Art. 38).
pub(crate) fn transfers_reduced(before: &Value, after: &Value) -> Vec<Value> {
    let lines = |f: &Value| f["loss_transfers"]["lines"].as_array().cloned().unwrap_or_default();
    lines(before)
        .iter()
        .zip(lines(after))
        .filter(|(b, a)| b["direction"] == "out" && num(&a["amount"]) < num(&b["amount"]))
        .map(|(b, a)| {
            json!({ "company": b["company"], "name": b["name"], "trn": b["trn"], "filed": b["amount"],
                    "corrected": a["amount"] })
        })
        .collect()
}

/// The figures a Corporate Tax disclosure shows of a result: taxable income before and after losses, the losses, the
/// tax and credits.
pub(crate) fn shown(out: &mut Value, r: &crate::corporate_tax::Result) {
    out["taxable_income"] = json!(r.taxable_income);
    out["income_before_losses"] = json!(r.income_before_losses);
    if let Some(cap) = &r.interest {
        out["interest_cap"] = json!(cap);
    } else if let Some(o) = out.as_object_mut() {
        o.remove("interest_cap");
    }
    out["warnings"] = json!(r.warnings);
    out["revenue"] = json!(r.revenue);
    out["sbr_eligible"] = json!(r.sbr_eligible);
    out["sbr_elected"] = json!(r.sbr_applied);
    out["sbr_blockers"] = json!(r.sbr_blockers);
    out["tax_without_sbr"] = json!(r.tax_without_sbr);
    out["losses"] = json!({
        "available": r.losses_available, "used": r.losses_used, "created": r.loss_created,
        "forfeited": r.losses_forfeited,
        "carried_forward": round2(r.losses_after.iter().map(|l| l.amount).sum()),
    });
    out["tax_due"] = json!(r.tax);
    out["payable"] = json!(r.payable);
    out["foreign_tax_credit"] = json!(r.foreign_tax_credit);
    if !r.foreign_credits.is_empty() {
        out["foreign_credits"] = json!(r.foreign_credits);
    }
}

/// How the law routes the difference (Art. 10(1); FTA Decision 8/2024): `required` above AED 10,000, or with no
/// difference in tax but supplies moved between emirates or zero-rated or exempt supplies misreported; `optional` for a
/// difference in the taxpayer's favour; `next_return` up to AED 10,000 (a later return may correct it).
/// As a return's own corrections are routed (`filings::correction_checks`): supplies moved between emirates (their VAT
/// nets to nil) need a disclosure whatever else changes; a nil box 4 or 5 row is no error. Without a return left to take
/// it (`return_left`: `no_return_left`), tax understated by up to AED 10,000 is a disclosure too (Art. 10(1)(b)(2));
/// no difference is none.
pub fn route(kind: &str, difference: Decimal, rows: &[Row], return_left: bool) -> &'static str {
    let boxes = rows.iter().map(|r| (r.box_id.as_str(), r.amount, r.vat));
    if difference > LIMIT || (kind == "vat" && filings::disclosure_for_boxes(boxes, difference)) {
        "required"
    } else if difference < Decimal::ZERO {
        "optional"
    } else if !return_left && difference > Decimal::ZERO {
        "required"
    } else {
        "next_return"
    }
}

/// No return is left to correct an error of `d`'s return in (Art. 10(1)(b)(2)). VAT: the registration ended (a final
/// period) and its final return is filed, or was due, by the day the error was found. A VAT group's return (its
/// representative's) has only the group's own left: none once the group ended (its last day in `Membership`), whatever
/// the representative files on its own after; a company's own return only its own, none while it is in a group. Corporate Tax: `filings::ct_return_left`.
async fn no_return_left(st: &AppState, ctx: &CompanyCtx, d: &Stored) -> AppResult<bool> {
    let Some(cal) = filings::settings(&st.db, ctx.id).await? else { return Ok(false) };
    let (on, aware) = (d.period_start, d.aware_on);
    match d.kind.as_str() {
        "ct" => return Ok(!filings::ct_return_left(st, ctx, &cal, d.period_start, d.aware_on).await?),
        "vat" => {}
        _ => return Ok(false),
    }
    let m = crate::vat_group::Membership::load(st, ctx).await?;
    let run = |p: &filings::Period| m.days.iter().find(|(a, b)| *a <= p.end && p.start <= *b);
    let (filed_in, found_in) = (filings::vat_period(&cal, on), filings::vat_period(&cal, aware));
    let person = m.filer(&filed_in);
    let last = match person {
        Some(Some(_)) => run(&filed_in).map(|r| r.1).filter(|end| *end != Date::MAX),
        // Its own, found while its VAT group files for it, or it for the group: its last own return is the one before.
        Some(None) if m.filer(&found_in) != person => run(&found_in).and_then(|r| r.0.previous_day()),
        _ => None,
    };
    let Some(last) = last.or(cal.vat_final) else { return Ok(false) };
    let mut p = filings::vat_period(&cal, last);
    if m.filer(&p) != person
        && let Some(before) = p.start.previous_day()
    {
        p = filings::vat_period(&cal, before);
    }
    if person == Some(None)
        && let Ok(Some(own)) = m.own(&p, &cal.holidays)
    {
        p.due = own.due;
    }
    let filed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM filings WHERE company_id = $1 AND kind = 'vat' AND period_start = $2 \
         AND status = 'filed')",
    )
    .bind(ctx.id)
    .bind(p.start)
    .fetch_one(&st.db)
    .await?;
    Ok(filed || aware > p.due)
}

/// What disclosing costs: the months or part counted, the rate (a month's, or the fixed one of the rule before 14 April
/// 2026), the rule (`2026`, or `2021` for Cabinet Decision 49/2021) and the amount.
#[derive(Debug, PartialEq)]
pub struct Penalty {
    pub months: u32,
    pub rate: Decimal,
    pub rule: &'static str,
    pub amount: Decimal,
    /// An estimate until the day the tax assessment is received is recorded (the 2021 rule after an audit notice).
    pub provisional: bool,
}

/// The penalty for disclosing a Tax Difference of `difference` (positive: tax understated) of a `kind` return due `due`,
/// the disclosure made (or to be made) on `on`, by the rule in force that day (Cabinet Decision 129/2025 has no
/// transitional provision). From 14 April 2026, and for Corporate Tax (Cabinet Decision 75/2023): 1% for each month or
/// part from the day after the due date, and 15% more after an audit notice (Table 1 items 11-12). Before, for VAT and
/// Excise (Cabinet Decision 49/2021 Table 1 items 11-12): 5%, 10%, 20%, 30% or 40% as the disclosure falls within the
/// first, second, third, fourth year after the due date or later; after an audit notice 50% and 4% for each month or
/// part from the due date to the receipt of the tax assessment (`assessed`; item 12(2)(a), estimated to the disclosure
/// until it is known). A disclosure on or before the due date corrects the return before it is due (2021 item 10(3),
/// 2026 item 10(1)), before the percentages' years from the due date begin: nothing without an audit notice, as the
/// monthly rule's no month. The fixed AED 1,000/2,000 of the older
/// item 10 is not estimated, as the newer AED 500.
pub fn penalty(
    kind: &str,
    difference: Decimal,
    due: Date,
    on: Date,
    audit_notified: bool,
    assessed: Option<Date>,
) -> Penalty {
    let old = kind != "ct" && on < crate::tax_account::RULE_2026;
    let rule = if old { "2021" } else { "2026" };
    if difference <= Decimal::ZERO {
        return Penalty { months: 0, rate: Decimal::ZERO, rule, amount: round2(Decimal::ZERO), provisional: false };
    }
    let until = match (old && audit_notified, assessed) {
        (true, Some(day)) => day,
        _ => on,
    };
    let provisional = old && audit_notified && assessed.is_none();
    let months = due.next_day().map_or(0, |first| crate::tax_account::months_or_part(first, until));
    let (rate, total) = match (old, audit_notified) {
        (false, audit) => {
            let month = Decimal::new(1, 2);
            (month, month * Decimal::from(months) + if audit { Decimal::new(15, 2) } else { Decimal::ZERO })
        }
        (true, true) => (Decimal::new(4, 2), Decimal::new(50, 2) + Decimal::new(4, 2) * Decimal::from(months)),
        (true, false) if on <= due => (Decimal::ZERO, Decimal::ZERO),
        (true, false) => {
            // Within the nth year: on or before the nth anniversary of the due date (a 29 February's on 1 March).
            let years = crate::tax_account::monthly(due).step_by(12).skip(1).take(4).take_while(|d| *d < on).count();
            let rate = [5, 10, 20, 30, 40].map(|r| Decimal::new(r, 2))[years];
            (rate, rate)
        }
    };
    Penalty { months, rate, rule, amount: round2(difference * total), provisional }
}

/// Tax Procedures Law Art. 46(6). Only a voluntary disclosure of an overclaimed
/// refund can qualify beyond five years. A pending application alone is insufficient.
fn last_day(d: &Stored, end: Date, difference: Decimal, account: &crate::tax_account::Account) -> Date {
    let normal = crate::tax_account::expiry(end);
    if difference <= Decimal::ZERO || d.data.refund_id.is_none() {
        return normal;
    }
    account
        .refunds_for(&d.kind, d.period_start, end)
        .find(|r| Some(r.id) == d.data.refund_id && r.submitted_on <= d.aware_on)
        .map_or(normal, |r| normal.max(r.disclosure_until(end)))
}

pub(crate) fn deadline(h: &filings::Holidays, aware: Date, last: Date, on: Date) -> Option<String> {
    (on <= last).then(|| filings::business_days_after(h, aware, 20).min(last).to_string())
}

pub(crate) fn check_limit(on: Date, last: Date) -> AppResult<()> {
    if on > last {
        return Err(AppError::conflict(
            "disclosure_time_barred",
            "The voluntary disclosure period had ended by the submission date",
        ));
    }
    Ok(())
}

/// Remind once per tax and discovery date. Most disclosures are well inside the
/// ordinary window. Only read their corrections if a refund exception could matter.
pub(crate) async fn open_deadlines(
    st: &AppState,
    ctx: &CompanyCtx,
    today: Date,
) -> AppResult<Vec<(String, Date, Date)>> {
    let open: Vec<(Uuid,String,Date,Date)> = sqlx::query_as(
        "SELECT d.id,d.kind,d.aware_on,COALESCE(f.reported_until,f.period_end) FROM disclosures d JOIN filings f \
         USING (company_id,kind,period_start) WHERE d.company_id=$1 AND d.status<>'submitted' ORDER BY d.aware_on,d.kind",
    ).bind(ctx.id).fetch_all(&st.db).await?;
    if open.is_empty() {
        return Ok(Vec::new());
    }
    let h = filings::holidays(&st.db, ctx.id).await?;
    let mut due = std::collections::BTreeMap::new();
    for (id, kind, aware, end) in open {
        let by = filings::business_days_after(&h, aware, 20);
        let last = crate::tax_account::expiry(end);
        let by = if by.max(today) > last {
            let d = load_one(st, ctx, id).await?;
            let doc = to_json(st, ctx, &d, None).await?;
            let Some(day) = doc["deadline"].as_str().and_then(v::parse_date) else { continue };
            day
        } else {
            by
        };
        let found = due.entry((aware, kind)).or_insert(by);
        *found = (*found).min(by);
    }
    Ok(due.into_iter().map(|((aware, kind), by)| (kind, aware, by)).collect())
}

/// The return's approved figures and due date, or the last submitted disclosure's figures before `id`, with the errors
/// later filed returns corrected (`with_returns`, `filings::ct_with_errors`).
async fn base(st: &AppState, ctx: &CompanyCtx, d: &Stored) -> AppResult<(Value, filings::Period)> {
    prior_figures(st, ctx, &d.kind, d.period_start, Some(d)).await
}

async fn prior_figures(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
    current: Option<&Stored>,
) -> AppResult<(Value, filings::Period)> {
    let (approved, period) = filings::filed_figures(st, ctx, kind, start).await?;
    let submitted = current.filter(|d| d.status == "submitted");
    // Submitted: from its own figures, as returns filed since may have corrected more.
    if let Some(d) = submitted.filter(|_| kind != "ct")
        && let Some(after) = d.data.figures.as_ref().filter(|f| !counted(f).is_empty())
    {
        let back: Vec<Row> = d.data.rows.iter().map(|r| Row { amount: -r.amount, vat: -r.vat, ..r.clone() }).collect();
        return Ok((corrected(kind, after, &back, period.end, None), period));
    }
    let mut earlier = load_all(st, ctx).await?.into_iter().filter(|x| {
        x.kind == kind
            && x.period_start == start
            && x.status == "submitted"
            && current.is_none_or(|d| {
                x.id != d.id
                    && (d.status != "submitted" || (x.submitted_on, x.created_at) < (d.submitted_on, d.created_at))
            })
    });
    let figures = match earlier.next_back().and_then(|x| x.data.figures) {
        Some(last) => last,
        None if kind == "ct" => filings::ct_with_errors(st, ctx, approved, start, period.end).await?,
        None => approved,
    };
    let figures = match kind {
        "ct" => figures,
        _ if submitted.is_some() => figures,
        _ => with_returns(st, ctx, kind, start, figures, period.end).await?,
    };
    Ok((figures, period))
}

/// The returns (by their last day) whose corrections `figures` hold (`corrections_in_returns`).
fn counted(figures: &Value) -> Vec<String> {
    let rows = figures["corrections_in_returns"].as_array().into_iter().flatten();
    rows.filter_map(|r| r["return_end"].as_str()).map(str::to_string).collect()
}

/// A VAT or Excise return's `figures` with what later filed returns corrected of it and they do not hold yet: listed in
/// `corrections_in_returns`, `corrected_in_returns` being what those changed its payable tax by.
async fn with_returns(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
    figures: Value,
    end: Date,
) -> AppResult<Value> {
    let held = counted(&figures);
    let mut new = filings::filed_corrections(st, ctx, kind, start, None).await?;
    new.retain(|(to, _)| !held.contains(&to.to_string()));
    if new.is_empty() {
        return Ok(figures);
    }
    let rows: Vec<Row> = new
        .iter()
        .map(|(_, c)| Row {
            box_id: c.box_id.clone(),
            online: c.online,
            amount: c.amount,
            vat: c.vat,
            ..Row::default()
        })
        .collect();
    let mut out = corrected(kind, &figures, &rows, end, None);
    out["corrected_in_returns"] = json!(round2(num(&out["payable"]) - num(&figures["payable"])));
    let mut listed = figures["corrections_in_returns"].as_array().cloned().unwrap_or_default();
    listed.extend(new.iter().map(|(to, c)| {
        json!({ "return_end": to.to_string(), "box": c.box_id, "online": c.online, "amount": round2(c.amount),
                "vat": round2(c.vat), "note": c.note })
    }));
    out["corrections_in_returns"] = json!(listed);
    Ok(out)
}

/// What the other `kind` returns filed (`own`: the last day of the one asking), whatever was filed first, changed the
/// payable tax of the return starting `start` by, but for those a submitted disclosure of it holds: that one restated the
/// return.
pub(crate) async fn corrected_in_returns(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
    own: Date,
    sales: &[crate::invoices::Stored],
) -> AppResult<Decimal> {
    let mut rows = filings::filed_corrections(st, ctx, kind, start, Some(sales)).await?;
    rows.retain(|(to, _)| *to != own);
    if rows.is_empty() {
        return Ok(Decimal::ZERO);
    }
    let all = load_all(st, ctx).await?;
    let ours = all.iter().filter(|d| d.kind == kind && d.period_start == start && d.status == "submitted");
    let held: Vec<String> = ours.filter_map(|d| d.data.figures.as_ref()).flat_map(counted).collect();
    let deductible = |b: &str| if kind == "excise" { b == "7" } else { b == "9" || b == "10" };
    let left = rows.iter().filter(|(to, _)| !held.contains(&to.to_string()));
    Ok(left.map(|(_, c)| if deductible(&c.box_id) { -round2(c.vat) } else { round2(c.vat) }).sum())
}

/// The losses and R&D credits a Corporate Tax disclosure's return carries in now, when a submitted disclosure of an
/// earlier return changed them (`filings::ct_carried_in`).
async fn carried_in(st: &AppState, ctx: &CompanyCtx, d: &Stored) -> AppResult<Option<Carried>> {
    if d.kind != "ct" {
        return Ok(None);
    }
    filings::ct_carried_in(st, ctx, d.period_start).await
}

/// A disclosure as the API shows it: its figures before and after, the difference and how the law routes it, the
/// deadline, the penalty (one not submitted yet: as submitting it on `on` would record it, else today), and the payment
/// due once submitted.
async fn to_json(st: &AppState, ctx: &CompanyCtx, d: &Stored, on: Option<Date>) -> AppResult<Value> {
    Ok(view(st, ctx, d, on).await?.0)
}

/// `to_json`, and what an approval of it covers (`reviewed`).
async fn view(st: &AppState, ctx: &CompanyCtx, d: &Stored, on: Option<Date>) -> AppResult<(Value, Value)> {
    let (before, filings::Period { start, due, end }) = base(st, ctx, d).await?;
    let unsupported = d.kind == "ct" && d.status != "submitted" && check_ct_regime(&before).is_err();
    let after = match (&d.data.figures, d.status.as_str()) {
        (Some(f), "submitted") => f.clone(),
        _ if unsupported => before.clone(),
        _ => corrected(&d.kind, &before, &d.data.rows, end, carried_in(st, ctx, d).await?),
    };
    let difference = round2(num(&after["payable"]) - num(&before["payable"]));
    let rd_overused = match d.kind.as_str() {
        "ct" => rd_overused(st, ctx, d.period_start, &after, Some(d.id)).await?,
        _ => Vec::new(),
    };
    let rd_overused: Vec<Value> =
        rd_overused.iter().map(|(p, a)| json!({ "period_start": p.to_string(), "amount": a })).collect();
    let relief_lost: Vec<String> = match d.kind.as_str() {
        "ct" => relief_lost(st, ctx, d.period_start, &after, d.id).await?.iter().map(Date::to_string).collect(),
        _ => Vec::new(),
    };
    let h = filings::holidays(&st.db, ctx.id).await?;
    let on = d.submitted_on.or(on).unwrap_or_else(filings::today);
    let assessed = d.data.assessment_on.as_deref().and_then(v::parse_date);
    let penalty = penalty(&d.kind, difference, due, on, d.data.audit_notified, assessed);
    let account = crate::tax_account::compute(&crate::tax_account::load(&st.db, ctx).await?, filings::today());
    let last = last_day(d, end, difference, &account);
    let deadline = deadline(&h, d.aware_on, last, on);
    // Out of time (Tax Procedures Law Art. 46(6)) it has no route left; an approval covers the route its figures take,
    // and the time limit is checked on the day it is recorded as submitted (`submit`).
    // The errors of one period count together (Art. 10(1)(b)), those later returns corrected too.
    let together = if difference > Decimal::ZERO {
        difference + num(&before["corrected_in_returns"]).max(Decimal::ZERO)
    } else {
        difference
    };
    let kept = d.data.route.as_deref().filter(|_| d.status == "submitted");
    let legal = match kept {
        Some(route) => route,
        None => route(&d.kind, together, &d.data.rows, !no_return_left(st, ctx, d).await?),
    };
    let route = if deadline.is_none() && d.submitted_on.is_none() { "time_barred" } else { legal };
    let refunds: Vec<_> = account
        .refunds_for(&d.kind, d.period_start, end)
        .filter(|r| r.submitted_on <= d.aware_on && difference > Decimal::ZERO)
        .map(|r| {
            json!({"id":r.id, "reference":r.reference,"on_date":r.submitted_on.to_string(),
            "decided_on":r.decided_on.map(|day|day.to_string())})
        })
        .collect();
    let paid = account.obligations.into_iter().find(|o| o.disclosure_id == Some(d.id));
    let mut out = json!({
        "id": d.id, "kind": d.kind, "period_start": d.period_start.to_string(), "period_end": end.to_string(),
        "reporting_start": start.to_string(), "reporting_end": end.to_string(),
        "return_due": due.to_string(), "status": d.status, "aware_on": d.aware_on.to_string(),
        "deadline": deadline, "last_submission": (last != Date::MAX).then(||last.to_string()),
        "refund_id":d.data.refund_id, "refunds":refunds,
        "submitted_on": d.submitted_on.map(|x| x.to_string()),
        "payment_due": d.submitted_on.map(|x| filings::business_days_after(&h, x, 20).to_string()),
        "rows": d.data.rows, "reason": d.data.reason, "audit_notified": d.data.audit_notified, "notes": d.data.notes,
        "book_to": d.data.book_to, "reference": d.data.reference,
        "approved": d.data.approved_by.as_ref().map(|by| json!({ "by": by, "at": d.data.approved_at })),
        "unsupported": unsupported,
        "before": before, "after": after, "difference": difference, "route": route,
        "penalty": { "months": penalty.months, "rate": penalty.rate, "rule": penalty.rule, "audit": d.data.audit_notified,
                     "amount": penalty.amount, "provisional": penalty.provisional },
        "assessment_on": d.data.assessment_on,
        "assessment_required": assessment_required(on, difference),
        "tax_assessment": d.data.tax_assessment,
        "outstanding": paid.as_ref().map(|o| o.outstanding), "paid": paid.as_ref().is_some_and(|o| o.state == "paid"),
        "rd_overused": rd_overused,
        "relief_lost": relief_lost,
        "transfers_reduced": transfers_reduced(&before, &after),
    });
    // The version shown, with the figures it shows: a change sent back with it is refused once either changed.
    let shown = reviewed(&out, legal);
    out["revision"] = json!(v::revision(ctx.dek.as_slice(), &stored(d), &shown));
    let approved = d.data.approved_figures.as_deref();
    out["changed_since_approval"] = json!(d.status == "approved" && approved != Some(&approval(&shown)));
    Ok((out, shown))
}

/// What an approval covers of a disclosure as `to_json` shows it: the figures before and after, the difference and how
/// the law routes it (`route`: not the time limit), and what it takes from later returns and other companies. The penalty
/// is the submission day's.
fn reviewed(view: &Value, route: &str) -> Value {
    let [before, after, difference, rd, transfers] =
        ["before", "after", "difference", "rd_overused", "transfers_reduced"].map(|k| &view[k]);
    json!([before, after, difference, route, rd, transfers])
}

/// The digest an approval of `shown` (`reviewed`) keeps, sealed with the disclosure (not keyed: a new company key keeps
/// the approvals).
fn approval(shown: &Value) -> String {
    crate::crypto::hex(&crate::crypto::sha256(shown.to_string().as_bytes()))
}

/// The version of `d` stored.
fn stored(d: &Stored) -> String {
    (d.updated_at.unix_timestamp_nanos() / 1000).to_string()
}

/// `409 disclosure_changed` when `sent`, the revision a screen showed (left out: not checked), is not of `d` as stored
/// or, given `shown`, of those figures (`v::unchanged`).
fn unchanged(ctx: &CompanyCtx, d: &Stored, sent: &Option<String>, shown: Option<&Value>) -> AppResult<()> {
    let message = "This disclosure was changed meanwhile, or its figures did: review it again";
    v::unchanged(sent.as_deref(), (ctx.dek.as_slice(), &stored(d), shown), "disclosure_changed", message)
}

/// Later filed Corporate Tax returns that took Small Business Relief although the return starting `start`, corrected to
/// `after`, is above its revenue limit (MD 73/2023 Art. 2): each needs its own disclosure.
async fn relief_lost(
    st: &AppState,
    ctx: &CompanyCtx,
    start: Date,
    after: &Value,
    except: Uuid,
) -> AppResult<Vec<Date>> {
    let limit = Decimal::from(crate::corporate_tax::SMALL_BUSINESS_LIMIT);
    if !filings::ct_result(after).is_some_and(|r| r.relief_revenue() > limit) {
        return Ok(Vec::new());
    }
    let corrected = filings::ct_disclosed(st, ctx, Some(except)).await?;
    let later = filings::filed_after(st, ctx, "ct", start).await?;
    let relieved = |(approved, p): &(Value, filings::Period)| {
        filings::ct_result(corrected.get(&p.start).unwrap_or(approved)).is_some_and(|r| r.sbr_applied)
    };
    Ok(later.iter().filter(|x| relieved(x)).map(|(_, p)| p.start).collect())
}

/// Later filed Corporate Tax returns that used R&D credit that the return starting `start`, corrected to `after`, no
/// longer leaves them (CD 215/2025 Art. 6): each period and the credit it used beyond what is left; each needs its own
/// disclosure. Their figures are the latest submitted disclosure's (but `except`), else filed; what reaches each passes
/// through the periods between as later returns carry it (`filings::ct_carried_with`), one never approved worked out
/// again from its books.
pub(crate) async fn rd_overused(
    st: &AppState,
    ctx: &CompanyCtx,
    start: Date,
    after: &Value,
    except: Option<Uuid>,
) -> AppResult<Vec<(Date, Decimal)>> {
    use crate::corporate_tax as ct;
    if ct::Result::deserialize(&after["ct_result"]).is_err() {
        return Ok(Vec::new());
    }
    let later = filings::filed_after(st, ctx, "ct", start).await?;
    if later.is_empty() {
        return Ok(Vec::new());
    }
    let mut corrected = filings::ct_disclosed(st, ctx, except).await?;
    corrected.insert(start, after.clone());
    let mut out = Vec::new();
    for (approved, p) in later {
        let Some(r) = filings::ct_result(corrected.get(&p.start).unwrap_or(&approved)) else { break };
        let Some(Carried { rd: carry, .. }) = filings::ct_carried_with(st, ctx, &corrected, p.start).await? else {
            break;
        };
        let short = ct::rd_shortfall(&r, &carry, p.end);
        if short > Decimal::ZERO {
            out.push((p.start, short));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// The entries of submitted disclosures, on their submission day (source `disclosure`, left out of the VAT accounts'
/// reconciliation as payments to the FTA are): the tax difference against `book_to`, the penalty on 7370.
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Posting>> {
    let all: Vec<Stored> = load_all(st, ctx).await?.into_iter().filter(|d| d.status == "submitted").collect();
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let custom = ledger::settings(st, ctx).await?.accounts;
    let penalties =
        ledger::role_code(&custom, ledger::acct::TAX_PENALTIES).unwrap_or_else(|| ledger::acct::TAX_PENALTIES.into());
    let mut out = Vec::new();
    for d in &all {
        let (Some(on), Some(after)) = (d.submitted_on, d.data.figures.as_ref()) else { continue };
        let (before, filings::Period { due, .. }) = base(st, ctx, d).await?;
        let difference = round2(num(&after["payable"]) - num(&before["payable"]));
        let payable = crate::tax_account::payable_account(&d.kind);
        let mut lines = Vec::new();
        if let Some(account) = d.data.book_to.as_deref().filter(|_| !difference.is_zero()) {
            let mut booked = ledger::signed(account, difference);
            // Not deductible, nor its return taxed, on any expense account (CT Law Art. 33(6)).
            if d.kind == "ct" {
                booked = booked.tagged("corporate_tax");
            }
            lines.extend([booked, ledger::signed(payable, -difference)]);
        }
        let assessed = d.data.assessment_on.as_deref().and_then(v::parse_date);
        let later = d.data.assessed_later_on.as_deref().and_then(v::parse_date);
        let penalty = |assessed| penalty(&d.kind, difference, due, on, d.data.audit_notified, assessed).amount;
        let booked = penalty(if later.is_some() { None } else { assessed });
        if booked > Decimal::ZERO {
            lines.extend([PostLine::debit(&penalties, booked), PostLine::credit(payable, booked)]);
        }
        let memo = format!("Voluntary disclosure of the {} return from {}", d.kind.to_uppercase(), d.period_start);
        let reference = d.data.reference.clone().unwrap_or_default();
        if !lines.is_empty() {
            let (reference, memo) = (reference.clone(), memo.clone());
            out.push(Posting { date: on, source: "disclosure", source_id: Some(d.id), reference, memo, lines });
        }
        // The months from the submission to the assessment, known later (`assess`; never fewer: it is not before it).
        let rest = penalty(assessed) - booked;
        if let Some(day) = later.filter(|_| rest > Decimal::ZERO) {
            let lines = vec![PostLine::debit(&penalties, rest), PostLine::credit(payable, rest)];
            let memo = format!("{memo}: penalty to the tax assessment");
            out.push(Posting { date: day, source: "disclosure", source_id: Some(d.id), reference, memo, lines });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/disclosures", get(list_all))
        .route("/api/companies/{cid}/filings/{kind}/{start}/disclosures", get(list_return).post(create))
        .route("/api/companies/{cid}/disclosures/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/disclosures/{id}/approve", post(approve))
        .route("/api/companies/{cid}/disclosures/{id}/submit", post(submit))
        .route("/api/companies/{cid}/disclosures/{id}/assessment", post(assess))
        .route("/api/companies/{cid}/disclosures/{id}/export", get(export))
}

async fn list_all(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let mut out = Vec::new();
    for d in load_all(&st, &ctx).await?.iter().rev() {
        out.push(to_json(&st, &ctx, d, None).await?);
    }
    Ok(Json(json!(out)))
}

async fn list_return(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    let start = v::parse_date(&start).ok_or_else(AppError::not_found)?;
    let mut out = Vec::new();
    for d in load_all(&st, &ctx).await?.iter().filter(|d| d.kind == kind && d.period_start == start).rev() {
        out.push(to_json(&st, &ctx, d, None).await?);
    }
    Ok(Json(json!(out)))
}

#[derive(Deserialize)]
struct ReadQ {
    submitted_on: Option<String>,
}

/// `?submitted_on=`: the penalty as recording the submission on that day would (`submit`), shown before it is recorded.
async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ReadQ>,
) -> AppResult<Json<Value>> {
    let d = load_one(&st, &ctx, id).await?;
    let on = match q.submitted_on.as_deref().filter(|_| d.status != "submitted") {
        Some(day) => {
            Some(submission_day(&d, day, (st.filing_day)()).map_err(|code| AppError::field("submitted_on", code))?)
        }
        None => None,
    };
    Ok(Json(to_json(&st, &ctx, &d, on).await?))
}

/// The day a disclosure may be recorded as submitted on: a date from the day its error was known to today, and not
/// before 28 June 2021 (the 2017 penalty schedule, which `penalty` does not model).
fn submission_day(d: &Stored, day: &str, today: Date) -> Result<Date, &'static str> {
    match v::parse_date(day) {
        None => Err("invalid_date"),
        Some(x) if x > today || x < d.aware_on || x < crate::tax_account::RULE_2021 => Err("out_of_range"),
        Some(x) => Ok(x),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DisclosureIn {
    rows: Vec<Row>,
    reason: String,
    refund_id: Option<Uuid>,
    aware_on: String,
    audit_notified: bool,
    assessment_on: Option<String>,
    notes: Option<String>,
    book_to: Option<String>,
    /// The `revision` the form was read at; left out: whatever is stored now.
    revision: Option<String>,
}

/// Checks a disclosure's fields for a return of `kind` standing at `figures` (`base`): `(aware_on, data)`.
async fn checked(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    req: DisclosureIn,
    figures: &Value,
) -> AppResult<(Date, Data)> {
    let mut e = Errors::default();
    let aware = v::parse_date(&req.aware_on);
    match aware {
        None => e.add("aware_on", "invalid_date"),
        Some(d) if d > (st.filing_day)() => e.add("aware_on", "out_of_range"),
        _ => {}
    }
    if req.rows.is_empty() {
        e.add("rows", "required");
    }
    if req.rows.len() > 50 {
        e.add("rows", "too_long");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    let boxes: &[&str] = match kind {
        "vat" => &VAT_BOXES,
        "excise" => &EXCISE_BOXES,
        _ => &CT_BOXES,
    };
    for (i, r) in req.rows.iter().enumerate() {
        let field = |n: &str| format!("rows.{i}.{n}");
        if !boxes.contains(&r.box_id.as_str()) {
            e.add(field("box"), "invalid");
        }
        if r.online && (kind != "vat" || !filings::emirate_row(&r.box_id)) {
            e.add(field("online"), "invalid");
        }
        // What was received only shrinks: more is a transfer of the two companies' open returns.
        let most = if r.box_id == "losses_received" { Decimal::ZERO } else { max };
        e.decimal(&field("amount"), r.amount, -max, most, 2);
        e.decimal(&field("vat"), r.vat, -max, max, 2);
        // Zero-rated and exempt supplies carry no VAT; Corporate Tax rows correct taxable income only.
        if ((kind == "vat" && (r.box_id == "4" || r.box_id == "5")) || kind == "ct") && !r.vat.is_zero() {
            e.add(field("vat"), "out_of_range");
        }
        e.text(&field("note"), r.note.trim(), 0, 300);
    }
    received_checked(&req.rows, figures, &mut e);
    e.text("reason", req.reason.trim(), 1, 2000);
    e.opt_text("notes", &req.notes, 4000);
    let assessment_on = req.assessment_on.as_deref().map(str::trim).filter(|x| !x.is_empty());
    match assessment_on.map(v::parse_date) {
        Some(None) => e.add("assessment_on", "invalid_date"),
        Some(Some(d)) if d > (st.filing_day)() || !req.audit_notified => e.add("assessment_on", "out_of_range"),
        _ => {}
    }
    e.finish()?;
    let book_to = req.book_to.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    if let Some(code) = &book_to {
        let s = ledger::settings(st, ctx).await?;
        let chart = ledger::full_chart(st, ctx, &s).await?;
        let ok = chart.iter().any(|a| {
            a.code == *code
                && matches!(a.kind, ledger::AccountType::Expense | ledger::AccountType::Asset)
                && !code.starts_with("10")
                && *code != crate::tax_account::payable_account(kind)
        });
        if !ok {
            return Err(AppError::field("book_to", "invalid"));
        }
    }
    let rows = req
        .rows
        .into_iter()
        .map(|r| Row { amount: round2(r.amount), vat: round2(r.vat), note: r.note.trim().into(), ..r })
        .collect();
    let data = Data {
        rows,
        reason: req.reason.trim().into(),
        refund_id: req.refund_id,
        audit_notified: req.audit_notified,
        assessment_on: assessment_on.map(str::to_string),
        notes: req.notes,
        book_to,
        ..Default::default()
    };
    Ok((aware.expect("validated"), data))
}

/// A receiver's `losses_received` rows (Art. 38): each names a transfer received in `figures` (return schedule 17.2) and
/// takes at most what is left of it, after the rows before it; no other row names a company.
fn received_checked(rows: &[Row], figures: &Value, e: &mut Errors) {
    let mut left: BTreeMap<Uuid, Decimal> = BTreeMap::new();
    for l in figures["loss_transfers"]["lines"].as_array().into_iter().flatten().filter(|l| l["direction"] == "in") {
        if let Some(c) = l["company"].as_str().and_then(|c| c.parse().ok()) {
            *left.entry(c).or_default() += num(&l["amount"]);
        }
    }
    for (i, r) in rows.iter().enumerate() {
        let field = |n: &str| format!("rows.{i}.{n}");
        match (r.box_id == "losses_received", r.company) {
            (true, None) => e.add(field("company"), "required"),
            (true, Some(c)) => match left.get_mut(&c) {
                None => e.add(field("company"), "invalid"),
                Some(rest) => {
                    *rest = rest.saturating_add(r.amount); // an amount beyond the limit is refused by the caller
                    if *rest < Decimal::ZERO {
                        e.add(field("amount"), "out_of_range");
                    }
                }
            },
            (false, Some(_)) => e.add(field("company"), "invalid"),
            (false, None) => {}
        }
    }
}

/// A disclosure of a filed return (accountants prepare, owners and admins approve and submit).
async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<DisclosureIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let start = v::parse_date(&start).ok_or_else(AppError::not_found)?;
    // What it starts from: the return as filed, or its last submitted disclosure (`base`).
    let (figures, _) = prior_figures(&st, &ctx, &kind, start, None).await?;
    let (aware, data) = checked(&st, &ctx, &kind, req, &figures).await?;
    check_rows(&kind, &figures, &data.rows)?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO disclosures (id, company_id, kind, period_start, status, aware_on, data, created_by) \
         VALUES ($1, $2, $3, $4, 'draft', $5, $6, $7)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&kind)
    .bind(start)
    .bind(aware)
    .bind(seal_doc(&ctx.dek, "disclosures", id, &data))
    .bind(ctx.auth.user_id)
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(
        &mut tx,
        "disclosure.created",
        json!({ "disclosure_id": id, "kind": kind, "period_start": start.to_string() }),
    )
    .await?;
    tx.commit().await?;
    let d = load_one(&st, &ctx, id).await?;
    Ok((StatusCode::CREATED, Json(to_json(&st, &ctx, &d, None).await?)).into_response())
}

/// Writes `d`'s status, dates and data only over the version it was read at, and takes the new version: of two
/// requests that read the same version (two assessments recorded at once), the second gets `409 disclosure_changed`.
async fn save(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, d: &mut Stored) -> AppResult<()> {
    let at = sqlx::query_scalar(
        "UPDATE disclosures SET status = $3, aware_on = $4, submitted_on = $5, data = $6, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $7 RETURNING updated_at",
    )
    .bind(d.id)
    .bind(ctx.id)
    .bind(&d.status)
    .bind(d.aware_on)
    .bind(d.submitted_on)
    .bind(seal_doc(&ctx.dek, "disclosures", d.id, &d.data))
    .bind(d.updated_at)
    .fetch_optional(&mut *tx)
    .await?;
    d.updated_at =
        at.ok_or_else(|| AppError::conflict("disclosure_changed", "This disclosure was changed meanwhile; reload it"))?;
    Ok(())
}

/// Changes a draft, or an approved disclosure, which goes back to draft.
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DisclosureIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut d = load_one(&st, &ctx, id).await?;
    if d.status == "submitted" {
        return Err(AppError::conflict("submitted", "A submitted disclosure cannot change: prepare another one"));
    }
    unchanged(&ctx, &d, &req.revision, None)?;
    let (figures, _) = base(&st, &ctx, &d).await?;
    let (aware, data) = checked(&st, &ctx, &d.kind, req, &figures).await?;
    check_rows(&d.kind, &figures, &data.rows)?;
    (d.aware_on, d.data, d.status) = (aware, data, "draft".into());
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, &ctx, &mut d).await?;
    ctx.audit_tx(&mut tx, "disclosure.updated", json!({ "disclosure_id": id })).await?;
    tx.commit().await?;
    Ok(Json(to_json(&st, &ctx, &d, None).await?))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<filings::RevisionIn>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let d = load_one(&st, &ctx, id).await?;
    if d.status == "submitted" {
        return Err(AppError::conflict("submitted", "A submitted disclosure is kept"));
    }
    unchanged(&ctx, &d, &shown.revision, None)?;
    let mut tx = ctx.begin(&st.db).await?;
    let gone = sqlx::query(
        "DELETE FROM disclosures WHERE id = $1 AND company_id = $2 AND status <> 'submitted' AND updated_at = $3",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(d.updated_at)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if gone == 0 {
        return Err(AppError::conflict("disclosure_changed", "This disclosure was changed meanwhile; reload it"));
    }
    ctx.audit_tx(&mut tx, "disclosure.deleted", json!({ "disclosure_id": id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Approves the figures the approver was shown (`revision`; left out: as they work out now) and keeps them: a draft, or
/// an approved disclosure whose figures changed since (another disclosure of the return submitted first).
async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(req): InputOr<filings::RevisionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut d = load_one(&st, &ctx, id).await?;
    if d.status == "submitted" {
        return Err(AppError::conflict("conflict", "A submitted disclosure is final"));
    }
    let shown = view(&st, &ctx, &d, None).await?.1;
    unchanged(&ctx, &d, &req.revision, Some(&shown))?;
    if d.status == "approved" && d.data.approved_figures.as_deref() == Some(&approval(&shown)) {
        return Err(AppError::conflict("conflict", "It is approved as it stands"));
    }
    check_rows(&d.kind, &base(&st, &ctx, &d).await?.0, &d.data.rows)?;
    (d.data.approved_by, d.data.approved_at) = (Some(ctx.auth.name.clone()), Some(rfc3339(OffsetDateTime::now_utc())));
    d.data.approved_figures = Some(approval(&shown));
    d.status = "approved".into();
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, &ctx, &mut d).await?;
    ctx.audit_tx(&mut tx, "disclosure.approved", json!({ "disclosure_id": id })).await?;
    tx.commit().await?;
    Ok(Json(to_json(&st, &ctx, &d, None).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SubmitIn {
    tax_assessment: Option<TaxAssessment>,
    reference: String,
    submitted_on: String,
    /// The `revision` the member submitted from; left out: whatever is approved now.
    revision: Option<String>,
}

/// TPL Art. 10(3), as amended by Decree-Law 15/2026. Independent of
/// assessment_on, which dates an audit penalty.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TaxAssessment {
    issued: bool,
    payable: Option<Decimal>,
}

pub(crate) fn assessment_required(on: Date, difference: Decimal) -> bool {
    on >= time::macros::date!(2026 - 11 - 10) && difference < Decimal::ZERO
}

pub(crate) fn check_assessment(
    on: Date,
    difference: Decimal,
    corrected: Decimal,
    answer: Option<TaxAssessment>,
) -> AppResult<Option<TaxAssessment>> {
    if !assessment_required(on, difference) {
        return Ok(None);
    }
    let mut a = answer.ok_or_else(|| AppError::field("tax_assessment", "required"))?;
    if a.issued {
        let amount = a.payable.ok_or_else(|| AppError::field("assessed_payable", "required"))?;
        let mut errors = Errors::default();
        errors.decimal("assessed_payable", amount, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
        errors.finish()?;
        if corrected < amount {
            return Err(AppError::field("assessed_payable", "assessment_review"));
        }
    } else {
        a.payable = None;
    }
    Ok(Some(a))
}

/// Records the submission on EmaraTax: final from now on, booked on its day, and in the FTA account.
async fn submit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SubmitIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut d = load_one(&st, &ctx, id).await?;
    if d.status != "approved" {
        return Err(AppError::conflict("conflict", "Approve the disclosure first"));
    }
    let mut e = Errors::default();
    e.text("reference", req.reference.trim(), 1, 60);
    let on = submission_day(&d, &req.submitted_on, (st.filing_day)());
    if let Err(code) = on {
        e.add("submitted_on", code);
    }
    e.finish()?;
    let on = on.expect("validated");
    // Its entries post on the submission day, which must be open.
    filings::ensure_unlocked(&st.db, ctx.id, on).await?;
    // Serialize the read of the previous submission with the write of its successor.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    // The version approved now, read under the lock every change of it waits for (`update`, `approve`: `begin`): one
    // edited and approved again since the member's screen showed it is not submitted in its place, nor one whose
    // figures changed since they were approved (another disclosure of the return submitted first: `base`).
    d = load_one(&st, &ctx, id).await?;
    if d.status != "approved" {
        return Err(AppError::conflict("disclosure_changed", "This disclosure was changed meanwhile; reload it"));
    }
    let shown = view(&st, &ctx, &d, None).await?.1;
    unchanged(&ctx, &d, &req.revision, Some(&shown))?;
    if d.data.approved_figures.as_deref() != Some(&approval(&shown)) {
        return Err(AppError::conflict(
            "disclosure_changed",
            "The disclosure's figures changed since it was approved: review them and approve it again",
        ));
    }
    // Each disclosure starts from the one submitted before it (`base`, by date): dated earlier, it would come first.
    let last = load_all(&st, &ctx).await?.into_iter().rfind(|x| {
        (&x.kind, x.period_start, x.status.as_str()) == (&d.kind, d.period_start, "submitted")
            && (x.submitted_on, x.created_at) > (Some(on), d.created_at)
    });
    if let Some(x) = last {
        let day = x.submitted_on.map(|x| x.to_string()).unwrap_or_default();
        // On the same day the one recorded first goes first (`base`).
        let message = if x.submitted_on == Some(on) {
            format!(
                "A disclosure of this return recorded after this one was submitted on {day}: date this one after it"
            )
        } else {
            format!("A disclosure of this return was submitted on {day}: date this one on or after it")
        };
        return Err(AppError::conflict("disclosure_order", message));
    }
    d.data.route = shown[3].as_str().map(str::to_string); // `reviewed`
    let (before, filings::Period { end, .. }) = base(&st, &ctx, &d).await?;
    check_rows(&d.kind, &before, &d.data.rows)?;
    // A disclosure submitted since may have left less of a transfer received than this one takes off.
    let mut e = Errors::default();
    received_checked(&d.data.rows, &before, &mut e);
    e.finish()?;
    let after = corrected(&d.kind, &before, &d.data.rows, end, carried_in(&st, &ctx, &d).await?);
    let difference = round2(num(&after["payable"]) - num(&before["payable"]));
    // The FTA may have decided a refund since approval. The exclusive company lock
    // serialises this read with every account writer. Test the actual submission date.
    let mut last = crate::tax_account::expiry(end);
    if on > last && on >= time::macros::date!(2026 - 01 - 01) && d.data.refund_id.is_some() {
        let account = crate::tax_account::compute(&crate::tax_account::load(&st.db, &ctx).await?, on);
        last = last_day(&d, end, difference, &account);
    }
    check_limit(on, last)?;
    // Corporate Tax: a tax paid by credits, losses used, created, carried forward or moved to or from another company
    // (Art. 37-38), R&D credits carried forward or clawed back change without a difference.
    let ct_change = d.kind == "ct"
        && [
            "/tax_due",
            "/revenue",
            "/interest_cap/carried_forward",
            "/losses/used",
            "/losses/created",
            "/losses/carried_forward",
            "/loss_transfers/transferred",
            "/loss_transfers/received_used",
            "/loss_transfers/received_unused",
            "/rd/carried_forward",
            "/rd/clawback",
        ]
        .iter()
        .any(|p| num(after.pointer(p).unwrap_or(&Value::Null)) != num(before.pointer(p).unwrap_or(&Value::Null)));
    // What later periods start from, by the period each part arose in: a total can stay while its parts change.
    let carried = |f: &Value| filings::ct_result(f).map(|r| (r.losses_after, r.interest_after, r.rd_after));
    let ct_change = ct_change || (d.kind == "ct" && carried(&after) != carried(&before));
    if difference.is_zero() && !ct_change && route(&d.kind, difference, &d.data.rows, true) != "required" {
        return Err(AppError::conflict("no_difference", "This disclosure changes nothing the FTA needs to know"));
    }
    d.data.tax_assessment = check_assessment(on, difference, num(&after["payable"]), req.tax_assessment)?;
    (d.data.figures, d.data.reference, d.data.submitted_by) =
        (Some(after), Some(req.reference.trim().to_string()), Some(ctx.auth.name.clone()));
    (d.status, d.submitted_on) = ("submitted".into(), Some(on));
    let h = filings::holidays(&st.db, ctx.id).await?;
    filings::ensure_uncorrected(&mut tx, &ctx, &d).await?;
    save(&mut tx, &ctx, &mut d).await?;
    let mut entry = crate::tax_account::NewEntry::payment(&d.kind, Some(d.period_start), Some(d.id), difference, on);
    (entry.entry, entry.due_on, entry.origin_end) =
        ("assessed", Some(filings::business_days_after(&h, on, 20)), Some(end));
    entry.reference = d.data.reference.clone();
    crate::tax_account::assess_disclosure(&mut tx, &ctx, &entry).await?;
    ctx.audit_tx(
        &mut tx,
        "disclosure.submitted",
        json!({ "disclosure_id": id, "kind": d.kind, "period_start": d.period_start.to_string() }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(to_json(&st, &ctx, &d, None).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AssessIn {
    assessment_on: String,
    /// The `revision` the member recorded it from; left out: whatever is stored now.
    revision: Option<String>,
}

/// The day the FTA's tax assessment was received, after a disclosure under the rule before 14 April 2026 was submitted
/// on an audit notice with its penalty estimated to the submission (CD 49/2021 Table 1 item 12(2)(a)): the penalty runs
/// to that day now. The estimate stays booked on the submission day; the rest is booked today (`postings`).
async fn assess(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<AssessIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut d = load_one(&st, &ctx, id).await?;
    let Some(on) =
        d.submitted_on.filter(|on| d.status == "submitted" && d.kind != "ct" && *on < crate::tax_account::RULE_2026)
    else {
        return Err(AppError::conflict(
            "conflict",
            "Only a submitted VAT or Excise disclosure of before 14 April 2026 takes it",
        ));
    };
    if !d.data.audit_notified || d.data.assessment_on.is_some() {
        return Err(AppError::conflict("conflict", "Its penalty is not an estimate waiting for the assessment"));
    }
    unchanged(&ctx, &d, &req.revision, None)?;
    let today = filings::today();
    match v::parse_date(&req.assessment_on) {
        None => return Err(AppError::field("assessment_on", "invalid_date")),
        Some(x) if x < on || x > today => return Err(AppError::field("assessment_on", "out_of_range")),
        Some(x) => d.data.assessment_on = Some(x.to_string()),
    }
    d.data.assessed_later_on = Some(today.to_string());
    filings::ensure_unlocked(&st.db, ctx.id, today).await?;
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, &ctx, &mut d).await?;
    ctx.audit_tx(&mut tx, "disclosure.assessed", json!({ "disclosure_id": id })).await?;
    tx.commit().await?;
    Ok(Json(to_json(&st, &ctx, &d, None).await?))
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

/// The disclosure as previously declared and new figures per box (the EmaraTax form's columns), with its reason,
/// dates and penalty: sealed JSON, CSV, XLSX or PDF ("Check a return file" reads them).
async fn export(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    let d = load_one(&st, &ctx, id).await?;
    let doc = to_json(&st, &ctx, &d, None).await?;
    let format = q.format.as_deref().unwrap_or("json");
    let key = crate::return_file::key(&st.db).await?;
    let name = format!("VD-{}-{}-{}", d.kind.to_uppercase(), d.period_start, d.id.simple());
    ctx.audit(&st.db, "disclosure.exported", json!({ "disclosure_id": id, "format": format })).await;
    if format == "json" {
        let profile = ctx.profile(&st.db).await?;
        let mut out = doc.clone();
        out["form"] = json!(format!("{}-VD", d.kind.to_uppercase()));
        // A VAT group's return was the group's: its TRN, as the return's own export (`filings::export_json`).
        let trn = doc["before"]["group_trn"].as_str().map(String::from).or(profile.trn);
        out["taxpayer"] = json!({ "legal_name": profile.legal_name, "trn": trn });
        out["generator"] = json!(crate::version::product());
        let body = crate::return_file::json(&key, out).into_bytes();
        return Ok(crate::io::download("application/json", format!("{name}.json"), body));
    }
    let (value, tax) = if d.kind == "excise" { ("value", "tax") } else { ("amount", "vat") };
    let rows_of = |f: &Value| -> BTreeMap<String, (String, String)> {
        let mut m = BTreeMap::new();
        for b in f["boxes"].as_array().into_iter().flatten() {
            let cell = |c: &str| match &b[c] {
                Value::Null => String::new(),
                x => x.as_str().map_or_else(|| x.to_string(), str::to_string),
            };
            m.insert(b["box"].as_str().unwrap_or_default().to_string(), (cell(value), cell(tax)));
        }
        m
    };
    let (before, after) = (rows_of(&doc["before"]), rows_of(&doc["after"]));
    let mut rows: Vec<Vec<String>> = Vec::new();
    for b in doc["before"]["boxes"].as_array().into_iter().flatten() {
        let k = b["box"].as_str().unwrap_or_default();
        let (b0, b1) = before.get(k).cloned().unwrap_or_default();
        let (a0, a1) = after.get(k).cloned().unwrap_or_default();
        rows.push(vec![k.into(), b0, b1, a0, a1]);
    }
    if d.kind == "ct" {
        for k in [
            "revenue",
            "interest_cap/carried_forward",
            "income_before_losses",
            "losses/used",
            "losses/created",
            "losses/carried_forward",
            "taxable_income",
            "tax_due",
            "payable",
        ] {
            let cell = |f: &Value| f.pointer(&format!("/{k}")).and_then(Value::as_str).unwrap_or_default().to_string();
            rows.push(vec![
                k.replace('/', "_"),
                cell(&doc["before"]),
                String::new(),
                cell(&doc["after"]),
                String::new(),
            ]);
        }
    }
    let header = ["Box", "Previously declared", "Tax previously declared", "Corrected", "Tax corrected"]
        .map(String::from)
        .to_vec();
    let text = |k: &str| doc[k].as_str().unwrap_or_default().to_string();
    let notes = vec![
        format!(
            "{} return {} – {} · status {}",
            d.kind.to_uppercase(),
            text("period_start"),
            text("period_end"),
            d.status
        ),
        if doc["route"] == "time_barred" {
            format!("Error found on {} · disclosure period closed · reason: {}", text("aware_on"), d.data.reason)
        } else {
            format!(
                "Error found on {} · disclose by {} · reason: {}",
                text("aware_on"),
                text("deadline"),
                d.data.reason
            )
        },
        format!(
            "Tax difference AED {} · penalty estimate AED {}",
            doc["difference"].as_str().unwrap_or("0"),
            doc["penalty"]["amount"].as_str().unwrap_or("0")
        ),
    ];
    crate::return_file::table(&key, format, &name, "Voluntary disclosure", notes, header, rows).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// Two reductions of a transfer received that fit a decimal alone but not together: refused, not added up first.
    #[test]
    fn received_losses_beyond_the_limit_do_not_overflow() {
        let from = Uuid::now_v7();
        let figures =
            json!({ "loss_transfers": { "lines": [{ "direction": "in", "company": from, "amount": "1000" }] } });
        let row = Row {
            box_id: "losses_received".into(),
            amount: -d("50000000000000000000000000000"),
            company: Some(from),
            ..Default::default()
        };
        let mut e = Errors::default();
        received_checked(&[row.clone(), row], &figures, &mut e);
        assert_eq!(e.0, [("rows.0.amount".to_string(), "out_of_range"), ("rows.1.amount".to_string(), "out_of_range")]);
    }

    #[test]
    fn penalty_is_one_percent_a_month_or_part() {
        let p = |difference: &str, due, on, audit| {
            let x = penalty("vat", d(difference), due, on, audit, None);
            (x.months, x.amount)
        };
        // 10,001 against a return due 28 April 2026, disclosed 1 July: three months, 300.03.
        assert_eq!(p("10001", date!(2026 - 04 - 28), date!(2026 - 07 - 01), false), (3, d("300.03")));
        // 12,000 disclosed 20 August: four months, 480; after an audit notice 1,800 more.
        assert_eq!(p("12000", date!(2026 - 04 - 28), date!(2026 - 08 - 20), false), (4, d("480.00")));
        assert_eq!(p("12000", date!(2026 - 04 - 28), date!(2026 - 08 - 20), true), (4, d("2280.00")));
        // In the taxpayer's favour: none.
        assert_eq!(p("-5000", date!(2026 - 04 - 28), date!(2026 - 08 - 20), true).1, d("0.00"));
    }

    #[test]
    fn before_14_april_2026_the_earlier_schedule_applies() {
        let due = date!(2024 - 04 - 28);
        let p = |kind: &str, on, audit| penalty(kind, d("10000"), due, on, audit, None);
        // Disclosed on 13 April 2026, within the second year after the due date: 10% (Cabinet Decision 49/2021).
        assert_eq!(
            (p("vat", date!(2026 - 04 - 13), false).rule, p("vat", date!(2026 - 04 - 13), false).amount),
            ("2021", d("1000.00"))
        );
        // On 14 April 2026 the monthly rule: 24 months or part, 24%.
        let new = p("vat", date!(2026 - 04 - 14), false);
        assert_eq!((new.rule, new.months, new.amount), ("2026", 24, d("2400.00")));
        // On an anniversary of the due date still the year ending then; the day after, the next year's rate.
        let year = |on| p("excise", on, false).rate;
        assert_eq!(year(date!(2024 - 05 - 01)), d("0.05"));
        assert_eq!(year(date!(2025 - 04 - 28)), d("0.05"));
        assert_eq!(year(date!(2025 - 04 - 29)), d("0.10"));
        assert_eq!(year(date!(2026 - 04 - 13)), d("0.10"));
        let early = |on| penalty("vat", d("10000"), date!(2021 - 07 - 28), on, false, None).rate;
        assert_eq!((early(date!(2024 - 07 - 28)), early(date!(2024 - 07 - 29))), (d("0.20"), d("0.30")));
        assert_eq!((early(date!(2025 - 07 - 28)), early(date!(2025 - 07 - 29))), (d("0.30"), d("0.40")));
        // After an audit notice: 50% and 4% for each month or part from the due date, 24 to 13 April 2026.
        let audit = p("vat", date!(2026 - 04 - 13), true);
        assert_eq!((audit.months, audit.amount), (24, d("14600.00")));
        // On or before the due date the return is corrected within its deadline: nothing; the day after, 5%.
        for (on, amount) in [(date!(2024 - 04 - 20), "0.00"), (due, "0.00"), (date!(2024 - 04 - 29), "500.00")] {
            assert_eq!((p("vat", on, false).rule, p("vat", on, false).amount), ("2021", d(amount)), "{on}");
        }
        assert_eq!(p("vat", due, true).amount, d("5000.00"), "an audit notice: 50% whatever the day");
        // After an audit notice the 4% a month runs to the tax assessment's receipt: 10,000 due 28 January 2025,
        // disclosed 10 February, assessed 10 April: three months, 6,200; until then an estimate to the disclosure.
        let audited =
            |assessed| penalty("vat", d("10000"), date!(2025 - 01 - 28), date!(2025 - 02 - 10), true, assessed);
        let (known, guess) = (audited(Some(date!(2025 - 04 - 10))), audited(None));
        assert_eq!((known.months, known.amount, known.provisional), (3, d("6200.00"), false));
        assert_eq!((guess.months, guess.amount, guess.provisional), (1, d("5400.00"), true));
        assert!(!penalty("vat", d("10000"), due, date!(2026 - 05 - 01), true, None).provisional, "the 2026 rule");
        // Corporate Tax had the monthly rule from its start (Cabinet Decision 75/2023).
        assert_eq!(p("ct", date!(2026 - 04 - 13), false).amount, d("2400.00"));
    }

    fn route_vat(difference: Decimal, rows: &[Row]) -> &'static str {
        route("vat", difference, rows, true)
    }

    #[test]
    fn the_law_routes_the_difference() {
        let row = |b: &str, amount: &str| Row { box_id: b.into(), amount: d(amount), ..Default::default() };
        assert_eq!(route_vat(d("10000.01"), &[row("1b", "1")]), "required");
        assert_eq!(route_vat(d("10000.00"), &[row("1b", "1")]), "next_return");
        assert_eq!(route_vat(d("-20000"), &[row("9", "1")]), "optional");
        assert_eq!(route_vat(Decimal::ZERO, &[row("1b", "-5"), row("1a", "5")]), "required", "moved between emirates");
        assert_eq!(route_vat(Decimal::ZERO, &[row("4", "100")]), "required", "zero-rated misreported");
        assert_eq!(route_vat(Decimal::ZERO, &[row("4", "0")]), "next_return", "a nil row misreports nothing");
        // Moved between emirates with a difference of its own: a disclosure, as in a return (`correction_checks`).
        let shifted = |vat: &str| {
            [
                Row { box_id: "1a".into(), amount: d("1000"), vat: d("50"), ..Default::default() },
                Row { box_id: "1b".into(), amount: d("-1000"), vat: d(vat), ..Default::default() },
                Row { box_id: "9".into(), amount: d("-200"), vat: d("-10"), ..Default::default() },
            ]
        };
        assert_eq!(route_vat(d("10"), &shifted("-50")), "required");
        assert_eq!(route_vat(d("35"), &shifted("-25")), "next_return", "partly a new supply: a plain correction");
        // Deregistered, its final return filed: no return is left to take AED 10,000.
        assert_eq!(route("vat", d("10000.00"), &[row("1b", "1")], false), "required");
        assert_eq!(route("vat", d("-500"), &[row("1b", "-1")], false), "optional");
        // Art. 10(1) is about payable tax understated: no difference, nothing to disclose, as `submit` answers.
        assert_eq!(route("vat", Decimal::ZERO, &[row("1b", "0")], false), "next_return");
        assert_eq!(route("vat", d("0.01"), &[row("1b", "0.2")], false), "required");
    }

    #[test]
    fn corrected_figures_recompute_the_totals() {
        let filed = json!({ "payable": "2500.00", "boxes": [
            { "box": "1b", "amount": "50000.00", "vat": "2500.00", "adjustment": "0.00" },
            { "box": "4", "amount": "0.00", "vat": null, "adjustment": null },
            { "box": "8", "amount": "50000.00", "vat": "2500.00", "adjustment": "0.00" },
            { "box": "9", "amount": "0.00", "vat": "0.00", "adjustment": "0.00" },
            { "box": "14", "amount": null, "vat": "2500.00", "adjustment": null },
        ]});
        let rows = [Row { box_id: "1b".into(), amount: d("240000"), vat: d("12000"), ..Default::default() }];
        let after = corrected("vat", &filed, &rows, date!(2026 - 03 - 31), None);
        assert_eq!(after["payable"], "14500.00");
        let b = |x: &str| after["boxes"].as_array().unwrap().iter().find(|r| r["box"] == x).unwrap().clone();
        assert_eq!(
            (b("1b")["vat"].as_str(), b("8")["vat"].as_str(), b("14")["vat"].as_str()),
            (Some("14500.00"), Some("14500.00"), Some("14500.00"))
        );
        assert!(b("4")["vat"].is_null(), "no VAT column on zero-rated supplies");
        // Excise: box 1 up 2,000, the payable follows.
        let ex = json!({ "payable": "500.00", "boxes": [{ "box": "1", "value": "1000.00", "tax": "500.00" },
            { "box": "6", "value": "1000.00", "tax": "500.00" }, { "box": "7", "value": "0.00", "tax": "0.00" },
            { "box": "8", "value": "0.00", "tax": "500.00" }]});
        let after = corrected(
            "excise",
            &ex,
            &[Row { box_id: "1".into(), amount: d("4000"), vat: d("2000"), ..Default::default() }],
            date!(2026 - 01 - 31),
            None,
        );
        assert_eq!(after["payable"], "2500.00");
    }

    const YEAR: Date = date!(2026 - 12 - 31);

    fn ct_filed(r: crate::corporate_tax::Result) -> Value {
        json!({ "taxable_income": r.taxable_income, "tax_due": r.tax, "payable": r.payable, "ct_result": r })
    }

    fn ct_rows(amount: &str) -> [Row; 1] {
        [Row { box_id: "taxable_income".into(), amount: d(amount), ..Default::default() }]
    }

    /// A second disclosure starts from the first one's corrected result: 400,000 filed (2,250 of tax), less 20,000
    /// twice, is taxed 450 and then nothing, never less.
    #[test]
    fn successive_corporate_tax_disclosures_start_from_the_corrected_income() {
        let filed = ct_filed(crate::corporate_tax::Result {
            taxable_person: true,
            taxable_income: d("400000"),
            zero_rate_band: d("375000.00"),
            tax: d("2250.00"),
            payable: d("2250.00"),
            ..Default::default()
        });
        let mut filed = filed;
        filed["tax_summary"] = json!([{ "line": 23, "key": "taxable_income", "amount": "400000.00", "aed": "400000" }]);
        let first = corrected("ct", &filed, &ct_rows("-20000"), YEAR, None);
        assert_eq!((first["tax_due"].as_str(), first["payable"].as_str()), (Some("450.00"), Some("450.00")));
        assert!(first["tax_summary"].is_null(), "the filed lines 1-26 are not the corrected return's: {first}");
        let second = corrected("ct", &first, &ct_rows("-20000"), YEAR, None);
        assert_eq!(
            (second["taxable_income"].as_str(), second["tax_due"].as_str(), second["payable"].as_str()),
            (Some("360000.00"), Some("0.00"), Some("0.00"))
        );
    }

    /// The loss relief is worked out again (CT Law Art. 37-39): 500,000 filed (11,250 of tax) less 1,300,000 is a loss of
    /// 800,000 carried forward and no tax, 300,000 back leaves 500,000; a period that used 750,000 of the 800,000 it
    /// brought in, 400,000 up, uses all of it. Under Small Business Relief nothing is used or created (Art. 21(2)(d)).
    #[test]
    fn a_corporate_tax_disclosure_works_the_losses_out_again() {
        use crate::corporate_tax::{LossBlock, Result};
        let shown = |f: &Value| {
            [
                "/income_before_losses",
                "/losses/used",
                "/losses/created",
                "/losses/carried_forward",
                "/taxable_income",
                "/tax_due",
            ]
            .map(|p| f.pointer(p).and_then(Value::as_str).unwrap_or("-").to_string())
        };
        let band = d("375000.00");
        let filed = ct_filed(Result {
            taxable_person: true,
            income_before_losses: d("500000"),
            taxable_income: d("500000"),
            zero_rate_band: band,
            tax: d("11250.00"),
            payable: d("11250.00"),
            ..Default::default()
        });
        let loss = corrected("ct", &filed, &ct_rows("-1300000"), YEAR, None);
        assert_eq!(shown(&loss), ["-800000.00", "0.00", "800000.00", "800000.00", "0.00", "0.00"]);
        let r: Result = serde_json::from_value(loss["ct_result"].clone()).unwrap();
        assert_eq!(r.losses_after, [LossBlock { origin_end: YEAR, amount: d("800000.00") }]);
        let less = corrected("ct", &loss, &ct_rows("300000"), YEAR, None);
        assert_eq!(shown(&less), ["-500000.00", "0.00", "500000.00", "500000.00", "0.00", "0.00"]);

        let e25 = date!(2025 - 12 - 31);
        let used = ct_filed(Result {
            taxable_person: true,
            income_before_losses: d("1000000"),
            losses_available: d("800000"),
            losses_used: d("750000"),
            losses_after: vec![LossBlock { origin_end: e25, amount: d("50000") }],
            taxable_income: d("250000"),
            zero_rate_band: band,
            ..Default::default()
        });
        let up = corrected("ct", &used, &ct_rows("400000"), YEAR, None);
        assert_eq!(shown(&up), ["1400000.00", "800000.00", "0.00", "0.00", "600000.00", "20250.00"]);

        let sbr = ct_filed(Result {
            taxable_person: true,
            sbr_eligible: true,
            sbr_applied: true,
            income_before_losses: d("100000"),
            taxable_income: d("0.00"),
            losses_used: d("0.00"),
            loss_created: d("0.00"),
            losses_available: d("200000"),
            losses_after: vec![LossBlock { origin_end: e25, amount: d("200000") }],
            zero_rate_band: band,
            tax_without_sbr: Some(d("0.00")),
            ..Default::default()
        });
        let down = corrected("ct", &sbr, &ct_rows("-400000"), YEAR, None);
        assert_eq!(shown(&down), ["-300000.00", "0.00", "0.00", "200000.00", "0.00", "0.00"]);
    }

    /// A transfer of a Tax Loss is at most what the corrected period has to give (Art. 38(2)(c)): a loss of 600,000, all
    /// transferred, corrected by +400,000 leaves 200,000; the schedule says so and names the receiver, whose return
    /// needs its own disclosure.
    #[test]
    fn a_disclosure_that_shrinks_a_transferred_loss_reduces_the_transfer() {
        let r = crate::corporate_tax::Result {
            taxable_person: true,
            income_before_losses: d("-600000.00"),
            loss_created: d("600000.00"),
            losses_transferred: d("600000.00"),
            zero_rate_band: d("375000.00"),
            ..Default::default()
        };
        let mut filed = ct_filed(r);
        let to = Uuid::now_v7();
        let line = json!({ "direction": "out", "company": to, "name": "Falcon East LLC", "trn": null, "amount": "600000.00",
                           "ownership": "100.00" });
        filed["loss_transfers"] = json!({ "lines": [line], "received_used": "0", "received_unused": "0",
                                          "transferred": "600000.00" });
        let after = corrected("ct", &filed, &ct_rows("400000"), YEAR, None);
        let t = &after["loss_transfers"];
        assert_eq!(
            (t["transferred"].as_str(), t["lines"][0]["amount"].as_str()),
            (Some("200000.00"), Some("200000.00"))
        );
        let reduced = json!({ "company": to, "name": "Falcon East LLC", "trn": null, "filed": "600000.00",
                              "corrected": "200000.00" });
        assert_eq!(transfers_reduced(&filed, &after), [reduced]);
        assert_eq!(transfers_reduced(&filed, &filed), Vec::<Value>::new());
    }

    /// Two transfers of a year that lost 600,000 with 300,000 older: 600,000 under an ownership of that year only, then
    /// 300,000 out of any. Corrected by +400,000 the first keeps the 200,000 left of the year's loss, the second its own.
    #[test]
    fn a_reduced_transfer_is_the_one_whose_loss_shrank() {
        use crate::corporate_tax::{Given, LossBlock, Result};
        let (first, last) = (date!(2026 - 01 - 01), date!(2025 - 12 - 31));
        let given = |from, amount| Given { from, amount: d(amount) };
        let mut filed = ct_filed(Result {
            taxable_person: true,
            income_before_losses: d("-600000.00"),
            loss_created: d("600000.00"),
            losses_available: d("300000.00"),
            losses_brought_in: vec![LossBlock { origin_end: last, amount: d("300000.00") }],
            losses_transferred: d("900000.00"),
            transfers: vec![given(Some(first), "600000.00"), given(None, "300000.00")],
            zero_rate_band: d("375000.00"),
            ..Default::default()
        });
        let line =
            |amount: &str| json!({ "direction": "out", "company": Uuid::now_v7(), "name": "Falcon", "amount": amount });
        filed["loss_transfers"] =
            json!({ "lines": [line("600000.00"), line("300000.00")], "transferred": "900000.00" });
        let after = corrected("ct", &filed, &ct_rows("400000"), YEAR, None);
        let t = &after["loss_transfers"];
        assert_eq!(
            (&t["lines"][0]["amount"], &t["lines"][1]["amount"], &t["transferred"]),
            (&json!("200000.00"), &json!("300000.00"), &json!("500000.00"))
        );
    }

    /// R&D Tax Credits are never refunded (MD 24/2026 Art. 2(2)): 500,000 taxed 11,250, all of it paid by the credit,
    /// corrected down by 125,000 owes nothing and carries the 11,250 forward again; corrected up, the credit pays more.
    #[test]
    fn a_corporate_tax_disclosure_never_refunds_a_credit() {
        use crate::corporate_tax::{RdBlock, RdCarry, RdLastClaim, RdSchedule, Result};
        let end = date!(2026 - 12 - 31);
        let filed = ct_filed(Result {
            taxable_person: true,
            taxable_income: d("500000"),
            zero_rate_band: d("375000.00"),
            tax: d("11250.00"),
            rd_tax_credit: d("11250.00"),
            payable: d("0.00"),
            rd: Some(RdSchedule {
                credit: d("108000.00"),
                used: d("11250.00"),
                carried_forward: d("96750.00"),
                ..Default::default()
            }),
            rd_after: RdCarry {
                credits: vec![RdBlock { origin_end: end, amount: d("96750.00") }],
                used: d("11250.00"),
                last_claim: Some(RdLastClaim { end, qfzp: false }),
            },
            ..Default::default()
        });
        let down = corrected("ct", &filed, &ct_rows("-125000"), YEAR, None);
        assert_eq!((down["tax_due"].as_str(), down["payable"].as_str()), (Some("0.00"), Some("0.00")));
        let r: Result = serde_json::from_value(down["ct_result"].clone()).unwrap();
        assert_eq!((r.rd_tax_credit, r.rd_after.used), (d("0.00"), d("0.00")));
        assert_eq!(r.rd_after.credits, [RdBlock { origin_end: end, amount: d("108000.00") }]);
        let up = corrected("ct", &down, &ct_rows("1250000"), YEAR, None);
        assert_eq!(
            (up["tax_due"].as_str(), up["payable"].as_str()),
            (Some("112500.00"), Some("4500.00")),
            "1,625,000 taxed 112,500, 108,000 of it paid by the credit"
        );
    }

    /// A receiver corrects the transfer it names (Art. 38; schedule 17.2), never below nothing; under Small Business
    /// Relief it uses none of what it received (Art. 21(2)), which follows its lines.
    #[test]
    fn a_receivers_correction_stays_within_the_transfer_it_names() {
        let (x, y) = (Uuid::now_v7(), Uuid::now_v7());
        let mut filed = ct_filed(crate::corporate_tax::Result {
            taxable_person: true,
            sbr_eligible: true,
            sbr_applied: true,
            income_before_losses: d("100000"),
            taxable_income: d("0.00"),
            losses_received_unused: d("80000.00"),
            zero_rate_band: d("375000.00"),
            tax_without_sbr: Some(d("0.00")),
            ..Default::default()
        });
        let line = |c: Uuid, amount: &str| json!({ "direction": "in", "company": c, "name": "Falcon", "trn": null, "amount": amount, "ownership": "100.00" });
        filed["loss_transfers"] = json!({ "lines": [line(x, "50000.00"), line(y, "30000.00")], "received_used": "0",
                                          "received_unused": "80000.00", "transferred": "0" });
        let row = |amount: &str| {
            [Row { box_id: "losses_received".into(), amount: d(amount), company: Some(x), ..Default::default() }]
        };
        for (amount, (lx, ly, unused)) in
            [("-20000", ("30000.00", "30000.00", "60000.00")), ("-100000", ("0.00", "30000.00", "30000.00"))]
        {
            let after = corrected("ct", &filed, &row(amount), YEAR, None);
            let t = &after["loss_transfers"];
            let got =
                (t["lines"][0]["amount"].as_str(), t["lines"][1]["amount"].as_str(), t["received_unused"].as_str());
            assert_eq!(got, (Some(lx), Some(ly), Some(unused)), "{amount}");
        }
    }
}
