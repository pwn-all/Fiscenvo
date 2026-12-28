//! Marketplace settlements end to end on synthetic reports (`tests/fixtures/marketplaces`, the rows the web
//! app's noon and Amazon presets produce from the .csv/.tsv next to them): summary simplified tax invoices
//! and credit notes per month, the fee expense with input VAT only with the marketplace's tax invoice, the
//! payout matched to its bank line through 1160, re-imports that change nothing, overlapping periods, and
//! orders mode beside the Amazon.ae plugin. `DATABASE_URL_TEST=postgres://… cargo test --test marketplaces`.
mod common;

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn num(v: &Value) -> Decimal {
    v.as_str().map(|s| s.parse().unwrap()).unwrap_or_default()
}

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/marketplaces/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Debit minus credit of an account in the trial balance.
fn balance(tb: &Value, code: &str) -> Decimal {
    tb["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == code)
        .map_or(Decimal::ZERO, |r| num(&r["debit"]) - num(&r["credit"]))
}

fn docs<'a>(v: &'a Value, kind: &str) -> Vec<&'a Value> {
    v["documents"].as_array().unwrap().iter().filter(|x| x["kind"] == kind).collect()
}

#[tokio::test]
async fn marketplace_settlements_end_to_end() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let email = format!("seller-{run}@market.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Hessa", &email, pw).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Home Goods LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    let mk = format!("{base}/marketplaces");
    let tb = |as_of: &str| format!("{base}/ledger/reports/trial-balance?as_of={as_of}");

    // --- noon: a weekly statement over two months -------------------------------------------------------
    let noon = fixture("noon-statement-detail.json");
    let mut req = json!({ "marketplace": "noon", "reference": noon["reference"], "rows": noon["rows"] });
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(req.clone())).await;
    assert_eq!((plan["start"].as_str(), plan["end"].as_str()), (Some("2027-01-28"), Some("2027-02-03")), "{plan}");
    let invoices = docs(&plan, "invoice");
    let amounts: Vec<(&str, Decimal, Decimal)> =
        invoices.iter().map(|x| (x["date"].as_str().unwrap(), num(&x["amount"]), num(&x["total"]))).collect();
    // Each month's sales on their own summary, dated on the month's last sale: VAT in the period of supply.
    assert_eq!(amounts, [("2027-01-30", d("325.50"), d("325.50")), ("2027-02-02", d("525.00"), d("525.00"))]);
    let credit = docs(&plan, "credit_note");
    assert_eq!(
        (credit.len(), num(&credit[0]["amount"]), credit[0]["month"].as_str()),
        (1, d("84.00"), Some("2027-02"))
    );
    let fees = docs(&plan, "expense");
    assert_eq!((num(&fees[0]["amount"]), num(&fees[0]["vat"])), (d("161.33"), d("8.07")));
    let warnings: Vec<&str> = plan["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
    assert_eq!(warnings, ["fee_vat_not_recoverable", "no_payout"]);
    assert_eq!((num(&plan["left"]), plan["recoverable"].as_bool()), (d("597.10"), Some(false)));
    // The fee VAT is recoverable with noon's tax invoice (and its TRN).
    req["fee_invoice"] = json!("NF-2027-000123");
    req["supplier_trn"] = json!("100234567800003");
    req["payouts"] = json!([{ "date": "2027-02-04", "amount": "597.10", "reference": "PAY-7781" }]);
    req["mapping"] = json!({ "preset": "noon_statement" });
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(req.clone())).await;
    assert_eq!((plan["recoverable"].as_bool(), num(&plan["left"])), (Some(true), Decimal::ZERO), "{plan}");
    assert!(plan["warnings"].as_array().unwrap().is_empty(), "{plan}");

    let done = ceo.ok("POST", &format!("{mk}/import"), Some(req.clone())).await;
    assert_eq!(done["duplicate"], false, "{done}");
    let s = &done["settlement"];
    assert_eq!(s["status"], "booked");
    let documents = s["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 4);
    assert!(documents.iter().all(|x| x["done"] == true && x["id"].is_string()), "{s}");
    for x in docs(s, "invoice").into_iter().chain(docs(s, "credit_note")) {
        let inv = ceo.ok("GET", &format!("{base}/invoices/{}", x["id"].as_str().unwrap()), None).await;
        // A simplified tax invoice (or credit note) to consumers, never an e-invoice, settled through 1160.
        assert_eq!((inv["status"].as_str(), inv["b2c"].as_bool()), (Some("issued"), Some(true)), "{inv}");
        assert_eq!(inv["payments"][0]["method"], "marketplace", "{inv}");
        assert_eq!(num(&inv["totals"]["due"]), Decimal::ZERO);
        assert_eq!(inv["customer"]["name"], "noon customers");
    }
    let cn =
        ceo.ok("GET", &format!("{base}/invoices/{}", docs(s, "credit_note")[0]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        cn["credit_note"]["original_invoice_id"],
        docs(s, "invoice")[1]["id"],
        "the refund corrects February's sales"
    );
    let fee = ceo.ok("GET", &format!("{base}/expenses/{}", docs(s, "expense")[0]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (fee["payment_method"].as_str(), fee["document_number"].as_str(), num(&fee["recoverable_percent"])),
        (Some("marketplace"), Some("NF-2027-000123"), d("100"))
    );
    let payout_id = s["payouts"][0]["id"].as_str().unwrap().to_string();
    assert!(s["payouts"][0]["bank_line"].is_null());

    // The books: noon holds the statement's net in 1160 until it pays out.
    let t = ceo.ok("GET", &tb("2027-02-28"), None).await;
    assert_eq!(balance(&t, "1160"), d("597.10"), "{t}");
    assert_eq!(balance(&t, "1100"), Decimal::ZERO);
    assert_eq!(balance(&t, "4000"), d("-730.00"), "310 + 500 - 80 net of VAT");
    assert_eq!(balance(&t, "2100"), d("-36.50"));
    assert_eq!(balance(&t, "1300"), d("8.07"));
    assert_eq!(balance(&t, "7900"), d("161.33"));
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let boxes = vat["vat"]["boxes"].as_array().unwrap();
    let dubai = boxes.iter().find(|b| b["box"] == "1b").unwrap();
    assert_eq!((num(&dubai["amount"]), num(&dubai["vat"])), (d("730.00"), d("36.50")), "{boxes:?}");
    let inputs = boxes.iter().find(|b| b["box"] == "9").unwrap();
    assert_eq!(num(&inputs["vat"]), d("8.07"), "{inputs}");
    let not_sent = vat["checks"].as_array().unwrap().iter().find(|c| c["code"] == "einvoice_not_sent");
    assert!(not_sent.is_none_or(|c| c["refs"].as_array().unwrap().is_empty()), "consumers get no e-invoices");

    // --- The same report again changes nothing; an overlapping one needs a decision ----------------------
    let count = ceo.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len();
    let again = ceo.ok("POST", &format!("{mk}/preview"), Some(req.clone())).await;
    assert_eq!(again["duplicate"]["id"], s["id"]);
    let again = ceo.ok("POST", &format!("{mk}/import"), Some(req.clone())).await;
    assert_eq!((again["duplicate"].as_bool(), &again["settlement"]["id"]), (Some(true), &s["id"]));
    // Mapped again without its statement number: a new fingerprint, but the same period of the same marketplace.
    let mut unnamed = req.clone();
    unnamed["reference"] = Value::Null;
    let (status, err) = ceo.call("POST", &format!("{mk}/import"), Some(unnamed.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("overlap")), "{err}");
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(unnamed)).await;
    assert_eq!(plan["overlaps"][0]["id"], s["id"]);
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len(), count);

    // A first report whose refunds fall in a later month than its sales: they correct the summary this same
    // import makes, not nothing.
    let split = json!({ "marketplace": "other", "supplier_name": "Souk Online FZ LLC", "reference": "SO-APR", "rows": [
        { "date": "2027-04-05", "order": "O-1", "kind": "sale", "amount": "105.00" },
        { "date": "2027-05-03", "order": "O-2", "kind": "sale", "amount": "-52.50" }
    ] });
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(split.clone())).await;
    assert!(!plan["warnings"].as_array().unwrap().iter().any(|w| w == "refunds_without_invoice"), "{plan}");
    let months: Vec<(&str, &str)> = plan["documents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["kind"] != "expense")
        .map(|x| (x["kind"].as_str().unwrap(), x["month"].as_str().unwrap()))
        .collect();
    assert_eq!(months, [("invoice", "2027-04"), ("credit_note", "2027-05")]);
    let split = ceo.ok("POST", &format!("{mk}/import"), Some(split)).await["settlement"].clone();
    let may = ceo
        .ok("GET", &format!("{base}/invoices/{}", docs(&split, "credit_note")[0]["id"].as_str().unwrap()), None)
        .await;
    assert_eq!(may["credit_note"]["original_invoice_id"], docs(&split, "invoice")[0]["id"], "{may}");
    assert_eq!(num(&may["totals"]["tax_inclusive"]), d("52.50"));

    // A report without any settlement id (another marketplace) is recognised by its rows, in any order.
    let small = |rows: Value| json!({ "marketplace": "other", "supplier_name": "Souk Online FZ LLC", "rows": rows });
    let rows = json!([
        { "date": "2027-03-02", "order": "S-1", "kind": "sale", "amount": "52.50" },
        { "date": "2027-03-02", "kind": "fee", "amount": "-5.00" }
    ]);
    let other = ceo.ok("POST", &format!("{mk}/import"), Some(small(rows.clone()))).await;
    assert_eq!(other["duplicate"], false, "{other}");
    let reversed = json!([rows[1], rows[0]]);
    let other_again = ceo.ok("POST", &format!("{mk}/import"), Some(small(reversed))).await;
    assert_eq!(
        (other_again["duplicate"].as_bool(), &other_again["settlement"]["id"]),
        (Some(true), &other["settlement"]["id"])
    );
    let fee = docs(&other["settlement"], "expense")[0];
    let fee = ceo.ok("GET", &format!("{base}/expenses/{}", fee["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (fee["treatment"].as_str(), fee["supplier_name"].as_str()),
        (Some("out_of_scope"), Some("Souk Online FZ LLC"))
    );

    // --- The payout reaches the bank: suggested, matched to 1160, undone and matched again --------------
    let bank = format!("{base}/bank");
    let acct =
        ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current", "opening_balance": "0" }))).await;
    let acct_id = acct["id"].as_str().unwrap().to_string();
    let csv = "Date;Description;Reference;Debit;Credit\n\
               05/02/2027;NOON AD HOLDINGS PAYOUT;PAY-7781;;597.10\n\
               06/02/2027;CUSTOMER TRANSFER;T2;;597.10\n";
    ceo.ok("POST", &format!("{bank}/accounts/{acct_id}/import"), Some(json!({ "content": csv, "filename": "feb" })))
        .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={acct_id}"), None).await;
    let line = |r: &str| {
        lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == r).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let sug = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", line("PAY-7781")), None).await;
    assert_eq!(
        (sug[0]["kind"].as_str(), sug[0]["id"].as_str(), sug[0]["confidence"].as_str()),
        (Some("payout"), Some(payout_id.as_str()), Some("high")),
        "{sug}"
    );
    let link = json!({ "links": [{ "kind": "payout", "id": payout_id }] });
    let matched = ceo.ok("POST", &format!("{bank}/transactions/{}/match", line("PAY-7781")), Some(link.clone())).await;
    assert_eq!(
        (matched["status"].as_str(), matched["account"].as_str()),
        (Some("categorised"), Some("1160")),
        "{matched}"
    );
    let (status, err) =
        ceo.call("POST", &format!("{bank}/transactions/{}/match", line("T2")), Some(link.clone())).await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("already_linked")));
    let t = ceo.ok("GET", &tb("2027-02-28"), None).await;
    assert_eq!(balance(&t, "1160"), Decimal::ZERO, "the payout emptied the clearing account: {t}");
    let list = ceo.ok("GET", &mk, None).await;
    let listed = list["settlements"].as_array().unwrap().iter().find(|x| x["id"] == s["id"]).unwrap();
    assert_eq!(listed["payouts"][0]["bank_line"]["id"].as_str(), Some(line("PAY-7781").as_str()));
    ceo.ok("POST", &format!("{bank}/transactions/{}/reset", line("PAY-7781")), None).await;
    assert_eq!(balance(&ceo.ok("GET", &tb("2027-02-28"), None).await, "1160"), d("597.10"));
    let sug = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", line("T2")), None).await;
    assert_eq!(sug[0]["kind"], "payout", "free again: {sug}");
    ceo.ok("POST", &format!("{bank}/accept-suggestions"), Some(json!({}))).await;
    let t = ceo.ok("GET", &tb("2027-02-28"), None).await;
    assert_eq!(balance(&t, "1160"), Decimal::ZERO, "accepted as a clear match: {t}");

    // --- Amazon.ae without its plugin and without the fee invoice: VAT on fees is a cost ----------------
    let amazon = fixture("amazon-v2-settlement.json");
    let areq = json!({ "marketplace": "amazon", "reference": amazon["reference"], "rows": amazon["rows"], "payouts": amazon["payouts"] });
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(areq.clone())).await;
    assert_eq!(plan["supplier_name"], "Souq.com FZ LLC (Amazon.ae)");
    assert_eq!(plan["orders_mode"], false);
    let summary: Vec<(Decimal, Decimal)> =
        plan["documents"].as_array().unwrap().iter().map(|x| (num(&x["amount"]), num(&x["vat"]))).collect();
    assert_eq!(summary, [(d("289.00"), Decimal::ZERO), (d("50.00"), Decimal::ZERO), (d("145.85"), d("4.95"))]);
    // The reserve Amazon holds stays in 1160.
    assert_eq!((num(&plan["other"]), num(&plan["left"])), (d("-30.00"), d("30.00")), "{plan}");
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(areq)).await;
    let a = &done["settlement"];
    let fee = ceo.ok("GET", &format!("{base}/expenses/{}", docs(a, "expense")[0]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (num(&fee["recoverable_percent"]), num(&fee["totals"]["recoverable_vat_aed"])),
        (Decimal::ZERO, Decimal::ZERO)
    );
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", docs(a, "invoice")[0]["id"].as_str().unwrap()), None).await;
    assert_eq!(inv["customer"]["name"], "Amazon.ae customers");
    let t = ceo.ok("GET", &tb("2027-01-31"), None).await;
    assert_eq!(balance(&t, "1300"), Decimal::ZERO, "no tax invoice, no input VAT: {t}");
    // noon's January summary (325.50) and Amazon's 289 - 50 - 150.80 before its payout of 58.20.
    assert_eq!(balance(&t, "1160"), d("413.70"));

    // --- Orders mode beside the Amazon.ae plugin: only fees and payouts, the orders' invoices paid ------
    let buyer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Amazon.ae buyers",
                         "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2027-02-01",
                         "notes": "Amazon.ae order 402-4444444-4444444 (id 402-4444444-4444444).",
                         "lines": [{ "description": "Tea set", "item_type": "G", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "200", "tax_category": "S" }] })),
        )
        .await;
    let order_invoice = draft["id"].as_str().unwrap().to_string();
    let number = ceo.ok("POST", &format!("{base}/invoices/{order_invoice}/issue"), None).await["number"].clone();
    sqlx::query(
        "INSERT INTO plugin_packages (hash, plugin_id, version, manifest, wasm, signature, publisher_key) \
         VALUES ($1, 'ae.fiscenvo.amazon', '1.1.1', '\\x00', '\\x00', '\\x00', '\\x00') ON CONFLICT DO NOTHING",
    )
    .bind(format!("test-{run}"))
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO plugin_installs (id, company_id, plugin_id, version, package_hash, publisher_key) \
         VALUES ($1, $2, 'ae.fiscenvo.amazon', '1.1.1', $3, '\\x00')",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(cid.parse::<uuid::Uuid>().unwrap())
    .bind(format!("test-{run}"))
    .execute(&db)
    .await
    .unwrap();
    let oreq = json!({ "marketplace": "amazon", "reference": "13579246802", "rows": [
        { "date": "2027-02-01", "order": "402-4444444-4444444", "kind": "sale", "amount": "210.00" },
        { "date": "2027-02-01", "order": "402-4444444-4444444", "kind": "fee", "amount": "-30.00" },
        { "date": "2027-02-01", "kind": "fee_vat", "amount": "-1.50" },
        { "date": "2027-02-03", "order": "402-5555555-5555555", "kind": "sale", "amount": "50.00" }
    ], "payouts": [{ "date": "2027-02-14", "amount": "228.50" }] });
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(oreq.clone())).await;
    assert_eq!(plan["orders_mode"], true, "{plan}");
    let warnings: Vec<&str> = plan["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
    assert_eq!(warnings, ["plugin", "orders_unbooked", "fee_vat_not_recoverable"]);
    assert!(docs(&plan, "invoice").is_empty() && docs(&plan, "credit_note").is_empty(), "no sales booked twice");
    assert_eq!(plan["payments"], json!([{ "order": "402-4444444-4444444", "amount": "210.00", "invoice": number }]));
    assert_eq!((num(&plan["unbooked"]), num(&plan["left"])), (d("50.00"), d("-50.00")));
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(oreq)).await;
    assert_eq!(done["settlement"]["payments"], 1);
    let paid = ceo.ok("GET", &format!("{base}/invoices/{order_invoice}"), None).await;
    assert_eq!(
        (paid["payment_status"].as_str(), paid["payments"][0]["method"].as_str()),
        (Some("paid"), Some("marketplace"))
    );
    assert_eq!(docs(&done["settlement"], "expense").len(), 1);

    // An invoice in another currency is never paid with AED proceeds; an invoice for two orders gets both.
    let usd = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2027-02-10", "currency": "USD",
                         "exchange_rate": "3.6725", "notes": "Amazon.ae order 402-6666666-6666666.",
                         "lines": [{ "description": "Tea set", "item_type": "G", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "100", "tax_category": "S" }] })),
        )
        .await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", usd["id"].as_str().unwrap()), None).await;
    let both = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2027-02-10",
                         "notes": "Amazon.ae orders 402-7777777-7777777 and 402-8888888-8888888.",
                         "lines": [{ "description": "Two mugs", "item_type": "G", "quantity": "2", "unit_code": "C62",
                                     "unit_price": "100", "tax_category": "S" }] })),
        )
        .await;
    let both_id = both["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{both_id}/issue"), None).await;
    let mreq = json!({ "marketplace": "amazon", "reference": "13579246803", "rows": [
        { "date": "2027-02-16", "order": "402-6666666-6666666", "kind": "sale", "amount": "105.00" },
        { "date": "2027-02-16", "order": "402-7777777-7777777", "kind": "sale", "amount": "105.00" },
        { "date": "2027-02-17", "order": "402-8888888-8888888", "kind": "sale", "amount": "105.00" }
    ], "payouts": [{ "date": "2027-02-28", "amount": "315.00" }] });
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(mreq.clone())).await;
    let payments: Vec<(Decimal, &str)> = plan["payments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (num(&p["amount"]), p["invoice"].as_str().unwrap()))
        .collect();
    assert_eq!(payments.len(), 1, "{plan}");
    assert_eq!(payments[0].0, d("210.00"));
    assert_eq!(num(&plan["unbooked"]), d("105.00"), "the USD invoice's order stays in 1160");
    ceo.ok("POST", &format!("{mk}/import"), Some(mreq)).await;
    let both = ceo.ok("GET", &format!("{base}/invoices/{both_id}"), None).await;
    assert_eq!((both["payment_status"].as_str(), num(&both["totals"]["due"])), (Some("paid"), Decimal::ZERO), "{both}");
    let usd = ceo.ok("GET", &format!("{base}/invoices/{}", usd["id"].as_str().unwrap()), None).await;
    assert!(usd["payments"].as_array().unwrap().is_empty(), "{usd}");

    // Every settlement is listed with what the next report of each marketplace starts from.
    let list = ceo.ok("GET", &mk, None).await;
    assert_eq!(list["settlements"].as_array().unwrap().len(), 6);
    assert_eq!(list["amazon_plugin"], true);
    assert_eq!(list["profiles"]["noon"]["supplier_trn"], "100234567800003");
    assert_eq!(list["profiles"]["noon"]["mapping"]["preset"], "noon_statement");

    // A payment that would land in closed books stops the import before anything is stored.
    let late = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2027-02-18",
                         "notes": "Amazon.ae order 402-9999999-9999999.",
                         "lines": [{ "description": "Tray", "item_type": "G", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "100", "tax_category": "S" }] })),
        )
        .await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", late["id"].as_str().unwrap()), None).await;
    sqlx::query("UPDATE companies SET books_closed_until = '2027-02-20' WHERE id = $1::uuid")
        .bind(&cid)
        .execute(&db)
        .await
        .unwrap();
    let lreq = json!({ "marketplace": "amazon", "reference": "13579246804", "rows": [
        { "date": "2027-02-19", "order": "402-9999999-9999999", "kind": "sale", "amount": "105.00" }
    ], "payouts": [] });
    for _ in 0..2 {
        let (status, err) = ceo.call("POST", &format!("{mk}/import"), Some(lreq.clone())).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    }
    let stuck: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM marketplace_settlements WHERE company_id = $1::uuid AND status = 'importing'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(stuck, 0, "nothing half-imported");
}

