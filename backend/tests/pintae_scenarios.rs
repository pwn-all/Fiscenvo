//! PINT AE special scenarios (docs/E-INVOICING.md): profit margin scheme, disclosed agent billing and
//! self-billing, end to end: totals, refusals, XML flags, ledger postings and VAT 201 boxes.
//! `DATABASE_URL_TEST=postgres://… cargo test --test pintae_scenarios` (skipped when unset).
mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn dec(v: &str) -> Decimal {
    v.parse().unwrap()
}

fn num(v: &Value) -> Decimal {
    v.as_str().map(dec).unwrap_or_default()
}

/// Debit minus credit of an account in a trial balance.
fn balance(tb: &Value, code: &str) -> Decimal {
    tb["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == code)
        .map(|r| num(&r["debit"]) - num(&r["credit"]))
        .unwrap_or_default()
}

fn vat_box<'a>(vat: &'a Value, id: &str) -> &'a Value {
    vat["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == id).unwrap()
}

/// A VAT-registered Dubai company with a calendar; returns the app, its owner and the company base path.
async fn company(tag: &str) -> Option<(Router, Browser, String)> {
    company_on(tag, false).await
}

/// `company`, with `local_asp`: its e-invoicing provider may be a local test double (plain http on 127.0.0.1).
async fn company_on(tag: &str, local_asp: bool) -> Option<(Router, Browser, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = local_asp;
    let app = app(AppState::new(db, cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("{tag}-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003", "tin": "1001234567",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    Some((app, ceo, base))
}

fn contact(name: &str, trn: Option<&str>) -> Value {
    json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn,
            "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "DED",
            "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })
}

/// What a share link's visitor decrypts: the snapshot from `/api/share/{id}`, with the key in the URL fragment.
async fn open_share(app: &Router, url: &str) -> Value {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let (path, key) = url.split_once('#').unwrap();
    let id = path.rsplit('/').next().unwrap();
    let (status, body) = Browser::new(app).call("GET", &format!("/api/share/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let b64 = |v: &Value| crypto::b64u_decode(v.as_str().unwrap()).unwrap();
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &crypto::b64u_decode(key).unwrap()).unwrap());
    let mut data = b64(&body["data"]);
    let nonce = Nonce::try_assume_unique_for_key(&b64(&body["nonce"])).unwrap();
    let plain = key.open_in_place(nonce, Aad::from(format!("share:{id}").as_bytes()), &mut data).unwrap();
    serde_json::from_slice(plain).unwrap()
}

async fn add_contact(ceo: &mut Browser, base: &str, body: Value) -> String {
    ceo.ok("POST", &format!("{base}/customers"), Some(body)).await["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn profit_margin_scheme_taxes_the_margin_and_shows_no_vat() {
    let Some((app, mut ceo, base)) = company("margin").await else { return };
    let buyer = add_contact(&mut ceo, &base, contact("Oasis Motors", Some("100765432100003"))).await;
    let car = |desc: &str, price: &str, bought: Option<&str>| {
        json!({ "description": desc, "item_type": "G", "hs_code": "870323", "quantity": "1", "unit_code": "H87",
                "unit_price": price, "tax_category": "S", "purchase_price": bought })
    };
    // FTA guide VATGPM1 section 6 example: one car sold at a profit, one at a loss.
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2027-01-10", "currency": "AED",
        "transaction_flags": "00100000",
        "lines": [car("Used Nissan Patrol", "20000", Some("10000")), car("Used Lexus", "5000", None)] });
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
    let id = d["id"].as_str().unwrap().to_string();
    // Every line is moved to N; the buyer sees the total only.
    assert_eq!(
        (d["lines"][0]["tax_category"].as_str(), d["lines"][1]["tax_category"].as_str()),
        (Some("N"), Some("N"))
    );
    let t = &d["totals"];
    assert_eq!((num(&t["tax_total"]), num(&t["tax_inclusive"])), (dec("0"), dec("25000")));
    // Without a purchase price the whole price would be margin (10,000/21 + 5,000/21).
    assert_eq!(num(&t["margin_vat"]), dec("714.29"));

    // Refused without a purchase price (no margin to tax) and without the user's confirmation.
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"]["lines.1.purchase_price"], "required", "{err}");
    assert_eq!(err["fields"]["margin_confirmed"], "required", "{err}");
    let mut fixed = d.clone();
    fixed["lines"][1]["purchase_price"] = json!("20000");
    fixed["margin_confirmed"] = json!(true);
    let saved = ceo.ok("PUT", &format!("{base}/invoices/{id}"), Some(fixed)).await;
    assert_eq!(num(&saved["totals"]["margin_vat"]), dec("476.19"), "10,000 margin × 5/105; the loss owes nothing");
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!((issued["status"].as_str(), issued["type_code"].as_str()), (Some("issued"), Some("380")));
    // Its share link gives the buyer neither our purchase prices nor the margin VAT (Art. 29(7)).
    let link = ceo.ok("POST", &format!("{base}/invoices/{id}/share"), None).await;
    let snap = open_share(&app, link["url"].as_str().unwrap()).await.to_string();
    assert!(snap.contains("Used Nissan Patrol"), "{snap}");
    for leak in ["purchase_price", "margin_vat", "margin_confirmed"] {
        assert!(!snap.contains(leak), "{leak}: {snap}");
    }

    // `N` without the margin flag is not a category of its own.
    let wrong = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2027-01-10",
        "lines": [{ "description": "x", "item_type": "S", "quantity": "1", "unit_price": "1", "tax_category": "N" }] });
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(wrong)).await;
    assert_eq!(
        (status, err["fields"]["lines.0.tax_category"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );

    // The XML: flag 3, one N breakdown at 5% with no VAT.
    let (status, xml) = ceo.call("GET", &format!("{base}/invoices/{id}/xml"), None).await;
    let xml = xml.as_str().unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(xml.contains("<cbc:ProfileExecutionID>00100000</cbc:ProfileExecutionID>"), "{xml}");
    assert!(xml.contains("<cbc:TaxAmount currencyID=\"AED\">0.00</cbc:TaxAmount><cac:TaxCategory><cbc:ID>N</cbc:ID><cbc:Percent>5</cbc:Percent>"));

    // Goods bought for the scheme: their price in box 9 without VAT (VATGPM1 6.3).
    let purchase = json!({ "date": "2027-01-05", "supplier_name": "Mr. Q", "supplier_country": "AE",
        "description": "Used Nissan Patrol bought from a private seller", "category": "cost_of_sales",
        "currency": "AED", "net_amount": "10000", "vat_amount": "0", "treatment": "margin_goods" });
    ceo.ok("POST", &format!("{base}/expenses"), Some(purchase)).await;

    // Books: the buyer owes 25,000; 476.19 of it is output VAT, the rest sales.
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!(balance(&tb, "1100"), dec("25000"));
    assert_eq!(balance(&tb, "2100"), dec("-476.19"));
    assert_eq!(balance(&tb, "4000"), dec("-24523.81"));
    assert_eq!(balance(&tb, "1300"), dec("0"), "no input VAT on the margin purchase");

    // VAT 201: box 1b holds the price less the margin VAT and that VAT; box 9 the purchase; the margin
    // question is answered Yes.
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let b1 = vat_box(&vat, "1b");
    assert_eq!((num(&b1["amount"]), num(&b1["vat"])), (dec("24523.81"), dec("476.19")), "{vat}");
    let b9 = vat_box(&vat, "9");
    assert_eq!((num(&b9["amount"]), num(&b9["vat"])), (dec("10000"), dec("0")));
    assert_eq!(vat["vat"]["profit_margin_scheme"], true);
    assert_eq!(num(&vat_box(&vat, "14")["vat"]), dec("476.19"));
    // The FTA Audit File lists the margin sale the same way and reconciles with the return.
    let check = ceo.ok("GET", &format!("{base}/faf/check?from=2027-01-01&to=2027-03-31"), None).await;
    assert_eq!(check["supplies"]["ok"], true, "{check}");
    assert_eq!(num(&check["supplies"]["reported_vat"]), dec("476.19"));

    // Reports that read the documents count revenue and VAT as the ledger books them.
    let (net, vat, revenue) = reported(&mut ceo, &base, "Oasis Motors").await;
    assert_eq!((net, vat, revenue), (dec("24523.81"), dec("476.19"), dec("24523.81")));

    // In US dollars, the Audit File's currency columns take the VAT on the margin out the same way.
    let usd = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2027-04-10", "currency": "USD",
        "exchange_rate": "3.6725", "transaction_flags": "00100000", "margin_confirmed": true,
        "lines": [car("Used Toyota", "2100", Some("1050"))] });
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(usd)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
    let faf = ceo.ok("GET", &format!("{base}/faf?from=2027-04-01&to=2027-06-30"), None).await;
    let row = faf["content"].as_str().unwrap().lines().find(|l| l.contains("Used Toyota")).unwrap().to_string();
    assert!(row.ends_with(",7528.62,183.63,SR,,USD,2050.00,50.00"), "{row}");
}

/// Net and VAT of the invoices listing, VAT of the VAT rows and revenue of the customer listing, for `customer`.
async fn reported(ceo: &mut Browser, base: &str, customer: &str) -> (Decimal, Decimal, Decimal) {
    let preview = format!("{base}/custom-reports/preview");
    let sum = |rows: &Value, i: usize| rows.as_array().unwrap().iter().map(|r| num(&r[i])).sum::<Decimal>();
    let issued = json!({ "name": "x", "source": "invoices", "columns": ["customer", "net_aed", "vat_aed", "status"] });
    let rows = ceo.ok("POST", &preview, Some(issued)).await["rows"].clone();
    let mine: Vec<Value> =
        rows.as_array().unwrap().iter().filter(|r| r[0] == customer && r[3] != "draft").cloned().collect();
    let (net, vat) = (sum(&json!(mine), 1), sum(&json!(mine), 2));
    let vat_rows = json!({ "name": "x", "source": "vat", "columns": ["party", "taxable_aed", "vat_aed"] });
    let rows = ceo.ok("POST", &preview, Some(vat_rows)).await["rows"].clone();
    let mine: Vec<Value> = rows.as_array().unwrap().iter().filter(|r| r[0] == customer).cloned().collect();
    assert_eq!((sum(&json!(mine), 1), sum(&json!(mine), 2)), (net, vat), "the VAT rows agree: {rows}");
    let customers = json!({ "name": "x", "source": "customers", "columns": ["customer", "revenue_aed"] });
    let rows = ceo.ok("POST", &preview, Some(customers)).await["rows"].clone();
    let revenue = rows.as_array().unwrap().iter().find(|r| r[0] == customer).map(|r| num(&r[1])).unwrap();
    (net, vat, revenue)
}

