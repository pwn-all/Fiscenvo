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

/// A sale, or a debit note of one, billed without VAT because the company was not registered yet: what it billed out of
/// scope, but for lines made outside the State, may have been taxable (`filings`: `unregistered_sales`).
pub(crate) fn before_registration(s: &Stored) -> bool {
    s.issued()
        && s.kind == "invoice"
        && s.imported.is_none()
        && crate::filings::in_returns(s)
        && !s.doc.deemed
        && s.doc.seller.as_ref().is_some_and(|p| !p.vat_registered)
        && billed(&s.doc.totals(), "O") > aside(s)
}

/// What a document bills in one VAT category with its own discounts and charges, in its currency.
fn billed(t: &calc::Totals, category: &str) -> Decimal {
    t.breakdown.iter().filter(|b| b.category == category).map(|b| b.taxable).sum()
}

/// Of what a document billed out of scope, what bears no VAT whatever the registration: charges collected for others, and
/// the lines made outside the State with their share of its discounts and charges.
fn aside(s: &Stored) -> Decimal {
    let (t, input) = (s.doc.totals(), &s.doc.input);
    let adjustments = input.adjustments.iter().zip(&t.adjustments);
    let for_others: Decimal =
        adjustments.filter(|(a, _)| a.tax_category == "O" && a.charge && a.on_behalf).map(|(_, x)| x.amount).sum();
    let net = |of: &dyn Fn(&Line) -> bool| -> Decimal {
        let lines = input.lines.iter().zip(&t.lines);
        lines.filter(|(l, _)| l.tax_category == "O" && of(l)).map(|(_, x)| x.net).sum()
    };
    let (abroad, whole) = (net(&|l| l.would_be_taxable), net(&|_| true));
    let own = billed(&t, "O") - for_others;
    for_others + if whole.is_zero() { Decimal::ZERO } else { round2(own * abroad / whole) }
}

/// The sales of `all` that `within` takes, made without VAT before the registration and still to be answered: some of it
/// was not credited, or the document that charges it again is a draft (given with it).
pub(crate) fn unanswered(all: &[Stored], within: impl Fn(&Stored) -> bool) -> HashMap<Uuid, Option<Uuid>> {
    let sales: Vec<&Stored> = all.iter().filter(|s| within(s) && before_registration(s)).collect();
    let mut out = HashMap::new();
    if sales.is_empty() {
        return out;
    }
    let drafts: HashMap<Uuid, Uuid> =
        all.iter().filter(|d| !d.issued()).filter_map(|d| Some((d.doc.replaces?, d.id))).collect();
    // By customer with credit notes, what they left; by sale, what they took back of what bears no VAT.
    let mut left: HashMap<Option<Uuid>, HashMap<Uuid, (Decimal, Decimal)>> = HashMap::new();
    let mut taken_aside: HashMap<Uuid, Decimal> = HashMap::new();
    for n in all.iter().filter(|n| n.issued() && n.kind == "credit_note") {
        let customer = n.doc.input.customer_id;
        left.entry(customer).or_insert_with(|| credits::left(all, customer, "O"));
        for id in credits::references(n) {
            *taken_aside.entry(id).or_default() += aside(n);
        }
    }
    for s in sales {
        let draft = drafts.get(&s.id).copied();
        let open = left.get(&s.doc.input.customer_id).and_then(|l| l.get(&s.id)).is_none_or(|l| {
            let taken = taken_aside.get(&s.id).copied().unwrap_or_default();
            l.0 > (aside(s) - taken).max(Decimal::ZERO)
        });
        if draft.is_some() || open {
            out.insert(s.id, draft);
        }
    }
    out
}

/// The document that charges sale `id` again, not issued yet.
fn draft_charge(all: &[Stored], id: Uuid) -> Option<&Stored> {
    all.iter().find(|d| !d.issued() && d.doc.replaces == Some(id))
}