/// Fees a marketplace kept are booked at once, also with expense approvals on (they are not a member's
/// purchase), and a fee credit reverses input VAT exactly as the fees it gives back recovered it.
#[tokio::test]
async fn marketplace_fees_skip_approvals_and_credits_mirror_recovery() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let email = format!("owner-{run}@fees.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Hessa", &email, pw).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Fees LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    let saved = ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/approvals/settings"),
        Some(json!({"enabled":true,"invoices":{"enabled":true},"updated_at":saved["updated_at"]})),
    )
    .await;
    let acc_email = format!("acc-{run}@fees.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acc_email, "role": "accountant" }))).await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &acc_email, pw).await;
    verify_email(&mut acc, &inbox, &acc_email).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let mk = format!("{base}/marketplaces");
    let tb = |as_of: &str| format!("{base}/ledger/reports/trial-balance?as_of={as_of}");
    let fees = |reference: &str, date: &str, fee: &str, vat: &str, invoice: Option<&str>| {
        json!({ "marketplace": "noon", "reference": reference, "fee_invoice": invoice, "supplier_trn": "100234567800003",
                "rows": [{ "date": date, "kind": "fee", "amount": fee }, { "date": date, "kind": "fee_vat", "amount": vat }],
                "payouts": [] })
    };

    let sales = json!({"marketplace":"noon", "reference":"SALE-1", "rows":[
        {"date":"2027-06-01", "order":"N-1", "kind":"sale", "amount":"105.00"}], "payouts":[]});
    let sale = acc.ok("POST", &format!("{mk}/import"), Some(sales)).await;
    let invoice = docs(&sale["settlement"], "invoice")[0]["id"].as_str().unwrap();
    let issued = acc.ok("GET", &format!("{base}/invoices/{invoice}"), None).await;
    assert_eq!(issued["status"], "issued");
    assert!(issued["approval"].is_null());

    // An accountant's import with approvals on: the fees are booked, not left waiting.
    let s =
        acc.ok("POST", &format!("{mk}/import"), Some(fees("ST-1", "2027-01-10", "-200", "-10", Some("NF-1")))).await;
    let fee = docs(&s["settlement"], "expense")[0]["id"].as_str().unwrap().to_string();
    let e = acc.ok("GET", &format!("{base}/expenses/{fee}"), None).await;
    assert!(e["approval"].is_null(), "{e}");
    let t = acc.ok("GET", &tb("2027-01-31"), None).await;
    assert_eq!((balance(&t, "1160"), balance(&t, "1300")), (d("-210.00"), d("10.00")), "{t}");

    // noon gives those fees back without a credit note number: the VAT recovered on them is reversed.
    let s = acc.ok("POST", &format!("{mk}/import"), Some(fees("ST-2", "2027-02-10", "200", "10", None))).await;
    let credit = docs(&s["settlement"], "expense_credit")[0]["id"].as_str().unwrap().to_string();
    let c = acc.ok("GET", &format!("{base}/expenses/{credit}"), None).await;
    assert_eq!((c["credit_note"].as_bool(), num(&c["recoverable_percent"])), (Some(true), d("100")), "{c}");
    let t = acc.ok("GET", &tb("2027-02-28"), None).await;
    assert_eq!((balance(&t, "1160"), balance(&t, "1300")), (Decimal::ZERO, Decimal::ZERO), "{t}");

    // Fees whose VAT was a cost (no tax invoice): their credit does not reduce input VAT either.
    let other = |reference: &str, date: &str, fee: &str, vat: &str| {
        json!({ "marketplace": "other", "supplier_name": "Souk Online FZ LLC", "reference": reference,
                "rows": [{ "date": date, "kind": "fee", "amount": fee }, { "date": date, "kind": "fee_vat", "amount": vat }] })
    };
    acc.ok("POST", &format!("{mk}/import"), Some(other("SO-1", "2027-03-05", "-100", "-5"))).await;
    let s = acc.ok("POST", &format!("{mk}/import"), Some(other("SO-2", "2027-03-20", "100", "5"))).await;
    let credit = docs(&s["settlement"], "expense_credit")[0]["id"].as_str().unwrap().to_string();
    let c = acc.ok("GET", &format!("{base}/expenses/{credit}"), None).await;
    assert_eq!(num(&c["recoverable_percent"]), Decimal::ZERO, "{c}");
    let t = acc.ok("GET", &tb("2027-03-31"), None).await;
    assert_eq!((balance(&t, "1160"), balance(&t, "1300")), (Decimal::ZERO, Decimal::ZERO), "{t}");

    // Fees recovered in part: their credit reverses exactly that share.
    let s = acc.ok("POST", &format!("{mk}/import"), Some(fees("ST-3", "2027-04-10", "-100", "-5", Some("NF-3")))).await;
    let fee3 = docs(&s["settlement"], "expense")[0]["id"].as_str().unwrap().to_string();
    let mut e = ceo.ok("GET", &format!("{base}/expenses/{fee3}"), None).await;
    e["recoverable_percent"] = json!("40");
    ceo.ok("PUT", &format!("{base}/expenses/{fee3}"), Some(e)).await;
    let s = acc.ok("POST", &format!("{mk}/import"), Some(fees("ST-4", "2027-04-20", "100", "5", None))).await;
    let credit = docs(&s["settlement"], "expense_credit")[0]["id"].as_str().unwrap().to_string();
    let c = acc.ok("GET", &format!("{base}/expenses/{credit}"), None).await;
    assert_eq!(
        (num(&c["recoverable_percent"]), num(&c["totals"]["recoverable_vat_aed"])),
        (d("40"), d("-2.00")),
        "{c}"
    );
    let t = acc.ok("GET", &tb("2027-04-30"), None).await;
    assert_eq!(balance(&t, "1300"), Decimal::ZERO, "2.00 recovered, 2.00 reversed: {t}");

    // Fees not in the books (an import left waiting for approval) are not what a credit mirrors.
    let s = acc.ok("POST", &format!("{mk}/import"), Some(fees("ST-5", "2027-05-05", "-60", "-3", Some("NF-5")))).await;
    let fee5: uuid::Uuid = docs(&s["settlement"], "expense")[0]["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE expenses SET approval = 'pending' WHERE id = $1").bind(fee5).execute(&db).await.unwrap();
    let mut pending = fees("ST-6", "2027-05-20", "60", "3", None);
    pending["fee_expense_id"] = json!(fee5);
    let (status, err) = acc.call("POST", &format!("{mk}/import"), Some(pending)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"]["fee_expense_id"], "invalid");
}

/// Refunds correct the summaries of their destination by value, however often each was credited before; what no summary
/// can take stays in clearing with a warning, and the rest of the report is booked.
#[tokio::test]
async fn refunds_are_credited_up_to_what_the_summaries_have_left() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Hessa", &format!("refunds-{run}@market.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Home Goods LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let mk = format!("{base}/marketplaces");
    let report = |reference: &str, sales: &[(&str, &str, &str)]| {
        let rows: Vec<Value> = sales
            .iter()
            .map(|(date, order, amount)| {
                json!({ "date": date, "order": order, "kind": "sale", "amount": amount, "emirate": "RAK" })
            })
            .chain([json!({ "date": sales[0].0, "kind": "fee", "amount": "-10" })])
            .collect();
        json!({ "marketplace": "noon", "reference": reference, "rows": rows, "payouts": [] })
    };
    let credits = async |b: &mut Browser, s: &Value| {
        let mut out = Vec::new();
        for x in docs(s, "credit_note") {
            let cn = b.ok("GET", &format!("{base}/invoices/{}", x["id"].as_str().unwrap()), None).await;
            assert_eq!(cn["status"], "issued");
            out.push(cn);
        }
        out
    };
    let named = |cn: &Value| {
        let more = cn["credit_note"]["references"].as_array().cloned().unwrap_or_default();
        1 + more.len()
    };

    let cal = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12});
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(cal)).await;
    // A refund reaching an older summary. The establishment was implicit, and
    // earlier summaries may also predate the online flag.
    for (month, online) in [(1, true), (2, false)] {
        let single = |date: &str, amount: &str| {
            let mut r = report(date, &[(date, date, amount)]);
            r["rows"].as_array_mut().unwrap().truncate(1);
            r["rows"][0]["emirate"] = Value::Null;
            r
        };
        let old = single(&format!("2026-0{month}-01"), "1050");
        let s = ceo.ok("POST", &format!("{mk}/import"), Some(old)).await["settlement"].clone();
        let invoice = docs(&s, "invoice")[0]["id"].as_str().unwrap();
        common::edit_sealed(&db, &base, company["recovery_key"].as_str().unwrap(), "invoices", invoice, |d| {
            d["emirate"] = Value::Null;
            if !online {
                d["transaction_flags"] = json!("00000000");
            }
        })
        .await;
        let new = single(&format!("2026-0{month}-10"), "1050");
        ceo.ok("POST", &format!("{mk}/import"), Some(new)).await;
        let refund = single(&format!("2026-0{}-10", month + 3), "-2100");
        let preview = ceo.ok("POST", &format!("{mk}/preview"), Some(refund.clone())).await;
        assert_eq!(docs(&preview, "credit_note").len(), if online { 1 } else { 2 });
        let s = ceo.ok("POST", &format!("{mk}/import"), Some(refund)).await["settlement"].clone();
        assert_eq!(s["status"], "booked");
        assert_eq!(num(&s["unbooked"]), Decimal::ZERO);
        let notes = credits(&mut ceo, &s).await;
        if online {
            assert_eq!((notes.len(), named(&notes[0])), (1, 2));
        } else {
            assert_eq!(notes.len(), 2);
            assert_eq!(notes[1]["transaction_flags"], "00000000");
        }
        let ret = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
        let dubai = ret["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "1b").unwrap();
        let expected = if online { (d("-2000"), d("-100")) } else { (d("-4000"), d("-200")) };
        assert_eq!((num(&dubai["amount"]), num(&dubai["vat"])), expected);
    }

    // January: sales of 1,050 and a refund of 105 on its summary. February: only a refund of 52.50, on the same summary.
    let january =
        report("R-1", &[("2027-01-10", "A1", "1050"), ("2027-01-20", "B1", "-105"), ("2027-02-03", "C1", "-52.50")]);
    let s = ceo.ok("POST", &format!("{mk}/import"), Some(january)).await["settlement"].clone();
    assert_eq!((s["status"].as_str(), num(&s["unbooked"])), (Some("booked"), Decimal::ZERO), "{s}");
    let summary = docs(&s, "invoice")[0]["id"].clone();
    let notes = credits(&mut ceo, &s).await;
    assert_eq!(notes.len(), 2);
    assert!(notes.iter().all(|cn| cn["credit_note"]["original_invoice_id"] == summary));

    // Another report with a refund only: the summary was credited twice and has 892.50 left.
    let refund = report("R-2", &[("2027-02-10", "D1", "-52.50")]);
    let s = ceo.ok("POST", &format!("{mk}/import"), Some(refund)).await["settlement"].clone();
    assert_eq!((s["status"].as_str(), docs(&s, "expense").len()), (Some("booked"), 1), "the fees are booked: {s}");
    assert_eq!(credits(&mut ceo, &s).await[0]["credit_note"]["original_invoice_id"], summary);

    // Sales of 105 and refunds of 315: 105 on its own summary, the other 210 on January's (840 left before).
    let week = report("R-3", &[("2027-03-05", "E1", "105"), ("2027-03-06", "F1", "-315")]);
    let s = ceo.ok("POST", &format!("{mk}/import"), Some(week)).await["settlement"].clone();
    let notes = credits(&mut ceo, &s).await;
    assert_eq!((num(&notes[0]["totals"]["tax_inclusive"]), named(&notes[0])), (d("315"), 2));
    assert_eq!(notes[0]["credit_note"]["original_invoice_id"], docs(&s, "invoice")[0]["id"]);

    // 630 are left in all: a refund of 700 leaves 70 in clearing, and the preview says so.
    let last = report("R-4", &[("2027-04-02", "G1", "-700")]);
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(last.clone())).await;
    assert_eq!((num(&plan["unbooked"]), num(&docs(&plan, "credit_note")[0]["total"])), (d("70"), d("630")), "{plan}");
    assert!(plan["warnings"].as_array().unwrap().contains(&json!("refunds_without_invoice")));
    let s = ceo.ok("POST", &format!("{mk}/import"), Some(last)).await["settlement"].clone();
    assert_eq!((s["status"].as_str(), num(&s["unbooked"])), (Some("booked"), d("70")));
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-04-30"), None).await;
    // Every dirham of the summaries (1,155) is credited; four fees of 10 stay to be paid out of clearing.
    assert_eq!((balance(&tb, "4000"), balance(&tb, "2100"), balance(&tb, "1160")), (d("0"), d("0"), d("-40")), "{tb}");
}

