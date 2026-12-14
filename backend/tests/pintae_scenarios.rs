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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    // Dates around today: a bill is open only while its payment date is still ahead.
    let today = time::OffsetDateTime::now_utc().date();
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
    let mut e = ceo.ok("GET", &format!("{base}/expenses/{bill}"), None).await;
    (e["paid_at"], e["payment_method"]) = (json!(later), json!("bank_transfer"));
    ceo.ok("PUT", &format!("{base}/expenses/{bill}"), Some(e)).await;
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
        (Some(day.as_str()), Some("0.00"), Some("bank_transfer")),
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
    let (sb2, _) = self_billed_invoice(&mut ceo, &base, &supplier, &day).await;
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
    cn["transaction_flags"] = json!("00000000");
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
    let gulf = add_contact(&mut ceo, &base, contact("Gulf Build", Some("100222333400003"))).await;
    let missing = ceo.ok("POST", &format!("{base}/customers/{gulf}/peppol-check"), None).await;
    assert_eq!(
        (missing["registered"].as_bool(), missing["einvoicing_status"].as_str()),
        (Some(false), Some("not_onboarded"))
    );
    // Without a TIN or a participant id there is nothing to look up.
    let mut no_tin = contact("No TIN Trading", None);
    no_tin["einvoicing_status"] = json!("not_subject");
    let no_tin = add_contact(&mut ceo, &base, no_tin).await;
    let (status, err) = ceo.call("POST", &format!("{base}/customers/{no_tin}/peppol-check"), None).await;
    assert_eq!((status, err["fields"]["tin"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    // ... and its e-invoice on 9900000098 needs IBT-046 or IBT-048: a trade licence alone does not do (ibr-135-ae).
    let licence_only = draft(&mut ceo, &base, invoice(&no_tin, "2027-01-22", "00000000", work("100"))).await;
    assert_eq!(refused(&mut ceo, &base, &licence_only).await["customer.tin"], "required");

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
    let summary = draft(&mut ceo, &base, summary).await;
    assert_eq!(refused(&mut ceo, &base, &summary).await["transaction_flags"], "not_for_out_of_scope");
    let next = draft(&mut ceo, &base, invoice(&oasis, "2027-01-31", "00000000", work("1"))).await;
    assert_eq!(ceo.ok("POST", &format!("{base}/invoices/{next}/issue"), None).await["number"], "INV-00002");
}