/// `409 charge_not_issued` for a draft charge (`charge`) whose sale a credit note took back already: deleted, the sale
/// would never be taxed.
pub(crate) async fn ensure_not_charge(st: &AppState, ctx: &CompanyCtx, draft: &Stored) -> AppResult<()> {
    let sale = draft.doc.input.debit_note.as_ref().and_then(|n| n.original_invoice_id);
    let Some(sale) = sale.filter(|_| draft.doc.replaces == sale) else { return Ok(()) };
    if load_all(st, ctx).await?.iter().any(|n| n.issued() && credits::references(n).contains(&sale)) {
        return Err(AppError::conflict(
            "charge_not_issued",
            "A credit note took this sale back to charge it again with this debit note: issue it, and credit it afterwards if nothing is owed",
        ));
    }
    Ok(())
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
    let (credit, invoice, refused) = out?;
    let mut out = json!({ "credit_note": credit.to_json(None), "invoice": invoice.to_json(None) });
    // Why the charge is still a draft.
    if let Some(AppError::Api { code, message, .. }) = refused {
        out["refused"] = json!({ "error": code, "message": message });
    }
    Ok((StatusCode::CREATED, Json(out)))
}

async fn charge(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    req: ChargeIn,
) -> AppResult<(Stored, Stored, Option<AppError>)> {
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
    if draft_charge(&all, id).is_some() {
        return Err(AppError::conflict(
            "charge_draft",
            "A document that charges this sale again is still a draft: open it, solve what stops it and issue it",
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
    let t = orig.doc.totals();
    let left = credits::left(&all, input.customer_id, from);
    let blocked = |l: &Line| l.asset_id.is_some() || l.deposit_id.is_some() || l.retention || l.retention_of.is_some();
    let corrected = all.iter().filter(|n| n.issued()).any(|n| {
        credits::references(n).contains(&id)
            || n.doc.input.debit_note.as_ref().is_some_and(|d| {
                d.original_invoice_id == Some(id) && n.doc.input.lines.iter().any(|l| l.tax_category == "S")
            })
    });
    if corrected
        || left.get(&id).is_none_or(|l| l.0 != billed(&t, from))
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
    chargeable(st, ctx, &orig, &debit).await?;
    save_in(&mut tx, ctx, &mut [&mut debit, &mut credit]).await?;
    let replaced = input.lines.iter().all(&taken);
    if replaced {
        crate::projects::copy_links(&mut tx, ctx, id, debit.id).await?;
    }
    let details = json!({ "invoice_id": id, "credit_note_id": credit.id, "charge_id": debit.id });
    ctx.audit_tx(&mut tx, "invoice.vat_charged", details).await?;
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
    // Refused now (the customer is on credit hold), the charge stays a draft: its page says why.
    let debit = match Box::pin(issue_or_submit(st, ctx, debit.id, Default::default())).await {
        Ok(d) => d,
        Err(e) => {
            tracing::info!("charge {} of invoice {id} left as a draft: {e:?}", debit.id);
            return Ok((credit, load(st, ctx, debit.id).await?, Some(e)));
        }
    };
    // What the customer paid already settles the charge, but for the tax.
    if debit.issued() && credit.doc.totals().due > Decimal::ZERO {
        let to = ApplyIn { invoice_id: Some(debit.id), ..Default::default() };
        if let Err(e) = apply_credit(st, ctx, credit.id, to).await {
            tracing::info!("credit note {} left open: {e:?}", credit.id);
        }
    }
    Ok((load(st, ctx, credit.id).await?, load(st, ctx, debit.id).await?, None))
}

/// What the charge of `orig` needs as a taxed document of the present seller and buyer, asked for before anything is
/// issued: an export names its buyer by less than a supply in the State does (ibr-135-ae).
async fn chargeable(st: &AppState, ctx: &CompanyCtx, orig: &Stored, charge: &Stored) -> AppResult<()> {
    let customer = orig.doc.input.customer_id.ok_or_else(|| AppError::field("customer_id", "required"))?;
    let mut doc = charge.doc.clone();
    doc.seller = Some(Box::new(ctx.profile(&st.db).await?));
    doc.customer = Some(customers::of_document(&st.db, ctx, customer).await?);
    (doc.b2c, doc.type_code) = (orig.doc.b2c, Some("380".into()));
    let on = today();
    let live = !pint_ae::buyer_unnamed(&doc) || on >= crate::filings::einvoicing_golive(st, ctx, on, on).await?;
    pint_ae::check_issue(&doc, live)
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

    /// Work of 10,000 with a setup charge of 2,000: credited for the work alone, 2,000 of it may still owe VAT. Of 1,000
    /// here and 5,000 abroad only the 1,000 may, whatever credit takes the 5,000 back; a charge collected for others never.
    #[test]
    fn a_sale_before_the_registration_is_open_until_nothing_of_it_is_left() {
        let line = |price: &str, abroad: bool| Line {
            quantity: Decimal::ONE,
            unit_price: d(price),
            tax_category: "O".into(),
            item_type: "S".into(),
            would_be_taxable: abroad,
            ..Default::default()
        };
        let charge = |amount: &str, on_behalf| calc::Adjustment {
            charge: true,
            amount: Some(d(amount)),
            tax_category: "O".into(),
            on_behalf,
            ..Default::default()
        };
        let doc = |id: u128, kind: &str, of: Option<u128>, lines: &[Line], adjustments: &[calc::Adjustment]| {
            let mut doc = InvoiceDoc { seller: Some(Default::default()), ..Default::default() };
            let of = of.map(|x| CreditNoteRef { original_invoice_id: Some(Uuid::from_u128(x)), ..Default::default() });
            let input = &mut doc.input;
            (input.kind, input.lines, input.adjustments) = (kind.into(), lines.to_vec(), adjustments.to_vec());
            if kind == "credit_note" {
                input.credit_note = of
            } else {
                input.debit_note = of
            }
            Stored {
                id: Uuid::from_u128(id),
                kind: kind.into(),
                status: "issued".into(),
                number: None,
                doc,
                imported: None,
                created_at: OffsetDateTime::UNIX_EPOCH,
                updated_at: OffsetDateTime::UNIX_EPOCH,
            }
        };
        let open = |docs: &[Stored]| {
            let mut ids: Vec<u128> = unanswered(docs, |_| true).into_keys().map(|id| id.as_u128()).collect();
            ids.sort();
            ids
        };
        let work = || doc(1, "invoice", None, &[line("10000", false)], &[charge("2000", false)]);
        let more = || doc(2, "invoice", Some(1), &[line("500", false)], &[]);
        let back = |id, price: &str, abroad| doc(id, "credit_note", Some(1), &[line(price, abroad)], &[]);
        assert_eq!(open(&[work(), more()]), [1, 2], "its debit note is a supply too");
        assert_eq!(open(&[work(), back(3, "10000", false)]), [1], "2,000 left");
        assert_eq!(open(&[work(), more(), back(3, "10000", false), back(4, "2000", false)]), [2]);
        assert_eq!(
            open(&[work(), more(), back(3, "12500", false)]),
            [0u128; 0],
            "the credit goes on to its debit note"
        );
        let mixed = || doc(1, "invoice", None, &[line("1000", false), line("5000", true)], &[]);
        assert_eq!(open(&[mixed(), back(3, "5000", true)]), [1]);
        assert_eq!(open(&[mixed(), back(3, "1000", false)]), [0u128; 0]);
        let fee = doc(1, "invoice", None, &[line("1000", false)], &[charge("500", true)]);
        assert_eq!(open(&[fee, back(3, "1000", false)]), [0u128; 0]);
        // Credited whole to be charged again: open while that is a draft.
        let mut again = doc(5, "invoice", Some(1), &[line("12000", false)], &[]);
        again.doc.replaces = Some(Uuid::from_u128(1));
        again.doc.seller = Some(Box::new(CompanyProfile { vat_registered: true, ..Default::default() }));
        again.status = "draft".into();
        let mut docs = [work(), back(3, "12000", false), again];
        assert_eq!(unanswered(&docs, |_| true), HashMap::from([(Uuid::from_u128(1), Some(Uuid::from_u128(5)))]));
        docs[2].status = "issued".into();
        assert_eq!(open(&docs), [0u128; 0]);
    }
}
