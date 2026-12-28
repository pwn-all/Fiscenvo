//! A sale made without VAT that turns out to be taxable (docs/TAX-FILING.md): an export whose goods were not shown to have
//! left in time (Executive Regulation Art. 30(9)), and a sale of a company registered with effect from an earlier day (Art.
//! 7(4), (7)). A credit note takes back what was billed without VAT and a debit note charges it with the VAT, both dated
//! today and linked to the invoice: the turnover and the price count once and the customer owes the tax more.

use axum::extract::{Path, State};
use axum::http::StatusCode;

use super::*;
use crate::error::AppError;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ChargeIn {
    /// What the supply was: `S` (left out), or for a sale before the registration `Z` or `E`.
    treatment: Option<String>,
    /// Of an exempt supply (`EXEMPTION_CODES`).
    exemption_code: Option<String>,
    /// Whether the price billed holds the 5% ("included") or it comes on top ("on_top"); an export's is on top.
    price: Option<String>,
}

/// A sale billed without VAT because the company was not registered yet: its out-of-scope lines, but for those billed as
/// made outside the State, may have been taxable (`filings`: `unregistered_sales`).
pub(crate) fn before_registration(s: &Stored) -> bool {
    s.issued()
        && s.kind == "invoice"
        && s.doc.input.debit_note.is_none()
        && s.imported.is_none()
        && crate::filings::in_returns(s)
        && !s.doc.deemed
        && s.doc.seller.as_ref().is_some_and(|p| !p.vat_registered)
        && !out_of_scope(s).is_zero()
}

/// The net of the lines a sale of an unregistered company may owe VAT on, in its currency.
fn out_of_scope(s: &Stored) -> Decimal {
    let t = s.doc.totals();
    let lines = s.doc.input.lines.iter().zip(&t.lines);
    lines.filter(|(l, _)| l.tax_category == "O" && !l.would_be_taxable).map(|(_, x)| x.net).sum()
}

/// `s` was taken back by credit notes of its own.
pub(crate) fn taken_back<'a>(s: &Stored, all: impl Iterator<Item = &'a Stored>) -> bool {
    let credited: Decimal = all
        .filter(|n| n.issued() && n.kind == "credit_note" && credits::references(n) == [s.id])
        .map(out_of_scope)
        .sum();
    credited >= out_of_scope(s)
}

pub(super) async fn charge_vat(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    crate::validate::InputOr(req): crate::validate::InputOr<ChargeIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Accountant)?;
    // Under the document's lease, as a re-issue: two at once would credit the sale twice.
    let Some(lease) = crate::try_lock(&st.db, &format!("einvoice:{id}")).await? else {
        return Err(AppError::conflict("einvoice_busy", "This document is being sent or re-issued right now"));
    };
    let out = charge(&st, &ctx, id, req).await;
    lease.release().await;
    let (credit, invoice) = out?;
    let out = json!({ "credit_note": credit.to_json(None), "invoice": invoice.to_json(None) });
    Ok((StatusCode::CREATED, Json(out)))
}

