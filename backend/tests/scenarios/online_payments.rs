//! Scenario: a Dubai web shop paid by card through Stripe (B062), its cheques deposited (B064) and a customer paying a
//! dollar invoice in dirhams (B063), November 2026, monthly VAT. From the switch date Stripe's receipts sit in the
//! Stripe clearing account; its balance transactions become that account's statement (charges reconciled with the
//! receipts, fees booked as reverse-charge purchases, the payout a transfer to the bank). After every phase the books
//! balance and agree with the documents, the VAT return with the ledger and the FAF, and the bank with its statement.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

/// Stripe as Payment Links and the balance use it: links numbered as made, paid by the sessions in `paid` (each names
/// its link), and the balance transactions in `balance` (newest first, `created[gte]` to `created[lt]`).
async fn fake_stripe(paid: Arc<Mutex<Vec<Value>>>, balance: Arc<Mutex<Vec<Value>>>) -> String {
    let links = Arc::new(AtomicU32::new(0));
    let stripe = axum::Router::new().fallback(
        move |method: axum::http::Method,
              uri: axum::http::Uri,
              axum::extract::Query(q): axum::extract::Query<Vec<(String, String)>>| {
            let (paid, balance, links) = (paid.clone(), balance.clone(), links.clone());
            async move {
                let arg = |k: &str| q.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone()).unwrap_or_default();
                let body = match (method.as_str(), uri.path()) {
                    ("GET", "/v1/checkout/sessions") => {
                        let link = arg("payment_link");
                        let data: Vec<Value> = paid
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|s| s["payment_link"] == link.as_str())
                            .cloned()
                            .collect();
                        json!({ "data": data, "has_more": false })
                    }
                    ("GET","/v1/balance")=>json!({"available":[{"currency":"usd","amount":100},{"currency":"aed","amount":356299}],"pending":[{"currency":"aed","amount":1}]}),
                    ("GET", "/v1/balance_transactions") => {
                        let gte: i64 = arg("created[gte]").parse().unwrap_or(0);
                        let lt: i64 = arg("created[lt]").parse().unwrap_or(i64::MAX);
                        let mut data: Vec<Value> = balance
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|t| (gte..lt).contains(&t["created"].as_i64().unwrap()))
                            .cloned()
                            .collect();
                        data.sort_by_key(|t| std::cmp::Reverse(t["created"].as_i64()));
                        json!({ "data": data, "has_more": false })
                    }
                    ("POST", "/v1/prices") => json!({ "id": "price_1" }),
                    ("POST", "/v1/payment_links") => {
                        let n = links.fetch_add(1, Ordering::SeqCst) + 1;
                        json!({ "id": format!("plink_{n}"), "url": format!("https://buy.stripe.com/test_{n}") })
                    }
                    ("POST", p) if p.starts_with("/v1/payment_links/") => json!({ "active": false }),
                    ("POST", "/v1/refunds") => json!({ "id": "re_1", "status": "succeeded" }),
                    _ => json!({ "data": [] }),
                };
                axum::Json(body)
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, stripe).await.unwrap() });
    url
}

/// 10:00 in Dubai on `date`, as Stripe's Unix time.
fn at(date: &str) -> i64 {
    let d = time::Date::parse(date, time::macros::format_description!("[year]-[month]-[day]")).unwrap();
    d.with_hms(6, 0, 0).unwrap().assume_utc().unix_timestamp()
}

#[tokio::test]
async fn foreign_card_receipts_and_an_excess_refund_balance_in_both_books() {
    let paid = Arc::new(Mutex::new(Vec::new()));
    let stripe = fake_stripe(paid.clone(), Arc::new(Mutex::new(Vec::new()))).await;
    let Some(mut co) = Co::start_with(
        "Layla Haddad",
        profile("Souk Online LLC", "سوق أونلاين ذ.م.م", "100123456700003"),
        |cfg| {
            cfg.stripe_api_url = stripe;
            cfg.plugins.key = None;
            cfg.fx.provider = Some("openexchangerates".into());
            cfg.fx.api_key = Some("fixture".into());
        },
    )
    .await
    else {
        return;
    };
    let day = today();
    let sale = day - time::Duration::days(1);
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate)
                 VALUES ($1, $2, 'EUR', 'AED', 4.1), ($1, $3, 'EUR', 'AED', 4.2)",
    )
    .bind(format!("openexchangerates:{}", co.cid))
    .bind(sale)
    .bind(day)
    .execute(&co.db)
    .await
    .unwrap();
    co.owner.put(&co.p("payment-settings"), json!({ "provider": "stripe", "secret_key": "rk_test_123" })).await;
    let customer = co
        .owner
        .post(
            &co.p("customers"),
            json!({ "kind": "individual", "name": "Online customer", "address": { "street":"Online", "city":"Dubai",
               "country":"AE", "emirate":"DXB" } }),
        )
        .await;
    let draft = co
        .owner
        .post(
            &co.p("invoices"),
            json!({ "kind":"invoice", "customer_id":customer["id"], "issue_date":sale.to_string(),
          "currency":"EUR", "exchange_rate":"4", "payment_means":"54", "transaction_flags":"00000000",
          "lines":[{"description":"Order","item_type":"S","quantity":"1","unit_code":"C62",
                    "unit_price":"100","tax_category":"S"}] }),
        )
        .await;
    let inv = co.p(&format!("invoices/{}", id(&draft)));
    co.owner.post(&format!("{inv}/issue"), json!({})).await;
    co.owner.post(&format!("{inv}/payment-link"), json!({})).await;
    for (n, amount) in [10_500, 1_000].into_iter().enumerate() {
        paid.lock().unwrap().push(json!({"id":format!("cs_{n}"),"payment_link":"plink_1","payment_status":"paid",
            "status":"complete","amount_total":amount,"currency":"eur","payment_intent":format!("pi_{n}"),
            "created":at(&sale.to_string())}));
    }
    let receipts = co.owner.get(&inv).await;
    let extra = receipts["payments"].as_array().unwrap().iter().find(|p| p["reference"] == "pi_1").unwrap();
    let done = co.owner.post(&format!("{inv}/refunds"), json!({"payment_id":id(extra),"amount":"10"})).await;
    assert_eq!(done["overpaid"], "0.00");
    let end = day.to_string();
    let report = co.owner.get(&co.p(&format!("ledger/reports/fx?from={sale}&to={end}"))).await;
    assert_eq!(report["total"], "9.50", "the refund loss is included in realised FX");
    let accrual = check_books(&mut co.owner, &co.base, &end, "foreign card refund", Expect::default()).await;
    let cash = tb_basis(&mut co.owner, &co.base, &end, "cash").await;
    for books in [accrual, cash] {
        assert_eq!(books.get("1010"), dec("429.50"), "115 at 4.10 less 10 at 4.20");
        assert_eq!(books.get("7300"), dec("-9.50"), "11.50 gain less 2.00 loss");
        assert_eq!(books.get("1100"), Decimal::ZERO);
        assert_eq!(books.get("2100"), dec("-20.00"), "the original VAT conversion is unchanged");
    }
}