/// A refund over summaries of two establishments makes a credit note for each, also when an import that planned one
/// resumes; refunds that round apart from their summary leave nothing in clearing.
#[tokio::test]
async fn refunds_follow_the_establishment_and_the_rounding_of_their_summaries() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Hessa", &format!("moved-{run}@market.ae"), "correct horse battery staple").await;
    let mut profile = json!({ "legal_name": "Falcon Home Goods LLC", "legal_form": "llc", "legal_id_type": "TL",
        "legal_id": "1", "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let key = company["recovery_key"].as_str().unwrap();
    let mk = format!("{base}/marketplaces");
    let report = |reference: &str, sales: &[(&str, &str, &str, &str)]| {
        let rows: Vec<Value> = sales
            .iter()
            .map(|(date, order, amount, emirate)| {
                json!({ "date": date, "order": order, "kind": "sale", "amount": amount, "emirate": emirate })
            })
            .collect();
        json!({ "marketplace": "noon", "reference": reference, "rows": rows, "payouts": [] })
    };
    let import = async |b: &mut Browser, r: &Value| {
        let s = b.ok("POST", &format!("{mk}/import"), Some(r.clone())).await["settlement"].clone();
        assert_eq!((s["status"].as_str(), num(&s["unbooked"])), (Some("booked"), Decimal::ZERO), "{s}");
        s
    };
    // The establishment, the total and the summary of each credit note.
    let notes = async |b: &mut Browser, s: &Value| {
        let mut out = Vec::new();
        for x in docs(s, "credit_note") {
            let cn = b.ok("GET", &format!("{base}/invoices/{}", x["id"].as_str().unwrap()), None).await;
            assert_eq!(
                (cn["status"].as_str(), num(&x["total"])),
                (Some("issued"), num(&cn["totals"]["tax_inclusive"]))
            );
            let of = cn["credit_note"]["original_invoice_id"].clone();
            out.push((cn["emirate"].as_str().unwrap().to_string(), num(&x["total"]), of));
        }
        out
    };

    // Sold from Dubai to two emirates, then the company moves to Abu Dhabi.
    let january = report("M-1", &[("2027-01-10", "A1", "210", "RAK"), ("2027-01-11", "A2", "210", "SHJ")]);
    let s = import(&mut ceo, &january).await;
    let sold = |emirate: &str| docs(&s, "invoice").into_iter().find(|x| x["emirate"] == emirate).unwrap()["id"].clone();
    let (rak, shj) = (sold("RAK"), sold("SHJ"));
    profile["address"] = json!({ "street": "Hamdan 1", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" });
    ceo.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    // 105 sold and 315 refunded: 105 on the new summary, 210 on Dubai's.
    let february = report("M-2", &[("2027-02-05", "B1", "105", "RAK"), ("2027-02-06", "B2", "-315", "RAK")]);
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(february.clone())).await;
    assert_eq!((docs(&plan, "credit_note").len(), num(&plan["unbooked"])), (2, Decimal::ZERO), "{plan}");
    let s = import(&mut ceo, &february).await;
    let new = docs(&s, "invoice")[0]["id"].clone();
    let split = |new: Value, old: Value| vec![("AUH".to_string(), d("105"), new), ("DXB".to_string(), d("210"), old)];
    assert_eq!(notes(&mut ceo, &s).await, split(new, rak));

    // The same planned as one credit note and stopped before it was made.
    let march = report("M-3", &[("2027-03-05", "C1", "105", "SHJ")]);
    let s = import(&mut ceo, &march).await;
    let new = docs(&s, "invoice")[0]["id"].clone();
    let id = s["id"].as_str().unwrap().to_string();
    let reopen = async |id: &str| {
        let sql = "UPDATE marketplace_settlements SET status = 'importing' WHERE id = $1::uuid";
        sqlx::query(sql).bind(id).execute(&db).await.unwrap();
    };
    common::edit_sealed(&db, &base, key, "marketplace_settlements", &id, |s| {
        s["left"] = json!("-210");
        let mut step = s["steps"][0].clone();
        (step["kind"], step["id"], step["number"]) = (json!("credit_note"), Value::Null, Value::Null);
        (step["amount"], step["total"], step["done"]) = (json!("315"), json!("315"), json!(false));
        s["steps"].as_array_mut().unwrap().push(step);
    })
    .await;
    reopen(&id).await;
    let s = import(&mut ceo, &march).await;
    assert_eq!(notes(&mut ceo, &s).await, split(new, shj));
    assert_eq!(num(&s["left"]), d("-210"));

    // 52.61 is 50.10 and 2.51. Refunds of 26.30 (25.05 and 1.25) and 26.31 (25.05 and the 1.26 left).
    import(&mut ceo, &report("F-1", &[("2027-05-05", "D1", "52.61", "FUJ")])).await;
    let s = import(&mut ceo, &report("F-2", &[("2027-06-05", "D2", "-26.30", "FUJ")])).await;
    assert_eq!(num(&docs(&s, "credit_note")[0]["total"]), d("26.30"));
    let july = report("F-3", &[("2027-07-05", "D3", "-26.31", "FUJ")]);
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(july.clone())).await;
    assert_eq!((num(&docs(&plan, "credit_note")[0]["total"]), num(&plan["unbooked"])), (d("26.31"), Decimal::ZERO));
    let s = import(&mut ceo, &july).await;
    assert_eq!((notes(&mut ceo, &s).await[0].1, num(&s["left"])), (d("26.31"), d("-26.31")));
    // Stopped after issue with a step a fil short: it takes the credit note as issued.
    let id = s["id"].as_str().unwrap().to_string();
    common::edit_sealed(&db, &base, key, "marketplace_settlements", &id, |s| {
        (s["left"], s["unbooked"]) = (json!("-26.30"), json!("0.01"));
        (s["steps"][0]["total"], s["steps"][0]["done"]) = (json!("26.30"), json!(false));
    })
    .await;
    reopen(&id).await;
    let s = import(&mut ceo, &july).await;
    assert_eq!((notes(&mut ceo, &s).await[0].1, num(&s["left"])), (d("26.31"), d("-26.31")));

    // Every sale was refunded: nothing is left of sales, output VAT or clearing.
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-12-31"), None).await;
    assert_eq!(["4000", "2100", "1160"].map(|code| balance(&tb, code)), [Decimal::ZERO; 3], "{tb}");
}

/// A report of the final VAT period that arrives once the profile says the company is no longer registered: its sales are
/// taxable, so it is booked while the profile still says registered; days after the registration are booked without VAT.
#[tokio::test]
async fn the_final_vat_periods_report_is_booked_with_its_vat() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Hessa", &format!("final-{run}@market.ae"), "correct horse battery staple").await;
    let mut profile = json!({ "legal_name": "Falcon Home Goods LLC", "legal_form": "llc", "legal_id_type": "TL",
        "legal_id": "1", "legal_id_authority": "DET", "vat_registered": false, "trn": "100123456700003",
        "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let cal = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "vat_final_period_end": "2026-11-30",
                      "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(cal)).await;
    let mk = format!("{base}/marketplaces");
    let report = |month: &str, sales: &str| {
        let row =
            |kind: &str, amount: &str| json!({ "date": format!("2026-{month}-20"), "kind": kind, "amount": amount });
        let mut sale = row("sale", sales);
        sale["order"] = json!("A1");
        json!({ "marketplace": "noon", "reference": month, "payouts": [], "fee_invoice": "F-1",
                "supplier_trn": "100222333444003", "rows": [sale, row("fee", "-10000"), row("fee_vat", "-500")] })
    };
    let november = report("11", "105000");
    for action in ["preview", "import"] {
        for amount in ["105000", "-105"] {
            let (status, err) = ceo.call("POST", &format!("{mk}/{action}"), Some(report("11", amount))).await;
            let got = (status, err["fields"]["rows"].as_str());
            assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("final_vat_period")), "{action} {amount}: {err}");
        }
    }
    // Sold after the registration ended: no VAT, and that on the fees is cost.
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(report("12", "105"))).await;
    assert!(plan["warnings"].as_array().unwrap().contains(&json!("not_vat_registered")), "{plan}");
    assert_eq!(plan["recoverable"], false);
    // While the profile says registered: 100,000 and 5,000 in box 1, 10,000 and 500 in box 9 of the final return.
    let set = async |b: &mut Browser, profile: &mut Value, yes: bool| {
        profile["vat_registered"] = json!(yes);
        b.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    };
    set(&mut ceo, &mut profile, true).await;
    // No summary with VAT for sales after the last day of registration.
    let (status, err) = ceo.call("POST", &format!("{mk}/preview"), Some(report("12", "105"))).await;
    let got = (status, err["fields"]["rows"].as_str());
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("outside_vat_registration")), "{err}");
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(november.clone())).await;
    assert_eq!(done["settlement"]["status"], "booked", "{done}");
    let ret = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    for (code, net, vat) in [("1b", "100000", "5000"), ("9", "10000", "500")] {
        let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == code).unwrap();
        assert_eq!((num(&row["amount"]), num(&row["vat"])), (d(net), d(vat)), "{code}");
    }
    // A report already booked is still recognised.
    set(&mut ceo, &mut profile, false).await;
    let again = ceo.ok("POST", &format!("{mk}/preview"), Some(november.clone())).await;
    assert_eq!(again["duplicate"]["status"], "booked", "{again}");
    assert_eq!(ceo.ok("POST", &format!("{mk}/import"), Some(november)).await["duplicate"], true);
}