async fn charge(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: ChargeIn) -> AppResult<(Stored, Stored)> {
    let orig = load(st, ctx, id).await?;
    let all = load_all(st, ctx).await?;
    let export = export_overdue(&orig, today(), crate::vat_records::charged_exports(all.iter(), today()).contains(&id));
    let supplied = crate::filings::tax_date(&orig);
    let late = !export && before_registration(&orig) && {
        let registered = crate::filings::purchase_registration(st, ctx).await?;
        supplied.is_some_and(registered)
    };
    if !export && !late {
        return Err(AppError::conflict(
            "nothing_to_charge",
            "Only an export without evidence past its deadline, or a sale billed before the company was registered for VAT, is charged this way",
        ));
    }
    let treatment = req.treatment.as_deref().unwrap_or("S");
    let included = req.price.as_deref() == Some("included");
    let mut e = Errors::default();
    if !["S", "Z", "E"].contains(&treatment) || (export && treatment != "S") {
        e.add("treatment", "invalid");
    }
    match req.price.as_deref() {
        None if late && treatment == "S" => e.add("price", "required"),
        Some(p) if !["included", "on_top"].contains(&p) || (export && included) => e.add("price", "invalid"),
        _ => {}
    }
    if treatment == "E" && !req.exemption_code.as_deref().is_some_and(|c| EXEMPTION_CODES.contains(&c)) {
        e.add("exemption_code", "required");
    }
    e.finish()?;

    // An export's goods (services follow Art. 31); of the other, all it billed out of scope.
    let from = if export { "Z" } else { "O" };
    let taken = |l: &Line| l.tax_category == from && if export { l.item_type != "S" } else { !l.would_be_taxable };
    let input = &orig.doc.input;
    let blocked = |l: &Line| l.asset_id.is_some() || l.deposit_id.is_some() || l.retention || l.retention_of.is_some();
    let corrected = all.iter().filter(|n| n.issued()).any(|n| {
        credits::references(n).contains(&id)
            || n.doc.input.debit_note.as_ref().is_some_and(|d| {
                d.original_invoice_id == Some(id) && n.doc.input.lines.iter().any(|l| l.tax_category == "S")
            })
    });
    if corrected
        || input.lines.iter().any(blocked)
        || input.deposit
        || input.margin()
        || input.agent()
        || !orig.doc.write_offs.is_empty()
    {
        return Err(AppError::conflict(
            "charge_by_hand",
            "This sale was corrected already, or it bills an advance, retention or an asset: credit what is left of it and issue an invoice with the VAT, dated to the same date of supply",
        ));
    }

    let t = orig.doc.totals();
    let of = |f: &dyn Fn(&Line) -> bool| -> Decimal {
        input.lines.iter().zip(&t.lines).filter(|(l, _)| f(l)).map(|(_, x)| x.net).sum()
    };
    let (part, whole) = (of(&taken), of(&|l| l.tax_category == from));
    // The document's own discounts and charges of the category, by the share of the lines taken.
    let adjustments: Vec<calc::Adjustment> = input
        .adjustments
        .iter()
        .zip(&t.adjustments)
        .filter(|(a, _)| a.tax_category == from && !a.on_behalf)
        .map(|(a, x)| {
            let amount = if whole.is_zero() || part == whole { x.amount } else { round2(x.amount * part / whole) };
            calc::Adjustment { amount: Some(amount), percent: None, before_retention: false, ..a.clone() }
        })
        .filter(|a| a.amount.is_some_and(|x| !x.is_zero()))
        .collect();
    let lines: Vec<Line> =
        input.lines.iter().filter(|l| taken(l)).map(|l| Line { order_line: None, ..l.clone() }).collect();
    let (taxed, taxed_adjustments) = charged(&lines, &adjustments, treatment, &req.exemption_code, included);

    let totals = |l: &[Line], a: &[calc::Adjustment]| calc::compute_doc(l, a, &[], orig.doc.fx()).tax_inclusive_aed;
    if crate::approvals::needed(st, ctx, "credit_note", totals(&lines, &adjustments)).await?
        || crate::approvals::needed(st, ctx, "invoice", totals(&taxed, &taxed_adjustments)).await?
    {
        return Err(AppError::conflict(
            "approval_required",
            "This issues a credit note and an invoice, which need approval here: ask an admin to charge the VAT",
        ));
    }

    let reason = if export {
        "Export not shown within its time limit: taxed at 5% (Executive Regulation Art. 30(9))"
    } else {
        "Supplied after the VAT registration took effect (Executive Regulation Art. 7)"
    };
    let details = |lines| NoteDetails {
        lines: Some(lines),
        reason_code: Some("DL8.61.1.B".into()),
        reason: Some(reason.into()),
        creation: None,
    };
    // Both drafts first, then the credit note, then the charge: refused in between, the customer never owes the price twice.
    let mut tx = ctx.begin(&st.db).await?;
    let original = load_in(&mut tx, ctx, id).await?;
    let (mut debit, _) = note_draft_in(&mut tx, ctx, original, true, details(taxed)).await?;
    let original = load_in(&mut tx, ctx, id).await?;
    let (mut credit, _) = note_draft_in(&mut tx, ctx, original, false, details(lines)).await?;
    for (note, adjustments) in [(&mut debit, taxed_adjustments), (&mut credit, adjustments)] {
        note.doc.input.adjustments = adjustments;
        note.doc.input.sales_order_id = None; // the order was billed once, by the sale
    }
    debit.doc.input.set_flag(pint_ae::FLAG_EXPORT, false);
    debit.doc.replaces = Some(id);
    // The tax of a supply made since the registration belongs in the return of its own day.
    debit.doc.retaxed_on = supplied.filter(|_| late).map(|d| d.to_string());
    save_in(&mut tx, ctx, &mut [&mut debit, &mut credit]).await?;
    let replaced = input.lines.iter().all(&taken);
    if replaced {
        crate::projects::copy_links(&mut tx, ctx, id, debit.id).await?;
    }
    tx.commit().await?;
    let undo = async || {
        for draft in [debit.id, credit.id] {
            let _ = crate::trash::move_to_trash(st, ctx, "invoice", draft).await;
        }
    };
    // Work it billed passes to the charge (`projects::release_credited`).
    if replaced && let Err(e) = crate::einvoices::reissued_as(st, ctx, id, Some(debit.id)).await {
        undo().await;
        return Err(e);
    }
    let credit = match Box::pin(issue_one(st, ctx, credit.id)).await {
        Ok(c) => c,
        Err(e) => {
            if !replaced || crate::einvoices::reissued_as(st, ctx, id, None).await.is_ok() {
                undo().await;
            }
            return Err(e);
        }
    };
    let details = json!({ "invoice_id": id, "credit_note_id": credit.id, "charge_id": debit.id });
    ctx.audit(&st.db, "invoice.vat_charged", details).await;
    // Refused now (the customer is on credit hold), the charge stays a draft: its page says why.
    let debit = match Box::pin(issue_or_submit(st, ctx, debit.id, Default::default())).await {
        Ok(d) => d,
        Err(e) => {
            tracing::info!("charge {} of invoice {id} left as a draft: {e:?}", debit.id);
            return Ok((credit, load(st, ctx, debit.id).await?));
        }
    };
    // What the customer paid already settles the charge, but for the tax.
    if debit.issued() && credit.doc.totals().due > Decimal::ZERO {
        let to = ApplyIn { invoice_id: Some(debit.id), ..Default::default() };
        if let Err(e) = apply_credit(st, ctx, credit.id, to).await {
            tracing::info!("credit note {} left open: {e:?}", credit.id);
        }
    }
    Ok((load(st, ctx, credit.id).await?, load(st, ctx, debit.id).await?))
}

