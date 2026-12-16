//! Scenario 5: a used-car dealer's November 2026 with three PINT AE special cases at once: cars bought from
//! private sellers and sold under the profit margin scheme (AED and USD), motor insurance sold as a disclosed
//! agent for an insurer (its premium is the insurer's supply: 2050, left out of our return) plus our commission,
//! and towing services the dealer self-bills for its supplier. The VAT 201 boxes are asserted from the
//! documents, then reconciled with the ledger and the FAF, and the return is filed.

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

const TRN_OASIS: &str = "100765432100003";
const TRN_INSURER: &str = "100555666700003";
const TRN_TOWING: &str = "100444555666003";

fn contact(name: &str, legal: &str, legal_ar: &str, trn: &str) -> Value {
    json!({ "kind": "business", "name": name, "legal_name": legal, "legal_name_ar": legal_ar, "trn": trn,
            "legal_id_type": "TL", "legal_id": "CN-5521", "legal_id_authority": "DED",
            "address": { "street": "Al Khabaisi", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
}

fn car(desc: &str, price: &str, bought: &str) -> Value {
    json!({ "description": desc, "item_type": "G", "hs_code": "870323", "quantity": "1", "unit_code": "H87",
            "unit_price": price, "tax_category": "S", "purchase_price": bought })
}

fn service(desc: &str, price: &str) -> Value {
    json!({ "description": desc, "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" })
}

async fn issue(u: &mut User, base: &str, body: Value) -> Value {
    let draft = u.post(&format!("{base}/invoices"), body).await;
    u.post(&format!("{base}/invoices/{}/issue", id(&draft)), json!({})).await
}

#[tokio::test]
async fn margin_scheme_agent_and_self_billing_month() {
    let mut company = profile("Al Waha Motors LLC", "الواحة للسيارات ذ.م.م", "100123456700003");
    company["tin"] = json!("1001234567");
    let Some(mut co) = Co::start("سلطان الظاهري", company).await else { return };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    co.owner
        .put(
            &p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    // Fatima keeps the books; Hamad sells but only views purchases (self-billed invoices are purchases); Noura views.
    let mut fatima = co.member("Fatima Al Zaabi فاطمة الزعابي", "accountant", None).await;
    let mut hamad = co.member("Hamad Al Nuaimi حمد النعيمي", "accountant", Some(json!({ "purchases": "view" }))).await;
    let mut noura = co.member("Noura Al Shamsi نورة الشامسي", "viewer", None).await;

    let oasis = id(&fatima
        .post(&p("customers"), contact("Oasis Motors", "Oasis Motors Trading LLC", "واحة للسيارات", TRN_OASIS))
        .await);
    let insurer = id(&fatima
        .post(&p("customers"), contact("Gulf Insurance", "Gulf Insurance PJSC", "الخليج للتأمين", TRN_INSURER))
        .await);
    let saeed = id(&fatima
        .post(
            &p("customers"),
            json!({ "kind": "individual", "name": "Saeed Al Ketbi سعيد الكتبي",
                    "address": { "street": "Al Barsha 2", "city": "Dubai", "emirate": "DXB", "country": "AE" } }),
        )
        .await);
    let mut towing_body =
        contact("Desert Recovery", "Desert Recovery Services LLC", "الصحراء لخدمات الإنقاذ", TRN_TOWING);
    towing_body["self_billing_agreed"] = json!("2026-10-01");
    let towing = id(&fatima.post(&p("customers"), towing_body).await);

    // --- Purchases: two cars from private sellers (margin goods, no VAT) and workshop parts on credit -----
    for (date, desc, net) in [
        ("2026-11-03", "Used Nissan Patrol 2019 from a private seller", "80000"),
        ("2026-11-04", "Used Lexus LX 2018 from a private seller", "95000"),
    ] {
        fatima
            .post(
                &p("expenses"),
                json!({ "date": date, "supplier_name": "Private seller", "supplier_country": "AE", "description": desc,
                        "category": "cost_of_sales", "currency": "AED", "net_amount": net, "vat_amount": "0",
                        "treatment": "margin_goods" }),
            )
            .await;
    }
    fatima
        .post(
            &p("expenses"),
            json!({ "date": "2026-11-06", "supplier_name": "Al Futtaim Auto Parts", "supplier_trn": "100222333444003",
                    "supplier_country": "AE", "document_number": "AFP-7781", "description": "Brake pads and filters",
                    "category": "cost_of_sales", "currency": "AED", "net_amount": "2000", "vat_amount": "100",
                    "treatment": "standard", "paid_at": "2030-12-31" }),
        )
        .await;
    check_books(&mut fatima, &base, "2026-11-30", "cars bought", Expect::default()).await;

    // --- Margin scheme sales: the Patrol in dirhams, the Lexus in dollars ----------------------------------
    let patrol = issue(
        &mut hamad,
        &base,
        json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2026-11-10", "currency": "AED",
                "payment_means": "30", "transaction_flags": "00100000", "margin_confirmed": true,
                "lines": [car("Used Nissan Patrol 2019", "92600", "80000")] }),
    )
    .await;
    assert_eq!((d(&patrol["totals"]["tax_total"]), d(&patrol["totals"]["margin_vat"])), (dec("0"), dec("600")));
    let lexus = issue(
        &mut hamad,
        &base,
        json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2026-11-18", "currency": "USD",
                "exchange_rate": "3.6725", "payment_means": "30", "transaction_flags": "00100000", "margin_confirmed": true,
                "lines": [car("Used Lexus LX 2018", "27000", "25868.27")] }),
    )
    .await;
    hamad
        .post(
            &p(&format!("invoices/{}/payments", id(&patrol))),
            json!({ "date": "2026-11-12", "amount": "92600", "method": "30" }),
        )
        .await;
    check_books(&mut fatima, &base, "2026-11-30", "margin sales", Expect::default()).await;

    // --- Disclosed agent: a premium billed for Gulf Insurance, half collected and passed on; our commission --
    let premium = issue(
        &mut hamad,
        &base,
        json!({ "kind": "invoice", "customer_id": oasis, "principal_id": insurer, "issue_date": "2026-11-12",
                "currency": "AED", "payment_means": "30",
                "lines": [service("Comprehensive motor insurance, Nissan Patrol", "4000")] }),
    )
    .await;
    assert_eq!(premium["transaction_flags"], "00000100");
    hamad
        .post(
            &p(&format!("invoices/{}/payments", id(&premium))),
            json!({ "date": "2026-11-15", "amount": "2100", "method": "30" }),
        )
        .await;
    fatima
        .post(
            &p("ledger/journals"),
            json!({ "date": "2026-11-20", "memo": "Premium collected, paid to Gulf Insurance",
                    "lines": [{ "account": "2050", "debit": "2100" }, { "account": "1010", "credit": "2100" }] }),
        )
        .await;
    issue(
        &mut hamad,
        &base,
        json!({ "kind": "invoice", "customer_id": insurer, "issue_date": "2026-11-30", "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [service("Agency commission, November", "400")] }),
    )
    .await;
    issue(
        &mut hamad,
        &base,
        json!({ "kind": "invoice", "customer_id": saeed, "issue_date": "2026-11-21", "currency": "AED", "payment_means": "10",
                "transaction_flags": "00000000", "lines": [service("Pre-purchase inspection", "1500")] }),
    )
    .await;
    let t = check_books(&mut fatima, &base, "2026-11-30", "agency", Expect::default()).await;
    assert_eq!(t.get("2050"), dec("-2100"), "what the buyer still owes is the insurer's");

    // --- Corrections: USD 1,000 off the Lexus (all of it margin) and AED 1,000 off the premium, credited ---
    let lexus_cn =
        credit(&mut hamad, &base, &id(&lexus), "2026-11-26", json!({ "unit_price": "1000", "purchase_price": "0" }))
            .await;
    assert_eq!(d(&lexus_cn["totals"]["margin_vat"]), dec("47.62"), "1,000 × 5/105");
    let premium_cn = credit(&mut hamad, &base, &id(&premium), "2026-11-27", json!({ "unit_price": "1000" })).await;
    assert_eq!(premium_cn["principal_id"].as_str(), Some(insurer.as_str()), "a credit note keeps the principal");
    let t = check_books(&mut fatima, &base, "2026-11-30", "credit notes", Expect::default()).await;
    assert_eq!(t.get("2050"), dec("-1050"), "the credit lowers what is due to the insurer");

    // --- Self-billing: the dealer raises the towing company's invoice (a purchase) --------------------------
    // Paid by cheque (20): a credit transfer would name the supplier's IBAN, which is on file only from December.
    let towing_doc = json!({ "kind": "self_billed", "customer_id": towing, "issue_date": "2026-11-25", "payment_means": "20",
                             "lines": [service("Towing and recovery services, November", "3000")] });
    let err = hamad.fails(StatusCode::FORBIDDEN, "POST", &p("invoices"), Some(towing_doc.clone())).await;
    assert_eq!(err["error"], "area_restricted", "self-billed invoices need full purchases access");
    let sb = issue(&mut fatima, &base, towing_doc).await;
    assert_eq!(sb["number"], "SB-00001");
    let listed = hamad.get(&p("invoices?kind=self_billed")).await;
    assert_eq!(listed.as_array().unwrap().len(), 1, "readable with a view of purchases");
    let booked = fatima.get(&p(&format!("expenses/{}", sb["expense_id"].as_str().unwrap()))).await;
    assert_eq!((d(&booked["net_amount"]), d(&booked["vat_amount"])), (dec("3000"), dec("150")));
    check_books(&mut fatima, &base, "2026-11-30", "self-billed", Expect::default()).await;

    // --- The VAT return, box by box ----------------------------------------------------------------------
    let margin_net = |doc: &Value| d(&doc["totals"]["tax_inclusive_aed"]) - d(&doc["totals"]["margin_vat_aed"]);
    let mv = |doc: &Value| d(&doc["totals"]["margin_vat_aed"]);
    let margin_vat = mv(&patrol) + mv(&lexus) - mv(&lexus_cn);
    let f = check_vat(&mut fatima, &base, "2026-11-01", "2026-11-30", "November 2026").await;
    assert_eq!(f["vat"]["profit_margin_scheme"], true);
    assert_eq!(
        vat_box(&f, "1b"),
        (
            dec("1900") + margin_net(&patrol) + margin_net(&lexus) - margin_net(&lexus_cn),
            dec("95") + margin_vat,
            Decimal::ZERO
        ),
        "inspection 1,500 + commission 400 at 5%, the cars (less the Lexus credit) at their price less the VAT on the margin: {}",
        f["vat"]
    );
    assert_eq!(
        vat_box(&f, "9"),
        (dec("180000"), dec("250"), Decimal::ZERO),
        "80,000 + 95,000 margin goods without VAT, parts 2,000 and towing 3,000 with theirs"
    );
    assert_eq!(
        (&f["vat"]["documents"]["invoices"], &f["vat"]["documents"]["credit_notes"]),
        (&json!(4), &json!(1)),
        "the premium and its credit are the insurer's supply, not ours: {}",
        f["vat"]
    );
    assert_eq!(vat_box(&f, "14").1, dec("95") + margin_vat - dec("250"));
    assert_eq!(noura.get(&p("filings/vat/2026-11-01")).await["vat"], f["vat"], "a viewer reads the return");
    noura.fails(StatusCode::FORBIDDEN, "POST", &p("filings/vat/2026-11-01/approve"), Some(json!({}))).await;
    assert_eq!(file_vat(&mut co.owner, &base, "2026-11-01", "FTA-VAT-2026-11", "2026-12-08").await["status"], "filed");
    let late = json!({ "date": "2026-11-28", "supplier_name": "Private seller", "supplier_country": "AE",
                       "description": "Used Toyota Prado", "category": "cost_of_sales", "currency": "AED",
                       "net_amount": "60000", "vat_amount": "0", "treatment": "margin_goods" });
    assert_eq!(fatima.fails(StatusCode::CONFLICT, "POST", &p("expenses"), Some(late)).await["error"], "period_locked");
    check_books(&mut fatima, &base, "2026-11-30", "filed", Expect::default()).await;

    // --- December: towing paid in 30 days, a self-billed credit note applied to it, the rest paid in a batch -----
    let (day, later) = (today().to_string(), (today() + time::Duration::days(30)).to_string());
    let bank = json!({ "name": "Mashreq Current", "iban": "AE950210000000693123456" });
    let bank = fatima.post(&p("bank/accounts"), bank).await;
    assert_eq!(bank["ledger_code"], "1011", "the premium journal already uses 1010");
    let bank = id(&bank);
    let payee = json!({ "name": "Desert Recovery Services LLC", "trn": TRN_TOWING, "iban": "AE070331234567890123456" });
    fatima.post(&p("suppliers"), payee).await;
    let towing_dec = json!({ "kind": "self_billed", "customer_id": towing, "issue_date": day, "payment_means": "42",
                             "lines": [service("Towing and recovery services, December", "4000")] });
    let sb = issue(&mut fatima, &base, towing_dec).await;
    let bill = sb["expense_id"].as_str().unwrap().to_string();
    let mut e = fatima.get(&p(&format!("expenses/{bill}"))).await;
    (e["paid_at"], e["payment_method"]) = (json!(later), json!("bank_transfer"));
    fatima.put(&p(&format!("expenses/{bill}")), e).await;
    let mut cn = fatima.post(&p(&format!("invoices/{}/credit-note", id(&sb))), json!({})).await;
    (cn["issue_date"], cn["lines"][0]["unit_price"]) = (json!(day), json!("1000"));
    cn["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    fatima.put(&p(&format!("invoices/{}", id(&cn))), cn.clone()).await;
    let credit = fatima.post(&p(&format!("invoices/{}/issue", id(&cn))), json!({})).await["expense_id"].clone();
    let batch = fatima.post(&p("payment-batches"), json!({ "account_id": bank, "expense_ids": [bill] })).await;
    assert_eq!(
        (d(&batch["total"]), &batch["credit_notes"]),
        (dec("3150"), &json!(0)),
        "4,200 less the 1,050 credit, applied when it was issued"
    );
    fatima.post(&p(&format!("payment-batches/{}/mark-sent", id(&batch))), json!({})).await;
    let number = batch["number"].as_str().unwrap();
    let statement = format!("Date,Description,Amount,Balance\n{day},BULK {number},-3150.00,-3150.00\n");
    fatima.post(&p(&format!("bank/accounts/{bank}/import")), json!({ "content": statement })).await;
    let line = id(&fatima.get(&p(&format!("bank/transactions?account_id={bank}"))).await["items"][0]);
    let to_batch = json!({ "links": [{ "kind": "batch", "id": id(&batch) }] });
    let before = check_books(&mut fatima, &base, &day, "batch sent", Expect::default()).await;
    fatima.post(&p(&format!("bank/transactions/{line}/match")), to_batch).await;
    for e in [json!(bill), credit] {
        let e = fatima.get(&p(&format!("expenses/{}", e.as_str().unwrap()))).await;
        assert_eq!(e["paid_at"].as_str(), Some(day.as_str()), "settled together on the bank's date: {e}");
    }
    // Earlier purchases and the insurer's journal remain on the built-in Bank account.
    let after = check_books(&mut fatima, &base, &day, "credit set off in a batch", Expect::default()).await;
    assert_eq!(after.get("1010"), before.get("1010"), "the old bank history stays separate");
    assert_eq!(after.get("1011") - before.get("1011"), dec("-3150"), "4,200 paid less 1,050 back");
    assert_eq!(after.get("2000") - before.get("2000"), dec("3150"), "the bill and its credit note leave 2000");
}

/// Drafts a credit note from an issued invoice, sets its first line's fields from `line` (a partial credit),
/// and issues it on `date`.
async fn credit(u: &mut User, base: &str, invoice: &str, date: &str, line: Value) -> Value {
    let mut cn = u.post(&format!("{base}/invoices/{invoice}/credit-note"), json!({})).await;
    for (k, v) in line.as_object().unwrap() {
        cn["lines"][0][k] = v.clone();
    }
    cn["issue_date"] = json!(date);
    cn["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    let cn_id = id(&cn);
    u.put(&format!("{base}/invoices/{cn_id}"), cn).await;
    let issued = u.post(&format!("{base}/invoices/{cn_id}/issue"), json!({})).await;
    assert_eq!(d(&issued["totals"]["due"]), Decimal::ZERO, "issuing applies the credit to the invoice it corrects");
    issued
}