/// An import cut off before its last steps goes on by itself at the next visit: the documents it had made are taken
/// up again, not made twice (noon still holds 597.10: 850.50 of sales, less 84.00 refunded and 169.40 of fees).
#[tokio::test]
async fn an_interrupted_import_finishes_by_itself() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Hessa", &format!("resume-{run}@market.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Home Goods LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let key = made["recovery_key"].as_str().unwrap();
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let noon = fixture("noon-statement-detail.json");
    let req = json!({ "marketplace": "noon", "reference": noon["reference"], "rows": noon["rows"] });
    let mk = format!("{base}/marketplaces");
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(req)).await;
    let id = done["settlement"]["id"].as_str().unwrap().to_string();
    let books = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2027-02-28"), None).await;
        let sales = b.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len();
        let bought = b.ok("GET", &format!("{base}/expenses"), None).await.as_array().unwrap().len();
        (balance(&tb, "1160"), sales, bought)
    };
    let whole = books(&mut ceo).await;
    assert_eq!(whole, (d("597.10"), 3, 1));
    // Cut off before the import recorded that its steps were done.
    common::edit_sealed(&db, &base, key, "marketplace_settlements", &id, |s| {
        s["steps"].as_array_mut().unwrap().iter_mut().for_each(|x| x["done"] = json!(false));
    })
    .await;
    let cut = "UPDATE marketplace_settlements SET status = 'importing' WHERE id = $1::uuid";
    sqlx::query(cut).bind(&id).execute(&db).await.unwrap();
    let visit = format!("{base}/automation/run");
    assert_eq!(ceo.ok("POST", &visit, None).await["marketplaces"]["resumed"], 1);
    assert_eq!(ceo.ok("GET", &mk, None).await["settlements"][0]["status"], "booked");
    assert_eq!(books(&mut ceo).await, whole);
    assert_eq!(ceo.ok("POST", &visit, None).await["marketplaces"]["resumed"], 0);
}