/// `lines` and `adjustments` billed at `treatment`; `included`: their amounts hold the 5%, so the net and its VAT come to
/// them (to the fils, but for the one total in 21 no net reaches).
fn charged(
    lines: &[Line],
    adjustments: &[calc::Adjustment],
    treatment: &str,
    exemption_code: &Option<String>,
    included: bool,
) -> (Vec<Line>, Vec<calc::Adjustment>) {
    let included = included && treatment == "S";
    let code = exemption_code.clone().filter(|_| treatment == "E");
    let net = |x: Decimal| if included { x / Decimal::new(105, 2) } else { x };
    let mut taxed: Vec<Line> = lines.to_vec();
    for l in &mut taxed {
        (l.tax_category, l.exemption_code) = (treatment.into(), code.clone());
        l.unit_price = if included { net(l.unit_price).round_dp(4) } else { l.unit_price };
    }
    let mut out: Vec<calc::Adjustment> = adjustments.to_vec();
    for a in &mut out {
        (a.tax_category, a.exemption_code) = (treatment.into(), code.clone());
        a.amount = a.amount.map(|x| round2(net(x)));
    }
    if included {
        let price = net_total(lines, adjustments);
        let short = crate::marketplaces::net_of(price, true) - net_total(&taxed, &out);
        if !short.is_zero() {
            out.push(calc::Adjustment {
                charge: short > Decimal::ZERO,
                reason: Some("Rounding of the price without VAT".into()),
                amount: Some(short.abs()),
                tax_category: treatment.into(),
                ..Default::default()
            });
        }
    }
    (taxed, out)
}

fn net_total(lines: &[Line], adjustments: &[calc::Adjustment]) -> Decimal {
    calc::compute_doc(lines, adjustments, &[], Decimal::ONE).tax_exclusive
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// 105,000 with the VAT inside is 100,000 and 5,000 (ER Art. 7(7)); on top, 105,000 and 5,250. Three at 10.00 less
    /// 1.00: 29.00 holds 27.62 and 1.38, which the prices without VAT (9.5238) and the discount (0.95) make to the fils.
    #[test]
    fn a_price_holds_its_vat_or_takes_it_on_top() {
        let line = |quantity: &str, price: &str| Line {
            quantity: d(quantity),
            unit_price: d(price),
            tax_category: "O".into(),
            ..Default::default()
        };
        let total = |lines: &[Line], adjustments: &[calc::Adjustment], included| {
            let (l, a) = charged(lines, adjustments, "S", &None, included);
            let t = calc::compute_doc(&l, &a, &[], Decimal::ONE);
            (t.tax_exclusive, t.tax_total)
        };
        let one = [line("1", "105000")];
        assert_eq!(total(&one, &[], true), (d("100000.00"), d("5000.00")));
        assert_eq!(total(&one, &[], false), (d("105000.00"), d("5250.00")));
        let off = [calc::Adjustment { amount: Some(d("1")), tax_category: "O".into(), ..Default::default() }];
        assert_eq!(total(&[line("3", "10")], &off, true), (d("27.62"), d("1.38")));
    }
}