#[tokio::test]
async fn web_shop_paid_through_stripe() {
    let (paid, balance) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let stripe = fake_stripe(paid.clone(), balance.clone()).await;
    let Some(mut co) = Co::start_with(
        "Layla Haddad",
        profile("Souk Online LLC", "سوق أونلاين ذ.م.م", "100123456700003"),
        |cfg| {
            cfg.stripe_api_url = stripe;
            cfg.plugins.key = None; // Payment Links: one completed session pays the link
        },
    )
    .await
    else {
        return;
    };
    let base = co.base.clone();
    let bank = co.p("bank");
    let today = today().to_string();
    let end = "2026-11-30";

    // --- Phase 0: the bank, Stripe, and the Stripe clearing account from 10 November -------------------------------
    co.owner
        .put(
            &co.p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    let enbd = co
        .owner
        .post(
            &format!("{bank}/accounts"),
            json!({ "name": "Emirates NBD", "opening_balance": "0", "opening_date": "2026-11-01" }),
        )
        .await;
    let enbd_id = id(&enbd);
    co.owner.put(&co.p("payment-settings"), json!({ "provider": "stripe", "secret_key": "rk_test_123" })).await;
    let mut kamal = co.member("Kamal Nair", "accountant", None).await;
    // Where a provider's receipts go is the company's policy: owner or admin.
    let clearing = json!({ "name": "Stripe balance", "kind": "clearing", "provider": "stripe", "fee_vat": "reverse_charge",
                           "opening_date": "2026-11-10" });
    kamal.fails(axum::http::StatusCode::FORBIDDEN, "POST", &format!("{bank}/accounts"), Some(clearing.clone())).await;
    let stripe_acc = co.owner.post(&format!("{bank}/accounts"), clearing.clone()).await;
    assert_eq!((stripe_acc["ledger_code"].as_str(), stripe_acc["kind"].as_str()), (Some("1011"), Some("clearing")));
    let err = co
        .owner
        .fails(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "POST", &format!("{bank}/accounts"), Some(clearing))
        .await;
    assert_eq!(err["fields"]["provider"], "taken", "one clearing account per provider");
    let stripe_id = id(&stripe_acc);

    // --- Phase 1: four card payments; the one before the switch date stays on 1010 ----------------------------------
    let customer = kamal
        .post(&co.p("customers"), json!({ "kind": "individual", "name": "Web shop customers", "address": { "street": "Online", "city": "Dubai", "country": "AE", "emirate": "DXB" } }))
        .await;
    let mut invoices = Vec::new();
    for (n, price) in ["500", "1000", "1500", "1000"].iter().enumerate() {
        let draft = kamal
            .post(
                &co.p("invoices"),
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-11-01", "currency": "AED",
                        "payment_means": "54", "transaction_flags": "00000000",
                        "lines": [{ "description": format!("Order {n}"), "item_type": "G", "quantity": "1", "unit_code": "H87",
                                    "unit_price": price, "tax_category": "S" }] }),
            )
            .await;
        let inv = kamal.post(&co.p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
        kamal.post(&co.p(&format!("invoices/{}/payment-link", id(&inv))), json!({})).await;
        invoices.push(id(&inv));
    }
    let sessions = [("2026-11-05", 52_500), ("2026-11-12", 105_000), ("2026-11-12", 157_500), ("2026-11-12", 105_000)];
    for (n, (day, amount)) in sessions.iter().enumerate() {
        paid.lock().unwrap().push(json!({ "id": format!("cs_{n}"), "payment_link": format!("plink_{}", n + 1),
            "payment_status": "paid", "status": "complete", "amount_total": amount, "currency": "aed",
            "payment_intent": format!("pi_{n}"), "created": at(day) }));
    }
    assert_eq!(kamal.post(&co.p("payments/sync"), json!({})).await["recorded"], 4);
    let accounts: Vec<Value> = {
        let mut out = Vec::new();
        for i in &invoices {
            out.push(kamal.get(&co.p(&format!("invoices/{i}"))).await["payments"][0]["account"].clone());
        }
        out
    };
    assert_eq!(
        accounts,
        [Value::Null, json!("1011"), json!("1011"), json!("1011")],
        "receipts before the switch stay on 1010"
    );
    let t = check_books(&mut kamal, &base, end, "card payments", Expect::default()).await;
    assert_eq!((t.get("1010"), t.get("1011")), (dec("525.00"), dec("3675.00")));

    // --- Phase 2: Stripe's balance: three charges with their fees and a payout ---------------------------------------
    let charge = |n: u32, amount: i64, fee: i64| {
        json!({ "id": format!("txn_{n}"), "object": "balance_transaction",
        "type": "charge", "amount": amount, "fee": fee, "net": amount - fee, "currency": "aed", "created": at("2026-11-12") + n as i64,
        "source": { "id": format!("ch_{n}"), "object": "charge", "payment_intent": format!("pi_{n}") } })
    };
    {
        let mut b = balance.lock().unwrap();
        // Before the switch date: never read (its receipt is on 1010).
        b.push(json!({ "id": "txn_0", "type": "charge", "amount": 52_500, "fee": 1_600, "currency": "aed", "created": at("2026-11-05"),
                       "source": { "id": "ch_0", "payment_intent": "pi_0" } }));
        b.extend([charge(1, 105_000, 3_300), charge(2, 157_500, 4_600), charge(3, 105_000, 3_300)]);
        b.push(json!({ "id": "txn_4", "type": "payout", "amount": -356_300, "fee": 0, "currency": "aed", "created": at("2026-11-14"),
                       "source": { "id": "po_1", "object": "payout" } }));
    }
    let synced = kamal.post(&co.p("payments/balance-sync"), json!({})).await;
    assert_eq!((synced["imported"].as_i64(), synced["fees"].as_i64()), (Some(7), Some(3)), "{synced}");
    assert_eq!(synced["balance"], "3563.00");
    let overview = kamal.get(&format!("{bank}/accounts")).await;
    let comparison =
        &overview["accounts"].as_array().unwrap().iter().find(|a| a["id"] == stripe_id).unwrap()["comparison"];
    assert_eq!(comparison["ok"], true, "{comparison}");
    let close = kamal.get(&co.p(&format!("close/{}", today))).await;
    assert!(close["checks"].as_array().unwrap().iter().any(|c| c["key"] == "stripe_balance" && c["ok"] == true));
    let prior = kamal.get(&co.p(&format!("close/{end}"))).await;
    assert!(prior["checks"].as_array().unwrap().iter().any(|c| c["key"] == "stripe_balance"
        && c["ok"] == false
        && c["blocking"] == false
        && c["comparison"]["provider"].is_null()));
    let lines = kamal.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let status = |s: &str| lines["items"].as_array().unwrap().iter().filter(|l| l["status"] == s).count();
    assert_eq!(
        (status("matched"), status("unmatched")),
        (6, 1),
        "charges and fees reconciled, the payout waits: {lines}"
    );
    let t = check_books(&mut kamal, &base, end, "Stripe balance read", Expect::default()).await;
    assert_eq!((t.get("1011"), t.get("7100")), (dec("3563.00"), dec("112.00")), "gross less fees, as Stripe's balance");
    // Read again: nothing twice.
    let again = kamal.post(&co.p("payments/balance-sync"), json!({})).await;
    assert_eq!(again["imported"], 0, "{again}");
    assert_eq!(check_books(&mut kamal, &base, end, "read twice", Expect::default()).await.get("7100"), dec("112.00"));

    // --- Phase 3: the bank statement: the old payout on its receipt, the new one a transfer from the clearing account -
    let csv = "Date,Description,Reference,Amount,Balance\n\
               2026-11-07,STRIPE PAYOUT pi_0,PO-0,525.00,525.00\n\
               2026-11-15,STRIPE PAYOUT,PO-1,3563.00,4088.00\n\
               2026-11-24,CHEQUE DEPOSIT,DEP-1,2100.00,6188.00\n";
    co.owner.post(&format!("{bank}/accounts/{enbd_id}/import"), json!({ "content": csv })).await;
    let lines = kamal.get(&format!("{bank}/transactions?account_id={enbd_id}")).await;
    let by_ref = |r: &str| lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == r).unwrap().clone();
    let line = |r: &str| id(&by_ref(r));
    // The old payout names its payment intent: the import's automation matched it to the receipt on 1010.
    assert_eq!(
        (by_ref("PO-0")["status"].as_str(), by_ref("PO-0")["links"][0]["kind"].as_str()),
        (Some("matched"), Some("payment"))
    );
    let sugg = kamal.get(&format!("{bank}/transactions/{}/suggestions", line("PO-1"))).await;
    assert_eq!(sugg[0]["kind"], "transfer", "{sugg}");
    let link = json!({ "kind": "transfer", "id": sugg[0]["id"] });
    kamal.post(&format!("{bank}/transactions/{}/match", line("PO-1")), json!({ "links": [link] })).await;
    let payout = kamal.get(&format!("{bank}/transactions?account_id={stripe_id}&status=categorised")).await;
    assert_eq!(payout["items"][0]["account"], "1010", "both legs of the payout: {payout}");
    assert_eq!(payout["items"][0]["transfer_peer"], by_ref("PO-1")["id"]);
    let books = check_books(&mut kamal, &base, end, "payout matched to the bank", Expect::default()).await;
    assert_eq!((books.get("1010"), books.get("1011")), (dec("4088.00"), Decimal::ZERO));

    let close = kamal.get(&co.p(&format!("close/{today}"))).await;
    let check = close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "stripe_balance").unwrap();
    assert_eq!(check["ok"], false);
    assert_eq!(check["comparison"]["difference"], "3563.00");
    // --- Phase 4: two cheques received into undeposited funds, deposited together (B064) ----------------------------
    let mut cheques = Vec::new();
    for (n, day) in [(1, "2026-11-20"), (2, "2026-11-21")] {
        let draft = kamal
            .post(
                &co.p("invoices"),
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-11-18", "currency": "AED",
                        "payment_means": "20", "transaction_flags": "00000000",
                        "lines": [{ "description": "Bulk order", "item_type": "G", "quantity": "1", "unit_code": "H87",
                                    "unit_price": "1000", "tax_category": "S" }] }),
            )
            .await;
        let inv = kamal.post(&co.p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
        kamal
            .post(&co.p(&format!("invoices/{}/payments", id(&inv))),
                  json!({ "date": day, "amount": "1050", "method": "20", "reference": format!("CHQ {n}"), "account": "1170" }))
            .await;
        cheques.push(id(&inv));
    }
    let t = check_books(&mut kamal, &base, "2026-11-23", "cheques in hand", Expect::default()).await;
    assert_eq!(t.get("1170"), dec("2100.00"));
    let sugg = kamal.get(&format!("{bank}/transactions/{}/suggestions", line("DEP-1"))).await;
    let set =
        sugg.as_array().unwrap().iter().find(|s| s["links"].is_array()).unwrap_or_else(|| panic!("{sugg}")).clone();
    kamal.post(&format!("{bank}/transactions/{}/match", line("DEP-1")), json!({ "links": set["links"] })).await;

    // The month: Stripe's account at zero, the bank as its statement, the return as the ledger.
    let t = check_books(&mut kamal, &base, end, "November reconciled", Expect::default()).await;
    assert_eq!((t.get("1011"), t.get("1170"), t.get("7100")), (Decimal::ZERO, Decimal::ZERO, dec("112.00")));
    check_bank(&mut kamal, &base, &enbd_id, end, dec("6188.00"), "November statement").await;
    let f = check_vat(&mut kamal, &base, "2026-11-01", end, "November VAT").await;
    assert_eq!(vat_box(&f, "3"), (dec("112.00"), dec("5.60"), Decimal::ZERO), "Stripe's fees under the reverse charge");
    assert_eq!(vat_box(&f, "10").1, dec("5.60"));
    assert_eq!(vat_box(&f, "1b").1, dec("300.00"), "4,000 card sales and 2,000 by cheque");

    // --- Phase 5: a credit note refunds a card payment through Stripe: out of Stripe's balance, the fee kept -------
    let sold = co.p(&format!("invoices/{}", invoices[1]));
    let receipt = id(&kamal.get(&sold).await["payments"][0]);
    let cn = kamal.post(&format!("{sold}/credit-note"), json!({})).await;
    let cn = kamal.post(&co.p(&format!("invoices/{}/issue", id(&cn))), json!({})).await;
    let refunded = kamal
        .post(&co.p(&format!("invoices/{}/refunds", id(&cn))), json!({ "payment_id": receipt, "amount": "1050" }))
        .await;
    assert_eq!(refunded["payments"][0]["account"], "1011", "paid back from the Stripe account: {refunded}");
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let refund = json!({ "id": "txn_5", "type": "refund", "amount": -105_000, "fee": 0, "currency": "aed",
                         "created": now - 60, "source": { "id": "re_1", "object": "refund" } });
    balance.lock().unwrap().push(refund);
    assert_eq!(kamal.post(&co.p("payments/balance-sync"), json!({})).await["imported"], 1);
    let lines = kamal.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let line = lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == "re_1").cloned().unwrap();
    assert_eq!(
        (line["status"].as_str(), line["links"][0]["kind"].as_str()),
        (Some("matched"), Some("payment")),
        "the refund line reconciled with the refund recorded on the credit note: {line}"
    );
    let t = check_books(&mut kamal, &base, &today, "refunded through Stripe", Expect::default()).await;
    assert_eq!((t.get("1011"), t.get("7100")), (dec("-1050.00"), dec("112.00")), "Stripe's balance less the refund");

    // --- Phase 6: without the TRN given to Stripe its fees carry 5% VAT, recovered only with its tax invoice ---------
    let settings = |tax_invoice: bool| {
        json!({ "name": "Stripe balance", "kind": "clearing", "provider": "stripe", "fee_vat": "standard",
                "fee_tax_invoice": tax_invoice, "opening_date": "2026-11-10" })
    };
    for (n, tax_invoice) in [(6, true), (7, false)] {
        co.owner.put(&format!("{bank}/accounts/{stripe_id}"), settings(tax_invoice)).await;
        let fee = json!({ "id": format!("txn_{n}"), "type": "stripe_fee", "amount": -3_465, "fee": 0, "currency": "aed",
                          "created": now - 50 + n, "source": null });
        balance.lock().unwrap().push(fee);
        assert_eq!(kamal.post(&co.p("payments/balance-sync"), json!({})).await["fees"], 1, "Stripe's own fee {n}");
    }
    let lines = kamal.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let fee = lines["items"].as_array().unwrap().iter().find(|l| l["description"] == "Stripe fee stripe_fee").unwrap();
    let reset = format!("{bank}/transactions/{}/reset", id(fee));
    assert_eq!(kamal.post(&reset, json!({ "created_document": "keep" })).await["status"], "unmatched");
    assert_eq!(kamal.post(&co.p("payments/balance-sync"), json!({})).await["fees"], 0);
    let synced = kamal.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let rematched = synced["items"].as_array().unwrap().iter().find(|l| l["id"] == fee["id"]).unwrap();
    assert_eq!(rematched["links"][0]["id"], fee["links"][0]["id"]);
    let after = check_books(&mut kamal, &base, &today, "Stripe fees with VAT", Expect::default()).await;
    assert_eq!(after.get("1300") - t.get("1300"), dec("1.65"), "5% of 33.00, with the tax invoice only");
    assert_eq!(after.get("7100") - t.get("7100"), dec("67.65"), "33.00, and 34.65 whose VAT is not recovered");

    // A dispute changes neither the original invoice nor its VAT: money out to 7900, its reversal (money in) takes it
    // back, whether Stripe reports it as an adjustment or as a dispute and its reversal.
    co.owner.put(&format!("{bank}/accounts/{stripe_id}"), settings(true)).await;
    for (n, sign, kind) in
        [(8, 1, "adjustment"), (9, -1, "adjustment"), (10, 1, "dispute"), (11, -1, "dispute_reversal")]
    {
        balance.lock().unwrap().push(json!({"id":format!("txn_{n}"),"type":kind,"source":{"id":format!("dp_{}", n / 10 + 1),"object":"dispute"},"currency":"aed","created":now-50+n,"amount":-105001*sign,"fee":1050*sign}));
        let sync = kamal.post(&co.p("payments/balance-sync"), json!({})).await;
        assert_eq!((sync["disputes"].as_i64(), sync["fees"].as_i64()), (Some(1), Some(1)), "{kind}: {sync}");
        let disputed = check_books(&mut kamal, &base, &today, "disputed charge", Expect::default()).await;
        let multiplier = Decimal::from(if sign == 1 { 1 } else { 0 });
        for (code, amount) in
            [("1011", "-1060.51"), ("7900", "1050.01"), ("7100", "10"), ("1300", "0.50"), ("2100", "0")]
        {
            assert_eq!(disputed.get(code) - after.get(code), dec(amount) * multiplier, "{code}");
        }
    }

    // A chargeback of a card payment recorded on an invoice (the dispute names its payment intent) reopens it: the
    // customer owes it again (1100) and the money left the Stripe account; undone with its line; a dispute won pays it
    // again. Sales, VAT and 7900 do not move.
    let before = check_books(&mut kamal, &base, &today, "before the chargeback", Expect::default()).await;
    let sold = co.p(&format!("invoices/{}", invoices[2]));
    let dispute = |n: i64, kind: &str, amount: i64| {
        json!({"id":format!("txn_{n}"),"type":kind,"source":{"id":"dp_3","object":"dispute","charge":"ch_2",
               "payment_intent":"pi_2"},"currency":"aed","created":now-50+n,"amount":amount,"fee":0})
    };
    balance.lock().unwrap().push(dispute(12, "dispute", -157_500));
    assert_eq!(kamal.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 1);
    let owed = |books: &Tb| (books.get("1100") - before.get("1100"), books.get("1011") - before.get("1011"));
    let lost = check_books(&mut kamal, &base, &today, "chargeback", Expect::default()).await;
    assert_eq!(owed(&lost), (dec("1575.00"), dec("-1575.00")));
    for code in ["4000", "2100", "7900"] {
        assert_eq!(lost.get(code), before.get(code), "{code}");
    }
    let inv = kamal.get(&sold).await;
    assert_eq!((d(&inv["totals"]["due"]), inv["payments"][1]["amount"].as_str()), (dec("1575.00"), Some("-1575.00")));
    let lines = kamal.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let line = lines["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["description"] == "Stripe dispute" && l["reference"] == "pi_2")
        .cloned()
        .unwrap();
    assert_eq!(
        (line["status"].as_str(), line["links"][0]["id"].as_str()),
        (Some("matched"), Some(invoices[2].as_str()))
    );
    // Undone with its line, booked again by the next read.
    kamal.post(&format!("{bank}/transactions/{}/reset", id(&line)), json!({})).await;
    assert_eq!(d(&kamal.get(&sold).await["totals"]["due"]), Decimal::ZERO);
    assert_eq!(kamal.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 1);
    assert_eq!(d(&kamal.get(&sold).await["totals"]["due"]), dec("1575.00"));
    balance.lock().unwrap().push(dispute(13, "dispute_reversal", 157_500));
    assert_eq!(kamal.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 1);
    let won = check_books(&mut kamal, &base, &today, "dispute won", Expect::default()).await;
    assert_eq!(owed(&won), (Decimal::ZERO, Decimal::ZERO));
    assert_eq!(d(&kamal.get(&sold).await["totals"]["due"]), Decimal::ZERO);

    // Never more than the charge paid: a dispute won again, or a chargeback beyond the charge, is left for review and
    // the invoice and the books stay as they were.
    balance.lock().unwrap().push(dispute(14, "dispute_reversal", 157_500));
    balance.lock().unwrap().push(dispute(15, "dispute", -200_000));
    assert_eq!(kamal.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 0);
    assert_eq!(d(&kamal.get(&sold).await["totals"]["due"]), Decimal::ZERO);
    let lines = kamal.get(&format!("{bank}/transactions?account_id={stripe_id}&status=unmatched")).await;
    let review = lines["items"].as_array().unwrap().iter().filter(|l| l["reference"] == "pi_2").count();
    assert_eq!(review, 2, "{lines}");
    let kept = check_books(&mut kamal, &base, &today, "disputes beyond the charge", Expect::default()).await;
    assert_eq!(owed(&kept), (Decimal::ZERO, Decimal::ZERO));
}