/// A VAT-registered Dubai seller with the tax calendar `calendar`.
async fn seller(tag: &str, calendar: Value) -> Option<(Browser, String, sqlx::PgPool)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db.clone(), test_config(url))));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Hessa", &format!("{tag}-{run}@market.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Home Goods LLC", "legal_form": "llc", "legal_id_type": "TL",
        "legal_id": "1", "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    Some((ceo, base, db))
}

/// The FTA changed the periods from 16 October, the first ending on the 31st: orders of AED 1,050 delivered on the 10th
/// and the 20th are two returns' supplies, 50 of VAT in each, though they share a calendar month. The first return filed,
/// nothing of the report is booked, and what belongs to the open one is.
#[tokio::test]
async fn a_summary_never_crosses_from_one_return_into_the_next() {
    let calendar = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                           "vat_changes": [{ "start": "2026-10-16", "months": 1, "end": "2026-10-31" }] });
    let sale = |day: &str, order: &str, amount: &str| json!({ "date": format!("2026-10-{day}"), "order": order, "kind": "sale", "amount": amount });
    // S-3 is sold in one return and given back in the next: a sale and a refund, not nothing.
    let rows = json!([
        sale("10", "S-1", "1050"),
        sale("20", "S-2", "1050"),
        sale("12", "S-3", "105"),
        sale("21", "S-3", "-105")
    ]);
    let report = |rows: &Value| json!({ "marketplace": "noon", "reference": "OCT", "payouts": [], "rows": rows });
    let output = |ret: &Value| {
        let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "1b").unwrap();
        (num(&row["amount"]), num(&row["vat"]))
    };
    let Some((mut ceo, base, _)) = seller("periods", calendar.clone()).await else { return };
    let mk = format!("{base}/marketplaces");
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(report(&rows))).await;
    let booked = |kind: &str| -> Vec<(String, Decimal)> {
        docs(&done["settlement"], kind).iter().map(|x| (x["date"].as_str().unwrap().into(), num(&x["total"]))).collect()
    };
    assert_eq!(booked("invoice"), [("2026-10-12".into(), d("1155")), ("2026-10-21".into(), d("1050"))], "{done}");
    assert_eq!(booked("credit_note"), [("2026-10-21".into(), d("105"))]);
    // 1,000 and 100; then 1,000 less the 100 given back.
    for (start, net, vat) in [("2026-10-01", "1100", "55"), ("2026-10-16", "900", "45")] {
        let ret = ceo.ok("GET", &format!("{base}/filings/vat/{start}"), None).await;
        assert_eq!(output(&ret), (d(net), d(vat)), "{start}");
    }

    let Some((mut ceo, base, _)) = seller("periods-filed", calendar).await else { return };
    let mk = format!("{base}/marketplaces");
    let first = format!("{base}/filings/vat/2026-10-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{first}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{first}/approve"), None).await;
    ceo.ok("POST", &format!("{first}/mark-filed"), Some(json!({ "reference": "FTA-1", "filed_at": "2026-11-02" })))
        .await;
    let two = json!([rows[0], rows[1]]);
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(report(&two))).await;
    assert!(plan["warnings"].as_array().unwrap().contains(&json!("period_locked:2026-10-10")), "{plan}");
    let (status, err) = ceo.call("POST", &format!("{mk}/import"), Some(report(&two))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    ceo.ok("POST", &format!("{mk}/import"), Some(report(&json!([rows[1]])))).await;
    let ret = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-16"), None).await;
    assert_eq!(output(&ret), (d("1000"), d("50")));
}