#[tokio::test]
async fn disclosed_agent_bills_for_its_principal_without_booking_its_sale() {
    let Some((_app, mut ceo, base)) = company("agent").await else { return };
    let buyer = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    let principal = add_contact(&mut ceo, &base, contact("Gulf Insurance", None)).await;
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "principal_id": principal, "issue_date": "2027-01-10",
        "lines": [{ "description": "Motor insurance premium", "item_type": "S", "quantity": "1", "unit_price": "1000",
                    "tax_category": "S" }] });
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
    let id = d["id"].as_str().unwrap().to_string();
    assert_eq!(d["transaction_flags"], "00000100", "choosing a principal sets the agent flag");
    assert_eq!(num(&d["totals"]["tax_total"]), dec("50"));

    // The principal's TRN is the Principal ID (BTAE-14): refused without one, and it cannot be ours.
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!((status, err["fields"]["principal.trn"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    ceo.ok("PUT", &format!("{base}/customers/{principal}"), Some(contact("Gulf Insurance", Some("100123456700003"))))
        .await;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!((status, err["fields"]["principal_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    ceo.ok("PUT", &format!("{base}/customers/{principal}"), Some(contact("Gulf Insurance", Some("100555666700003"))))
        .await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!(issued["principal"]["trn"], "100555666700003", "frozen with the document");

    // XML: we are the seller, the principal's TRN after the buyer.
    let (_, xml) = ceo.call("GET", &format!("{base}/invoices/{id}/xml"), None).await;
    let xml = xml.as_str().unwrap();
    assert!(xml.contains("<cbc:ProfileExecutionID>00000100</cbc:ProfileExecutionID>"));
    assert!(
        xml.contains("<cac:SellerSupplierParty><cac:Party><cac:PartyIdentification><cbc:ID>100555666700003</cbc:ID>")
    );
    assert!(xml.contains("<cac:PartyTaxScheme><cbc:CompanyID>100123456700003</cbc:CompanyID>"), "our TRN as seller");

    // A credit note keeps the principal.
    let cn = ceo.ok("POST", &format!("{base}/invoices/{id}/credit-note"), None).await;
    assert_eq!(
        (cn["principal_id"].as_str(), cn["transaction_flags"].as_str()),
        (Some(principal.as_str()), Some("00000100"))
    );

    // Books: what the buyer owes is due to the principal; no sales, no VAT of ours. The payment clears it.
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{id}/payments"),
        Some(json!({ "date": "2027-01-20", "amount": "1050", "method": "30" })),
    )
    .await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!(balance(&tb, "2050"), dec("-1050"));
    assert_eq!(balance(&tb, "1010"), dec("1050"));
    assert_eq!((balance(&tb, "1100"), balance(&tb, "4000"), balance(&tb, "2100")), (dec("0"), dec("0"), dec("0")));
    let cash = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31&basis=cash"), None).await;
    assert_eq!((balance(&cash, "2050"), balance(&cash, "4000")), (dec("-1050"), dec("0")));

    // The supply is the principal's (Decree-Law Art. 9(1)): not in our VAT return.
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let b1 = vat_box(&vat, "1b");
    assert_eq!((num(&b1["amount"]), num(&b1["vat"])), (dec("0"), dec("0")), "{vat}");
    assert_eq!(vat["vat"]["documents"]["invoices"], 0);
    // Nor in the reports that read the documents: no revenue or VAT of ours.
    assert_eq!(reported(&mut ceo, &base, "Oasis Retail").await, (dec("0"), dec("0"), dec("0")));
}

#[tokio::test]
async fn self_billing_books_a_purchase_and_needs_an_agreement() {
    let Some((_app, mut ceo, base)) = company("selfbill").await else { return };
    let mut supplier_body = contact("Copper Recyclers", Some("100765432100003"));
    let supplier = add_contact(&mut ceo, &base, supplier_body.clone()).await;
    let draft = json!({ "kind": "self_billed", "customer_id": supplier, "issue_date": "2027-02-01", "payment_means": "42",
        "lines": [{ "description": "Scrap collection services, January", "item_type": "S", "quantity": "1",
                    "unit_price": "12000", "tax_category": "S" }] });
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
    let id = d["id"].as_str().unwrap().to_string();
    assert_eq!((d["kind"].as_str(), d["b2c"].as_bool()), (Some("self_billed"), Some(false)));

    // No written agreement on file: refused (Executive Regulation Art. 59(9)(b)).
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!(
        (status, err["fields"]["customer.self_billing_agreed"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );
    // An agreement needs a VAT-registered supplier.
    let mut no_trn = supplier_body.clone();
    (no_trn["trn"], no_trn["self_billing_agreed"]) = (Value::Null, json!("2027-01-01"));
    let (status, err) = ceo.call("PUT", &format!("{base}/customers/{supplier}"), Some(no_trn)).await;
    assert_eq!((status, err["fields"]["trn"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    supplier_body["self_billing_agreed"] = json!("2027-01-01");
    ceo.ok("PUT", &format!("{base}/customers/{supplier}"), Some(supplier_body)).await;
    // "Payment to bank account" (42) of a draft saved before the UAE list is a credit transfer (30): it names the
    // supplier's IBAN (ibr-192-ae), which its supplier profile keeps, matched by TRN.
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!(
        (status, err["fields"]["payment_means"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("no_supplier_iban")),
        "{err}"
    );
    supplier_profile(&mut ceo, &base, "100765432100003").await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!((issued["number"].as_str(), issued["type_code"].as_str()), (Some("SB-00001"), Some("389")));
    assert_eq!(issued["payment_means"], "30");
    let expense_id = issued["expense_id"].as_str().unwrap().to_string();

    // XML: the self-billing specification, the supplier as seller, us as buyer.
    let (_, xml) = ceo.call("GET", &format!("{base}/invoices/{id}/xml"), None).await;
    let xml = xml.as_str().unwrap();
    assert!(xml.contains("<cbc:CustomizationID>urn:peppol:pint:selfbilling-1@ae-1</cbc:CustomizationID>"));
    assert!(xml.contains("<cbc:InvoiceTypeCode>389</cbc:InvoiceTypeCode>"));
    let supplier_part =
        &xml[xml.find("<cac:AccountingSupplierParty>").unwrap()..xml.find("<cac:AccountingCustomerParty>").unwrap()];
    assert!(supplier_part.contains("Copper Recyclers LLC") && supplier_part.contains("100765432100003"));
    assert!(xml.contains("<cbc:PaymentMeansCode>30</cbc:PaymentMeansCode><cac:PayeeFinancialAccount><cbc:ID>AE950210000000693123456</cbc:ID>"), "{xml}");

    // It is a purchase: booked as an expense with input VAT, never among sales.
    let e = ceo.ok("GET", &format!("{base}/expenses/{expense_id}"), None).await;
    assert_eq!(
        (e["supplier_trn"].as_str(), e["document_number"].as_str()),
        (Some("100765432100003"), Some("SB-00001"))
    );
    assert_eq!(
        (num(&e["net_amount"]), num(&e["vat_amount"]), e["treatment"].as_str()),
        (dec("12000"), dec("600"), Some("standard"))
    );
    // Coding and payment are local. Fiscal corrections belong to the self-billed document.
    let purchase = format!("{base}/expenses/{expense_id}");
    let mut edit = e.clone();
    edit["notes"] = json!("Assigned to the main workshop");
    let mut edit = ceo.ok("PUT", &purchase, Some(edit)).await;
    edit["supplier_trn"] = json!("100765432200003");
    for (method, path, body) in [
        ("DELETE", purchase.clone(), None),
        ("PUT", purchase.clone(), Some(edit)),
        ("PUT", format!("{purchase}/attachment"), Some(json!({"file":null}))),
        ("POST", format!("{purchase}/reverse"), Some(json!({}))),
    ] {
        let (status, err) = ceo.call(method, &path, body).await;
        assert_eq!(
            (status, err["error"].as_str()),
            (StatusCode::CONFLICT, Some("self_billed_purchase")),
            "{method} {path}"
        );
    }
    let sales = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    assert!(sales.as_array().unwrap().iter().all(|i| i["id"] != json!(id)), "not a sale");
    let own = ceo.ok("GET", &format!("{base}/invoices?kind=self_billed"), None).await;
    assert_eq!(own.as_array().unwrap().len(), 1);
    // Payments, debit notes and the customer's statement are for sales (its credit note is self-billed too, below).
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{id}/payments"),
            Some(json!({ "date": "2027-02-02", "amount": "1", "method": "30" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{id}/debit-note"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-02-28"), None).await;
    assert_eq!(balance(&tb, "1300"), dec("600"));
    assert_eq!((balance(&tb, "4000"), balance(&tb, "2100"), balance(&tb, "1100")), (dec("0"), dec("0"), dec("0")));
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let b9 = vat_box(&vat, "9");
    assert_eq!((num(&b9["amount"]), num(&b9["vat"])), (dec("12000"), dec("600")), "{vat}");
    assert_eq!(num(&vat_box(&vat, "1b")["vat"]), dec("0"));

    // The numbers have their own series; an agreement dated after the invoice does not cover it.
    let late = json!({ "kind": "self_billed", "customer_id": supplier, "issue_date": "2026-12-15", "payment_means": "42",
        "lines": [{ "description": "Scrap collection, December", "item_type": "S", "quantity": "1", "unit_price": "100", "tax_category": "S" }] });
    let late = ceo.ok("POST", &format!("{base}/invoices"), Some(late)).await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{}/issue", late["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (status, err["fields"]["customer.self_billing_agreed"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
}

/// The purchasing profile of the supplier with `trn`, with the IBAN a self-billed credit transfer pays.
async fn supplier_profile(ceo: &mut Browser, base: &str, trn: &str) {
    let profile =
        json!({ "name": "Copper Recyclers LLC", "trn": trn, "country": "AE", "iban": "AE950210000000693123456" });
    ceo.ok("POST", &format!("{base}/suppliers"), Some(profile)).await;
}

/// Sum of every account's debit minus credit: zero when the books balance.
fn unbalanced(tb: &Value) -> Decimal {
    tb["rows"].as_array().unwrap().iter().map(|r| num(&r["debit"]) - num(&r["credit"])).sum()
}

/// Issues a self-billed invoice for 12,000 + 600 VAT dated `day`; returns its id and the expense it was booked as.
async fn self_billed_invoice(ceo: &mut Browser, base: &str, supplier: &str, day: &str) -> (String, String) {
    let draft = json!({ "kind": "self_billed", "customer_id": supplier, "issue_date": day, "payment_means": "42",
        "due_date": (fiscenvo::validate::parse_date(day).unwrap()+time::Duration::days(30)).to_string(),
        "lines": [{ "description": "Scrap collection services", "item_type": "S", "quantity": "1",
                    "unit_price": "12000", "tax_category": "S" }] });
    let id = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    (id, issued["expense_id"].as_str().unwrap().to_string())
}

/// A self-billed credit note (Executive Regulation Art. 60(4)) of a quarter of `invoice`, dated `day`: drafted from it,
/// issued, and the purchase it was booked as.
async fn self_billed_credit(ceo: &mut Browser, base: &str, invoice: &str, day: &str) -> (Value, Value) {
    let mut cn = ceo.ok("POST", &format!("{base}/invoices/{invoice}/credit-note"), None).await;
    assert_eq!(
        (cn["kind"].as_str(), cn["credit_note"]["original_invoice_id"].as_str()),
        (Some("self_billed"), Some(invoice))
    );
    let id = cn["id"].as_str().unwrap().to_string();
    (cn["issue_date"], cn["lines"][0]["quantity"]) = (json!(day), json!("0.25"));
    cn["credit_note"]["reason"] = json!("Weighed again: a quarter less");
    ceo.ok("PUT", &format!("{base}/invoices/{id}"), Some(cn)).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let e = ceo.ok("GET", &format!("{base}/expenses/{}", issued["expense_id"].as_str().unwrap()), None).await;
    (issued, e)
}

#[tokio::test]
async fn self_billed_credit_notes_reverse_the_purchase() {
    let Some((app, mut ceo, base)) = company("selfcredit").await else { return };
    // Dates around today: a bill is open only while its payment date is still ahead. The server's today (UAE time):
    // a credit note is applied on it, and from 20:00 UTC it is already tomorrow's date.
    let today = fiscenvo::invoices::today();
    let (day, later) = (today.to_string(), (today + time::Duration::days(30)).to_string());
    let quarter = today
        .replace_day(1)
        .unwrap()
        .replace_month(time::Month::try_from((u8::from(today.month()) - 1) / 3 * 3 + 1).unwrap())
        .unwrap();
    let mut body = contact("Copper Recyclers", Some("100765432100003"));
    body["self_billing_agreed"] = json!("2026-01-01");
    let supplier = add_contact(&mut ceo, &base, body).await;
    supplier_profile(&mut ceo, &base, "100765432100003").await;

    // 1. Applied: the invoice's purchase is a bill due in 30 days, so the credit note is applied to it at once.
    let (sb, bill) = self_billed_invoice(&mut ceo, &base, &supplier, &day).await;
    let e = ceo.ok("GET", &format!("{base}/expenses/{bill}"), None).await;
    assert_eq!(e["due_date"], later);
    assert_eq!(e["open_balance"], "12600.00");
    let (cn, credit) = self_billed_credit(&mut ceo, &base, &sb, &day).await;
    assert_eq!((cn["number"].as_str(), cn["type_code"].as_str()), (Some("SBCN-00001"), Some("261")), "{cn}");
    assert_eq!(cn["payment_status"], "unpaid", "a purchase: paid through its expense, nothing on the document");
    assert_eq!(
        (credit["credit_note"].as_bool(), credit["original_document"].as_str(), credit["supplier_trn"].as_str()),
        (Some(true), Some("SB-00001"), Some("100765432100003"))
    );
    assert_eq!((num(&credit["net_amount"]), num(&credit["vat_amount"])), (dec("3000"), dec("150")));
    assert_eq!(
        (credit["paid_at"].as_str(), credit["open_balance"].as_str(), credit["payment_method"].as_str()),
        (Some(day.as_str()), Some("0.00"), None),
        "applied to the bill: no money moves"
    );
    let owed = ceo.ok("GET", &format!("{base}/expenses/{bill}"), None).await;
    assert_eq!(
        (owed["open_balance"].as_str(), owed["paid_at"].as_str()),
        (Some("9450.00"), None),
        "only the rest is owed"
    );

    // XML: the Self-Billing specification's CreditNote 261, naming the self-billed invoice; the supplier sells.
    let cn_id = cn["id"].as_str().unwrap();
    let (_, xml) = ceo.call("GET", &format!("{base}/invoices/{cn_id}/xml"), None).await;
    let xml = xml.as_str().unwrap();
    assert!(xml.contains("<CreditNote ") && xml.contains("<cbc:CreditNoteTypeCode>261</cbc:CreditNoteTypeCode>"));
    assert!(xml.contains("<cbc:CustomizationID>urn:peppol:pint:selfbilling-1@ae-1</cbc:CustomizationID>"));
    assert!(xml.contains("<cac:InvoiceDocumentReference><cbc:ID>SB-00001</cbc:ID>"));
    assert!(xml[..xml.find("<cac:AccountingCustomerParty>").unwrap()].contains("Copper Recyclers LLC"));
    // The PDF is titled as Art. 60(4)(d) asks.
    let (status, _) = ceo.call("GET", &format!("{base}/invoices/{cn_id}/pdf"), None).await;
    assert_eq!(status, StatusCode::OK);

    // Books: cost and input VAT fall by the credit, the payable to the rest; paid, only the rest leaves the bank.
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={day}"), None).await;
    assert_eq!((balance(&tb, "7900"), balance(&tb, "1300")), (dec("9000"), dec("450")));
    assert_eq!((balance(&tb, "2000"), balance(&tb, "1010")), (dec("-9450"), dec("0")));
    assert_eq!((balance(&tb, "4000"), balance(&tb, "2100"), balance(&tb, "1100")), (dec("0"), dec("0"), dec("0")));
    assert_eq!(unbalanced(&tb), dec("0"));
    // Paid when it is due: the rest leaves the bank.
    ceo.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(json!({ "date": later, "amount": "9450" }))).await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={later}"), None).await;
    assert_eq!((balance(&tb, "2000"), balance(&tb, "1010")), (dec("0"), dec("-9450")));

    // Never among sales; listed with the self-billed documents as a credit note.
    let sales = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    assert!(sales.as_array().unwrap().iter().all(|i| i["id"] != cn["id"]), "not a sale");
    let own = ceo.ok("GET", &format!("{base}/invoices?kind=self_billed"), None).await;
    let listed = own.as_array().unwrap().iter().find(|i| i["id"] == cn["id"]).unwrap();
    assert_eq!((listed["kind"].as_str(), listed["credit_note"].as_bool()), (Some("self_billed"), Some(true)));
    // Neither a credit note of a credit note, nor a debit note of a self-billed invoice.
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{cn_id}/credit-note"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 2. Refunded: a second invoice paid on its date; its credit note is money the supplier pays back.
    let (sb2, bill2) = self_billed_invoice(&mut ceo, &base, &supplier, &day).await;
    ceo.ok(
        "POST",
        &format!("{base}/expenses/{bill2}/payments"),
        Some(json!({"date":day,"amount":"12600","method":"bank_transfer"})),
    )
    .await;
    let (cn2, refund) = self_billed_credit(&mut ceo, &base, &sb2, &day).await;
    assert_eq!(cn2["number"].as_str(), Some("SBCN-00002"));
    // A self-billed draft stays what it was drafted as: a credit note never turns into an invoice.
    let mut draft = ceo.ok("POST", &format!("{base}/invoices/{sb2}/credit-note"), None).await;
    let path = format!("{base}/invoices/{}", draft["id"].as_str().unwrap());
    draft["credit_note"] = Value::Null;
    let (status, err) = ceo.call("PUT", &path, Some(draft)).await;
    assert_eq!((status, err["fields"]["kind"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "{err}");
    ceo.ok("DELETE", &path, None).await;
    assert_eq!((refund["paid_at"].as_str(), refund["original_document"].as_str()), (None, Some("SB-00002")));
    assert_eq!(refund["open_balance"], "3150.00", "the refund is still owed");
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={day}"), None).await;
    assert_eq!((balance(&tb, "1010"), balance(&tb, "2000")), (dec("-12600"), dec("-6300")));
    ceo.ok(
        "POST",
        &format!("{base}/expenses/{}/payments", refund["id"].as_str().unwrap()),
        Some(json!({"date":day,"amount":"3150","method":"bank_transfer"})),
    )
    .await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={day}"), None).await;
    // Both purchases: 24,000 less 6,000 of credit; input VAT 1,200 less 300; the second paid 12,600, 3,150 back.
    assert_eq!((balance(&tb, "7900"), balance(&tb, "1300")), (dec("18000"), dec("900")));
    assert_eq!((balance(&tb, "1010"), balance(&tb, "2000")), (dec("-9450"), dec("-9450")));
    assert_eq!(unbalanced(&tb), dec("0"));

    // VAT 201: box 9 nets the credit notes in the period of their date; nothing in the sales boxes.
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/{quarter}"), None).await;
    let b9 = vat_box(&vat, "9");
    assert_eq!((num(&b9["amount"]), num(&b9["vat"])), (dec("18000"), dec("900")), "{vat}");
    assert_eq!((num(&vat_box(&vat, "1b")["amount"]), num(&vat_box(&vat, "1b")["vat"])), (dec("0"), dec("0")));
    assert_eq!(num(&vat_box(&vat, "14")["vat"]), dec("-900"));
    // The FTA Audit File lists the credit notes as negative purchases and reconciles with the return.
    let check = ceo.ok("GET", &format!("{base}/faf/check?from={quarter}&to={day}"), None).await;
    assert_eq!(check["purchases"]["ok"], true, "{check}");
    let _ = app;
}

// ---------------------------------------------------------------------------
// PINT AE 1.0.5 content (docs/E-INVOICING.md): buyers not on Peppol and abroad, deliver-to, free-zone beneficiaries,
// deemed supplies, payment means and code lists
// ---------------------------------------------------------------------------

async fn draft(ceo: &mut Browser, base: &str, body: Value) -> String {
    ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string()
}

async fn xml_of(ceo: &mut Browser, base: &str, id: &str) -> String {
    let (status, xml) = ceo.call("GET", &format!("{base}/invoices/{id}/xml"), None).await;
    assert_eq!(status, StatusCode::OK, "{xml}");
    xml.as_str().unwrap().to_string()
}

/// The field errors issuing `id` is refused with (422).
async fn refused(ceo: &mut Browser, base: &str, id: &str) -> Value {
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    err["fields"].clone()
}

fn invoice(customer: &str, day: &str, flags: &str, line: Value) -> Value {
    json!({ "kind": "invoice", "customer_id": customer, "issue_date": day, "transaction_flags": flags, "lines": [line] })
}

fn work(price: &str) -> Value {
    json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_price": price, "tax_category": "S" })
}

fn goods(price: &str, category: &str) -> Value {
    json!({ "description": "Dates (premium)", "item_type": "G", "hs_code": "080410", "quantity": "1", "unit_price": price,
            "tax_category": category, "exemption_code": (category == "E").then_some("DL8.46.1") })
}

const BERLIN: &str = r#"{ "street": "Unter den Linden 1", "city": "Berlin", "region": "Berlin", "country": "DE" }"#;
const MUSCAT: &str = r#"{ "street": "Sultan Qaboos Street", "city": "Muscat", "region": "Muscat", "country": "OM" }"#;

#[tokio::test]
async fn deemed_supplies_owe_only_their_vat() {
    let Some((_app, mut ceo, base)) = company("deemed").await else { return };
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
    // Gift hampers costing AED 1,000 (a deemed supply valued at cost, Decree-Law Art. 11 and 37) to a customer with
    // a TIN and no TRN.
    let mut body = contact("Oasis Retail", None);
    body["tin"] = json!("1007654321");
    let recipient = add_contact(&mut ceo, &base, body).await;
    let mut gift = invoice(&recipient, "2027-01-20", "01000000", goods("250", "S"));
    gift["lines"][0]["quantity"] = json!("4");
    (gift["due_date"], gift["payment_means"], gift["terms"]) = (json!("2027-02-19"), json!("30"), json!("30 days"));
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(gift)).await;
    // Nothing is paid for it: no due date or terms, payment means 1 "instrument not defined".
    assert_eq!((d["payment_means"].as_str(), d["due_date"].as_str(), d["terms"].as_str()), (Some("1"), None, None));
    let id = d["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!((issued["due_date"].as_str(), issued["deemed"].as_bool()), (None, Some(true)));
    assert_eq!((num(&issued["totals"]["tax_total"]), num(&issued["totals"]["due"])), (dec("50"), dec("0")));
    assert_eq!(issued["buyer_endpoint"], "0235:9900000097");
    // 9900000097 whatever the recipient's TIN (MoF guidelines §10.4 scenario 2), which identifies it (IBT-046).
    let xml = xml_of(&mut ceo, &base, &id).await;
    assert!(xml.contains("<cbc:EndpointID schemeID=\"0235\">9900000097</cbc:EndpointID><cac:PartyIdentification><cbc:ID schemeID=\"0235\">1007654321</cbc:ID>"), "{xml}");
    assert!(xml.contains("<cac:PaymentMeans><cbc:PaymentMeansCode>1</cbc:PaymentMeansCode></cac:PaymentMeans>"));
    assert!(!xml.contains("DueDate") && !xml.contains("PayeeFinancialAccount") && !xml.contains("PaymentTerms"));
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{id}/payments"),
            Some(json!({ "date": "2027-01-21", "amount": "1", "method": "30" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "nothing to collect");
    let (status, _) = ceo.call("GET", &format!("{base}/invoices/{id}/pdf"), None).await;
    assert_eq!(status, StatusCode::OK);

    // Books: the output VAT is a cost of ours; no revenue, no receivable, on either basis.
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!((balance(&tb, "2100"), balance(&tb, "7900")), (dec("-50"), dec("50")));
    assert_eq!((balance(&tb, "1100"), balance(&tb, "4000"), unbalanced(&tb)), (dec("0"), dec("0"), dec("0")));
    let cash = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31&basis=cash"), None).await;
    assert_eq!((balance(&cash, "2100"), balance(&cash, "4000")), (dec("-50"), dec("0")));
    // VAT 201 box 1 has its value and VAT, as the ledger and the FTA Audit File.
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let b1 = vat_box(&vat, "1b");
    assert_eq!((num(&b1["amount"]), num(&b1["vat"])), (dec("1000"), dec("50")), "{vat}");
    let check = ceo.ok("GET", &format!("{base}/faf/check?from=2027-01-01&to=2027-03-31"), None).await;
    assert_eq!(check["supplies"]["ok"], true, "{check}");
    assert_eq!(num(&check["supplies"]["reported_vat"]), dec("50"));
    // The invoices listing counts its VAT but no revenue.
    let preview = format!("{base}/custom-reports/preview");
    let listing =
        json!({ "name": "x", "source": "invoices", "columns": ["number", "net_aed", "vat_aed", "balance_aed"] });
    let rows = ceo.ok("POST", &preview, Some(listing)).await["rows"].clone();
    let row = rows.as_array().unwrap().iter().find(|r| r[0] == issued["number"]).unwrap().clone();
    assert_eq!((num(&row[1]), num(&row[2]), num(&row[3])), (dec("0"), dec("50"), dec("0")), "{row}");

    // Private use: the company itself is the recipient (its own TIN): the owner's drawings bear the VAT.
    let mut own = contact("Falcon Trading (own use)", Some("100123456700003"));
    own["tin"] = json!("1001234567");
    let own = add_contact(&mut ceo, &base, own).await;
    let laptop = json!({ "description": "Laptop taken for private use, at cost", "item_type": "G", "hs_code": "847130",
                         "quantity": "1", "unit_price": "200", "tax_category": "S" });
    let used = draft(&mut ceo, &base, invoice(&own, "2027-01-25", "01000000", laptop)).await;
    ceo.ok("POST", &format!("{base}/invoices/{used}/issue"), None).await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!((balance(&tb, "3200"), balance(&tb, "2100"), balance(&tb, "7900")), (dec("10"), dec("-60"), dec("50")));

    // A credit note of the gift takes its VAT back: booked as the invoice it corrects was, whatever its own flags say.
    let mut cn = ceo.ok("POST", &format!("{base}/invoices/{id}/credit-note"), None).await;
    assert_eq!((cn["transaction_flags"].as_str(), cn["payment_means"].as_str()), (Some("01000000"), Some("1")));
    let cn_url = format!("{base}/invoices/{}", cn["id"].as_str().unwrap());
    // Dated in January, as the books read below: a draft is dated today once the invoice is no longer ahead.
    (cn["transaction_flags"], cn["issue_date"]) = (json!("00000000"), json!("2027-01-27"));
    ceo.ok("PUT", &cn_url, Some(cn)).await;
    let cn = ceo.ok("POST", &format!("{cn_url}/issue"), None).await;
    assert_eq!((cn["deemed"].as_bool(), num(&cn["totals"]["due"])), (Some(true), dec("0")));
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!((balance(&tb, "2100"), balance(&tb, "7900"), balance(&tb, "1100")), (dec("-10"), dec("0"), dec("0")));
    assert_eq!(unbalanced(&tb), dec("0"));

    // A deemed supply is a taxable one: never wholly exempt (ibr-157-ae), and no number is used by the refusal.
    let exempt = draft(&mut ceo, &base, invoice(&recipient, "2027-01-26", "01000000", goods("100", "E"))).await;
    assert_eq!(refused(&mut ceo, &base, &exempt).await["transaction_flags"], "not_for_out_of_scope");
    let next = draft(&mut ceo, &base, invoice(&recipient, "2027-01-26", "00000000", work("100"))).await;
    let next = ceo.ok("POST", &format!("{base}/invoices/{next}/issue"), None).await;
    assert_eq!(next["number"], "INV-00003");
}

/// A fake Flick (`GET /v1/peppol/lookup/{scheme:value}`) that knows the participants in `on_peppol`.
async fn fake_flick(on_peppol: &'static [&'static str]) -> String {
    use axum::extract::Path;
    let lookup = move |Path(id): Path<String>, h: axum::http::HeaderMap| async move {
        assert_eq!(h.get("x-flick-auth-key").and_then(|v| v.to_str().ok()), Some("key-1"));
        let data = json!({ "network": "peppol", "sml": "production", "identifier": id,
                           "is_registered": on_peppol.contains(&id.as_str()), "supported_document_types": [] });
        axum::Json(json!({ "status": "success", "message": "Success", "data": data }))
    };
    let router = Router::new().route("/v1/peppol/lookup/{id}", axum::routing::get(lookup));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

#[tokio::test]
async fn buyers_not_on_peppol_and_abroad() {
    let Some((_app, mut ceo, base)) = company_on("peppol", true).await else { return };
    // A UAE buyer with a TRN not on e-invoicing yet (it goes live on 1 July 2027): its e-invoice is reported to
    // 9900000098, identified by its TIN (IBT-046) and TRN (IBT-048), and it gets the PDF too (§10.2.2).
    let mut body = contact("Oasis Retail", Some("100765432100003"));
    (body["einvoicing_status"], body["einvoicing_from"]) = (json!("not_onboarded"), json!("2027-07-01"));
    let oasis = add_contact(&mut ceo, &base, body).await;
    let first = draft(&mut ceo, &base, invoice(&oasis, "2027-01-20", "00000000", work("1000"))).await;
    let d = ceo.ok("GET", &format!("{base}/invoices/{first}"), None).await;
    assert_eq!(d["buyer_endpoint"], "0235:9900000098", "a draft shows where it would go");
    let issued = ceo.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
    assert_eq!(issued["buyer_endpoint"], "0235:9900000098");
    let xml = xml_of(&mut ceo, &base, &first).await;
    assert!(xml.contains("<cbc:EndpointID schemeID=\"0235\">9900000098</cbc:EndpointID><cac:PartyIdentification><cbc:ID schemeID=\"0235\">1007654321</cbc:ID>"), "{xml}");
    assert!(xml.contains("<cac:PartyTaxScheme><cbc:CompanyID>100765432100003</cbc:CompanyID>"));

    // The participant lookup goes through the company's provider: the sandbox looks nobody up.
    let check = format!("{base}/customers/{oasis}/peppol-check");
    let (status, err) = ceo.call("POST", &check, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("no_lookup")), "{err}");
    let flick = fake_flick(&["0235:1007654321"]).await;
    let settings = json!({ "provider": "flick", "endpoint_url": flick, "account": "019fc2bd-5623-7e33-aeca-a95afb39541a",
                           "api_key": "key-1" });
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(settings)).await;
    // Flick finds it on Peppol now: on Peppol, and the next invoice goes to its TIN; the issued one keeps 9900000098.
    let found = ceo.ok("POST", &check, None).await;
    assert_eq!((found["registered"].as_bool(), found["einvoicing_status"].as_str()), (Some(true), Some("on_peppol")));
    assert_eq!(found["einvoicing_from"], Value::Null);
    let second = draft(&mut ceo, &base, invoice(&oasis, "2027-01-21", "00000000", work("1000"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{second}/issue"), None).await;
    assert!(xml_of(&mut ceo, &base, &second).await.contains(">1007654321</cbc:EndpointID>"));
    assert!(xml_of(&mut ceo, &base, &first).await.contains(">9900000098</cbc:EndpointID>"), "frozen on issue");
    // A buyer Flick does not find is not onboarded yet.
    let mut gulf = contact("Gulf Build", Some("100222333400003"));
    gulf["einvoicing_status"] = json!("not_onboarded");
    gulf["einvoicing_from"] = json!(fiscenvo::invoices::today().to_string());
    let gulf = add_contact(&mut ceo, &base, gulf).await;
    let missing = ceo.ok("POST", &format!("{base}/customers/{gulf}/peppol-check"), None).await;
    assert_eq!(
        (missing["registered"].as_bool(), missing["einvoicing_status"].as_str()),
        (Some(false), Some("not_onboarded"))
    );
    assert_eq!(missing["einvoicing_from"], Value::Null);
    let next = draft(&mut ceo, &base, invoice(&gulf, "2027-01-21", "00000000", work("1000"))).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{next}/issue"), None).await;
    assert_eq!(issued["buyer_endpoint"], "0235:9900000098");
    assert!(xml_of(&mut ceo, &base, &next).await.contains(">9900000098</cbc:EndpointID>"));
    // Looking up a stale form must not give it the revision of a credit hold another member added.
    let path = format!("{base}/customers/{gulf}");
    let mut contact_edit = ceo.ok("GET", &path, None).await;
    let seen = json!({"updated_at":contact_edit["updated_at"]});
    contact_edit["credit_hold"] = json!(true);
    let held = ceo.ok("PUT", &path, Some(contact_edit)).await;
    let lookup = format!("{path}/peppol-check");
    let (status, err) = ceo.call("POST", &lookup, Some(seen)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("customer_changed")));
    let current = ceo.ok("POST", &lookup, Some(json!({"updated_at":held["updated_at"]}))).await;
    assert_eq!(current["credit_hold"], true);
    // Without a TIN or a participant id there is nothing to look up.
    let mut no_tin = contact("No TIN Trading", None);
    no_tin["einvoicing_status"] = json!("not_subject");
    let no_tin = add_contact(&mut ceo, &base, no_tin).await;
    let (status, err) = ceo.call("POST", &format!("{base}/customers/{no_tin}/peppol-check"), None).await;
    assert_eq!((status, err["fields"]["tin"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    // ... and its e-invoice on 9900000098 needs IBT-046 or IBT-048: a trade licence alone does not do (ibr-135-ae).
    let licence_only = draft(&mut ceo, &base, invoice(&no_tin, "2027-01-22", "00000000", work("100"))).await;
    // Before the company's own go-live (1 July 2027) a buyer without a VAT registration is invoiced all the same
    // (Executive Regulation Art. 59(5)(a)), only without an e-invoice.
    let issued = ceo.ok("POST", &format!("{base}/invoices/{licence_only}/issue"), None).await;
    assert_eq!((issued["status"].as_str(), issued["b2c"].as_bool()), (Some("issued"), Some(false)));
    let (status, err) = ceo.call("GET", &format!("{base}/invoices/{licence_only}/xml"), None).await;
    assert_eq!((status, err["fields"]["customer.tin"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let ready = ceo.ok("GET", &format!("{base}/einvoicing/readiness"), None).await;
    let gap = ready["customers"].as_array().unwrap().iter().find(|c| c["name"] == "No TIN Trading").unwrap();
    assert!(gap["missing"].as_array().unwrap().contains(&json!("tin")), "{gap}");
    // Once e-invoicing started for the company, the same invoice is refused.
    let live = json!({ "voluntary_from": "2027-01-01" });
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(live)).await;
    let later = draft(&mut ceo, &base, invoice(&no_tin, "2027-01-22", "00000000", work("100"))).await;
    assert_eq!(refused(&mut ceo, &base, &later).await["customer.tin"], "required");
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({}))).await;

    // Customer records: a participant id of the EAS list with its check digits; a known status.
    for (field, value) in
        [("peppol_endpoint", "0088:5790000435952"), ("peppol_endpoint", "0999:1"), ("einvoicing_status", "soon")]
    {
        let mut body = contact("Bad", None);
        body[field] = json!(value);
        let (status, err) = ceo.call("POST", &format!("{base}/customers"), Some(body)).await;
        assert_eq!(
            (status, err["fields"][field].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
            "{value}"
        );
    }

    // A German buyer with its own Peppol participant (VAT scheme 9930), in a sale that is not an export: there,
    // with its company number and no UAE type (§18.2.1).
    let german = json!({ "kind": "business", "name": "Berlin Optik", "legal_name": "Berlin Optik GmbH",
        "peppol_endpoint": "9930:DE123456789", "legal_id": "HRB 12345", "address": serde_json::from_str::<Value>(BERLIN).unwrap() });
    let berlin = add_contact(&mut ceo, &base, german.clone()).await;
    let sale = draft(&mut ceo, &base, invoice(&berlin, "2027-01-22", "00000000", work("500"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &sale).await;
    assert!(xml.contains("<cbc:EndpointID schemeID=\"9930\">DE123456789</cbc:EndpointID>"), "{xml}");
    assert!(xml.contains(
        "<cbc:RegistrationName>Berlin Optik GmbH</cbc:RegistrationName><cbc:CompanyID>HRB 12345</cbc:CompanyID>"
    ));
    // Without one: 9900000098, identified by its VAT number abroad (§18.2.2); without that, refused (ibr-135-ae).
    let mut german = german;
    (german["peppol_endpoint"], german["foreign_tax_id"]) = (Value::Null, json!("DE 123 456 789"));
    ceo.ok("PUT", &format!("{base}/customers/{berlin}"), Some(german.clone())).await;
    let sale = draft(&mut ceo, &base, invoice(&berlin, "2027-01-22", "00000000", work("500"))).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    assert_eq!(issued["customer"]["foreign_tax_id"], "DE123456789");
    let xml = xml_of(&mut ceo, &base, &sale).await;
    assert!(xml.contains(">9900000098</cbc:EndpointID><cac:PartyIdentification><cbc:ID>DE123456789</cbc:ID>"), "{xml}");
    german["foreign_tax_id"] = Value::Null;
    ceo.ok("PUT", &format!("{base}/customers/{berlin}"), Some(german)).await;
    let sale = draft(&mut ceo, &base, invoice(&berlin, "2027-01-22", "00000000", work("500"))).await;
    let live = json!({ "voluntary_from": "2027-01-01" });
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(live)).await;
    assert_eq!(refused(&mut ceo, &base, &sale).await["customer.foreign_tax_id"], "required");
    // An export to it goes to 9900000099, delivered at its address abroad (ibr-152-ae).
    let export = draft(&mut ceo, &base, invoice(&berlin, "2027-01-22", "00000001", goods("900", "Z"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{export}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &export).await;
    assert!(
        xml.contains(">9900000099</cbc:EndpointID>")
            && xml.contains("<cac:Delivery><cac:DeliveryLocation><cac:Address><cbc:StreetName>Unter den Linden 1")
    );
}

#[tokio::test]
async fn deliver_to_and_free_zone_beneficiaries() {
    let Some((_app, mut ceo, base)) = company("deliver").await else { return };
    // Asked for from the company's go-live on.
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
    let oasis = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    // E-commerce (flag 7) needs where the goods go (ibr-142-ae): refused before a number is taken.
    let shop = draft(&mut ceo, &base, invoice(&oasis, "2027-01-20", "00000010", goods("100", "S"))).await;
    assert_eq!(refused(&mut ceo, &base, &shop).await["delivery.address.street"], "required");
    let mut d = ceo.ok("GET", &format!("{base}/invoices/{shop}"), None).await;
    d["delivery"] = json!({ "party_name": "Oasis Retail, Al Reem branch", "date": "2027-01-19",
        "address": { "street": "Shams Boutik", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    ceo.ok("PUT", &format!("{base}/invoices/{shop}"), Some(d)).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{shop}/issue"), None).await;
    assert_eq!(issued["number"], "INV-00001", "the refusal used no number");
    let xml = xml_of(&mut ceo, &base, &shop).await;
    assert!(xml.contains("<cac:Delivery><cbc:ActualDeliveryDate>2027-01-19</cbc:ActualDeliveryDate><cac:DeliveryLocation><cac:Address><cbc:StreetName>Shams Boutik</cbc:StreetName>"), "{xml}");
    assert!(xml.contains("<cac:DeliveryParty><cac:PartyName><cbc:Name>Oasis Retail, Al Reem branch</cbc:Name>"));
    // Its credit note keeps the flag, so the deliver-to too.
    let cn = ceo.ok("POST", &format!("{base}/invoices/{shop}/credit-note"), None).await;
    assert_eq!(cn["delivery"]["address"]["street"], "Shams Boutik");

    // An export to a buyer with a UAE address: refused without a deliver-to; delivered to Oman it passes (ibr-152-ae).
    let export = draft(&mut ceo, &base, invoice(&oasis, "2027-01-20", "00000001", goods("100", "Z"))).await;
    assert_eq!(refused(&mut ceo, &base, &export).await["delivery.address.street"], "required");
    let mut d = ceo.ok("GET", &format!("{base}/invoices/{export}"), None).await;
    d["delivery"] = json!({ "address": serde_json::from_str::<Value>(MUSCAT).unwrap() });
    ceo.ok("PUT", &format!("{base}/invoices/{export}"), Some(d)).await;
    ceo.ok("POST", &format!("{base}/invoices/{export}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &export).await;
    assert!(xml.contains("<cbc:CountrySubentity>Muscat</cbc:CountrySubentity><cac:Country><cbc:IdentificationCode>OM</cbc:IdentificationCode>"), "{xml}");
    let (status, _) = ceo.call("GET", &format!("{base}/invoices/{export}/pdf"), None).await;
    assert_eq!(status, StatusCode::OK);
    // A deliver-to address is checked like any other.
    let mut bad = invoice(&oasis, "2027-01-20", "00000000", work("1"));
    bad["delivery"] =
        json!({ "party_id": "100222333400003", "address": { "street": "x", "city": "Dubai", "country": "AE" } });
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (err["fields"]["delivery.address.emirate"].as_str(), err["fields"]["delivery.party_name"].as_str()),
        (Some("required"), Some("required")),
        "{err}"
    );

    // Saved delivery addresses on the customer (the editor offers them).
    let mut body = contact("Gulf Build", Some("100222333400003"));
    body["ship_to"] = json!([{ "party_name": "Site 12", "address": { "street": "Industrial Area 12", "city": "Sharjah", "emirate": "SHJ", "country": "AE" } }]);
    let saved = ceo.ok("POST", &format!("{base}/customers"), Some(body.clone())).await;
    assert_eq!(saved["ship_to"][0]["address"]["emirate"], "SHJ");
    body["ship_to"] = json!([{ "party_name": "No address" }]);
    let (status, err) = ceo.call("POST", &format!("{base}/customers"), Some(body)).await;
    assert_eq!(
        (status, err["fields"]["ship_to.0.address.street"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );

    // Free zone (flag 1): a customer without a TRN is the beneficiary by its TIN (BTAE-01) ...
    let mut body = contact("Dune Labs", None);
    body["tin"] = json!("1009998887");
    let dune = add_contact(&mut ceo, &base, body).await;
    let fz = draft(&mut ceo, &base, invoice(&dune, "2027-01-21", "10000000", work("2000"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{fz}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &fz).await;
    assert!(
        xml.contains("<cac:BuyerCustomerParty><cac:Party><cac:PartyIdentification><cbc:ID>1009998887</cbc:ID>"),
        "{xml}"
    );
    // ... or another company is (MoF guidelines §10.4 scenario 1), its identifier required.
    let mut other = invoice(&dune, "2027-01-21", "10000000", work("2000"));
    other["beneficiary"] = json!({ "name": "Tenant Co FZE", "id": "" });
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(other.clone())).await;
    assert_eq!(
        (status, err["fields"]["beneficiary.id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    other["beneficiary"]["id"] = json!("100444555600003");
    let other = draft(&mut ceo, &base, other).await;
    ceo.ok("POST", &format!("{base}/invoices/{other}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &other).await;
    assert!(
        xml.contains("<cac:BuyerCustomerParty><cac:Party><cac:PartyIdentification><cbc:ID>100444555600003</cbc:ID>")
    );
    let (status, _) = ceo.call("GET", &format!("{base}/invoices/{other}/pdf"), None).await;
    assert_eq!(status, StatusCode::OK);
    // Without the flag no beneficiary is kept.
    let mut plain = invoice(&dune, "2027-01-21", "00000000", work("10"));
    plain["beneficiary"] = json!({ "id": "100444555600003" });
    assert_eq!(ceo.ok("POST", &format!("{base}/invoices"), Some(plain)).await["beneficiary"], Value::Null);
}

#[tokio::test]
async fn payment_means_and_code_lists() {
    let Some((_app, mut ceo, base)) = company("codes").await else { return };
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
    let oasis = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    // Only the UAE payment means: payment to bank account and bank card of drafts saved before become a credit
    // transfer and a credit card; codes off the list are refused.
    for (given, kept) in [("42", "30"), ("48", "54"), ("20", "20"), ("68", "68")] {
        let mut body = invoice(&oasis, "2027-01-20", "00000000", work("100"));
        body["payment_means"] = json!(given);
        assert_eq!(ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await["payment_means"], kept, "{given}");
    }
    let mut body = invoice(&oasis, "2027-01-20", "00000000", work("100"));
    body["payment_means"] = json!("97");
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(body.clone())).await;
    assert_eq!((status, err["fields"]["payment_means"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    // A cheque names no account.
    body["payment_means"] = json!("20");
    let cheque = draft(&mut ceo, &base, body).await;
    ceo.ok("POST", &format!("{base}/invoices/{cheque}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &cheque).await;
    assert!(
        xml.contains("<cac:PaymentMeans><cbc:PaymentMeansCode>20</cbc:PaymentMeansCode></cac:PaymentMeans>"),
        "{xml}"
    );

    // Code lists of PINT AE 1.0.5: units (UN/ECE Rec 20/21), currencies (ISO 4217), countries (ISO 3166-1).
    let mut line = work("1");
    line["unit_code"] = json!("XX9");
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices"), Some(invoice(&oasis, "2027-01-20", "00000000", line))).await;
    assert_eq!(
        (status, err["fields"]["lines.0.unit_code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let mut line = work("1");
    line["unit_code"] = json!("xbx");
    assert_eq!(
        ceo.ok("POST", &format!("{base}/invoices"), Some(invoice(&oasis, "2027-01-20", "00000000", line))).await["lines"]
            [0]["unit_code"],
        "XBX"
    );
    let mut body = invoice(&oasis, "2027-01-20", "00000000", work("1"));
    (body["currency"], body["exchange_rate"]) = (json!("ABC"), json!("1.5"));
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(body)).await;
    assert_eq!((status, err["fields"]["currency"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let mut body = contact("Nowhere", None);
    body["address"] = json!({ "street": "x", "city": "y", "region": "z", "country": "ZZ" });
    let (status, err) = ceo.call("POST", &format!("{base}/customers"), Some(body)).await;
    assert_eq!(
        (status, err["fields"]["address.country"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let item = json!({ "name": "Rope", "item_type": "G", "unit_code": "XX9", "price": "5", "currency": "AED", "tax_category": "S" });
    let (status, err) = ceo.call("POST", &format!("{base}/items"), Some(item)).await;
    assert_eq!((status, err["fields"]["unit_code"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    // A summary invoice is a VAT document (ibr-157-ae): refused when every line is exempt, before it is numbered.
    let mut summary = invoice(&oasis, "2027-01-31", "00010000", goods("100", "E"));
    (summary["period_start"], summary["period_end"]) = (json!("2027-01-01"), json!("2027-01-31"));
    summary["supply_date"] = summary["period_end"].clone();
    let summary = draft(&mut ceo, &base, summary).await;
    assert_eq!(refused(&mut ceo, &base, &summary).await["transaction_flags"], "not_for_out_of_scope");
    let next = draft(&mut ceo, &base, invoice(&oasis, "2027-01-31", "00000000", work("1"))).await;
    assert_eq!(ceo.ok("POST", &format!("{base}/invoices/{next}/issue"), None).await["number"], "INV-00002");
}

// ---------------------------------------------------------------------------
// Round 10, e-invoice extras (docs/E-INVOICING.md): discounts and charges on the whole document, advances referenced
// by the final invoice, sales our customers self-bill, the issue date, one credit note for several invoices,
// supporting documents, the paid amount and the self-billing agreement's end and scope.
// ---------------------------------------------------------------------------

/// Today in Gulf Standard Time, and `days` before it.
fn gst_day(days: i64) -> String {
    (time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date() - time::Duration::days(days))
        .to_string()
}

#[tokio::test]
async fn document_discounts_and_charges_reach_the_return_the_books_and_the_audit_file() {
    let Some((_app, mut ceo, base)) = company("adjust").await else { return };
    let buyer = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    let desk = json!({ "description": "Office desk", "item_type": "G", "hs_code": "940330", "quantity": "2",
                       "unit_price": "500", "tax_category": "S" });
    // A 5% discount on the whole of AED 1,000 standard-rated: 950.00 taxed 47.50.
    let mut body = invoice(&buyer, "2027-01-10", "00000000", desk.clone());
    body["adjustments"] = json!([{ "charge": false, "percent": "5", "reason_code": "95", "tax_category": "s" }]);
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(body.clone())).await;
    let t = &d["totals"];
    assert_eq!(
        (num(&t["line_total"]), num(&t["allowance_total"]), num(&t["tax_exclusive"]), num(&t["tax_total"])),
        (dec("1000"), dec("50"), dec("950"), dec("47.50"))
    );
    assert_eq!(d["adjustments"][0]["tax_category"], "S");
    let id = d["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &id).await;
    assert!(xml.contains("<cbc:TaxExclusiveAmount currencyID=\"AED\">950.00</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount currencyID=\"AED\">997.50</cbc:TaxInclusiveAmount><cbc:AllowanceTotalAmount currencyID=\"AED\">50.00</cbc:AllowanceTotalAmount>"), "{xml}");
    let (status, _) = ceo.call("GET", &format!("{base}/invoices/{id}/pdf"), None).await;
    assert_eq!(status, StatusCode::OK);

    // A hotel bill: a 7% municipality fee in the standard rate, and the Tourism Dirham out of scope, collected for
    // the government (not revenue: 2050).
    let room = json!({ "description": "Room, 2 nights", "item_type": "S", "quantity": "2", "unit_price": "450", "tax_category": "S" });
    let mut hotel = invoice(&buyer, "2027-01-12", "00000000", room);
    hotel["adjustments"] = json!([
        { "charge": true, "amount": "63", "reason": "Municipality fee 7%", "tax_category": "S" },
        { "charge": true, "amount": "20", "reason": "Tourism Dirham", "tax_category": "O", "on_behalf": true }]);
    let h = draft(&mut ceo, &base, hotel).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{h}/issue"), None).await;
    assert_eq!(
        (
            num(&issued["totals"]["charge_total"]),
            num(&issued["totals"]["tax_total"]),
            num(&issued["totals"]["tax_inclusive"])
        ),
        (dec("83"), dec("48.15"), dec("1031.15"))
    );

    // VAT 201 box 1 holds the nets after the discount and with the taxable fee; the ledger agrees and balances.
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let b1 = vat_box(&vat, "1b");
    assert_eq!((num(&b1["amount"]), num(&b1["vat"])), (dec("1913"), dec("95.65")), "{vat}");
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!((balance(&tb, "1100"), balance(&tb, "4000")), (dec("2028.65"), dec("-1913")));
    assert_eq!((balance(&tb, "2100"), balance(&tb, "2050")), (dec("-95.65"), dec("-20")));
    assert_eq!(unbalanced(&tb), dec("0"));
    // Paid on the cash basis, the Tourism Dirham still goes to 2050.
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{h}/payments"),
        Some(json!({ "date": "2027-01-15", "amount": "1031.15", "method": "10" })),
    )
    .await;
    let cash = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31&basis=cash"), None).await;
    assert_eq!(
        (balance(&cash, "2050"), balance(&cash, "4000"), balance(&cash, "2100")),
        (dec("-20"), dec("-963"), dec("-48.15"))
    );
    // The FTA Audit File lists each discount and charge as a row and reconciles with the return.
    let check = ceo.ok("GET", &format!("{base}/faf/check?from=2027-01-01&to=2027-03-31"), None).await;
    assert_eq!(check["supplies"]["ok"], true, "{check}");
    assert_eq!(num(&check["supplies"]["reported_vat"]), dec("95.65"));
    let faf = ceo.ok("GET", &format!("{base}/faf?from=2027-01-01&to=2027-03-31"), None).await;
    let content = faf["content"].as_str().unwrap();
    let row = |what: &str| {
        content.lines().find(|l| l.contains(what)).unwrap_or_else(|| panic!("{what}: {content}")).to_string()
    };
    assert!(
        row("Tourism Dirham").ends_with(",3,Tourism Dirham,20.00,0.00,OS,,XXX,0.00,0.00"),
        "{}",
        row("Tourism Dirham")
    );
    assert!(row(",2,Discount,").contains(",2,Discount,-50.00,-2.50,SR,"), "{}", row(",2,Discount,"));
    // Reports that read the documents count the fee collected for others out of revenue (the VAT rows keep it, out
    // of scope).
    let preview = format!("{base}/custom-reports/preview");
    let docs = json!({ "name": "x", "source": "invoices", "columns": ["customer", "net_aed", "vat_aed"] });
    let rows = ceo.ok("POST", &preview, Some(docs)).await["rows"].clone();
    let net: Decimal = rows.as_array().unwrap().iter().map(|r| num(&r[1])).sum();
    let customers = json!({ "name": "x", "source": "customers", "columns": ["customer", "revenue_aed"] });
    let rows = ceo.ok("POST", &preview, Some(customers)).await["rows"].clone();
    let revenue = rows.as_array().unwrap().iter().find(|r| r[0] == "Oasis Retail").map(|r| num(&r[1])).unwrap();
    assert_eq!((net, revenue), (dec("1913"), dec("1913")));

    // A credit note of the discounted invoice takes the discount back too.
    let cn = ceo.ok("POST", &format!("{base}/invoices/{id}/credit-note"), None).await;
    assert_eq!(
        (cn["adjustments"][0]["percent"].as_str(), num(&cn["totals"]["tax_inclusive"])),
        (Some("5"), dec("997.50"))
    );

    // Refused: an exempt one without its exemption code (ibr-168-ae), no reason, a reason code off the list, the
    // margin category (ibr-115-ae), and a discount taking its category below zero (AED 1,000.00 is the most).
    let refuse = async |ceo: &mut Browser, adjustment: Value, field: &str, code: &str| {
        let mut b = body.clone();
        b["adjustments"] = json!([adjustment]);
        let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(b)).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    };
    refuse(
        &mut ceo,
        json!({ "amount": "10", "reason": "Rebate", "tax_category": "E" }),
        "adjustments.0.exemption_code",
        "required",
    )
    .await;
    refuse(&mut ceo, json!({ "amount": "10", "tax_category": "S" }), "adjustments.0.reason", "required").await;
    refuse(
        &mut ceo,
        json!({ "amount": "10", "reason_code": "XX", "tax_category": "S" }),
        "adjustments.0.reason_code",
        "invalid",
    )
    .await;
    refuse(
        &mut ceo,
        json!({ "amount": "10", "reason": "x", "tax_category": "N" }),
        "adjustments.0.tax_category",
        "invalid",
    )
    .await;
    refuse(
        &mut ceo,
        json!({ "amount": "1000.01", "reason": "x", "tax_category": "S" }),
        "adjustments.0.amount",
        "out_of_range",
    )
    .await;
    refuse(&mut ceo, json!({ "reason": "x", "tax_category": "S" }), "adjustments.0.amount", "required").await;
    let mut whole = body.clone();
    whole["adjustments"] = json!([{ "amount": "1000", "reason": "Free of charge", "tax_category": "S" }]);
    assert_eq!(
        num(&ceo.ok("POST", &format!("{base}/invoices"), Some(whole)).await["totals"]["tax_inclusive"]),
        dec("0")
    );
}

#[tokio::test]
async fn a_final_invoice_references_the_advance_invoices() {
    let Some((_app, mut ceo, base)) = company("advance").await else { return };
    let buyer = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    let today = gst_day(0);
    let order = json!({ "customer_id": buyer, "issue_date": today, "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "lines": [{ "description": "Fit-out works", "item_type": "S", "quantity": "1",
        "unit_code": "C62", "unit_price": "10000", "tax_category": "S" }] });
    let so = ceo.ok("POST", &format!("{base}/sales-orders"), Some(order)).await["id"].as_str().unwrap().to_string();
    let o = format!("{base}/sales-orders/{so}");
    ceo.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    let dep = ceo.ok("POST", &format!("{o}/deposit"), Some(json!({ "percent": "10" }))).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let advance = ceo.ok("POST", &format!("{base}/invoices/{dep}/issue"), None).await;
    let made = ceo.ok("POST", &format!("{o}/invoice"), None).await;
    let fin = made["id"].as_str().or(made["invoice_id"].as_str()).unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{fin}/issue"), None).await;
    let number = advance["number"].as_str().unwrap();
    assert_eq!(
        (issued["advances"][0]["number"].as_str(), issued["advances"][0]["issue_date"].as_str()),
        (Some(number), Some(today.as_str()))
    );
    // IBG-03 names the advance's tax invoice, the note says what was deducted (MoF guidelines App. 5 §17.1).
    let xml = xml_of(&mut ceo, &base, &fin).await;
    assert!(xml.contains(&format!("<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>{number}</cbc:ID><cbc:IssueDate>{today}</cbc:IssueDate>")), "{xml}");
    assert!(xml.contains(&format!("advance payments invoiced on {number} of {today}</cbc:Note>")), "{xml}");
    // The advance invoice itself names none.
    assert!(!xml_of(&mut ceo, &base, &dep).await.contains("<cac:BillingReference>"));
}

#[tokio::test]
async fn an_e_invoice_is_dated_the_day_it_is_issued() {
    let Some((_app, mut ceo, base)) = company("issuedate").await else { return };
    let buyer = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    // From the company's mandatory go-live (1 July 2027 for this one), an e-invoice is dated the day it is issued
    // (IBT-002): a draft dated another day is refused (after the go-live and never today).
    let later = (fiscenvo::invoices::today() + time::Duration::days(1)).max(time::macros::date!(2027 - 07 - 12));
    let id = draft(&mut ceo, &base, invoice(&buyer, &later.to_string(), "00000000", work("100"))).await;
    assert_eq!(refused(&mut ceo, &base, &id).await["issue_date"], "must_be_today");
    // With its reason (issued on paper while the system was down) it keeps its date, without an issue time of that day.
    let mut d = ceo.ok("GET", &format!("{base}/invoices/{id}"), None).await;
    d["issue_date_reason"] = json!("Issued on paper during the e-invoicing outage of 12 July");
    ceo.ok("PUT", &format!("{base}/invoices/{id}"), Some(d)).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert!(issued["einvoice_due"].is_string(), "an e-invoice: {issued}");
    let xml = xml_of(&mut ceo, &base, &id).await;
    assert!(xml.contains(&format!("<cbc:IssueDate>{later}</cbc:IssueDate>")) && !xml.contains("IssueTime"), "{xml}");
    // Before the go-live (and for a voluntary adopter until then) the date is as given; a consumer's simplified tax
    // invoice is no e-invoice at all.
    let early = draft(&mut ceo, &base, invoice(&buyer, "2027-06-30", "00000000", work("100"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{early}/issue"), None).await;
    let mut person = contact("Omar Haddad", None);
    (person["kind"], person["legal_name"], person["legal_id_type"], person["legal_id"]) =
        (json!("individual"), Value::Null, Value::Null, Value::Null);
    let person = add_contact(&mut ceo, &base, person).await;
    let b2c = draft(&mut ceo, &base, invoice(&person, "2027-07-12", "00000000", work("100"))).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{b2c}/issue"), None).await;
    assert_eq!((issued["b2c"].as_bool(), issued["issue_date"].as_str()), (Some(true), Some("2027-07-12")));
    // Issued today, the e-invoice states today and the moment it was issued; an earlier date of supply its own field.
    let (today, yesterday) = (gst_day(0), gst_day(1));
    let mut body = invoice(&buyer, &today, "00000000", work("100"));
    body["supply_date"] = json!(yesterday);
    let now = draft(&mut ceo, &base, body).await;
    ceo.ok("POST", &format!("{base}/invoices/{now}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &now).await;
    assert!(xml.contains(&format!("<cbc:IssueDate>{today}</cbc:IssueDate><cbc:IssueTime>")), "{xml}");
    assert!(xml.contains(&format!("<cbc:TaxPointDate>{yesterday}</cbc:TaxPointDate>")), "{xml}");
}

#[tokio::test]
async fn one_credit_note_for_several_invoices() {
    let Some((_app, mut ceo, base)) = company("multicredit").await else { return };
    let buyer = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    let other = add_contact(&mut ceo, &base, contact("Gulf Build", Some("100222333400003"))).await;
    let mut ids = Vec::new();
    for (who, day) in [(&buyer, "2027-01-10"), (&buyer, "2027-01-12"), (&other, "2027-01-12")] {
        let id = draft(&mut ceo, &base, invoice(who, day, "00000000", work("1000"))).await;
        let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        ids.push((id, issued["number"].as_str().unwrap().to_string()));
    }
    // A rebate on both invoices of January: one credit note naming both.
    let mut cn = ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", ids[0].0), None).await;
    let cid = cn["id"].as_str().unwrap().to_string();
    cn["issue_date"] = json!("2027-01-20");
    cn["lines"] = json!([work("1500")]);
    cn["credit_note"]["references"] = json!([{ "invoice_id": ids[2].0 }]);
    let mut cn = ceo.ok("PUT", &format!("{base}/invoices/{cid}"), Some(cn)).await;
    // Another customer's invoice is refused (the same buyer, currency and rate only).
    assert_eq!(refused(&mut ceo, &base, &cid).await["credit_note.references.0.invoice_id"], "invalid");
    // What a draft is given for them is bounded (the numbers are taken from the invoices on issue).
    cn["credit_note"]["references"] = json!([{ "invoice_id": ids[1].0, "number": "x".repeat(101) }]);
    let (status, err) = ceo.call("PUT", &format!("{base}/invoices/{cid}"), Some(cn.clone())).await;
    assert_eq!(
        (status, err["fields"]["credit_note.references.0.number"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("too_long"))
    );
    cn["credit_note"]["references"] = json!([{ "invoice_id": ids[1].0, "number": "made up" }]);
    let saved = ceo.ok("PUT", &format!("{base}/invoices/{cid}"), Some(cn)).await;
    assert_eq!(saved["credit_note"]["references"].as_array().unwrap().len(), 1);
    let issued = ceo.ok("POST", &format!("{base}/invoices/{cid}/issue"), None).await;
    assert_eq!(
        issued["credit_note"]["references"][0]["number"].as_str(),
        Some(ids[1].1.as_str()),
        "taken from the invoice"
    );
    // Two BillingReferences; the 1,575 credit settles the first invoice (1,050) and 525 of the second.
    let xml = xml_of(&mut ceo, &base, &cid).await;
    assert_eq!(xml.matches("<cac:BillingReference>").count(), 2, "{xml}");
    assert!(xml.contains(&format!("<cbc:ID>{}</cbc:ID><cbc:IssueDate>2027-01-12</cbc:IssueDate>", ids[1].1)));
    let first = ceo.ok("GET", &format!("{base}/invoices/{}", ids[0].0), None).await;
    let second = ceo.ok("GET", &format!("{base}/invoices/{}", ids[1].0), None).await;
    assert_eq!((num(&first["totals"]["due"]), num(&second["totals"]["due"])), (dec("0"), dec("525")));
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!((balance(&tb, "1100"), unbalanced(&tb)), (dec("1575"), dec("0")), "1,050 of Gulf Build and 525 left");
}

#[tokio::test]
async fn supporting_documents_and_the_paid_amount() {
    let Some((_app, mut ceo, base)) = company("attach").await else { return };
    let buyer = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    use base64::Engine as _;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let upload = async |ceo: &mut Browser, name: &str, mime: &str, bytes: &[u8]| -> String {
        let body = json!({ "filename": name, "file": format!("data:{mime};base64,{}", b64(bytes)) });
        ceo.ok("POST", &format!("{base}/files"), Some(body)).await["id"].as_str().unwrap().to_string()
    };
    let pdf = |kb: usize| {
        let mut b = b"%PDF-1.4\n".to_vec();
        b.resize(kb * 1024, b'%');
        b
    };
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=")
        .unwrap();
    let note = upload(&mut ceo, "delivery-note.pdf", "application/pdf", &pdf(50)).await;
    let signed = upload(&mut ceo, "signed.png", "image/png", &png).await;
    let mut body = invoice(&buyer, "2027-01-10", "00000000", work("1000"));
    (body["attachments"], body["embed_pdf"]) = (json!([note, signed]), json!(true));
    let id = draft(&mut ceo, &base, body.clone()).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let embedded = issued["embedded"].as_array().unwrap();
    assert_eq!(
        (embedded.len(), embedded[0]["size"].as_u64(), embedded[1]["mime"].as_str()),
        (2, Some(51_200), Some("image/png"))
    );
    let xml = xml_of(&mut ceo, &base, &id).await;
    assert_eq!(xml.matches("<cbc:EmbeddedDocumentBinaryObject ").count(), 3, "two files and the invoice's own PDF");
    assert!(xml.contains(&format!(
        "mimeCode=\"image/png\" filename=\"signed.png\">{}</cbc:EmbeddedDocumentBinaryObject>",
        b64(&png)
    )));
    assert!(xml.contains("filename=\"INV-00001.pdf\">JVBERi0"), "the invoice's PDF");
    // A 6 MB set is refused, and so is a type PINT AE does not embed (ibr-cl-24).
    let (a, b) = (
        upload(&mut ceo, "a.pdf", "application/pdf", &pdf(3 * 1024)).await,
        upload(&mut ceo, "b.pdf", "application/pdf", &pdf(3 * 1024)).await,
    );
    body["attachments"] = json!([a, b]);
    body["embed_pdf"] = json!(false);
    let big = draft(&mut ceo, &base, body.clone()).await;
    assert_eq!(refused(&mut ceo, &base, &big).await["attachments"], "too_large");
    let text = upload(&mut ceo, "notes.txt", "text/plain", b"hello").await;
    body["attachments"] = json!([text]);
    let txt = draft(&mut ceo, &base, body.clone()).await;
    assert_eq!(refused(&mut ceo, &base, &txt).await["attachments.0"], "file_type");
    body["attachments"] = json!(["00000000-0000-4000-8000-000000000001"]);
    let unknown = draft(&mut ceo, &base, body.clone()).await;
    assert_eq!(refused(&mut ceo, &base, &unknown).await["attachments.0"], "invalid");
    body["attachments"] = json!([note, signed, a, b, text]);
    body["embed_pdf"] = json!(true);
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(body)).await;
    assert_eq!((status, err["fields"]["attachments"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_long")));

    // A business buyer paid in full at the till: the Paid amount (IBT-113) is the total, nothing is due, no due date.
    let item = json!({ "name": "Printer service", "item_type": "S", "unit_code": "C62", "price": "180", "currency": "AED", "tax_category": "S" });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let pos = format!("{base}/pos");
    ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0" }))).await;
    let sale = json!({ "customer_id": buyer, "lines": [{ "item_id": item, "quantity": "2" }],
                       "payments": [{ "method": "card", "amount": "378" }] });
    let r = ceo.ok("POST", &format!("{pos}/sales"), Some(sale)).await;
    let sold = r["document"]["id"].as_str().unwrap();
    assert_eq!((r["document"]["b2c"].as_bool(), r["document"]["prepaid"].as_str()), (Some(false), Some("378.00")));
    let xml = xml_of(&mut ceo, &base, sold).await;
    assert!(xml.contains("<cbc:PrepaidAmount currencyID=\"AED\">378.00</cbc:PrepaidAmount><cbc:PayableAmount currencyID=\"AED\">0.00</cbc:PayableAmount>"), "{xml}");
    assert!(!xml.contains("<cbc:DueDate>"), "{xml}");
    // An invoice paid after it was issued keeps what it said: all of it due.
    let later = draft(&mut ceo, &base, invoice(&buyer, "2027-01-10", "00000000", work("100"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{later}/issue"), None).await;
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{later}/payments"),
        Some(json!({ "date": "2027-01-10", "amount": "105", "method": "10" })),
    )
    .await;
    let xml = xml_of(&mut ceo, &base, &later).await;
    assert!(
        !xml.contains("PrepaidAmount")
            && xml.contains("<cbc:PayableAmount currencyID=\"AED\">105.00</cbc:PayableAmount>")
    );
}

#[tokio::test]
async fn self_billing_agreements_end_and_may_leave_credit_notes_out() {
    let Some((_app, mut ceo, base)) = company("sbterm").await else { return };
    let mut body = contact("Copper Recyclers", Some("100765432100003"));
    (body["self_billing_agreed"], body["self_billing_until"]) = (json!("2027-01-01"), json!("2026-12-31"));
    let (status, err) = ceo.call("POST", &format!("{base}/customers"), Some(body.clone())).await;
    assert_eq!(
        (status, err["fields"]["self_billing_until"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    body["self_billing_until"] = json!("2027-01-31");
    let supplier = add_contact(&mut ceo, &base, body.clone()).await;
    supplier_profile(&mut ceo, &base, "100765432100003").await;
    // After its last day: refused; on its last day: issued.
    let after = json!({ "kind": "self_billed", "customer_id": supplier, "issue_date": "2027-02-01", "payment_means": "30",
        "lines": [{ "description": "Scrap collection", "item_type": "S", "quantity": "1", "unit_price": "1000", "tax_category": "S" }] });
    let late = draft(&mut ceo, &base, after.clone()).await;
    assert_eq!(refused(&mut ceo, &base, &late).await["customer.self_billing_until"], "out_of_range");
    let (sb, _) = self_billed_invoice(&mut ceo, &base, &supplier, "2027-01-31").await;
    // An agreement for invoices only: the supplier issues its own credit notes (Executive Regulation Art. 60(4)).
    body["self_billing_invoices_only"] = json!(true);
    ceo.ok("PUT", &format!("{base}/customers/{supplier}"), Some(body.clone())).await;
    let mut cn = ceo.ok("POST", &format!("{base}/invoices/{sb}/credit-note"), None).await;
    let cid = cn["id"].as_str().unwrap().to_string();
    cn["issue_date"] = json!("2027-01-31");
    ceo.ok("PUT", &format!("{base}/invoices/{cid}"), Some(cn)).await;
    assert_eq!(refused(&mut ceo, &base, &cid).await["customer.self_billing_invoices_only"], "not_covered");
    // Open-ended, it keeps working; ending within 30 days, the overview says so.
    (body["self_billing_until"], body["self_billing_invoices_only"]) = (Value::Null, json!(false));
    ceo.ok("PUT", &format!("{base}/customers/{supplier}"), Some(body.clone())).await;
    ceo.ok("POST", &format!("{base}/invoices/{late}/issue"), None).await;
    let notices = |o: &Value| {
        o["notices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["code"] == "self_billing_ending")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(notices(&ceo.ok("GET", &format!("{base}/filings"), None).await).is_empty());
    let soon = gst_day(-10);
    (body["self_billing_agreed"], body["self_billing_until"]) = (json!("2026-01-01"), json!(soon));
    ceo.ok("PUT", &format!("{base}/customers/{supplier}"), Some(body.clone())).await;
    let mut customer = contact("Falcon Buyers", Some("100555666700003"));
    customer["self_billed_by"] = json!({ "agreed_on": "2026-01-01", "valid_until": gst_day(-40) });
    add_contact(&mut ceo, &base, customer).await;
    let shown = notices(&ceo.ok("GET", &format!("{base}/filings"), None).await);
    assert_eq!(
        (shown.len(), shown[0]["date"].as_str(), shown[0]["n"].as_u64()),
        (1, Some(soon.as_str()), Some(1)),
        "{shown:?}"
    );
}

#[tokio::test]
async fn self_billed_documents_from_customers_are_booked_as_sales() {
    // Falcon (the buyer) raises the tax invoices of Copper Recyclers (its supplier), both on this install.
    let Some((_app, mut ceo, falcon)) = company("sbsales").await else { return };
    let profile = json!({ "legal_name": "Copper Recyclers LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "CN-1",
        "legal_id_authority": "DED", "vat_registered": true, "trn": "100765432100003", "tin": "1007654321",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
        "bank": { "iban": "AE950210000000693123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let copper = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{copper}/tax-settings"), Some(calendar)).await;
    // Copper e-invoices (voluntarily) from July 2026: the sales it issues itself are e-invoices to send.
    ceo.ok("PUT", &format!("{copper}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    let mut supplier = contact("Copper Recyclers", Some("100765432100003"));
    supplier["self_billing_agreed"] = json!("2026-01-01");
    let supplier = add_contact(&mut ceo, &falcon, supplier).await;
    supplier_profile(&mut ceo, &falcon, "100765432100003").await;
    let (sb, bill) = self_billed_invoice(&mut ceo, &falcon, &supplier, "2027-01-15").await;
    let xml = xml_of(&mut ceo, &falcon, &sb).await;

    // Copper receives it: a document its customer raised for it, which needs that customer's agreement.
    let mut buyer = contact("Falcon Trading", Some("100123456700003"));
    let customer = add_contact(&mut ceo, &copper, buyer.clone()).await;
    let got =
        ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": xml, "filename": "SB-00001.xml" }))).await;
    let inbound = got["id"].as_str().unwrap().to_string();
    assert_eq!(got["raised_by_buyer"], true, "{got}");
    assert_eq!(got["blocking"], json!(["self_billing_agreement_missing"]), "{got}");
    assert!(got.get("preview").is_none(), "no purchase to preview");
    let convert = format!("{copper}/inbound/{inbound}/convert");
    let (status, err) = ceo.call("POST", &convert, Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("blocking_checks")), "{err}");
    buyer["self_billed_by"] = json!({ "agreed_on": "2026-01-01" });
    ceo.ok("PUT", &format!("{copper}/customers/{customer}"), Some(buyer.clone())).await;
    assert!(
        ceo.ok("GET", &format!("{copper}/inbound/{inbound}"), None).await["blocking"].as_array().unwrap().is_empty()
    );
    let done = ceo.ok("POST", &convert, Some(json!({}))).await;
    let sale = done["invoice"]["id"].as_str().unwrap().to_string();
    assert_eq!(done["inbound"]["invoice_id"].as_str(), Some(sale.as_str()));
    let s = ceo.ok("GET", &format!("{copper}/invoices/{sale}"), None).await;
    assert_eq!(
        (s["kind"].as_str(), s["number"].as_str(), s["type_code"].as_str(), s["status"].as_str()),
        (Some("invoice"), Some("SB-00001/100123456700003"), Some("389"), Some("issued"))
    );
    assert_eq!(
        (s["raised_by_buyer"]["number"].as_str(), num(&s["totals"]["tax_inclusive"])),
        (Some("SB-00001"), dec("12600"))
    );
    assert_eq!(s["emirate"], "AUH", "the establishment that made the supply, frozen as on issue");
    // Copper's sale: AR, revenue and output VAT in box 1; the buyer transmits it, never Copper; its XML is the buyer's.
    let tb = ceo.ok("GET", &format!("{copper}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!(
        (balance(&tb, "1100"), balance(&tb, "4000"), balance(&tb, "2100")),
        (dec("12600"), dec("-12000"), dec("-600"))
    );
    let vat = ceo.ok("GET", &format!("{copper}/filings/vat/2027-01-01"), None).await;
    let b1 = vat_box(&vat, "1a"); // Abu Dhabi
    assert_eq!((num(&b1["amount"]), num(&b1["vat"])), (dec("12000"), dec("600")), "{vat}");
    // Not an e-invoice of Copper's to send: neither the worklist nor the return's check asks for it.
    let w = ceo.ok("GET", &format!("{copper}/einvoices/worklist"), None).await;
    assert_eq!((w["counts"]["to_send"].as_u64(), w["documents"].as_array().map(Vec::len)), (Some(0), Some(0)), "{w}");
    let not_sent = vat["checks"].as_array().unwrap().iter().find(|c| c["code"] == "einvoice_not_sent");
    assert!(not_sent.is_none_or(|c| !c["refs"].as_array().unwrap().contains(&json!(sale))), "{not_sent:?}");
    let (status, err) = ceo.call("POST", &format!("{copper}/invoices/{sale}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("self_billed_by_buyer")));
    assert_eq!(xml_of(&mut ceo, &copper, &sale).await.trim_end(), xml.trim_end(), "the e-invoice is the one received");
    let (status, _) = ceo.call("GET", &format!("{copper}/invoices/{sale}/pdf"), None).await;
    assert_eq!(status, StatusCode::OK);
    // No duplicates: Copper books no purchase from it, the same document again is refused, Falcon keeps its purchase.
    assert!(ceo.ok("GET", &format!("{copper}/expenses"), None).await.as_array().unwrap().is_empty());
    let again = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": xml }))).await;
    assert_eq!(again["duplicate_of"]["id"].as_str(), Some(inbound.as_str()));
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{copper}/inbound/{}/convert", again["id"].as_str().unwrap()),
            Some(json!({ "allow_duplicate": true })),
        )
        .await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("duplicate")),
        "the number is taken: {err}"
    );
    // Without "allow_duplicate" the copy is refused before anything is booked; the booked one is not booked again.
    let (status, err) =
        ceo.call("POST", &format!("{copper}/inbound/{}/convert", again["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")), "{err}");
    let (status, err) = ceo.call("POST", &convert, Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_ready")), "{err}");
    let tb = ceo.ok("GET", &format!("{falcon}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!(
        (balance(&tb, "7900"), balance(&tb, "1300"), balance(&tb, "4000")),
        (dec("12000"), dec("600"), dec("0"))
    );
    let _ = bill;

    // Falcon credits a quarter; Copper books the credit note and it settles the sale.
    let (cn, _) = self_billed_credit(&mut ceo, &falcon, &sb, "2027-01-20").await;
    let cn_xml = xml_of(&mut ceo, &falcon, cn["id"].as_str().unwrap()).await;
    let got = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": cn_xml }))).await;
    let done =
        ceo.ok("POST", &format!("{copper}/inbound/{}/convert", got["id"].as_str().unwrap()), Some(json!({}))).await;
    let credit = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (credit["kind"].as_str(), credit["type_code"].as_str(), credit["credit_note"]["original_invoice_id"].as_str()),
        (Some("credit_note"), Some("261"), Some(sale.as_str()))
    );
    let s = ceo.ok("GET", &format!("{copper}/invoices/{sale}"), None).await;
    assert_eq!(num(&s["totals"]["due"]), dec("9450"), "12,600 less the 3,150 credit");
    let vat = ceo.ok("GET", &format!("{copper}/filings/vat/2027-01-01"), None).await;
    let b1 = vat_box(&vat, "1a"); // Abu Dhabi
    assert_eq!((num(&b1["amount"]), num(&b1["vat"])), (dec("9000"), dec("450")));
    let tb = ceo.ok("GET", &format!("{copper}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert_eq!((balance(&tb, "1100"), unbalanced(&tb)), (dec("9450"), dec("0")));
    // While the agreement covers credit notes the buyer issues them: one of Copper's own would be no tax credit note
    // (Executive Regulation Art. 60(5)).
    let mut own = ceo.ok("POST", &format!("{copper}/invoices/{sale}/credit-note"), None).await;
    let own_id = own["id"].as_str().unwrap().to_string();
    own["issue_date"] = json!("2027-01-25");
    ceo.ok("PUT", &format!("{copper}/invoices/{own_id}"), Some(own)).await;
    let (status, err) = ceo.call("POST", &format!("{copper}/invoices/{own_id}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("self_billed_by_buyer")), "{err}");
    // An agreement for invoices only does not cover the buyer's credit notes: Copper issues its own, naming the buyer's
    // number.
    buyer["self_billed_by"] = json!({ "agreed_on": "2026-01-01", "invoices_only": true });
    ceo.ok("PUT", &format!("{copper}/customers/{customer}"), Some(buyer)).await;
    let again = ceo
        .ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": cn_xml.replace("SBCN-00001", "SBCN-00009") })))
        .await;
    assert_eq!(again["blocking"], json!(["self_billing_agreement_missing"]), "{again}");
    // The buyer already credited one quarter. Refuse a full second credit, then credit half.
    let (status, err) = ceo.call("POST", &format!("{copper}/invoices/{own_id}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_exceeds_original")));
    let mut own = ceo.ok("GET", &format!("{copper}/invoices/{own_id}"), None).await;
    own["lines"][0]["quantity"] = json!("0.50");
    ceo.ok("PUT", &format!("{copper}/invoices/{own_id}"), Some(own)).await;
    let issued = ceo.ok("POST", &format!("{copper}/invoices/{own_id}/issue"), None).await;
    assert_eq!(issued["credit_note"]["original_number"], "SB-00001", "{issued}");
    // A buyer's credit note naming the sale without its date (optional in IBG-03), booked with a reason: the sale's date.
    let undated = cn_xml.replace("SBCN-00001", "SBCN-00010").replace(
        "<cbc:IssueDate>2027-01-15</cbc:IssueDate></cac:InvoiceDocumentReference>",
        "</cac:InvoiceDocumentReference>",
    );
    assert!(!undated.contains("2027-01-15"), "{undated}");
    let got = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": undated }))).await;
    let convert = format!("{copper}/inbound/{}/convert", got["id"].as_str().unwrap());
    // (It looks like the copy uploaded above: booked all the same.)
    let body = json!({ "confirm": "Agreed with the buyer by email", "allow_duplicate": true });
    let done = ceo.ok("POST", &convert, Some(body)).await;
    assert_eq!(done["inbound"]["confirmed"], "Agreed with the buyer by email", "the person's reason is kept");
    let credit = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (credit["credit_note"]["original_invoice_id"].as_str(), credit["credit_note"]["original_issue_date"].as_str()),
        (Some(sale.as_str()), Some("2027-01-15"))
    );
    // One in another currency stating no rate (no calculation rate, no VAT in AED) is booked at the rate given.
    let long_number = format!("SB-{}2", "0".repeat(100));
    let usd = xml
        .replace("SB-00001", &long_number)
        .replace("currencyID=\"AED\"", "currencyID=\"USD\"")
        .replace(">AED</cbc:DocumentCurrencyCode>", ">USD</cbc:DocumentCurrencyCode>");
    let got = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": usd }))).await;
    assert!(got["checks"].as_array().unwrap().contains(&json!("exchange_rate_missing")), "{got}");
    let convert = format!("{copper}/inbound/{}/convert", got["id"].as_str().unwrap());
    let (status, err) = ceo.call("POST", &convert, Some(json!({ "allow_duplicate": true }))).await;
    assert_eq!(
        (status, err["fields"]["exchange_rate"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );
    let done = ceo.ok("POST", &convert, Some(json!({ "allow_duplicate": true, "exchange_rate": "3.6725" }))).await;
    let s = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(s["exchange_rate"], "3.6725", "{s}");
    let usd_credit = cn_xml
        .replace("SBCN-00001", "SBCN-00002")
        .replace("SB-00001", &long_number)
        .replace("currencyID=\"AED\"", "currencyID=\"USD\"")
        .replace(">AED</cbc:DocumentCurrencyCode>", ">USD</cbc:DocumentCurrencyCode>");
    let got = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": usd_credit }))).await;
    let convert = format!("{copper}/inbound/{}/convert", got["id"].as_str().unwrap());
    let mut body =
        json!({ "confirm": "Agreed with the buyer by email", "allow_duplicate": true, "exchange_rate": "3.7" });
    let (status, err) = ceo.call("POST", &convert, Some(body.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("exchange_rate_mismatch")));
    body["exchange_rate"] = json!("3.6725");
    let corrected = ceo.ok("POST", &convert, Some(body)).await;
    let credit =
        ceo.ok("GET", &format!("{copper}/invoices/{}", corrected["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(credit["credit_note"]["original_invoice_id"], s["id"]);
    assert_eq!(credit["credit_note"]["original_number"], long_number);

    let stated = usd.replace(&long_number, "SB-USD").replace(
        "</Invoice>",
        r#"
        <cac:TaxExchangeRate><cbc:CalculationRate>3.6725</cbc:CalculationRate></cac:TaxExchangeRate>
        <cac:TaxTotal><cbc:TaxAmount currencyID="AED">2160</cbc:TaxAmount></cac:TaxTotal>
        <cac:AdditionalDocumentReference><cbc:DocumentTypeCode>aedtotal-incl-vat</cbc:DocumentTypeCode>
        <cbc:DocumentDescription>45360</cbc:DocumentDescription></cac:AdditionalDocumentReference></Invoice>"#,
    );
    let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":stated}))).await;
    let url = format!("{copper}/inbound/{}", up["id"].as_str().unwrap());
    let (status, err) = ceo.call("POST", &format!("{url}/convert"), Some(json!({"allow_duplicate":true}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("totals_differ")));
    assert_eq!(ceo.ok("GET", &url, None).await["status"], "ready");

    // 10.03 × 3.6725 = 36.835175, 0.50 × 3.6725 = 1.83625.
    // 36.84 + 1.84 = 38.68, though 10.53 × 3.6725 rounds to 38.67.
    let split = stated
        .replace("SB-USD", "SB-SPLIT")
        .replace(">12000.00<", ">10.03<")
        .replace(">12000<", ">10.03<")
        .replace(">12600.00<", ">10.53<")
        .replace(">600.00<", ">0.50<")
        .replace(">2160<", ">1.84<")
        .replace(">45360<", ">38.68<");
    let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":split}))).await;
    let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
    let done = ceo.ok("POST", &url, Some(json!({"allow_duplicate":true}))).await;
    let sale = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(num(&sale["totals"]["tax_inclusive"]), dec("10.53"));
    assert_eq!(num(&sale["totals"]["tax_total_aed"]), dec("1.84"));

    // One 3,150 credit clears the first 2,100 and half the second.
    let mut booked = Vec::new();
    for number in ["SB-A", "SB-B"] {
        let small = xml
            .replace("SB-00001", number)
            .replace(">12000", ">2000")
            .replace(">12600", ">2100")
            .replace(">600", ">100");
        let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":small}))).await;
        let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
        let done = ceo.ok("POST", &url, Some(json!({"allow_duplicate":true}))).await;
        booked.push(done["invoice"]["id"].as_str().unwrap().to_string());
    }
    let multi = cn_xml.replace("SBCN-00001","SBCN-00011").replace("SB-00001","SB-A")
        .replace("</cac:BillingReference>", "</cac:BillingReference><cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>SB-B</cbc:ID></cac:InvoiceDocumentReference></cac:BillingReference>");
    // The first invoice with another date than the one booked is not that invoice: nothing is settled.
    let dated = "<cbc:ID>SB-A</cbc:ID><cbc:IssueDate>";
    let (before, after) = multi.split_once(dated).expect("the credit note dates its invoice");
    let odd = format!("{before}{dated}2020-01-01{}", &after[10..]).replace("SBCN-00011", "SBCN-00012");
    let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":odd}))).await;
    let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
    let body = json!({"confirm":"Agreement extended","allow_duplicate":true});
    let (status, err) = ceo.call("POST", &url, Some(body)).await;
    assert_eq!(
        (status, err["fields"]["credit_note.original_issue_date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "{err}"
    );
    for id in &booked {
        let sale = ceo.ok("GET", &format!("{copper}/invoices/{id}"), None).await;
        assert_eq!(num(&sale["totals"]["due"]), dec("2100"));
    }
    let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":multi}))).await;
    let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
    let done = ceo.ok("POST", &url, Some(json!({"confirm":"Agreement extended","allow_duplicate":true}))).await;
    let credit = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(credit["credit_note"]["references"][0]["invoice_id"], booked[1]);
    for (id, due) in booked.iter().zip(["0", "1050"]) {
        let original = ceo.ok("GET", &format!("{copper}/invoices/{id}"), None).await;
        assert_eq!(num(&original["totals"]["due"]), dec(due));
    }

    // Two units at 10.50 with VAT 1.05, credited one by one: the buyer states VAT 0.53, then the 0.52 left. Nothing stays
    // open. A VAT three fils off 5%, or a total that is not the net and the VAT, is no rounding.
    let put = |xml: &str, pairs: &[(&str, &str)]| {
        pairs.iter().fold(xml.to_string(), |x, (a, b)| x.replace(&format!(">{a}<"), &format!(">{b}<")))
    };
    let small = xml.replace("SB-00001", "SB-L");
    let small = put(&small, &[("12000.00", "21.00"), ("12000", "21"), ("12600.00", "22.05"), ("600.00", "1.05")]);
    let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":small}))).await;
    let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
    let sale = ceo.ok("POST", &url, Some(json!({"allow_duplicate":true}))).await["invoice"]["id"].clone();
    let sale = format!("{copper}/invoices/{}", sale.as_str().unwrap());
    assert_eq!(num(&ceo.ok("GET", &sale, None).await["totals"]["due"]), dec("22.05"));
    for (n, (vat, total, booked)) in
        [("0.53", "11.03", true), ("0.56", "11.06", false), ("0.52", "11.03", false), ("0.52", "11.02", true)]
            .into_iter()
            .enumerate()
    {
        let unit = cn_xml.replace("SBCN-00001", &format!("SBCN-L{n}")).replace("SB-00001", "SB-L");
        let unit = put(&unit, &[("3000.00", "10.50"), ("3150.00", total), ("150.00", vat)]);
        let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":unit}))).await;
        let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
        let body = json!({"confirm":"Agreement extended","allow_duplicate":true});
        let (status, out) = ceo.call("POST", &url, Some(body)).await;
        if booked {
            assert!(status.is_success(), "{status}: {out}");
            let credit =
                ceo.ok("GET", &format!("{copper}/invoices/{}", out["invoice"]["id"].as_str().unwrap()), None).await;
            assert_eq!(num(&credit["totals"]["tax_total"]), dec(vat));
            assert_eq!(num(&credit["credit_note"]["values"][0]["vat_aed"]), dec(vat));
        } else {
            assert_eq!((status, out["error"].as_str()), (StatusCode::CONFLICT, Some("totals_differ")), "{vat} {total}");
        }
    }
    assert_eq!(num(&ceo.ok("GET", &sale, None).await["totals"]["due"]), dec("0"));

    // The same sale credited by two notes of 0.53, 1.06 in all: both are booked as stated, and the fils stays a credit.
    let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":small.replace("SB-L", "SB-M")}))).await;
    let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
    let sale = ceo.ok("POST", &url, Some(json!({"allow_duplicate":true}))).await["invoice"]["id"].clone();
    let sale = format!("{copper}/invoices/{}", sale.as_str().unwrap());
    for (n, left) in [(0, "0"), (1, "0.01")] {
        let unit = cn_xml.replace("SBCN-00001", &format!("SBCN-M{n}")).replace("SB-00001", "SB-M");
        let unit = put(&unit, &[("3000.00", "10.50"), ("3150.00", "11.03"), ("150.00", "0.53")]);
        let up = ceo.ok("POST", &format!("{copper}/inbound"), Some(json!({"xml":unit}))).await;
        let url = format!("{copper}/inbound/{}/convert", up["id"].as_str().unwrap());
        let body = json!({"confirm":"Agreement extended","allow_duplicate":true});
        let out = ceo.ok("POST", &url, Some(body)).await;
        let note = format!("{copper}/invoices/{}", out["invoice"]["id"].as_str().unwrap());
        let note = ceo.ok("GET", &note, None).await;
        assert_eq!((num(&note["totals"]["tax_total"]), num(&note["totals"]["due"])), (dec("0.53"), dec(left)), "{n}");
        assert_eq!(num(&note["credit_note"]["values"][0]["vat_aed"]), dec("0.53"));
    }
    assert_eq!(num(&ceo.ok("GET", &sale, None).await["totals"]["due"]), dec("0"));
}

/// A VAT group member books the sales its customer raised for it under the group's TRN (Decree-Law Art. 14), and a
/// self-billed domestic reverse charge (Art. 48) with its goods type and GTIN (ibr-166/174-ae); without the buyer's
/// declarations and a verified registration it is refused, as issuing one is (Cabinet Decision 127/2024).
#[tokio::test]
async fn customers_self_billed_reverse_charge_and_group_sales() {
    let Some((app, mut ceo, _falcon)) = company("sbgroup").await else { return };
    let new_company = async |b: &mut Browser, name: &str, trn: &str, tin: &str| {
        let profile = json!({ "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "CN-1",
            "legal_id_authority": "DED", "vat_registered": true, "trn": trn, "tin": tin,
            "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
            "bank": { "iban": "AE950210000000693123456" } });
        let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
        b.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(calendar)).await;
        cid
    };
    let copper_id = new_company(&mut ceo, "Copper Recyclers LLC", "100765432100003", "1007654321").await;
    let east = new_company(&mut ceo, "Copper East LLC", "100765432200003", "1007654322").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Copper", "companies": [copper_id, east] }))).await;
    let group_trn = "100444444400003";
    let registration = json!({ "trn": group_trn, "representative": copper_id, "members": [
        { "company": copper_id, "joined": "2026-04-01" }, { "company": east, "joined": "2026-04-01" }] });
    ceo.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(registration)).await;
    let copper = format!("/api/companies/{copper_id}");
    let mut falcon = contact("Falcon Trading", Some("100123456700003"));
    let customer = add_contact(&mut ceo, &copper, falcon.clone()).await;
    // The buyer's documents, as Copper's own sales to it would read (issued here only to have their XML), raised
    // by the buyer instead (389) under its own number.
    let rc = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
        "rc_declarations": "warn" });
    ceo.ok("PUT", &format!("{copper}/tax-settings"), Some(rc.clone())).await;
    let raised = async |b: &mut Browser, number: &str, line: Value| {
        let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-15", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
        let id = b.ok("POST", &format!("{copper}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
        let issued = b.ok("POST", &format!("{copper}/invoices/{id}/issue"), None).await;
        let xml = xml_of(b, &copper, &id).await;
        assert!(xml.contains(&format!(">{group_trn}<")), "the group's TRN: {xml}");
        xml.replace(issued["number"].as_str().unwrap(), number)
            .replace(">380</cbc:InvoiceTypeCode>", ">389</cbc:InvoiceTypeCode>")
    };
    let standard = raised(&mut ceo, "SB-STD-1", work("1000")).await;
    let phones = json!({ "description": "Smartphones", "item_type": "G", "hs_code": "851713", "quantity": "1",
        "unit_code": "H87", "unit_price": "20000", "tax_category": "AE", "rc_goods_type": "DL8.48.8.2",
        "gtin": "12345678" });
    let reverse = raised(&mut ceo, "SB-RC-1", phones).await;
    // A commercial invoice (480) the buyer issued on Copper's behalf under the self-billing specification.
    let commercial = raised(&mut ceo, "SB-EX-1", goods("500", "E"))
        .await
        .replace("urn:peppol:pint:billing-1@ae-1", "urn:peppol:pint:selfbilling-1@ae-1");
    assert!(commercial.contains(">480</cbc:InvoiceTypeCode>"), "{commercial}");
    // A sister member raising Copper's sale: taxed as the buyer wrote it, and out of scope (O) as issuing writes it.
    let mut east_customer = contact("Copper East", Some(group_trn));
    east_customer["tin"] = json!("1007654322");
    let east_id = add_contact(&mut ceo, &copper, east_customer.clone()).await;
    let taxed = raised(&mut ceo, "SB-GRP-1", work("2000"))
        .await
        .replace("100123456700003", group_trn)
        .replace(">1001234567<", ">1007654322<");
    let draft = json!({ "kind": "invoice", "customer_id": east_id, "issue_date": "2027-01-15", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [work("3000")] });
    let id = ceo.ok("POST", &format!("{copper}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{copper}/invoices/{id}/issue"), None).await;
    assert_eq!(issued["intra_group"], true, "{issued}");
    let internal = xml_of(&mut ceo, &copper, &id)
        .await
        .replace(issued["number"].as_str().unwrap(), "SB-GRP-2")
        .replace(">480</cbc:InvoiceTypeCode>", ">389</cbc:InvoiceTypeCode>");
    let mut refuse = rc;
    refuse["rc_declarations"] = json!("refuse");
    ceo.ok("PUT", &format!("{copper}/tax-settings"), Some(refuse)).await;
    falcon["self_billed_by"] = json!({ "agreed_on": "2026-01-01" });
    ceo.ok("PUT", &format!("{copper}/customers/{customer}"), Some(falcon.clone())).await;
    let upload = async |b: &mut Browser, xml: &str| {
        let got = b.ok("POST", &format!("{copper}/inbound"), Some(json!({ "xml": xml }))).await;
        assert_eq!((got["raised_by_buyer"].as_bool(), &got["blocking"]), (Some(true), &json!([])), "{got}");
        format!("{copper}/inbound/{}/convert", got["id"].as_str().unwrap())
    };

    // A sale under the group's TRN: the TRN it keeps is the group's, not Copper's own.
    let convert = upload(&mut ceo, &standard).await;
    let done = ceo.ok("POST", &convert, Some(json!({}))).await;
    let sale = done["invoice"]["id"].as_str().unwrap().to_string();
    let link = ceo.ok("POST", &format!("{copper}/invoices/{sale}/share"), None).await;
    let snap = open_share(&app, link["url"].as_str().unwrap()).await;
    assert_eq!(snap["seller"]["trn"], group_trn, "{}", snap["seller"]);

    // Reverse charge: refused while the buyer's declarations and verified registration are missing, then booked.
    let convert = upload(&mut ceo, &reverse).await;
    let (status, err) = ceo.call("POST", &convert, Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        (err["fields"]["lines.0.tax_category"].as_str(), err["fields"]["customer.trn_verified_on"].as_str()),
        (Some("rc_conditions_unmet"), Some("required")),
        "{err}"
    );
    falcon["rc_declarations"] = json!([{ "goods_types": ["DL8.48.8.2"], "received_on": "2026-01-02" }]);
    falcon["trn_verified_on"] = json!("2026-01-02");
    ceo.ok("PUT", &format!("{copper}/customers/{customer}"), Some(falcon)).await;
    let done = ceo.ok("POST", &convert, Some(json!({}))).await;
    let s = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    let l = &s["lines"][0];
    assert_eq!(
        (l["tax_category"].as_str(), l["rc_goods_type"].as_str(), l["gtin"].as_str(), s["type_code"].as_str()),
        (Some("AE"), Some("DL8.48.8.2"), Some("12345678"), Some("389")),
        "{s}"
    );
    assert_eq!((num(&s["totals"]["tax_total"]), num(&s["totals"]["tax_inclusive"])), (dec("0"), dec("20000")));
    // The commercial invoice: Copper's untaxed sale to the buyer, under the agreement, as the buyer wrote it.
    let convert = upload(&mut ceo, &commercial).await;
    let done = ceo.ok("POST", &convert, Some(json!({}))).await;
    let s = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (
            s["type_code"].as_str(),
            s["customer_id"].as_str(),
            num(&s["totals"]["tax_total"]),
            num(&s["totals"]["tax_inclusive"])
        ),
        (Some("480"), Some(customer.as_str()), dec("0"), dec("500")),
        "{s}"
    );

    // Between members the supply is disregarded (Decree-Law Art. 14(4)): VAT the buyer charged on it is refused, one
    // out of scope is booked as issuing books it, outside the VAT return.
    east_customer["self_billed_by"] = json!({ "agreed_on": "2026-01-01" });
    ceo.ok("PUT", &format!("{copper}/customers/{east_id}"), Some(east_customer)).await;
    let convert = upload(&mut ceo, &taxed).await;
    let (status, err) = ceo.call("POST", &convert, Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_internal")), "{err}");
    let convert = upload(&mut ceo, &internal).await;
    let done = ceo.ok("POST", &convert, Some(json!({}))).await;
    let s = ceo.ok("GET", &format!("{copper}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (s["intra_group"].as_bool(), s["customer_id"].as_str(), num(&s["totals"]["tax_total"])),
        (Some(true), Some(east_id.as_str()), dec("0")),
        "{s}"
    );
}

fn abu_dhabi_profile(name: &str, trn: &str, tin: &str, vat_group: bool) -> Value {
    json!({ "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "CN-1",
        "legal_id_authority": "DED", "vat_registered": true, "trn": trn, "tin": tin, "vat_group": vat_group,
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
        "bank": { "iban": "AE950210000000693123456" } })
}

/// A VAT-registered Abu Dhabi company with a quarterly calendar: its base path.
async fn abu_dhabi(b: &mut Browser, name: &str, trn: &str, tin: &str, vat_group: bool) -> String {
    let profile = abu_dhabi_profile(name, trn, tin, vat_group);
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(calendar)).await;
    format!("/api/companies/{cid}")
}

/// One rule finds a sale between VAT group members, whichever way it reaches the books (`vat_group::internal_new`):
/// booked from a sister's self-billed document or issued, the buyer known by the group's TRN, a member's own or a
/// profile holding the group's TRN, its customer card with or without one, an invoice or a note of an invoice booked
/// before the registration was recorded. One taxed is refused (or issued out of scope); none reaches box 1 (Decree-Law
/// Art. 14(4)).
#[tokio::test]
async fn sales_between_members_follow_one_rule() {
    let Some((_app, mut ceo, _falcon)) = company("sbrule").await else { return };
    let (group, copper_trn, copper_tin) = ("100444444400003", "100765432100003", "1007654321");
    // The sister's own TRN is not where its TIN comes from: its cards are told apart.
    let (east_trn, east_tin, solo_tin) = ("100765432900003", "1007654322", "1007654323");
    let copper = abu_dhabi(&mut ceo, "Copper Recyclers LLC", copper_trn, copper_tin, false).await;
    let east = abu_dhabi(&mut ceo, "Copper East LLC", east_trn, east_tin, false).await;
    // A member whose fellow members are kept elsewhere: its profile holds the group's TRN, no registration here.
    let solo = abu_dhabi(&mut ceo, "Copper Solo LLC", group, solo_tin, true).await;
    // The sister's documents naming a member as their seller (its TIN, the group's TRN), written by a stand-in.
    let tpl = abu_dhabi(&mut ceo, "Copper Recyclers LLC", group, copper_tin, false).await;
    // Its self-billing agreement needs its TRN (a card without one books the buyer's documents with a reason).
    let card = |name: &str, trn: Option<&str>, tin: Option<&str>| {
        let mut c = contact(name, trn);
        c["tin"] = json!(tin);
        if trn.is_some() {
            c["self_billed_by"] = json!({ "agreed_on": "2026-01-01" });
        }
        c
    };
    let to_group = add_contact(&mut ceo, &tpl, card("Copper East", Some(group), Some(east_tin))).await;
    let to_own = add_contact(&mut ceo, &tpl, card("Copper East", Some(east_trn), None)).await;
    let seller_tin = async |b: &mut Browser, tin: &str| {
        let profile = abu_dhabi_profile("Copper Recyclers LLC", group, tin, false);
        b.ok("PUT", &tpl, Some(json!({ "profile": profile }))).await;
    };
    // A 389 of AED 2,000 in `category`, dated 15 January 2027: the stand-in's id and number, and the XML as `number`.
    let raise = async |b: &mut Browser, number: &str, buyer: &str, category: &str| {
        let line = json!({ "description": "Scrap", "item_type": "S", "quantity": "1", "unit_price": "2000",
            "tax_category": category });
        let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2027-01-15", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
        let id = b.ok("POST", &format!("{tpl}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
        let issued = b.ok("POST", &format!("{tpl}/invoices/{id}/issue"), None).await;
        let own = issued["number"].as_str().unwrap().to_string();
        let xml = xml_of(b, &tpl, &id).await.replace(&own, number).replace(">380<", ">389<").replace(">480<", ">389<");
        (id, own, xml)
    };
    let upload = async |b: &mut Browser, to: &str, xml: &str| {
        let got = b.ok("POST", &format!("{to}/inbound"), Some(json!({ "xml": xml }))).await;
        assert_eq!(got["raised_by_buyer"].as_bool(), Some(true), "{got}");
        let confirm = json!({ "confirm": "Agreed with the sister company" });
        b.call("POST", &format!("{to}/inbound/{}/convert", got["id"].as_str().unwrap()), Some(confirm)).await
    };
    let refused = |(status, err): (StatusCode, Value)| {
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_internal")), "{err}");
    };
    let booked = async |b: &mut Browser, to: &str, (status, done): (StatusCode, Value)| {
        assert_eq!(status, StatusCode::OK, "{done}");
        b.ok("GET", &format!("{to}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await
    };
    let box1 = async |b: &mut Browser, to: &str| {
        let vat = b.ok("GET", &format!("{to}/filings/vat/2027-01-01"), None).await;
        (num(&vat_box(&vat, "1a")["amount"]), num(&vat_box(&vat, "1a")["vat"]))
    };
    let issue =
        async |b: &mut Browser, to: &str, id: &str| b.ok("POST", &format!("{to}/invoices/{id}/issue"), None).await;

    // A profile holding the group's TRN: the sister's taxed document is refused, one out of scope booked outside the
    // return, and a sale it issues to a buyer with that TRN is out of scope.
    seller_tin(&mut ceo, solo_tin).await;
    let sister = add_contact(&mut ceo, &solo, card("Copper East", Some(group), Some(east_tin))).await;
    let taxed = raise(&mut ceo, "SB-S-1", &to_group, "S").await.2;
    refused(upload(&mut ceo, &solo, &taxed).await);
    let out = raise(&mut ceo, "SB-S-2", &to_group, "O").await.2;
    let done = upload(&mut ceo, &solo, &out).await;
    let s = booked(&mut ceo, &solo, done).await;
    assert_eq!(s["intra_group"], true, "{s}");
    let own = draft(&mut ceo, &solo, invoice(&sister, "2027-01-20", "00000000", work("3000"))).await;
    let own = issue(&mut ceo, &solo, &own).await;
    assert_eq!((own["intra_group"].as_bool(), num(&own["totals"]["tax_total"])), (Some(true), dec("0")), "{own}");
    assert_eq!(box1(&mut ceo, &solo).await, (dec("0"), dec("0")));

    // Before the registration is recorded: a sale booked from the sister's document under its own TRN, one issued.
    seller_tin(&mut ceo, copper_tin).await;
    let by_tin = add_contact(&mut ceo, &copper, card("Copper East", None, Some(east_tin))).await;
    let by_trn = add_contact(&mut ceo, &copper, card("Copper East (own TRN)", Some(east_trn), None)).await;
    let (tpl_early, tpl_early_number, early) = raise(&mut ceo, "SB-C-1", &to_own, "S").await;
    let done = upload(&mut ceo, &copper, &early).await;
    let early = booked(&mut ceo, &copper, done).await;
    assert_eq!(early["intra_group"].as_bool(), None, "no registration yet: {early}");
    let sold = draft(&mut ceo, &copper, invoice(&by_trn, "2027-01-16", "00000000", work("1000"))).await;
    issue(&mut ceo, &copper, &sold).await;
    let (copper_id, east_id) = (copper.rsplit('/').next().unwrap(), east.rsplit('/').next().unwrap());
    let registration = json!({ "trn": group, "representative": copper_id, "members": [
        { "company": copper_id, "joined": "2026-04-01" }, { "company": east_id, "joined": "2026-04-01" }] });
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Copper", "companies": [copper_id, east_id] }))).await;
    ceo.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(registration)).await;
    // Recorded with the days they were made in: the return leaves both out.
    assert_eq!(box1(&mut ceo, &copper).await, (dec("0"), dec("0")));

    // The sister's taxed credit note of the booked one is refused; a note Copper issues of its own is out of scope.
    let mut cn = ceo.ok("POST", &format!("{tpl}/invoices/{tpl_early}/credit-note"), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    (cn["issue_date"], cn["credit_note"]["reason"]) = (json!("2027-02-01"), json!("Weighed again"));
    ceo.ok("PUT", &format!("{tpl}/invoices/{cn_id}"), Some(cn)).await;
    let cn = issue(&mut ceo, &tpl, &cn_id).await;
    let cn_xml = xml_of(&mut ceo, &tpl, &cn_id)
        .await
        .replace(cn["number"].as_str().unwrap(), "SBCN-C-1")
        .replace(&tpl_early_number, "SB-C-1")
        .replace(">381<", ">261<");
    refused(upload(&mut ceo, &copper, &cn_xml).await);
    let mut note = ceo.ok("POST", &format!("{copper}/invoices/{sold}/credit-note"), None).await;
    let note_id = note["id"].as_str().unwrap().to_string();
    (note["issue_date"], note["credit_note"]["reason"]) = (json!("2027-02-01"), json!("Returned"));
    ceo.ok("PUT", &format!("{copper}/invoices/{note_id}"), Some(note)).await;
    let note = issue(&mut ceo, &copper, &note_id).await;
    assert_eq!((note["intra_group"].as_bool(), num(&note["totals"]["tax_total"])), (Some(true), dec("0")), "{note}");

    // The group's TRN on the sister's document, its card found by TIN without one.
    let taxed = raise(&mut ceo, "SB-C-2", &to_group, "S").await.2;
    refused(upload(&mut ceo, &copper, &taxed).await);
    let out = raise(&mut ceo, "SB-C-3", &to_group, "O").await.2;
    let done = upload(&mut ceo, &copper, &out).await;
    let s = booked(&mut ceo, &copper, done).await;
    assert_eq!(
        (s["intra_group"].as_bool(), s["customer_id"].as_str(), s["customer"]["trn"].as_str()),
        (Some(true), Some(by_tin.as_str()), Some(group)),
        "{s}"
    );
    assert_eq!(box1(&mut ceo, &copper).await, (dec("0"), dec("0")));
}

// A customer issues our sale under its own series. Use the same XML our sale would carry.
async fn external_self_bill(b: &mut Browser, base: &str, customer: &str, number: &str) -> String {
    let draft = invoice(customer, "2027-01-15", "00000000", work("100"));
    let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let issued = b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    xml_of(b, base, &id)
        .await
        .replace(issued["number"].as_str().unwrap(), number)
        .replace(">380</cbc:InvoiceTypeCode>", ">389</cbc:InvoiceTypeCode>")
}

#[tokio::test]
async fn imported_numbers_and_normal_series_cannot_stall_self_billing() {
    let Some((_app, mut ceo, base)) = company("sbimports").await else { return };
    ceo.ok(
        "POST",
        &format!("{base}/ledger/journals"),
        Some(json!({"date":"2026-03-01","memo":"Opening balances",
        "lines":[{"account":"1100","debit":"15"},{"account":"3000","credit":"15"}]})),
    )
    .await;
    let row = |number: &str, credit: bool| {
        json!({"number":number,"credit":credit,"date":"2026-02-01","due_date":"2026-02-28",
        "contact":"East","trn":"100999888700003","open":if credit {"5"} else {"10"}})
    };
    ceo.ok(
        "POST",
        &format!("{base}/opening-items/import"),
        Some(json!({"kind":"invoices","cutover":"2026-03-01","vat":"none",
        "rows":[row("SB-00001",false),row("SB-00009",false),row("SBCN-00004",true)]})),
    )
    .await;
    let mut supplier = contact("Copper Recyclers", Some("100765432100003"));
    supplier["self_billing_agreed"] = json!("2026-01-01");
    let id = add_contact(&mut ceo, &base, supplier).await;
    supplier_profile(&mut ceo, &base, "100765432100003").await;
    let (sb, _) = self_billed_invoice(&mut ceo, &base, &id, "2026-06-01").await;
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{sb}"), None).await["number"], "SB-00010");
    let (cn, _) = self_billed_credit(&mut ceo, &base, &sb, "2026-06-02").await;
    assert_eq!(cn["number"], "SBCN-00005");
    // A backup made before imports advanced these counters restores a stale sequence.
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sqlx::query("UPDATE companies SET self_billing_seq=0, self_billing_credit_seq=4 WHERE id=$1")
        .bind(base.rsplit('/').next().unwrap().parse::<uuid::Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let (next, _) = self_billed_invoice(&mut ceo, &base, &id, "2026-06-03").await;
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{next}"), None).await["number"], "SB-00011");
    let (next_cn, _) = self_billed_credit(&mut ceo, &base, &next, "2026-06-04").await;
    assert_eq!(next_cn["number"], "SBCN-00006");
    for (field, prefix) in [("invoice_prefix", "SB-"), ("credit_note_prefix", "SBCN-"), ("invoice_prefix", "SB-0")] {
        let mut profile = ceo.ok("GET", &base, None).await["profile"].clone();
        profile[field] = json!(prefix);
        let (status, err) = ceo.call("PUT", &base, Some(json!({"profile":profile}))).await;
        assert_eq!(
            (status, err["fields"][format!("profile.{field}")].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
        );
    }
}

#[tokio::test]
async fn self_billed_numbers_keep_their_distinguishing_suffix() {
    let Some((_app, mut ceo, base)) = company("sbseries").await else { return };
    let mut buyer = contact("East", Some("100765432100003"));
    let customer = add_contact(&mut ceo, &base, buyer.clone()).await;
    let mut docs = Vec::new();
    for length in [60, 3000] {
        for suffix in ["A", "B"] {
            let number = format!("{}{suffix}", "N".repeat(length));
            let xml = external_self_bill(&mut ceo, &base, &customer, &number).await;
            docs.push((xml, number));
        }
    }
    buyer["self_billed_by"] = json!({"agreed_on":"2026-01-01"});
    ceo.ok("PUT", &format!("{base}/customers/{customer}"), Some(buyer)).await;
    let mut stored = std::collections::HashSet::new();
    for (xml, number) in docs {
        let doc = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({"xml":xml}))).await;
        let done =
            ceo.ok("POST", &format!("{base}/inbound/{}/convert", doc["id"].as_str().unwrap()), Some(json!({}))).await;
        let sale = ceo.ok("GET", &format!("{base}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
        assert_eq!(sale["raised_by_buyer"]["number"], number);
        assert!(stored.insert(sale["number"].as_str().unwrap().to_string()));
    }
}

#[tokio::test]
async fn self_billing_identifies_each_customer_in_a_vat_group() {
    let Some((_app, mut ceo, base)) = company("sbmembers").await else { return };
    let member = |name: &str, tin: &str| {
        let mut c = contact(name, Some("100777777700003"));
        c["tin"] = json!(tin);
        c
    };
    let mut a = member("West", "1006000001");
    let mut b = member("East", "1006000002");
    let west = add_contact(&mut ceo, &base, a.clone()).await;
    let east = add_contact(&mut ceo, &base, b.clone()).await;
    let west_xml = external_self_bill(&mut ceo, &base, &west, "SERIES-1").await;
    let east_xml = external_self_bill(&mut ceo, &base, &east, "SERIES-1").await;
    let ambiguous =
        external_self_bill(&mut ceo, &base, &west, "SERIES-2").await.replace(">1006000001<", ">9900000099<");
    for (id, customer) in [(&west, &mut a), (&east, &mut b)] {
        customer["self_billed_by"] = json!({"agreed_on":"2026-01-01"});
        ceo.ok("PUT", &format!("{base}/customers/{id}"), Some(customer.clone())).await;
    }
    for (xml, id) in [(east_xml, east), (west_xml, west)] {
        let doc = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({"xml":xml}))).await;
        assert_eq!(doc["blocking"], json!([]));
        let done =
            ceo.ok("POST", &format!("{base}/inbound/{}/convert", doc["id"].as_str().unwrap()), Some(json!({}))).await;
        let sale = ceo.ok("GET", &format!("{base}/invoices/{}", done["invoice"]["id"].as_str().unwrap()), None).await;
        assert_eq!(sale["customer_id"], id);
        assert_eq!(sale["raised_by_buyer"]["number"], "SERIES-1");
    }
    let doc = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({"xml":ambiguous}))).await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/inbound/{}/convert", doc["id"].as_str().unwrap()),
            Some(json!({"confirm":"Agreement signed"})),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("customer_missing")));
}

/// Continuous supplies and summary invoices (B106): a summary invoice covers one calendar month (Executive Regulation
/// Art. 59(6), 59(13)(b)): 1 January to 5 February is refused, to 31 January taken; the billing frequency (IBT-008)
/// sits in the invoice period, "other" needs a note (ibr-160-ae); the contract and its value (IBT-012, BTAE-05) are in
/// the e-invoice; a monthly recurring continuous supply bills its month with frequency MTH.
#[tokio::test]
async fn continuous_supplies_state_frequency_period_and_contract() {
    let Some((_app, mut ceo, base)) = company("continuous").await else { return };
    let oasis = add_contact(&mut ceo, &base, contact("Oasis Retail", Some("100765432100003"))).await;
    let mut summary = invoice(&oasis, "2027-01-31", "00010000", work("100"));
    (summary["period_start"], summary["period_end"]) = (json!("2027-01-01"), json!("2027-02-05"));
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(summary.clone())).await;
    assert_eq!(
        (status, err["fields"]["period_end"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_same_month"))
    );
    summary["period_end"] = json!("2027-01-31");
    summary["supply_date"] = summary["period_end"].clone();
    ceo.ok("POST", &format!("{base}/invoices"), Some(summary)).await;

    let mut retainer = invoice(&oasis, &gst_day(0), "00001000", work("5000"));
    (retainer["period_start"], retainer["period_end"]) = (json!(gst_day(0)), json!(gst_day(0)));
    retainer["billing_frequency"] = json!("oth");
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(retainer.clone())).await;
    assert_eq!((status, err["fields"]["notes"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    retainer["billing_frequency"] = json!("XYZ");
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(retainer.clone())).await;
    assert_eq!(err["fields"]["billing_frequency"].as_str(), Some("invalid"), "{status}");
    retainer["billing_frequency"] = json!("MTH");
    retainer["contract"] = json!({ "reference": "ZXC-CS-03", "value": "1000000" });
    let id = draft(&mut ceo, &base, retainer).await;
    ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let xml = xml_of(&mut ceo, &base, &id).await;
    assert!(xml.contains("<cbc:DescriptionCode>MTH</cbc:DescriptionCode></cac:InvoicePeriod>"), "{xml}");
    assert!(xml.contains(
        "<cac:ContractDocumentReference><cbc:ID>ZXC-CS-03</cbc:ID><cbc:DocumentDescription>AED 1000000</cbc:DocumentDescription>"
    ));

    // A monthly recurring continuous supply: each run states its month and MTH. Its template names the frequency
    // without a period: the schedule gives each run its own.
    let mut template = invoice(&oasis, &gst_day(0), "00001000", work("5000"));
    template["billing_frequency"] = json!("MTH");
    let schedule = json!({ "template": template, "frequency": "monthly", "start_date": gst_day(0) });
    ceo.ok("POST", &format!("{base}/recurring"), Some(schedule)).await;
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["recurring"]["created"], 1, "{ran}");
    let list = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    let made = list.as_array().unwrap().iter().find(|i| i["status"] == "draft" && i["total"] == "5250.00").unwrap();
    let doc = ceo.ok("GET", &format!("{base}/invoices/{}", made["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (doc["billing_frequency"].as_str(), doc["period_start"].as_str()),
        (Some("MTH"), Some(gst_day(0).as_str()))
    );
    assert!(doc["period_end"].as_str().unwrap() > gst_day(0).as_str(), "the day before the next run");
}
