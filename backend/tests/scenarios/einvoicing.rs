//! Scenario 7: e-invoices through an accredited service provider. A Dubai electronics trader sends every invoice to
//! its ASP as it is issued (a local stand-in for the provider's bridge). An accepted invoice with a wrong buyer
//! name is credited and re-issued: the goods come back with the credit note and leave again with the new invoice.
//! An invoice the provider refuses for an unknown buyer is corrected under its number and accepted. The books, the
//! stock and the VAT return reconcile after each step.

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde_json::json;

use crate::support::*;

/// A buyer TIN the stand-in provider does not know.
const UNKNOWN_TIN: &str = "1009998887";

/// The bridge protocol (docs/E-INVOICING.md): accepts every document but one for an unknown buyer.
async fn provider() -> String {
    let documents = axum::routing::post(|h: HeaderMap, body: String| async move {
        if body.contains(&format!(">{UNKNOWN_TIN}<")) {
            let refused = json!({ "message": "Buyer is not a Peppol participant" });
            return (StatusCode::UNPROCESSABLE_ENTITY, axum::Json(refused)).into_response();
        }
        let key = h.get("idempotency-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        axum::Json(json!({ "id": format!("ASP-{key}"), "status": "accepted" })).into_response()
    });
    let router = axum::Router::new().route("/documents", documents);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

#[tokio::test]
async fn einvoices_through_an_asp() {
    let Some(mut co) = Co::start_with(
        "Hamdan Al Falasi حمدان الفلاسي",
        profile("Falcon Electronics LLC", "فالكون للإلكترونيات ذ.م.م", "100123456700003"),
        |cfg| cfg.allow_insecure_asp = true,
    )
    .await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let today = today().to_string();
    co.owner
        .put(
            &p("tax-settings"),
            json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    let asp = provider().await;
    let saved = co
        .owner
        .put(&p("einvoicing"), json!({ "provider": "http", "endpoint_url": asp, "api_key": "k", "auto_submit": true }))
        .await;
    assert_eq!((saved["auto_submit"].as_bool(), saved["environment"].as_str()), (Some(true), Some("live")));
    let mut sara = co.member("Sara Khan سارة خان", "accountant", None).await;

    let charger = sara
        .post(
            &p("items"),
            json!({ "name": "USB-C charger 45W", "sku": "CHG45", "item_type": "G", "unit_code": "H87", "price": "45",
                    "hs_code": "850440", "cost": "20", "track_stock": true, "tax_category": "S" }),
        )
        .await;
    let charger = id(&charger);
    sara.post(
        &p(&format!("items/{charger}/movements")),
        json!({ "kind": "opening", "date": "2026-10-01", "quantity": "100", "unit_cost": "20" }),
    )
    .await;
    let buyer = |name: &str, trn: &str| {
        json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })
    };
    let gulf = id(&sara.post(&p("customers"), buyer("Gulf Retail", "100765432100003")).await);
    let sale = |customer: &str, qty: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": today, "currency": "AED", "payment_means": "30",
                "lines": [{ "description": "USB-C charger 45W", "item_type": "G", "hs_code": "850440", "quantity": qty,
                            "unit_code": "H87", "unit_price": "45", "tax_category": "S", "item_id": charger }] })
    };
    let item = p(&format!("items/{charger}"));
    let stock = async |u: &mut User| d(&u.get(&item).await["stock"]["on_hand"]);

    // --- An invoice for 10 chargers, handed to the ASP as it is issued and accepted ---------------------------------
    let draft = sara.post(&p("invoices"), sale(&gulf, "10")).await;
    let first = sara.post(&p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
    assert_eq!(
        (first["einvoice"]["status"].as_str(), first["einvoice"]["env"].as_str()),
        (Some("accepted"), Some("live"))
    );
    assert_eq!(stock(&mut sara).await, dec("90"));
    check_books(&mut sara, &base, &today, "invoice accepted", Expect::default()).await;

    // --- The buyer's name was wrong: credit and re-issue (the goods return with the credit note) --------------------
    let out = sara.post(&p(&format!("invoices/{}/reissue", id(&first))), json!({})).await;
    let (cn, copy) = (out["credit_note"].clone(), out["draft"].clone());
    assert_eq!(cn["einvoice"]["status"], "accepted", "the credit note is an e-invoice too: {cn}");
    assert_eq!(stock(&mut sara).await, dec("100"), "cancelled: the chargers are back");
    let original = sara.get(&p(&format!("invoices/{}", id(&first)))).await;
    assert_eq!((original["payment_status"].as_str(), original["totals"]["due"].as_str()), (Some("paid"), Some("0.00")));
    check_books(&mut sara, &base, &today, "credited", Expect::default()).await;
    let reissued = sara.post(&p(&format!("invoices/{}/issue", id(&copy))), json!({})).await;
    assert_eq!(
        (reissued["einvoice"]["status"].as_str(), reissued["replaces"].as_str()),
        (Some("accepted"), first["id"].as_str())
    );
    assert_eq!(reissued["totals"]["tax_inclusive"], first["totals"]["tax_inclusive"]);
    assert_eq!(stock(&mut sara).await, dec("90"), "and leave again with the new invoice");
    check_books(&mut sara, &base, &today, "re-issued", Expect::default()).await;

    // --- Refused for an unknown buyer, corrected under its number ------------------------------------------------
    let desert = buyer("Desert Trading", "100999888700003");
    let desert_id = id(&sara.post(&p("customers"), desert.clone()).await);
    let draft = sara.post(&p("invoices"), sale(&desert_id, "5")).await;
    let refused = sara.post(&p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
    assert_eq!(refused["einvoice"]["status"], "rejected", "issued all the same: {refused}");
    assert_eq!(stock(&mut sara).await, dec("85"));
    let bell = sara.get(&p("notifications?notices=true")).await;
    assert_eq!(bell["einvoices"]["refused"], 1, "{bell}");
    let mut fixed = desert;
    fixed["tin"] = json!("1009998888");
    sara.put(&p(&format!("customers/{desert_id}")), fixed).await;
    let corrected = sara.post(&p(&format!("invoices/{}/einvoice/correct", id(&refused))), json!({})).await;
    assert_eq!(
        (corrected["einvoice"]["status"].as_str(), &corrected["number"]),
        (Some("accepted"), &refused["number"])
    );
    assert_eq!(corrected["totals"], refused["totals"], "same amounts");
    assert_eq!(stock(&mut sara).await, dec("85"), "a correction moves no goods");
    check_books(&mut sara, &base, &today, "corrected", Expect::default()).await;

    // --- A bulk order: 5% off the whole invoice, the courier's charge, the signed delivery note embedded (IBG-20/21/24)
    let note = sara
        .post(
            &p("files"),
            json!({ "filename": "delivery-note.pdf", "file": "data:application/pdf;base64,JVBERi0xLjQKJXNpZ25lZAo=" }),
        )
        .await;
    let mut bulk = sale(&gulf, "20");
    bulk["adjustments"] = json!([{ "percent": "5", "reason": "Bulk order", "tax_category": "S" },
                                 { "charge": true, "amount": "25", "reason": "Courier", "tax_category": "S" }]);
    bulk["attachments"] = json!([id(&note)]);
    let draft = sara.post(&p("invoices"), bulk).await;
    let sent = sara.post(&p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
    // 20 × 45 = 900, less 45, plus 25: 880 taxed 44.
    assert_eq!(
        (
            sent["einvoice"]["status"].as_str(),
            sent["totals"]["tax_exclusive"].as_str(),
            sent["totals"]["tax_total"].as_str()
        ),
        (Some("accepted"), Some("880.00"), Some("44.00"))
    );
    assert_eq!(stock(&mut sara).await, dec("65"));
    // The XML handed over is kept as it was, the delivery note inside it.
    let xml = sara.get(&p(&format!("invoices/{}/xml", id(&sent)))).await;
    let xml = xml.as_str().unwrap();
    assert!(
        xml.contains("filename=\"delivery-note.pdf\">JVBERi0xLjQKJXNpZ25lZAo=</cbc:EmbeddedDocumentBinaryObject>"),
        "{xml}"
    );
    assert!(xml.contains("<cbc:AllowanceTotalAmount currencyID=\"AED\">45.00</cbc:AllowanceTotalAmount><cbc:ChargeTotalAmount currencyID=\"AED\">25.00</cbc:ChargeTotalAmount>"));
    let record = sara.get(&p(&format!("invoices/{}/einvoice", id(&sent)))).await;
    assert!(record.to_string().contains("\"sent\""), "archived as handed over: {record}");
    check_books(&mut sara, &base, &today, "discounted and charged", Expect::default()).await;

    // --- A supplier's e-invoice received: fittings at the standard rate and gold under the domestic reverse charge,
    // converted line by line; the gold's VAT is the recipient's to account for (boxes 3 and 10) ----------------------
    let up = sara.post(&p("inbound"), json!({ "xml": supplier_einvoice(&today) })).await;
    assert_eq!(up["blocking"], json!([]), "{up}");
    let done = sara.post(&p(&format!("inbound/{}/convert", id(&up))), json!({})).await;
    let lines = done["expense"]["lines"].as_array().unwrap();
    let got: Vec<(&str, &str)> =
        lines.iter().map(|l| (l["treatment"].as_str().unwrap(), l["vat_amount"].as_str().unwrap())).collect();
    assert_eq!(got, [("standard", "50.00"), ("reverse_charge", "100.00")]);
    assert_eq!(done["expense"]["totals"]["total_aed"], "3050.00", "the gold's VAT is not paid to the supplier");
    check_books(&mut sara, &base, &today, "received e-invoice", Expect::default()).await;
    let end = format!("{}-12-31", &today[..4]);
    let start = format!("{}-10-01", &today[..4]);
    check_vat(&mut sara, &base, &start, &end, "e-invoices").await;
    // The FTA Audit File lists the discount and the charge as rows of their own and agrees with the return.
    let faf = sara.get(&p(&format!("faf/check?from={start}&to={end}"))).await;
    assert_eq!(faf["supplies"]["ok"], true, "{faf}");
}

/// A supplier's PINT AE invoice to Falcon Electronics dated `date`: fittings 1,000 at 5% and gold bars 2,000 under the
/// domestic reverse charge (`AE`, no VAT shown).
fn supplier_einvoice(date: &str) -> String {
    let uuid = uuid::Uuid::new_v4();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
<cbc:CustomizationID>urn:peppol:pint:billing-1@ae-1</cbc:CustomizationID><cbc:ID>GM-7781</cbc:ID><cbc:UUID>{uuid}</cbc:UUID>
<cbc:IssueDate>{date}</cbc:IssueDate><cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode><cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode>
<cac:AccountingSupplierParty><cac:Party><cbc:EndpointID schemeID="0235">1002223334</cbc:EndpointID>
<cac:PostalAddress><cac:Country><cbc:IdentificationCode>AE</cbc:IdentificationCode></cac:Country></cac:PostalAddress>
<cac:PartyTaxScheme><cbc:CompanyID>100222333400003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>
<cac:PartyLegalEntity><cbc:RegistrationName>Gulf Metals LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingSupplierParty>
<cac:AccountingCustomerParty><cac:Party><cbc:EndpointID schemeID="0235">1001234567</cbc:EndpointID>
<cac:PartyIdentification><cbc:ID schemeID="0235">1001234567</cbc:ID></cac:PartyIdentification>
<cac:PartyTaxScheme><cbc:CompanyID>100123456700003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>
<cac:PartyLegalEntity><cbc:RegistrationName>Falcon Electronics LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingCustomerParty>
<cac:TaxTotal><cbc:TaxAmount currencyID="AED">50.00</cbc:TaxAmount>
<cac:TaxSubtotal><cbc:TaxableAmount currencyID="AED">1000.00</cbc:TaxableAmount><cbc:TaxAmount currencyID="AED">50.00</cbc:TaxAmount><cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:TaxCategory></cac:TaxSubtotal>
<cac:TaxSubtotal><cbc:TaxableAmount currencyID="AED">2000.00</cbc:TaxableAmount><cbc:TaxAmount currencyID="AED">0.00</cbc:TaxAmount><cac:TaxCategory><cbc:ID>AE</cbc:ID><cbc:Percent>5</cbc:Percent></cac:TaxCategory></cac:TaxSubtotal></cac:TaxTotal>
<cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID="AED">3000.00</cbc:LineExtensionAmount><cbc:TaxExclusiveAmount currencyID="AED">3000.00</cbc:TaxExclusiveAmount>
<cbc:TaxInclusiveAmount currencyID="AED">3050.00</cbc:TaxInclusiveAmount><cbc:PayableAmount currencyID="AED">3050.00</cbc:PayableAmount></cac:LegalMonetaryTotal>
<cac:InvoiceLine><cbc:ID>1</cbc:ID><cbc:InvoicedQuantity unitCode="H87">40</cbc:InvoicedQuantity><cbc:LineExtensionAmount currencyID="AED">1000.00</cbc:LineExtensionAmount>
<cac:Item><cbc:Name>Fittings</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine>
<cac:InvoiceLine><cbc:ID>2</cbc:ID><cbc:InvoicedQuantity unitCode="H87">2</cbc:InvoicedQuantity><cbc:LineExtensionAmount currencyID="AED">2000.00</cbc:LineExtensionAmount>
<cac:Item><cbc:Name>Gold bars</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>AE</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine>
</Invoice>"#
    )
}