/// March sold without VAT (3,150), registered from 1 April. In April 10,500 is sold and an order of March (2,100) comes back:
/// the import asks when it was sold, and credits it on March's summary, without VAT. Box 1b keeps 10,000 and 500. An order
/// of April sent back (105) lowers them by 100 and 5.
#[tokio::test]
async fn a_refund_of_a_sale_before_the_registration_takes_back_no_vat() {
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-04-01", "ct_year_end_month": 12 });
    let Some((mut ceo, base, _)) = seller("before-vat", calendar).await else { return };
    let mk = format!("{base}/marketplaces");
    let mut profile = ceo.ok("GET", &base, None).await["profile"].clone();
    profile["vat_registered"] = json!(false);
    ceo.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    let sale = |date: &str, order: &str, amount: &str, emirate: Option<&str>| json!({ "date": date, "order": order, "emirate": emirate, "kind": "sale", "amount": amount });
    let report = |reference: &str, rows: Value| json!({ "marketplace": "noon", "reference": reference, "payouts": [], "rows": rows });
    let march = json!([sale("2026-03-05", "M1", "1050", None), sale("2026-03-20", "M2", "2100", None)]);
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(report("MAR", march))).await;
    let march = docs(&done["settlement"], "invoice")[0]["id"].clone();
    profile["vat_registered"] = json!(true);
    ceo.ok("PUT", &base, Some(json!({ "profile": profile }))).await;

    let output = |ret: &Value| {
        let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "1b").unwrap();
        (num(&row["amount"]), num(&row["vat"]))
    };
    let rows = json!([sale("2026-04-04", "A1", "10500", Some("DXB")), sale("2026-04-10", "M2", "-2100", Some("DXB"))]);
    let mut april = report("APR", rows);
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(april.clone())).await;
    assert_eq!(plan["refunds_to_date"], json!([{ "order": "M2", "amount": "2100.00" }]), "{plan}");
    let (status, err) = ceo.call("POST", &format!("{mk}/import"), Some(april.clone())).await;
    let got = (status, err["fields"]["before_registration"].as_str());
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("required")), "{err}");
    assert_eq!(
        ceo.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len(),
        1,
        "nothing is booked"
    );
    april["before_registration"] = json!(["M2"]);
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(april)).await["settlement"].clone();
    assert_eq!(num(&done["unbooked"]), Decimal::ZERO);
    let notes = docs(&done, "credit_note");
    assert_eq!(notes.len(), 1, "{done}");
    let note = ceo.ok("GET", &format!("{base}/invoices/{}", notes[0]["id"].as_str().unwrap()), None).await;
    assert_eq!(note["credit_note"]["original_invoice_id"], march);
    assert_eq!((num(&note["totals"]["tax_total"]), num(&note["totals"]["tax_inclusive"])), (d("0"), d("2100")));
    let ret = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(output(&ret), (d("10000"), d("500")));

    // 1,050 of March can still come back, so it is asked again; this order is April's.
    let mut may = report("MAY", json!([sale("2026-05-03", "A1", "-105", Some("DXB"))]));
    may["before_registration"] = json!([]);
    ceo.ok("POST", &format!("{mk}/import"), Some(may)).await;
    let ret = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(output(&ret), (d("9900"), d("495")));
}