#[tokio::test]
async fn pos_card_payout_clears_after_provider_fee() {
    let Some(mut co) = Co::start("Aisha", profile("Souk Card LLC", "سوق أونلاين ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |s: &str| format!("{base}/{s}");
    let u = &mut co.owner;
    let day = today().to_string();
    let bank = id(&u.post(&p("bank/accounts"), json!({"name":"Current"})).await);
    let card=id(&u.post(&p("bank/accounts"),json!({"name":"Acquirer","kind":"clearing","provider":"pos","opening_date":day,"fee_vat":"standard","fee_tax_invoice":true})).await);
    let item=id(&u.post(&p("items"),json!({"name":"Consulting","item_type":"S","unit_code":"C62","price":"100","currency":"AED","tax_category":"S"})).await);
    u.post(&p("pos/sessions"), json!({"float":"0","register":"Shop"})).await;
    u.post(&p("pos/sales"),json!({"lines":[{"item_id":item,"quantity":"1"}],"payments":[{"method":"card","amount":"105","reference":"CARD1234"}]})).await;
    assert_eq!(tb(u, &base, &day).await.get("1011"), dec("105"));
    let import = |id: &str| p(&format!("bank/accounts/{id}/import"));
    u.post(&import(&card),json!({"content":format!("Date,Description,Reference,Amount\n{day},Provider charge,CARD1234,105.00\n{day},Provider fee,FEE1234,-1.05\n{day},Provider payout,PO1234,-103.95\n")})).await;
    u.post(
        &import(&bank),
        json!({"content":format!("Date,Description,Reference,Amount\n{day},Card payout,PO1234,103.95\n")}),
    )
    .await;
    let lines = u.get(&p(&format!("bank/transactions?account_id={bank}"))).await;
    let tx = p(&format!("bank/transactions/{}", id(&lines["items"][0])));
    let picks = u.get(&format!("{tx}/suggestions")).await;
    let pick = picks.as_array().unwrap().iter().find(|x| x["kind"] == "transfer").unwrap();
    u.post(&format!("{tx}/match"), json!({"links":[{"kind":"transfer","id":pick["id"]}]})).await;
    let t = check_books(u, &base, &day, "POS payout", Expect::default()).await;
    assert_eq!(
        (t.get("1011"), t.get("1010"), t.get("7100"), t.get("1300")),
        (dec("0"), dec("103.95"), dec("1"), dec("0.05"))
    );
}

#[tokio::test]
async fn earlier_stripe_opening_backfills_once() {
    let balance = Arc::new(Mutex::new(vec![
        json!({"id":"txn_prior","type":"stripe_fee","amount":-3300,"fee":0,"currency":"aed","created":at("2026-11-05")}),
    ]));
    let stripe = fake_stripe(Arc::new(Mutex::new(Vec::new())), balance).await;
    let Some(mut co) = Co::start_with(
        "Layla",
        profile("Souk Online LLC", "سوق أونلاين ذ.م.م", "100123456700003"),
        |cfg| cfg.stripe_api_url = stripe,
    )
    .await
    else {
        return;
    };
    co.owner.put(&co.p("payment-settings"), json!({ "provider": "stripe", "secret_key": "rk_test_123" })).await;
    let account = |date: &str| json!({"name":"Stripe","kind":"clearing","provider":"stripe","opening_date":date});
    let id = id(&co.owner.post(&co.p("bank/accounts"), account("2026-11-10")).await);
    let sync = co.p("payments/balance-sync");
    assert_eq!(co.owner.post(&sync, json!({})).await["imported"], 0);
    co.owner.put(&co.p(&format!("bank/accounts/{id}")), account("2026-11-05")).await;
    assert_eq!(co.owner.post(&sync, json!({})).await["imported"], 1);
    assert_eq!(co.owner.post(&sync, json!({})).await["imported"], 0);
}

/// Stripe disputes against card receipts recorded on invoices (B062). A chargeback and the dispute won after it, read
/// together, are booked in their order, so the invoice ends paid; the chargeback cannot be undone under the dispute
/// won (the invoice would be paid twice and its excess offered for refund) until that line is undone first. A
/// chargeback of a charge whose overpayment was already refunded is left for review: booked, the invoice would show
/// paid while the customer owes it. The books balance throughout.
#[tokio::test]
async fn stripe_disputes_follow_their_charges() {
    let (paid, balance) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let stripe = fake_stripe(paid.clone(), balance.clone()).await;
    let Some(mut co) = Co::start_with(
        "Layla Haddad",
        profile("Souk Online LLC", "سوق أونلاين ذ.م.م", "100123456700003"),
        |cfg| {
            cfg.stripe_api_url = stripe;
            cfg.plugins.key = None;
        },
    )
    .await
    else {
        return;
    };
    let base = co.base.clone();
    let bank = co.p("bank");
    let now = today();
    let ago = |n: i64| (now - time::Duration::days(n)).to_string();
    let end = now.to_string();
    co.owner.put(&co.p("payment-settings"), json!({ "provider": "stripe", "secret_key": "rk_test_123" })).await;
    let clearing = json!({ "name": "Stripe balance", "kind": "clearing", "provider": "stripe", "fee_vat": "reverse_charge",
                           "opening_date": ago(20) });
    let stripe_id = id(&co.owner.post(&format!("{bank}/accounts"), clearing).await);
    let customer = co
        .owner
        .post(&co.p("customers"), json!({ "kind": "individual", "name": "Web shop customers", "address": { "street": "Online", "city": "Dubai", "country": "AE", "emirate": "DXB" } }))
        .await;
    let mut invoices = Vec::new();
    for n in 0..2 {
        let draft = co
            .owner
            .post(
                &co.p("invoices"),
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": ago(15), "currency": "AED",
                        "payment_means": "54", "transaction_flags": "00000000",
                        "lines": [{ "description": format!("Order {n}"), "item_type": "G", "quantity": "1", "unit_code": "H87",
                                    "unit_price": "100", "tax_category": "S" }] }),
            )
            .await;
        let inv = co.owner.post(&co.p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
        co.owner.post(&co.p(&format!("invoices/{}/payment-link", id(&inv))), json!({})).await;
        invoices.push(co.p(&format!("invoices/{}", id(&inv))));
    }
    // The first invoice paid once; the second twice through its link (the customer paid again).
    for (n, (link, intent)) in [("plink_1", "pi_a"), ("plink_2", "pi_b"), ("plink_2", "pi_c")].iter().enumerate() {
        paid.lock().unwrap().push(json!({ "id": format!("cs_{n}"), "payment_link": link, "payment_status": "paid",
            "status": "complete", "amount_total": 10_500, "currency": "aed", "payment_intent": intent,
            "created": at(&ago(12)) + n as i64 }));
    }
    co.owner
        .post(
            &co.p("automation-rules"),
            json!({"name":"Paid in full","object":"invoice","event":"paid",
        "actions":[{"kind":"task","text":"Send receipt"}]}),
        )
        .await;
    assert_eq!(co.owner.post(&co.p("payments/sync"), json!({})).await["recorded"], 3);
    // The second invoice's extra payment is refunded as an overpayment.
    let inv = co.owner.get(&invoices[1]).await;
    assert_eq!(d(&inv["totals"]["paid"]), dec("210.00"), "{inv}");
    let extra = inv["payments"].as_array().unwrap().iter().find(|p| p["reference"] == "pi_c").unwrap()["id"].clone();
    co.owner.post(&format!("{}/refunds", invoices[1]), json!({ "payment_id": extra, "amount": "105" })).await;
    let before = check_books(&mut co.owner, &base, &end, "card payments", Expect::default()).await;
    let due = async |co: &mut Co, inv: &str| d(&co.owner.get(inv).await["totals"]["due"]);

    // A chargeback on day 10 and the dispute won on day 5, read by one sync: both booked, oldest first.
    let dispute = |n: i64, kind: &str, amount: i64, intent: &str, day: &str| {
        json!({"id":format!("txn_d{n}"),"type":kind,"source":{"id":format!("dp_{intent}"),"object":"dispute",
               "payment_intent":intent},"currency":"aed","created":at(day) + n,"amount":amount,"fee":0})
    };
    {
        let mut b = balance.lock().unwrap();
        b.push(dispute(1, "dispute", -10_500, "pi_a", &ago(10)));
        b.push(dispute(2, "dispute_reversal", 10_500, "pi_a", &ago(5)));
    }
    assert_eq!(co.owner.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 2);
    assert_eq!(due(&mut co, &invoices[0]).await, Decimal::ZERO, "taken back and paid again");
    // The first invoice was settled twice. The second had two receipts in one sync.
    let mut settlements = Vec::new();
    for path in &invoices {
        settlements.push(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM automation_events WHERE record_id=$1::uuid AND event='paid'",
            )
            .bind(path.rsplit('/').next().unwrap())
            .fetch_one(&co.db)
            .await
            .unwrap(),
        );
    }
    assert_eq!(settlements, [2, 1]);
    let won = check_books(&mut co.owner, &base, &end, "dispute won", Expect::default()).await;
    assert_eq!((won.get("1100"), won.get("1011")), (before.get("1100"), before.get("1011")));

    // Undone out of order: refused; the dispute won first, then the chargeback; read again, both again.
    let lines = co.owner.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let line = |amount: &str| {
        let l = lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == amount && l["reference"] == "pi_a");
        format!("{bank}/transactions/{}/reset", id(l.unwrap_or_else(|| panic!("{lines}"))))
    };
    let err = co.owner.fails(axum::http::StatusCode::CONFLICT, "POST", &line("-105.00"), None).await;
    assert_eq!(err["error"], "dispute_order");
    assert_eq!(due(&mut co, &invoices[0]).await, Decimal::ZERO);
    co.owner.post(&line("105.00"), json!({})).await;
    assert_eq!(due(&mut co, &invoices[0]).await, dec("105.00"));
    co.owner.post(&line("-105.00"), json!({})).await;
    assert_eq!(due(&mut co, &invoices[0]).await, Decimal::ZERO);
    assert_eq!(co.owner.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 2);
    assert_eq!(due(&mut co, &invoices[0]).await, Decimal::ZERO);
    let again = check_books(&mut co.owner, &base, &end, "undone and booked again", Expect::default()).await;
    assert_eq!(again.get("1100"), won.get("1100"));

    // The second invoice's first charge is disputed after its overpayment was refunded.
    let mut late = dispute(3, "dispute", -10_500, "pi_b", &ago(1));
    late["created"] = json!(time::OffsetDateTime::now_utc().unix_timestamp() - 60); // within the hour read again
    balance.lock().unwrap().push(late);
    assert_eq!(co.owner.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 0);
    let lines = co.owner.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let left = lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == "pi_b").unwrap();
    assert_eq!(left["status"], "unmatched", "left for review: {left}");
    assert_eq!(co.owner.get(&invoices[1]).await["payments"].as_array().unwrap().len(), 2);
    check_books(&mut co.owner, &base, &end, "chargeback left for review", Expect::default()).await;

    // The dispute won for that charge cannot be booked before its chargeback: it stays for review too, never matched
    // as the charge's own receipt (no charge line reconciled it), by the automation or by hand.
    let mut won = dispute(4, "dispute_reversal", 10_500, "pi_b", &ago(1));
    won["created"] = json!(time::OffsetDateTime::now_utc().unix_timestamp() - 30);
    balance.lock().unwrap().push(won);
    assert_eq!(co.owner.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 0);
    let lines = co.owner.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let won = lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == "pi_b" && l["amount"] == "105.00");
    let won = won.unwrap_or_else(|| panic!("{lines}")).clone();
    assert_eq!(won["status"], "unmatched", "left for review: {won}");
    let inv = co.owner.get(&invoices[1]).await;
    let receipt = inv["payments"].as_array().unwrap().iter().find(|p| p["reference"] == "pi_b").unwrap()["id"].clone();
    let links = json!({ "links": [{ "kind": "payment", "id": inv["id"], "payment_id": receipt }] });
    let path = format!("{bank}/transactions/{}/match", id(&won));
    let err = co.owner.fails(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(links)).await;
    assert_eq!(err["fields"]["links"], "payment_not_matchable");
    check_books(&mut co.owner, &base, &end, "dispute won left for review", Expect::default()).await;

    // A third charge taken back; its chargeback's reset has read the invoice when the dispute is won and booked: the
    // reset reads the invoice again and stops, never leaving the charge paid twice.
    let draft = co
        .owner
        .post(
            &co.p("invoices"),
            json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": ago(15), "currency": "AED",
                    "payment_means": "54", "transaction_flags": "00000000",
                    "lines": [{ "description": "Order 2", "item_type": "G", "quantity": "1", "unit_code": "H87",
                                "unit_price": "100", "tax_category": "S" }] }),
        )
        .await;
    let inv = co.owner.post(&co.p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
    co.owner.post(&co.p(&format!("invoices/{}/payment-link", id(&inv))), json!({})).await;
    let third = co.p(&format!("invoices/{}", id(&inv)));
    paid.lock().unwrap().push(json!({ "id": "cs_9", "payment_link": "plink_3", "payment_status": "paid",
        "status": "complete", "amount_total": 10_500, "currency": "aed", "payment_intent": "pi_d",
        "created": at(&ago(12)) + 9 }));
    paid.lock().unwrap().push(json!({ "id": "cs_10", "payment_link": "plink_3", "payment_status": "paid",
        "status": "complete", "amount_total": 10_500, "currency": "aed", "payment_intent": "pi_e",
        "created": at(&ago(11)) }));
    assert_eq!(co.owner.post(&co.p("payments/sync"), json!({})).await["recorded"], 2);
    // Taking back just the excess leaves the first receipt earned.
    let before = tb_basis(&mut co.owner, &base, &end, "cash").await;
    let mut excess = dispute(7, "dispute", -10_500, "pi_e", &ago(1));
    excess["created"] = json!(time::OffsetDateTime::now_utc().unix_timestamp() - 40);
    balance.lock().unwrap().push(excess);
    assert_eq!(co.owner.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 1);
    let after = tb_basis(&mut co.owner, &base, &end, "cash").await;
    assert_eq!(after.get("4000"), before.get("4000"));
    assert_eq!(after.get("2100"), before.get("2100"));
    assert_eq!(after.get("1100"), before.get("1100") + dec("105"));
    // An upgrade after today's books were closed leaves that historical cash report unchanged.
    sqlx::query("UPDATE companies SET ledger_rules_from = $2 WHERE id = $1::text::uuid")
        .bind(&co.cid)
        .bind(now.next_day().unwrap())
        .execute(&co.db)
        .await
        .unwrap();
    assert_eq!(tb_basis(&mut co.owner, &base, &end, "cash").await.get("4000"), before.get("4000") + dec("100"));
    sqlx::query("UPDATE companies SET ledger_rules_from = $2 WHERE id = $1::text::uuid")
        .bind(&co.cid)
        .bind(now)
        .execute(&co.db)
        .await
        .unwrap();
    assert_eq!(tb_basis(&mut co.owner, &base, &end, "cash").await.get("4000"), before.get("4000"));
    let recent = |n: i64, kind: &str, amount: i64| {
        let mut line = dispute(n, kind, amount, "pi_d", &ago(1));
        line["created"] = json!(time::OffsetDateTime::now_utc().unix_timestamp() - 40 + n);
        line
    };
    balance.lock().unwrap().push(recent(5, "dispute", -10_500));
    assert_eq!(co.owner.post(&co.p("payments/balance-sync"), json!({})).await["disputes"], 1);
    assert_eq!(due(&mut co, &third).await, dec("105.00"));
    let lines = co.owner.get(&format!("{bank}/transactions?account_id={stripe_id}")).await;
    let taken = lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == "pi_d").unwrap();
    let reset = format!("{bank}/transactions/{}/reset", id(taken));
    // The reset is held after reading the invoice for its removal (the till's records locked).
    let mut gate = co.db.begin().await.unwrap();
    // On a busy machine the steps below can take longer than a transaction may rest.
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0").execute(&mut *gate).await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *gate).await.unwrap();
    crate::common::lock_table(&mut gate, "LOCK TABLE pos_sales IN ACCESS EXCLUSIVE MODE").await;
    let mut tab = co.owner.b.clone();
    let resetting = tokio::spawn(async move { tab.call("POST", &reset, None).await });
    let mut held = false;
    for _ in 0..500 {
        held = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) \
             AND strpos(query, 'SELECT EXISTS (SELECT 1 FROM pos_sales WHERE invoice_id') > 0)",
        )
        .bind(holder)
        .fetch_one(&co.db)
        .await
        .unwrap();
        if held {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(held, "the reset never reached the removal");
    balance.lock().unwrap().push(recent(6, "dispute_reversal", 10_500));
    // The dispute won is recorded meanwhile; the sync's own last write (its cursor, under the company row) waits for the
    // reset, which holds that row shared until its line is saved.
    let (mut tab, sync) = (co.owner.b.clone(), co.p("payments/balance-sync"));
    let syncing = tokio::spawn(async move { tab.call("POST", &sync, Some(json!({}))).await });
    let mut won = false;
    for _ in 0..1500 {
        won = due(&mut co, &third).await.is_zero();
        if won {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(won, "the dispute won was not recorded while the reset was held");
    gate.commit().await.unwrap();
    let (status, synced) = syncing.await.unwrap();
    assert_eq!((status, synced["disputes"].as_u64()), (axum::http::StatusCode::OK, Some(1)), "{synced}");
    let (status, err) = resetting.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (axum::http::StatusCode::CONFLICT, Some("dispute_order")), "{err}");
    assert_eq!(due(&mut co, &third).await, Decimal::ZERO, "paid once: the charge, taken back and won back");
    check_books(&mut co.owner, &base, &end, "chargeback reset refused under a dispute won", Expect::default()).await;
}