/// Refunds without order numbers, and refunds of sales the previous app keeps. 3,150 sold without VAT in March, then in April
/// 10,500 sold and 2,100 of March sent back, no order named: box 1b keeps 10,000 and 500. A company whose March is not here
/// sells 5,250 and gives 1,050 of March back: 5,000 and 250, and the 1,050 stays in the clearing account.
#[tokio::test]
async fn refunds_nobody_can_match_are_asked_about_and_take_back_no_vat() {
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-04-01", "vat_first_period_end": "2026-06-30",
                           "ct_year_end_month": 12 });
    let sale = |date: &str, order: Option<&str>, amount: &str, emirate: Option<&str>| json!({ "date": date, "order": order, "emirate": emirate, "kind": "sale", "amount": amount });
    let report = |reference: &str, rows: Value| json!({ "marketplace": "noon", "reference": reference, "payouts": [], "rows": rows });
    let output = |ret: &Value| {
        let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "1b").unwrap();
        (num(&row["amount"]), num(&row["vat"]))
    };

    // The refund is on another day than the sale, and on the same.
    for day in ["2026-04-10", "2026-04-04"] {
        let Some((mut ceo, base, _)) = seller("no-orders", calendar.clone()).await else { return };
        let mk = format!("{base}/marketplaces");
        let mut profile = ceo.ok("GET", &base, None).await["profile"].clone();
        profile["vat_registered"] = json!(false);
        ceo.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
        let march = json!([sale("2026-03-05", None, "3150", None)]);
        ceo.ok("POST", &format!("{mk}/import"), Some(report("MAR", march))).await;
        profile["vat_registered"] = json!(true);
        ceo.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
        let rows = json!([sale("2026-04-04", None, "10500", Some("DXB")), sale(day, None, "-2100", Some("DXB"))]);
        let mut april = report("APR", rows);
        let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(april.clone())).await;
        let asked = json!([{ "order": day, "date": day, "amount": "2100.00" }]);
        assert_eq!(plan["refunds_to_date"], asked, "{plan}");
        let (status, err) = ceo.call("POST", &format!("{mk}/import"), Some(april.clone())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        april["before_registration"] = json!([day]);
        let done = ceo.ok("POST", &format!("{mk}/import"), Some(april)).await["settlement"].clone();
        let notes: Vec<_> = docs(&done, "credit_note").iter().map(|n| num(&n["total"])).collect();
        assert_eq!((notes, num(&done["unbooked"])), (vec![d("2100")], Decimal::ZERO), "{done}");
        let ret = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
        assert_eq!(output(&ret), (d("10000"), d("500")), "{day}");
    }

    let Some((mut ceo, base, _)) = seller("moved", calendar).await else { return };
    let mk = format!("{base}/marketplaces");
    let rows = json!([
        sale("2026-04-04", Some("A1"), "5250", Some("DXB")),
        sale("2026-04-10", Some("M2"), "-1050", Some("DXB"))
    ]);
    let mut april = report("APR", rows);
    let plan = ceo.ok("POST", &format!("{mk}/preview"), Some(april.clone())).await;
    assert_eq!(plan["refunds_to_date"], json!([{ "order": "M2", "amount": "1050.00" }]), "{plan}");
    april["before_registration"] = json!(["M2"]);
    let done = ceo.ok("POST", &format!("{mk}/import"), Some(april)).await["settlement"].clone();
    assert_eq!((docs(&done, "credit_note").len(), num(&done["unbooked"])), (0, d("1050")), "{done}");
    let ret = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(output(&ret), (d("5000"), d("250")));
}

/// One supplier document is one purchase, whichever way it comes first: a settlement pays the marketplace's invoice that
/// is recorded already (in parts, when it covers several), one that arrives after the settlement is the settlement's, and
/// both at once record it once.
#[tokio::test]
async fn a_marketplace_fee_invoice_is_one_purchase() {
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let xml = include_str!("fixtures/supplier-invoice.xml").replace("100123456700003", "100222333444003");
    let fees = |reference: &str, number: &str, net: &str, vat: &str| {
        json!({ "marketplace": "other", "supplier_name": "Gulf Paper Trading LLC", "supplier_trn": "100222333444003",
                "reference": reference, "fee_invoice": number, "payouts": [],
                "rows": [{ "date": "2026-12-20", "kind": "fee", "amount": net }, { "date": "2026-12-20", "kind": "fee_vat", "amount": vat }] })
    };
    // What the books hold in the end: 1160, payables, input VAT, and how many purchases.
    let books = async |b: &mut Browser, base: &str| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2031-12-31"), None).await;
        let bought = b.ok("GET", &format!("{base}/expenses"), None).await.as_array().unwrap().len();
        (balance(&tb, "1160"), balance(&tb, "2000"), balance(&tb, "1300"), bought)
    };
    let once = (d("-1050"), Decimal::ZERO, d("50"), 1);

    // Received first: 1,000 and 50 of VAT, paid by two settlements that kept 630 and 420; a third finds nothing open.
    let Some((mut ceo, base, _)) = seller("fee-inbox", calendar.clone()).await else { return };
    let import = format!("{base}/marketplaces/import");
    let up = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
    let bill = ceo.ok("POST", &format!("{base}/inbound/{}/convert", up["id"].as_str().unwrap()), Some(json!({}))).await;
    let bill = bill["expense"]["id"].clone();
    let week = fees("W-1", "GP-2026-0412", "-600", "-30");
    let plan = ceo.ok("POST", &format!("{base}/marketplaces/preview"), Some(week.clone())).await;
    assert_eq!((&plan["fee_document"]["id"], &plan["fee_document"]["pays"]), (&bill, &json!(true)), "{plan}");
    let done = ceo.ok("POST", &import, Some(week)).await;
    let step = docs(&done["settlement"], "expense")[0];
    assert_eq!((&step["id"], &step["recorded"]), (&bill, &json!(true)), "{done}");
    ceo.ok("POST", &import, Some(fees("W-2", "gp-2026-0412", "-400", "-20"))).await;
    assert_eq!(books(&mut ceo, &base).await, once);
    let paid = ceo.ok("GET", &format!("{base}/expenses/{}", bill.as_str().unwrap()), None).await;
    let methods: Vec<_> = paid["payments"].as_array().unwrap().iter().map(|p| p["method"].clone()).collect();
    assert_eq!((methods, num(&paid["open_balance"])), (vec![json!("marketplace"); 2], Decimal::ZERO));
    // A payment stays with its settlement: taken off alone, the report imported again would not bring it back.
    let payment =
        format!("{base}/expenses/{}/payments/{}", bill.as_str().unwrap(), paid["payments"][0]["id"].as_str().unwrap());
    let (status, err) = ceo.call("DELETE", &payment, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("settlement_payment")), "{err}");
    let again = ceo.ok("POST", &import, Some(fees("W-1", "GP-2026-0412", "-600", "-30"))).await;
    assert_eq!(again["duplicate"], true);
    assert_eq!(books(&mut ceo, &base).await, once);
    let more = fees("W-3", "GP-2026-0412", "-100", "-5");
    let (status, err) = ceo.call("POST", &import, Some(more.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")), "{err}");
    assert_eq!(books(&mut ceo, &base).await, once, "nothing booked");
    // Another document with a number the marketplace used again: the person says so.
    let mut other = more;
    other["allow_duplicate"] = json!(true);
    ceo.ok("POST", &import, Some(other)).await;
    assert_eq!(books(&mut ceo, &base).await, (d("-1155"), Decimal::ZERO, d("55"), 2));

    // The settlement first: neither the e-invoice nor a typed bill records it again.
    let Some((mut ceo, base, _)) = seller("fee-first", calendar.clone()).await else { return };
    ceo.ok("POST", &format!("{base}/marketplaces/import"), Some(fees("W-1", "GP-2026-0412", "-1000", "-50"))).await;
    let up = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
    let convert = format!("{base}/inbound/{}/convert", up["id"].as_str().unwrap());
    let typed = json!({ "date": "2026-12-10", "supplier_name": "Gulf Paper Trading LLC", "supplier_trn": "100222333444003",
        "document_number": "GP-2026-0412", "description": "Fees", "category": "other", "currency": "AED",
        "net_amount": "1000", "vat_amount": "50", "treatment": "standard", "pay_later": true });
    for (path, body) in [(convert, json!({})), (format!("{base}/expenses"), typed)] {
        let (status, err) = ceo.call("POST", &path, Some(body)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")), "{path}: {err}");
    }
    assert_eq!(books(&mut ceo, &base).await, once);

    // Both at once: whichever takes the lock of numbered purchases first.
    let Some((mut ceo, base, db)) = seller("fee-race", calendar).await else { return };
    let up = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
    let convert = format!("{base}/inbound/{}/convert", up["id"].as_str().unwrap());
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("expense_documents:{}", base.rsplit('/').next().unwrap()))
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut inbox, mut market, import) = (ceo.clone(), ceo.clone(), format!("{base}/marketplaces/import"));
    let received = tokio::spawn(async move { inbox.call("POST", &convert, Some(json!({}))).await });
    let settlement = fees("W-1", "GP-2026-0412", "-1000", "-50");
    let settled = tokio::spawn(async move { market.call("POST", &import, Some(settlement)).await });
    common::wait_behind(&db, holder, 2).await;
    hold.commit().await.unwrap();
    let ((received, err), (settled, report)) = (received.await.unwrap(), settled.await.unwrap());
    assert_eq!(settled, StatusCode::OK, "{report}");
    if docs(&report["settlement"], "expense")[0]["recorded"] == true {
        assert!(received.is_success(), "{err}");
    } else {
        assert_eq!((received, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")), "{err}");
    }
    assert_eq!(books(&mut ceo, &base).await, once);
}
