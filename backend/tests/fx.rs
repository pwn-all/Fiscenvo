//! Exchange rates (docs/FX-RATES.md) against a fake provider serving recorded answers: the Central Bank's
//! rate for VAT, the previous business day for a weekend, the cache, a provider error, a keyed provider whose
//! key is missing, rejected or set, rates pre-filled and recorded on invoices and expenses, project figures in
//! another currency, and who may read what.
//! `DATABASE_URL_TEST=postgres://… cargo test --test fx`; the live checks: `cargo test --test fx -- --ignored`.
mod common;

use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";
/// Days the fake Central Bank published (2019-03-16/17 are a weekend; 2019-06-05 it fails).
const PUBLISHED: &[&str] = &["2019-03-13", "2019-03-14", "2019-03-15", "2019-06-04"];
const GOOD_KEY: &str = "good-key-1234567";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fx").join(name))
        .unwrap()
}

/// The Central Bank's page and Open Exchange Rates, as recorded, for any date; every request is noted.
async fn fake_fx() -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (s1, s2) = (seen.clone(), seen.clone());
    let router = axum::Router::new()
        .route(
            "/umbraco/Surface/Exchange/GetExchangeRateAllCurrencyDate",
            get(move |Query(q): Query<std::collections::HashMap<String, String>>| {
                let date = q.get("dateTime").cloned().unwrap_or_default();
                s1.lock().unwrap().push(format!("cbuae {date}"));
                async move {
                    if date == "2019-06-05" {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "maintenance").into_response();
                    }
                    let Some(day) =
                        PUBLISHED.contains(&date.as_str()).then(|| fiscenvo::validate::parse_date(&date)).flatten()
                    else {
                        return Html(fixture("cbuae-no-data.html")).into_response();
                    };
                    let stamp = day
                        .format(time::macros::format_description!("[day padding:none] [month repr:long] [year]"))
                        .unwrap();
                    Html(fixture("cbuae-2026-12-10.html").replace("10 December 2026", &stamp)).into_response()
                }
            }),
        )
        .route(
            "/api/historical/{file}",
            get(move |Path(file): Path<String>, headers: HeaderMap| {
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                s2.lock().unwrap().push(format!("oxr {file}"));
                async move {
                    if auth == format!("Token {GOOD_KEY}") {
                        (StatusCode::OK, fixture("openexchangerates.json")).into_response()
                    } else {
                        (StatusCode::UNAUTHORIZED, fixture("openexchangerates-invalid-key-401.json")).into_response()
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

async fn join(owner: &mut Browser, base: &str, email: &str, role: &str, member: &mut Browser) {
    member.register("Omar", email, PW).await;
    let invite = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    member.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
}

#[tokio::test]
async fn exchange_rates() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // The cache outlives test runs: start from nothing for the days used here.
    sqlx::query("DELETE FROM fx_rates WHERE provider = 'cbuae' AND date BETWEEN '2019-01-01' AND '2019-12-31'")
        .execute(&db)
        .await
        .unwrap();
    let (fx_url, seen) = fake_fx().await;
    let mut cfg = test_config(url);
    cfg.fx.url = Some(fx_url);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha", &format!("fx-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let rate = |q: &str| format!("{base}/fx?{q}");
    let calls = |prefix: &str| seen.lock().unwrap().iter().filter(|s| s.starts_with(prefix)).count();

    // --- The Central Bank's rate, as published, then from the cache -------------------------------------
    let q = owner.ok("GET", &rate("currency=usd&date=2019-03-13"), None).await;
    assert_eq!(
        (q["provider"].as_str(), q["rate"].as_str(), q["rate_date"].as_str(), q["vat"].as_bool()),
        (Some("cbuae"), Some("3.6725"), Some("2019-03-13"), Some(true)),
        "{q}"
    );
    assert_eq!(calls("cbuae"), 1);
    let eur = owner.ok("GET", &rate("currency=EUR&date=2019-03-13"), None).await;
    assert_eq!(eur["rate"], "3.976719", "the same publication, from the cache");
    owner.ok("GET", &rate("currency=USD&date=2019-03-13&purpose=vat"), None).await;
    assert_eq!(calls("cbuae"), 1, "nothing fetched twice");

    // --- A weekend takes the previous business day's publication and says so ----------------------------
    let sunday = owner.ok("GET", &rate("currency=GBP&date=2019-03-17"), None).await;
    assert_eq!((sunday["rate_date"].as_str(), sunday["date"].as_str()), (Some("2019-03-15"), Some("2019-03-17")));
    assert_eq!(sunday["rate"], "4.770757");
    let asked: Vec<String> = seen.lock().unwrap().iter().skip(1).cloned().collect();
    assert_eq!(asked, ["cbuae 2019-03-17", "cbuae 2019-03-16", "cbuae 2019-03-15"]);
    owner.ok("GET", &rate("currency=USD&date=2019-03-16"), None).await;
    assert_eq!(calls("cbuae"), 4, "the empty weekend is not asked again for a while");

    // --- What cannot be had --------------------------------------------------------------------------------
    let (status, err) = owner.call("GET", &rate("currency=XAU&date=2019-03-13"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("fx_currency_unsupported")));
    let (status, err) = owner.call("GET", &rate("currency=USD&date=2019-06-05"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("fx_unavailable")), "a provider error");
    assert!(err["message"].as_str().unwrap().contains("Central Bank of the UAE"));
    // Never the day before's in its place, however often it is asked (the failure is remembered for a while): the VAT
    // of a supply is converted at the rate of its own date (Decree-Law Art. 69).
    assert_eq!(owner.ok("GET", &rate("currency=USD&date=2019-06-04"), None).await["rate_date"], "2019-06-04");
    for _ in 0..2 {
        let (status, err) = owner.call("GET", &rate("currency=USD&date=2019-06-05"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("fx_unavailable")), "{err}");
    }
    assert_eq!(calls("cbuae 2019-06-05"), 1, "not asked again at once");
    for (q, field) in
        [("currency=US", "currency"), ("currency=USD&date=13/03/2019", "date"), ("currency=USD&purpose=tax", "purpose")]
    {
        let (status, err) = owner.call("GET", &rate(q), None).await;
        assert_eq!((status, err["fields"][field].is_string()), (StatusCode::UNPROCESSABLE_ENTITY, true), "{q}: {err}");
    }

    // --- Tax documents default to the Central Bank's rate and record it -------------------------------------
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let line = json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" });
    let invoice = |rate: Option<&str>| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2019-03-14", "currency": "USD",
                "exchange_rate": rate, "payment_means": "30", "transaction_flags": "00000000", "lines": [line.clone()] })
    };
    let inv = owner.ok("POST", &format!("{base}/invoices"), Some(invoice(None))).await;
    assert_eq!(inv["exchange_rate"], "3.6725", "{inv}");
    assert_eq!(inv["fx_source"], json!({ "provider": "cbuae", "date": "2019-03-14" }));
    assert_eq!(inv["totals"]["tax_inclusive_aed"], "3856.13", "USD 1,050 at the Central Bank's rate");
    let id = inv["id"].as_str().unwrap();
    let typed = owner.ok("PUT", &format!("{base}/invoices/{id}"), Some(invoice(Some("3.7")))).await;
    assert_eq!((typed["exchange_rate"].as_str(), typed.get("fx_source")), (Some("3.7"), None), "a typed rate is kept");
    let back = owner.ok("PUT", &format!("{base}/invoices/{id}"), Some(invoice(Some("3.672500")))).await;
    assert_eq!(back["fx_source"]["date"], "2019-03-14", "the published rate, typed: recognised");

    let expense = json!({ "date": "2019-03-17", "supplier_name": "Cloud Inc", "supplier_country": "US", "description": "Hosting",
                          "category": "software", "currency": "EUR", "net_amount": "100", "vat_amount": "0",
                          "treatment": "reverse_charge", "recoverable_percent": "100" });
    let exp = owner.ok("POST", &format!("{base}/expenses"), Some(expense)).await;
    assert_eq!(exp["exchange_rate"], "3.976719", "{exp}");
    assert_eq!(exp["fx_source"], json!({ "provider": "cbuae", "date": "2019-03-15" }), "Sunday: Friday's publication");

    // A file's foreign purchase: its own rate, else the published one, which the check and the import name.
    let row = |number: &str, rate: Option<&str>| {
        json!({ "date": "2019-03-17", "supplier_name": "Cloud Inc", "supplier_country": "US", "description": "Hosting",
                "document_number": number, "currency": "EUR", "net_amount": "100", "treatment": "reverse_charge",
                "exchange_rate": rate, "fx_source": { "provider": "cbuae", "date": "1999-01-01" } })
    };
    let mut unknown = row("F-3", None);
    unknown["currency"] = json!("XAU");
    let import = format!("{base}/import/expenses");
    let used = json!([{ "row": 0, "currency": "EUR", "rate": "3.976719", "date": "2019-03-15" }]);
    for dry_run in [true, false] {
        let rows = json!({ "dry_run": dry_run, "rows": [row("F-1", None), row("F-2", Some("4")), unknown.clone()] });
        let r = owner.ok("POST", &import, Some(rows)).await;
        assert_eq!((r["created"]["expenses"].as_u64(), &r["rates"]), (Some(2), &used), "{r}");
        assert_eq!(r["errors"][0]["fields"]["exchange_rate"], "required", "{r}");
    }
    let all = owner.ok("GET", &format!("{base}/expenses"), None).await;
    // 100 at 3.976719 is 397.67 with 19.88 of reverse-charge VAT; at 4 it is 400.00 with 20.00.
    for (number, net, vat, source) in [
        ("F-1", "397.67", "19.88", json!({ "provider": "cbuae", "date": "2019-03-15" })),
        ("F-2", "400.00", "20.00", Value::Null),
    ] {
        let e = all.as_array().unwrap().iter().find(|e| e["document_number"] == number).unwrap();
        assert_eq!((e["totals"]["net_aed"].as_str(), e["totals"]["vat_aed"].as_str()), (Some(net), Some(vat)), "{e}");
        assert_eq!(e.get("fx_source").cloned().unwrap_or_default(), source, "{e}");
    }
    let (_, csv) = owner.call("GET", &format!("{base}/export/expenses.csv"), None).await;
    let csv = csv.as_str().unwrap();
    assert!(csv.lines().next().unwrap().contains("exchange_rate") && csv.contains("3.976719"), "{csv}");

    // A domestic purchase uses the supply's rate even when recovery belongs to the next quarter.
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES
        ('cbuae','2019-03-28','EUR','AED',4), ('cbuae','2019-04-02','EUR','AED',4.1)",
    )
    .execute(&db)
    .await
    .unwrap();
    let calendar = json!({"vat_period_months":3,"vat_first_period_start":"2019-01-01","ct_year_end_month":12});
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let domestic = json!({"date":"2019-04-02","supply_date":"2019-03-28","supplier_name":"Gulf",
        "supplier_country":"AE","supplier_trn":"100222333444003","description":"Office supplies",
        "category":"office","currency":"EUR","net_amount":"10000","vat_amount":"500",
        "treatment":"standard","recoverable_percent":"100","document_number":"G-44"});
    let bill = owner.ok("POST", &format!("{base}/expenses"), Some(domestic)).await;
    assert_eq!(bill["exchange_rate"], "4");
    assert_eq!(bill["fx_source"]["date"], "2019-03-28");
    let ret = owner.ok("GET", &format!("{base}/filings/vat/2019-04-01"), None).await;
    let nine = ret["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap();
    assert_eq!(nine["amount"], "40000.00");
    assert_eq!(nine["vat"], "2000.00");
    assert_eq!(ret["vat_accounts"]["input"]["books"], "2000.00");
    let faf = owner.ok("GET", &format!("{base}/faf/check?from=2019-04-01&to=2019-06-30"), None).await;
    assert_eq!(faf["purchases"]["vat"], "2000.00");

    // Generated tax documents use the publication for the new supply (VAT Law Art. 69).
    let mut template = invoice(Some("4"));
    template["currency"] = json!("EUR");
    let schedule = |date: &str| {
        json!({"template":template,"frequency":"monthly","start_date":date,
        "auto_issue":true,"max_runs":1})
    };
    let recurring = format!("{base}/recurring");
    let sale = owner.ok("POST", &recurring, Some(schedule("2019-03-17"))).await;
    let missing = owner.ok("POST", &recurring, Some(schedule("2019-06-05"))).await;
    let bills = format!("{base}/recurring-bills");
    let bill = owner.ok("POST", &bills, Some(json!({
        "frequency":"monthly","start_date":"2019-03-17","max_runs":1,"book":true,
        "bill":{"supply_date":"2019-03-13","supplier_name":"Gulf Paper","supplier_trn":"100222333444003","description":"Paper",
        "category":"office","currency":"EUR","exchange_rate":"4","net_amount":"1000","vat_amount":"50","treatment":"standard"}
    }))).await;
    owner.ok("POST", &format!("{base}/automation/run"), None).await;
    let detail = async |b: &mut Browser, path: &str, schedule: &Value| {
        b.ok("GET", &format!("{path}/{}", schedule["id"].as_str().unwrap()), None).await
    };
    let generated = async |b: &mut Browser, path: &str, schedule: &Value, kind: &str| {
        let run = detail(b, path, schedule).await;
        let document = run["history"][0]["document_id"].as_str().expect("document created");
        b.ok("GET", &format!("{base}/{kind}/{document}"), None).await
    };
    let issued = generated(&mut owner, &recurring, &sale, "invoices").await;
    let booked = generated(&mut owner, &bills, &bill, "expenses").await;
    assert!(booked["supply_date"].is_null(), "a recurring bill has its own date of supply");
    // No rate could be read for 5 June: the draft keeps the schedule's own rate, waits for a person, and the schedule
    // says so without stopping.
    let waiting = generated(&mut owner, &recurring, &missing, "invoices").await;
    let went_on = detail(&mut owner, &recurring, &missing).await;
    let po = owner
        .ok(
            "POST",
            &format!("{base}/purchase-orders"),
            Some(json!({
                "supplier":{"name":"Gulf Office","trn":"100222333444003"},"issue_date":"2019-03-01",
                "currency":"EUR","exchange_rate":"4","lines":[line]
            })),
        )
        .await;
    let path = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    owner.ok("POST", &format!("{path}/mark-sent"), None).await;
    let purchase =
        owner.ok("POST", &format!("{path}/bill"), Some(json!({"date":"2019-03-17","document_number":"PO-FX"}))).await;
    let docs = [&issued, &booked, &purchase["expense"]];
    assert_eq!(docs.map(|d| d["exchange_rate"].as_str()), [Some("3.976719"); 3]);
    for doc in docs {
        assert_eq!(doc["fx_source"], json!({"provider":"cbuae","date":"2019-03-15"}));
    }
    assert_eq!(issued["status"], "issued");
    assert_eq!(issued["totals"]["tax_total_aed"], "198.84");
    assert_eq!(
        (waiting["status"].as_str(), waiting["exchange_rate"].as_str(), waiting["rate_unchecked"].as_bool()),
        (Some("draft"), Some("4"), Some(true)),
        "{waiting}"
    );
    assert_eq!((went_on["paused"].as_bool(), went_on["next_run"].as_str()), (Some(false), None), "{went_on}");
    assert!(went_on["last_error"].as_str().unwrap().contains("Check the exchange rate"), "{went_on}");
    // A date of supply ahead takes today's publication, so its rate, pre-filled, is recognised.
    let today = fiscenvo::invoices::today();
    sqlx::query("INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES ('cbuae', $1, 'ISK', 'AED', 0.0266) ON CONFLICT DO NOTHING")
        .bind(today)
        .execute(&db)
        .await
        .unwrap();
    // Converting an old quote to an order today cannot make its historical rate current
    // for a deposit invoiced on the same day as the order.
    let mut estimate = invoice(Some("0.03"));
    estimate["currency"] = json!("ISK");
    let estimate = owner.ok("POST", &format!("{base}/quotes"), Some(estimate)).await;
    let quote = estimate["id"].as_str().unwrap();
    let converted = owner.ok("POST", &format!("{base}/quotes/{quote}/order"), None).await;
    let order = format!("{base}/sales-orders/{}", converted["order_id"].as_str().unwrap());
    owner.ok("POST", &format!("{order}/status"), Some(json!({"status":"confirmed"}))).await;
    let deposit = owner.ok("POST", &format!("{order}/deposit"), Some(json!({"percent":"20"}))).await;
    let path = format!("{base}/invoices/{}", deposit["invoice_id"].as_str().unwrap());
    let sale = owner.ok("GET", &path, None).await;
    assert_eq!(sale["exchange_rate"], "0.0266");
    assert_eq!(sale["fx_source"]["date"], today.to_string());
    // Cancellation reverses the old rate. The invoice that replaces it bills the same supply at its rate (VAT Law Art. 69);
    // that day belongs to an earlier VAT return, so the draft only says which it was.
    let mut previous = invoice(Some("0.03"));
    previous["currency"] = json!("ISK");
    let old = owner.ok("POST", &format!("{base}/invoices"), Some(previous)).await;
    let path = format!("{base}/invoices/{}", old["id"].as_str().unwrap());
    owner.ok("POST", &format!("{path}/issue"), Some(json!({}))).await;
    let replacement = owner.ok("POST", &format!("{path}/reissue"), Some(json!({}))).await;
    assert_eq!(replacement["credit_note"]["exchange_rate"], "0.03");
    let supplied = old["supply_date"].as_str().or(old["issue_date"].as_str());
    let draft = &replacement["draft"];
    assert_eq!((draft["supply_date"].as_str(), draft["supply_dropped"].as_str()), (None, supplied), "{draft}");
    assert_eq!(draft["exchange_rate"], "0.03");
    let mut ahead = invoice(Some("0.0266"));
    ahead["currency"] = json!("ISK");
    ahead["issue_date"] = json!((today + time::Duration::days(30)).to_string());
    let ahead = owner.ok("POST", &format!("{base}/invoices"), Some(ahead)).await;
    assert_eq!(ahead["fx_source"], json!({ "provider": "cbuae", "date": today.to_string() }), "{ahead}");
    sqlx::query("DELETE FROM fx_rates WHERE provider = 'cbuae' AND base = 'ISK'").execute(&db).await.unwrap();
    // A malformed provider address is reported without the URL, which can hold a key.
    let st = AppState::new(db.clone(), test_config(std::env::var("DATABASE_URL_TEST").unwrap()));
    let bad = st.outbound(reqwest::Method::GET, "v6.example/v6/secret-key-123/latest/USD").unwrap_err();
    assert!(!format!("{bad:?}").contains("secret-key-123"), "{bad:?}");

    // --- The company's provider for everything else: a keyed one ---------------------------------------------
    let settings = format!("{base}/fx-settings");
    let s = owner.ok("GET", &settings, None).await;
    assert_eq!(
        (s["provider"].as_str(), s["own"].as_bool(), s["ready"].as_bool()),
        (Some("cbuae"), Some(false), Some(true))
    );
    let books = owner.ok("GET", &rate("currency=USD&date=2019-03-13&purpose=books"), None).await;
    assert_eq!(books["provider"], "cbuae", "the server's default");
    let (status, err) = owner.call("PUT", &settings, Some(json!({ "provider": "openexchangerates" }))).await;
    assert_eq!(
        (status, err["fields"]["api_key"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "no key set"
    );
    let (status, err) = owner
        .call("PUT", &settings, Some(json!({ "provider": "openexchangerates", "api_key": "wrong-key-12345" })))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("fx_key_rejected")));
    let (status, err) = owner.call("PUT", &settings, Some(json!({ "provider": "nope" }))).await;
    assert_eq!((status, err["fields"]["provider"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let s = owner.ok("PUT", &settings, Some(json!({ "provider": "openexchangerates", "api_key": GOOD_KEY }))).await;
    assert_eq!(
        (s["provider"].as_str(), s["own"].as_bool(), s["has_api_key"].as_bool()),
        (Some("openexchangerates"), Some(true), Some(true))
    );
    assert!(!s.to_string().contains(GOOD_KEY), "the key is write-only");
    // Kept when saved again without it.
    owner.ok("PUT", &settings, Some(json!({ "provider": "openexchangerates" }))).await;
    let gbp = owner.ok("GET", &rate("currency=GBP&date=2019-03-13&purpose=books"), None).await;
    assert_eq!(
        (gbp["provider"].as_str(), gbp["rate"].as_str(), gbp["vat"].as_bool()),
        (Some("openexchangerates"), Some("4.755455"), Some(false))
    );
    let vat = owner.ok("GET", &rate("currency=GBP&date=2019-03-13"), None).await;
    assert_eq!(vat["provider"], "cbuae", "VAT stays with the Central Bank");
    // The bank summary values money at the provider's rate of today, not the one kept on the account (IAS 21.23(a)).
    // What was paid without saying from which account is on the first one's.
    let main = json!({ "name": "Main", "currency": "AED" });
    owner.ok("POST", &format!("{base}/bank/accounts"), Some(main)).await;
    let sterling = json!({ "name": "Sterling", "currency": "GBP", "exchange_rate": "5", "opening_balance": "100" });
    owner.ok("POST", &format!("{base}/bank/accounts"), Some(sterling)).await;
    let held = owner.ok("GET", &format!("{base}/bank/balances"), None).await;
    let amount = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    let of = |name: &str| {
        let row = held["accounts"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap();
        amount(&row["balance_aed"])
    };
    assert_eq!(of("Sterling"), "475.55".parse().unwrap(), "100 at 4.755455");
    assert_eq!(amount(&held["totals"]["bank"]), of("Main") + of("Sterling"));
    let before = calls("oxr");
    let test = owner.ok("POST", &format!("{settings}/test"), None).await;
    assert_eq!((test["provider"].as_str(), test["rate"].as_str()), (Some("openexchangerates"), Some("3.6725")));
    assert_eq!(calls("oxr"), before + 1, "the test asks the provider itself");
    // A rejected key is not taken on the strength of an earlier day in the cache.
    let yesterday = (fiscenvo::invoices::today() - time::Duration::days(1)).to_string();
    owner.ok("GET", &rate(&format!("currency=USD&date={yesterday}&purpose=books")), None).await;
    let (status, err) = owner
        .call("PUT", &settings, Some(json!({ "provider": "openexchangerates", "api_key": "wrong-key-12345" })))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("fx_key_rejected")));
    // What the key fetched is this company's alone, and the cache holds no key.
    let slots: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT provider FROM fx_rates WHERE provider LIKE 'openexchangerates%'")
            .fetch_all(&db)
            .await
            .unwrap();
    assert!(slots.contains(&format!("openexchangerates:{cid}")), "{slots:?}");
    let leaked: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_rates WHERE provider LIKE '%' || $1 || '%'")
        .bind(GOOD_KEY)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(leaked, 0);
    let setup = owner.ok("GET", &format!("{base}/setup"), None).await;
    assert_eq!(setup["steps"]["fx"], "done", "the onboarding step");

    // --- Project figures in another currency use the company's rate --------------------------
    let me = owner.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let p = owner
        .ok(
            "POST",
            &format!("{base}/projects"),
            Some(json!({ "name": "Website", "customer_id": customer["id"], "billing": "project_rate", "currency": "USD",
                         "hourly_rate": "100", "budget_amount": "1000", "members": [{ "user_id": me, "cost_rate": "150" }] })),
        )
        .await;
    let pid = p["id"].as_str().unwrap();
    owner
        .ok(
            "POST",
            &format!("{base}/time-entries"),
            Some(json!({ "project_id": pid, "date": "2019-03-13", "minutes": 60, "description": "Work" })),
        )
        .await;
    let p = owner.ok("GET", &format!("{base}/projects/{pid}"), None).await;
    // 1 h × USD 100 at 3.6725 = AED 367.25 against an AED budget of 1,000.
    assert_eq!(
        (p["figures"]["used_amount"].as_str(), p["figures"]["amount_used_percent"].as_str()),
        (Some("367.25"), Some("36.7")),
        "{p}"
    );
    assert_eq!(p["fx"]["provider"], "openexchangerates");

    // --- Who reads what: every member reads rates; the provider is the settings area, owners and admins ---------
    let mut viewer = Browser::new(&app);
    join(&mut owner, &base, &format!("viewer-{run}@falcon.ae"), "viewer", &mut viewer).await;
    viewer.ok("GET", &rate("currency=USD&date=2019-03-13"), None).await;
    let (status, _) = viewer.call("GET", &settings, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut admin = Browser::new(&app);
    join(&mut owner, &base, &format!("admin-{run}@falcon.ae"), "admin", &mut admin).await;
    let members = owner.ok("GET", &format!("{base}/members"), None).await;
    let admin_id =
        members["members"].as_array().unwrap().iter().find(|m| m["role"] == "admin").unwrap()["user_id"].clone();
    owner
        .ok(
            "PUT",
            &format!("{base}/members/{}/access", admin_id.as_str().unwrap()),
            Some(json!({ "access": { "settings": "none" } })),
        )
        .await;
    admin.ok("GET", &rate("currency=USD&date=2019-03-13"), None).await;
    let (status, err) = admin.call("GET", &settings, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
}

/// The keyless providers, live (run by hand: `cargo test --test fx -- --ignored`): today's dollar rate from
/// each, through the app's own fetch and parsers.
#[tokio::test]
#[ignore]
async fn live_keyless_providers() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.fx.url = None;
    let st = AppState::new(db.clone(), cfg);
    // Force a real fetch of the last week.
    sqlx::query("DELETE FROM fx_rates WHERE provider IN ('cbuae', 'ecb') AND date > current_date - 10")
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::fx::refresh(&st).await;
    for p in ["cbuae", "ecb"] {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT date::text, rate::text FROM fx_rates WHERE provider = $1 AND date > current_date - 10 \
             AND ((base = 'USD' AND currency = 'AED') OR (base = 'EUR' AND currency = 'USD')) ORDER BY date DESC LIMIT 1",
        )
        .bind(p)
        .fetch_all(&db)
        .await
        .unwrap();
        println!("{p}: {rows:?}");
        assert!(!rows.is_empty(), "{p}: no rate in the last week");
    }
}

/// B063: exchange differences. An open USD 1,000 invoice booked at 3.6725 revalued on 30 November at 3.68: 7.50
/// unrealised (7310) that day, reversed on 1 December; one run a day; a rate the Central Bank cannot give must be typed.
/// Paid at 3.69 on 10 December: the whole 17.50 is realised (7300). A credit note at 3.60 applied to an invoice at
/// 3.70 is accepted and its 10.00 difference booked; a USD bill paid at 3.70 costs 2.75 more. The report shows each
/// currency. Runs dated in closed books are refused, and kept.
#[tokio::test]
async fn exchange_differences() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha", &format!("fxdiff-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = owner
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
              "trn": "100765432100003", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })))
        .await;
    let usd = |date: &str, rate: &str, price: &str| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date,
        "currency": "USD", "exchange_rate": rate, "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price,
                   "tax_category": "S" }] })
    };
    let issue = async |owner: &mut Browser, body: Value| {
        let d = owner.ok("POST", &format!("{base}/invoices"), Some(body)).await;
        owner.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await
    };
    let tb = async |owner: &mut Browser, as_of: &str, code: &str| -> String {
        let tb = owner.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).cloned();
        row.map_or("0".into(), |r| {
            if r["debit"] != "0" {
                r["debit"].as_str().unwrap().to_string()
            } else {
                format!("-{}", r["credit"].as_str().unwrap())
            }
        })
    };
    let inv = issue(&mut owner, usd("2026-11-01", "3.6725", "952.38")).await;
    assert_eq!(inv["totals"]["tax_inclusive"], "1000.00");
    let runs = format!("{base}/ledger/fx-revaluations");
    // No Central Bank here (the fake answers nothing): the rate must be typed.
    let (status, err) = owner.call("POST", &runs, Some(json!({ "date": "2026-11-30" }))).await;
    assert_eq!(
        (status, err["fields"]["rates.USD"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );
    let made = owner.ok("POST", &runs, Some(json!({ "date": "2026-11-30", "rates": { "USD": "3.68" } }))).await;
    assert_eq!(made["effect"]["USD"], "7.50", "{made}");
    let (status, _) = owner.call("POST", &runs, Some(json!({ "date": "2026-11-30", "rates": { "USD": "3.7" } }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "one run a day");
    assert_eq!(tb(&mut owner, "2026-11-30", "7310").await, "-7.50");
    assert_eq!(tb(&mut owner, "2026-11-30", "1100").await, "3680.00");
    assert_eq!(tb(&mut owner, "2026-12-01", "7310").await, "0", "reversed the next day");
    // A dollar account's line is revalued once it is in the books, not while it waits to be reconciled (the receipt
    // it may be is still an open invoice, revalued there). A run's effect is derived from the books as they are.
    let dollars = owner
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.6725" })),
        )
        .await;
    let statement = json!({ "content": "Date,Description,Amount\n2026-11-20,WIRE IN,500.00\n" });
    owner
        .ok("POST", &format!("{base}/bank/accounts/{}/import", dollars["id"].as_str().unwrap()), Some(statement))
        .await;
    let lines = owner
        .ok("GET", &format!("{base}/bank/transactions?account_id={}", dollars["id"].as_str().unwrap()), None)
        .await;
    let line = format!("{base}/bank/transactions/{}", lines["items"][0]["id"].as_str().unwrap());
    let effect = async |owner: &mut Browser| owner.ok("GET", &runs, None).await[0]["effect"]["USD"].clone();
    assert_eq!(effect(&mut owner).await, "7.50", "the open invoice only");
    owner.ok("POST", &format!("{line}/categorise"), Some(json!({ "account": "3000" }))).await;
    assert_eq!(effect(&mut owner).await, "11.25", "and the 500 dollars in the books, at 3.68 instead of 3.6725");
    // A new rate of the account is for lines categorised from now on: the run restates the line from its 3.6725.
    let account = format!("{base}/bank/accounts/{}", dollars["id"].as_str().unwrap());
    owner.ok("PUT", &account, Some(json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.70" }))).await;
    assert_eq!(effect(&mut owner).await, "11.25", "the run's figures stay as they were");
    owner.ok("POST", &format!("{line}/reset"), None).await;
    assert_eq!(effect(&mut owner).await, "7.50");
    let pay = format!("{base}/invoices/{}/payments", inv["id"].as_str().unwrap());
    let typed = |rate: &str| json!({ "date": "2026-12-10", "amount": "1000", "method": "30", "rate": rate });
    let (status, err) = owner.call("POST", &pay, Some(typed("3.6900001"))).await;
    assert_eq!(
        (status, err["fields"]["rate"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_decimal")),
        "six decimals at most, as a bill's"
    );
    owner.ok("POST", &pay, Some(typed("3.69"))).await;
    assert_eq!(tb(&mut owner, "2026-12-31", "7300").await, "-17.50", "the whole difference realised");
    assert_eq!(tb(&mut owner, "2026-12-31", "1100").await, "0");

    // A credit note at 3.60 (its invoice already paid) applied to an invoice at 3.70.
    let a = issue(&mut owner, usd("2026-12-01", "3.60", "95.24")).await;
    owner
        .ok(
            "POST",
            &format!("{base}/invoices/{}/payments", a["id"].as_str().unwrap()),
            Some(json!({ "date": "2026-12-02", "amount": "100", "method": "30", "rate": "3.60" })),
        )
        .await;
    let cn = owner.ok("POST", &format!("{base}/invoices/{}/credit-note", a["id"].as_str().unwrap()), None).await;
    let cn_id = cn["id"].as_str().or(cn["invoice_id"].as_str()).unwrap().to_string();
    let mut draft = owner.ok("GET", &format!("{base}/invoices/{cn_id}"), None).await;
    draft["issue_date"] = json!("2026-12-03");
    draft["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    draft["credit_note"]["reason"] = json!("Discount agreed");
    owner.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(draft)).await;
    owner.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    let b = issue(&mut owner, usd("2026-12-04", "3.70", "95.24")).await;
    let before = tb(&mut owner, "2026-12-31", "7300").await;
    let applied = owner
        .ok(
            "POST",
            &format!("{base}/invoices/{cn_id}/apply-credit"),
            Some(json!({ "invoice_id": b["id"], "date": "2026-12-05" })),
        )
        .await;
    assert_eq!(applied["totals"]["due"], "0.00", "{applied}");
    assert_eq!(
        (before.as_str(), tb(&mut owner, "2026-12-31", "7300").await.as_str()),
        ("-17.50", "-7.50"),
        "10.00 lost"
    );
    assert_eq!(tb(&mut owner, "2026-12-31", "1100").await, "0", "both settled, nothing left in 1100");

    // A USD bill paid at 3.70 instead of its 3.6725.
    let bill = owner
        .ok("POST", &format!("{base}/expenses"), Some(json!({ "date": "2026-12-01", "supplier_name": "Cloud Co", "description": "Hosting",
              "category": "software", "currency": "USD", "exchange_rate": "3.6725", "net_amount": "100", "vat_amount": "0",
              "treatment": "out_of_scope", "due_date": "2026-12-31" })))
        .await;
    owner
        .ok(
            "POST",
            &format!("{base}/expenses/{}/payments", bill["id"].as_str().unwrap()),
            Some(json!({ "date": "2026-12-06", "amount": "100", "rate": "3.70" })),
        )
        .await;
    assert_eq!(tb(&mut owner, "2026-12-31", "7300").await, "-4.75", "a 2.75 loss on the bill");
    let report = owner.ok("GET", &format!("{base}/ledger/reports/fx?from=2026-11-01&to=2026-12-31"), None).await;
    assert_eq!(
        (report["currencies"][0]["currency"].as_str(), report["total"].as_str()),
        (Some("USD"), Some("4.75")),
        "{report}"
    );
    let nov = owner.ok("GET", &format!("{base}/ledger/reports/fx?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(nov["currencies"][0]["unrealised"], "7.50", "{nov}");

    // A supplier credit note at 3.60 applied to a USD 100 bill at 3.70: the bill books the 10.00 it gained, so 2000
    // nets to zero with both settled.
    let purchase = |rate: &str, credit: bool| {
        json!({ "date": "2026-12-07", "supplier_name": "Cloud Co", "description": "Hosting", "category": "software",
                "currency": "USD", "exchange_rate": rate, "net_amount": "100", "vat_amount": "0", "treatment": "out_of_scope",
                "due_date": "2026-12-31", "credit_note": credit })
    };
    let bill = owner.ok("POST", &format!("{base}/expenses"), Some(purchase("3.70", false))).await;
    let credit = owner.ok("POST", &format!("{base}/expenses"), Some(purchase("3.60", true))).await;
    let applied = owner
        .ok(
            "POST",
            &format!("{base}/expenses/{}/apply-credit", bill["id"].as_str().unwrap()),
            Some(json!({ "credit_note_id": credit["id"] })),
        )
        .await;
    assert_eq!(applied["open_balance"], "0.00", "{applied}");
    // Applied today: read the books as of a day after it.
    assert_eq!(tb(&mut owner, "2099-12-31", "2000").await, "0", "both settled, nothing left in 2000");
    assert_eq!(tb(&mut owner, "2099-12-31", "7300").await, "-14.75", "10.00 gained");
    let dec = owner.ok("GET", &format!("{base}/ledger/reports/fx?from=2026-12-01&to=2099-12-31"), None).await;
    let items = dec["currencies"][0]["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["kind"] == "credit_applied" && i["gain"] == "10.00"), "{dec}");

    // Closed books keep their runs.
    let ledger = format!("{base}/ledger/settings");
    owner.ok("PUT", &ledger, Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    let listed = owner.ok("GET", &runs, None).await;
    let run_id = listed[0]["id"].as_str().unwrap().to_string();
    let (status, err) = owner.call("DELETE", &format!("{runs}/{run_id}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let (status, err) =
        owner.call("POST", &runs, Some(json!({ "date": "2026-11-15", "rates": { "USD": "3.68" } }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let made = owner.ok("POST", &runs, Some(json!({ "date": "2026-12-12", "rates": { "USD": "3.6725" } }))).await;
    owner.ok("DELETE", &format!("{runs}/{}", made["id"].as_str().unwrap()), None).await;
}

/// B063: the first revaluation of a company whose only foreign-currency balance is a bank account (USD 1,000
/// categorised at 3.60) restates it at 3.70, AED 100.00 gained; before that run the period-end checklist asks for it.
#[tokio::test]
async fn the_first_revaluation_restates_a_bank_only_currency() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha", &format!("fxbank-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let dollars = owner
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.60" })),
        )
        .await;
    let id = dollars["id"].as_str().unwrap();
    let statement = json!({ "content": "Date,Description,Amount\n2026-11-20,WIRE IN,1000.00\n" });
    owner.ok("POST", &format!("{base}/bank/accounts/{id}/import"), Some(statement)).await;
    let lines = owner.ok("GET", &format!("{base}/bank/transactions?account_id={id}"), None).await;
    let line = format!("{base}/bank/transactions/{}", lines["items"][0]["id"].as_str().unwrap());
    owner.ok("POST", &format!("{line}/categorise"), Some(json!({ "account": "3000" }))).await;
    let close = owner.ok("GET", &format!("{base}/close/2026-11-30"), None).await;
    let check = close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "fx_not_revalued").cloned();
    assert_eq!(check.map(|c| c["count"].clone()), Some(json!(1)), "{close}");
    let runs = format!("{base}/ledger/fx-revaluations");
    let made = owner.ok("POST", &runs, Some(json!({ "date": "2026-11-30", "rates": { "USD": "3.70" } }))).await;
    assert_eq!(
        (made["rates"]["USD"].as_str(), made["effect"]["USD"].as_str()),
        (Some("3.70"), Some("100.00")),
        "{made}"
    );
}

/// An expected bill of a schedule confirmed by an invoice of another day is a purchase of that day: EUR 1,000 of reverse
/// charge expected on 5 February at 4.00 and invoiced on the 9th at 4.10 costs AED 4,100 with 205 of VAT and is due 30
/// days after the invoice, or on its date without terms. What a person typed stays.
#[tokio::test]
async fn an_expected_bill_takes_the_rate_and_due_date_of_its_invoice() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES
        ('cbuae','2018-02-05','EUR','AED',4), ('cbuae','2018-02-09','EUR','AED',4.1) ON CONFLICT DO NOTHING",
    )
    .execute(&db)
    .await
    .unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha", &format!("fxexp-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let company = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let supplier = json!({ "name": "Cloud Terms Inc", "country": "US", "payment_terms": { "days": 30 } });
    owner.ok("POST", &format!("{base}/suppliers"), Some(supplier)).await;
    let later = |name: &str, days: u32| json!({ "name": name, "country": "US", "payment_terms": { "days": days } });
    let mut changed = Vec::new();
    for name in ["Cloud Later Inc", "Cloud Longer Inc"] {
        let made = owner.ok("POST", &format!("{base}/suppliers"), Some(later(name, 30))).await;
        changed.push((name, format!("{base}/suppliers/{}", made["id"].as_str().unwrap())));
    }
    for name in ["Cloud Terms Inc", "Cloud Now Inc", "Cloud Typed Inc", "Cloud Later Inc", "Cloud Longer Inc"] {
        let schedule = json!({ "frequency": "monthly", "start_date": "2018-02-05", "max_runs": 1,
            "bill": { "supplier_name": name, "supplier_country": "US", "description": "Hosting", "category": "software",
                      "currency": "EUR", "exchange_rate": "3.9", "net_amount": "1000", "treatment": "reverse_charge" } });
        owner.ok("POST", &format!("{base}/recurring-bills"), Some(schedule)).await;
    }
    owner.ok("POST", &format!("{base}/automation/run"), None).await;
    let list = owner.ok("GET", &format!("{base}/expenses"), None).await;
    let bill = |name: &str| list.as_array().unwrap().iter().find(|e| e["supplier_name"] == name).unwrap().clone();
    let path = |e: &Value| format!("{base}/expenses/{}", e["id"].as_str().unwrap());
    let shown =
        |e: &Value| ["exchange_rate", "due_date"].map(|k| e[k].as_str().unwrap_or_default().to_string()).to_vec();
    let invoice = |number: &str| json!({ "document_number": number, "date": "2018-02-09" });

    let expected = bill("Cloud Terms Inc");
    assert_eq!(
        (expected["approval"].as_str(), shown(&expected)),
        (Some("expected"), vec!["4".into(), "2018-03-07".into()])
    );
    let booked = owner.ok("POST", &format!("{}/confirm", path(&expected)), Some(invoice("T-1"))).await;
    assert_eq!(shown(&booked), ["4.1", "2018-03-11"], "{booked}");
    assert_eq!(booked["fx_source"], json!({ "provider": "cbuae", "date": "2018-02-09" }));
    let totals = &booked["totals"];
    assert_eq!((totals["net_aed"].as_str(), totals["vat_aed"].as_str()), (Some("4100.00"), Some("205.00")), "{totals}");
    // No terms: due on the invoice's date, or on the day typed when it is confirmed.
    let expected = bill("Cloud Now Inc");
    assert_eq!(shown(&expected), ["4", "2018-02-05"]);
    let mut typed = invoice("N-1");
    typed["due_date"] = json!("2018-02-01");
    let (status, err) = owner.call("POST", &format!("{}/confirm", path(&expected)), Some(typed)).await;
    assert_eq!((status, err["fields"]["due_date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let booked = owner.ok("POST", &format!("{}/confirm", path(&expected)), Some(invoice("N-1"))).await;
    assert_eq!(shown(&booked), ["4.1", "2018-02-09"]);
    // A rate and a due date typed on the expected bill stay.
    let mut edited = bill("Cloud Typed Inc");
    (edited["exchange_rate"], edited["due_date"]) = (json!("4.25"), json!("2018-04-01"));
    let edited = owner.ok("PUT", &path(&edited), Some(edited.clone())).await;
    let booked = owner.ok("POST", &format!("{}/confirm", path(&edited)), Some(invoice("Y-1"))).await;
    assert_eq!(shown(&booked), ["4.25", "2018-04-01"]);
    // Terms of 30 days changed to 60 since: 60 days from the invoice's date, or from the expected one when it is that.
    for (name, url) in &changed {
        assert_eq!(shown(&bill(name)), ["4", "2018-03-07"]);
        owner.ok("PUT", url, Some(later(name, 60))).await;
    }
    let booked = owner.ok("POST", &format!("{}/confirm", path(&bill("Cloud Later Inc"))), Some(invoice("L-1"))).await;
    assert_eq!(shown(&booked), ["4.1", "2018-04-10"]);
    let same_day = json!({ "document_number": "L-2" });
    let booked = owner.ok("POST", &format!("{}/confirm", path(&bill("Cloud Longer Inc"))), Some(same_day)).await;
    assert_eq!(shown(&booked), ["4", "2018-04-06"]);
}

/// Payments recorded while the rates did not answer: they say so, the period-end checklist counts them, and the
/// automation run gives them their day's rate once it can be had, never over a typed one nor into closed books. Two
/// documents at 4.00 settled on a day worth 4.30: a gain of 10,500 × 0.30 = 3,150.00 on the invoice, a loss of
/// 10,000 × 0.30 = 3,000.00 on the bill; the invoice paid at a typed 4.10 keeps its 1,050.00.
#[tokio::test]
async fn a_payment_recorded_without_the_rates_gets_its_rate_later() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let forget = async || {
        let days = "DELETE FROM fx_rates WHERE provider = 'cbuae' AND date BETWEEN '2018-10-01' AND '2018-10-31'";
        sqlx::query(days).execute(&db).await.unwrap();
    };
    forget().await;
    // The Central Bank answering for every day but 3 October, EUR at 4.30; the usual test configuration reaches nobody.
    let router = axum::Router::new().route(
        "/umbraco/Surface/Exchange/GetExchangeRateAllCurrencyDate",
        get(|Query(q): Query<std::collections::HashMap<String, String>>| async move {
            if q["dateTime"] == "2018-10-03" {
                return (StatusCode::INTERNAL_SERVER_ERROR, "maintenance").into_response();
            }
            let day = fiscenvo::validate::parse_date(&q["dateTime"]).unwrap();
            let stamp =
                day.format(time::macros::format_description!("[day padding:none] [month repr:long] [year]")).unwrap();
            let page = fixture("cbuae-2026-12-10.html").replace("10 December 2026", &stamp).replace("3.976719", "4.3");
            Html(page).into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut answering = test_config(url.clone());
    answering.fx.url = Some(format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let state = AppState::new(db.clone(), answering);
    let (guard, back) = (state.guard.clone(), app(state));
    let away = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&away);
    owner.register("Aisha", &format!("fxlate-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let company = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let cid = company["company"]["id"].as_str().unwrap().to_string();
    let base = format!("/api/companies/{cid}");
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let customer = owner
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
              "trn": "100765432100003", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })))
        .await;
    let invoice = async |b: &mut Browser, date: &str| {
        let body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date,
            "currency": "EUR", "exchange_rate": "4", "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": "10000", "tax_category": "S" }] });
        let d = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
        b.ok("POST", &format!("{base}/invoices/{d}/issue"), None).await;
        d
    };
    let (unsaid, typed) = (invoice(&mut owner, "2018-10-01").await, invoice(&mut owner, "2018-10-01").await);
    let (closed, refused) = (invoice(&mut owner, "2018-09-15").await, invoice(&mut owner, "2018-10-01").await);
    let bill = json!({ "date": "2018-10-01", "due_date": "2018-10-31", "supplier_name": "Cloud Inc", "supplier_country": "US",
                       "document_number": "C-1", "description": "Hosting", "category": "software", "currency": "EUR", "exchange_rate": "4",
                       "net_amount": "10000", "vat_amount": "0", "treatment": "reverse_charge", "recoverable_percent": "100" });
    let bill = id(&owner.ok("POST", &format!("{base}/expenses"), Some(bill)).await);

    // --- Recorded all the same, and marked ---------------------------------------------------------------------------
    let pay = |date: &str, amount: &str, rate: Option<&str>| json!({ "date": date, "amount": amount, "method": "30", "rate": rate });
    let paid = async |b: &mut Browser, i: &str, body: Value| {
        b.ok("POST", &format!("{base}/invoices/{i}/payments"), Some(body)).await["payments"][0].clone()
    };
    let p = paid(&mut owner, &unsaid, pay("2018-10-09", "10500", None)).await;
    assert_eq!((p.get("rate"), p["rate_missing"].as_str()), (None, Some("2018-10-09")), "{p}");
    let p = paid(&mut owner, &typed, pay("2018-10-09", "10500", Some("4.1"))).await;
    assert_eq!((p["rate"].as_str(), p.get("rate_missing")), (Some("4.1"), None), "{p}");
    paid(&mut owner, &closed, pay("2018-09-30", "1", None)).await;
    paid(&mut owner, &refused, pay("2018-10-03", "1", None)).await;
    let mut body = pay("2018-10-09", "10000", None);
    body["method"] = json!("bank_transfer");
    owner.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(body)).await;
    let waiting = async |b: &mut Browser| {
        let close = b.ok("GET", &format!("{base}/close/2018-10-31"), None).await;
        let all = close["checks"].as_array().unwrap();
        all.iter().find(|c| c["key"] == "payments_without_rate").unwrap()["count"].clone()
    };
    assert_eq!(waiting(&mut owner).await, 4);

    // --- A refund the provider sent back, taken out of the books again: both stay at the rate the refund was booked at,
    // so the bank ends where it was, whatever the day's rate turns out to be ----------------------------------------
    let sale = invoice(&mut owner, "2018-10-01").await;
    let receipt = paid(&mut owner, &sale, pay("2018-10-01", "10500", Some("4"))).await["id"].clone();
    let note = id(&owner.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await);
    owner.ok("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    let (refund, booked) = (uuid::Uuid::now_v7().to_string(), uuid::Uuid::now_v7().to_string());
    let key = company["recovery_key"].as_str().unwrap();
    let at = "2018-10-09T08:00:00Z";
    common::edit_sealed(&db, &base, key, "invoices", &note, |d| {
        d["payments"] = json!([{ "id": booked, "date": "2018-10-09", "amount": "100.00", "method": "54", "reference": "re_1",
                                 "online": true, "provider": "stripe", "rate_missing": "2018-10-09" }]);
    })
    .await;
    common::edit_sealed(&db, &base, key, "invoices", &sale, |d| {
        d["online_refunds"] = json!([{ "id": refund, "credit_note_id": note, "payment_id": receipt, "provider": "stripe",
            "payment_reference": "pi_1", "amount": "100.00", "status": "refunded", "reference": "re_1", "created_at": at,
            "recorded": booked, "returned_at": at }]);
    })
    .await;
    assert_eq!(waiting(&mut owner).await, 5);
    owner.ok("POST", &format!("{base}/invoices/{note}/refunds/{refund}/reverse"), None).await;
    let refunded = async |b: &mut Browser| -> Vec<(String, bool, bool)> {
        let n = b.ok("GET", &format!("{base}/invoices/{note}"), None).await;
        let all = n["payments"].as_array().unwrap().iter();
        all.map(|p| (p["amount"].as_str().unwrap().into(), p.get("rate").is_some(), p.get("rate_missing").is_some()))
            .collect()
    };
    let both = vec![("100.00".to_string(), false, false), ("-100.00".to_string(), false, false)];
    assert_eq!(refunded(&mut owner).await, both);
    assert_eq!(waiting(&mut owner).await, 4);
    owner.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2018-09-30" }))).await;

    // --- The rates still away: nothing changes. Back: each open one gets its own day's --------------------------------
    let automate = async |b: &mut Browser| {
        guard.reset(&format!("fx-fill:{cid}")).await; // ten minutes later
        b.ok("POST", &format!("{base}/automation/run"), None).await["fx_filled"].clone()
    };
    assert_eq!(automate(&mut owner).await, 0);
    owner.app = back.clone();
    // The day the provider says nothing about keeps neither the other invoice nor the bill waiting.
    assert_eq!(automate(&mut owner).await, 2);
    assert_eq!(automate(&mut owner).await, 0, "once");
    assert_eq!(refunded(&mut owner).await, both);
    let p = owner.ok("GET", &format!("{base}/invoices/{refused}"), None).await["payments"][0].clone();
    assert_eq!((p.get("rate"), p["rate_missing"].as_str()), (None, Some("2018-10-03")), "{p}");
    let first = async |b: &mut Browser, path: String| b.ok("GET", &path, None).await["payments"][0].clone();
    for path in [format!("{base}/invoices/{unsaid}"), format!("{base}/expenses/{bill}")] {
        let p = first(&mut owner, path).await;
        assert_eq!((p["rate"].as_str(), p.get("rate_missing")), (Some("4.3"), None), "{p}");
    }
    assert_eq!(first(&mut owner, format!("{base}/invoices/{typed}")).await["rate"], "4.1", "a typed rate stays");
    let p = first(&mut owner, format!("{base}/invoices/{closed}")).await;
    assert_eq!((p.get("rate"), p["rate_missing"].as_str()), (None, Some("2018-09-30")), "closed books stay closed");
    let tb = owner.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2018-10-31"), None).await;
    let fx = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "7300").unwrap().clone();
    assert_eq!(fx["credit"], "1200.00", "3,150.00 + 1,050.00 - 3,000.00: {fx}");
    assert_eq!(waiting(&mut owner).await, 1, "the closed period's own is not this period's");

    // --- Cash of EUR 13,000 counts at the document's 4.00, AED 52,000, until its day's rate is known: 55,900 -----------
    owner.app = away;
    owner
        .ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "dpms", "enabled_on": "2018-10-12" })))
        .await;
    let buyer = json!({ "kind": "individual", "name": "Gold Buyer", "cdd": { "id_number": "784-9" },
                        "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = owner.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    let body = json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2018-10-15",
        "currency": "EUR", "exchange_rate": "4", "payment_means": "10", "transaction_flags": "00000000",
        "lines": [{ "description": "Bracelet", "item_type": "G", "quantity": "1", "unit_code": "C62",
                    "unit_price": "20000", "tax_category": "S" }] });
    let gold = id(&owner.ok("POST", &format!("{base}/invoices"), Some(body)).await);
    owner.ok("POST", &format!("{base}/invoices/{gold}/issue"), None).await;
    let cash = json!({ "date": "2018-10-16", "amount": "13000", "method": "10" });
    let p = paid(&mut owner, &gold, cash).await;
    assert_eq!((p.get("rate"), p["rate_missing"].as_str()), (None, Some("2018-10-16")), "{p}");
    assert_eq!(owner.ok("GET", &format!("{base}/aml/cases"), None).await, json!([]));
    owner.app = back;
    assert_eq!(automate(&mut owner).await, 1);
    assert_eq!(first(&mut owner, format!("{base}/invoices/{gold}")).await["rate"], "4.3");
    let cases = owner.ok("GET", &format!("{base}/aml/cases"), None).await;
    assert_eq!((cases.as_array().map(Vec::len), cases[0]["due_on"].as_str()), (Some(1), Some("2018-10-30")), "{cases}");
    forget().await;
}

/// A currency the Central Bank does not publish (GEL): what is made from a document keeps the rate typed there, marked
/// to be checked, and never leaves by itself: an advance, an order's invoice, a quote's, released retention, a
/// supplier's bill, recurring invoices and bills. A person's save or issue is the check. 1,000 GEL at 1.35 and 5%: VAT
/// AED 67.50.
#[tokio::test]
async fn a_currency_the_central_bank_does_not_publish_keeps_its_typed_rate() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("gel-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let company = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let customer = json!({ "kind": "individual", "name": "Nino", "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let customer = id(&b.ok("POST", &format!("{base}/customers"), Some(customer)).await);
    let line = json!({ "description": "Design", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" });
    let doc = |date: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": "GEL", "exchange_rate": "1.35",
                "payment_means": "30", "transaction_flags": "00000000", "lines": [line] })
    };
    let shown = async |b: &mut Browser, invoice: &Value| {
        b.ok("GET", &format!("{base}/invoices/{}", invoice.as_str().unwrap()), None).await
    };
    let kept = |d: &Value| {
        assert_eq!(
            (d["status"].as_str(), d["exchange_rate"].as_str(), d["rate_unchecked"].as_bool()),
            (Some("draft"), Some("1.35"), Some(true)),
            "{d}"
        );
    };

    // An order of an earlier day: its advance, then its invoice.
    let order = async |b: &mut Browser| {
        let o = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(doc("2026-03-01"))).await);
        let path = format!("{base}/sales-orders/{o}");
        b.ok("POST", &format!("{path}/status"), Some(json!({ "status": "confirmed" }))).await;
        path
    };
    let path = order(&mut b).await;
    let advance = b.ok("POST", &format!("{path}/deposit"), Some(json!({ "percent": "20" }))).await;
    kept(&shown(&mut b, &advance["invoice_id"]).await);
    let path = order(&mut b).await;
    let billed = b.ok("POST", &format!("{path}/invoice"), None).await;
    let draft = shown(&mut b, &billed["invoice_id"]).await;
    kept(&draft);
    // Saved by a person: checked.
    let invoice = format!("{base}/invoices/{}", id(&draft));
    let saved = b.ok("PUT", &invoice, Some(draft)).await;
    assert!(saved["rate_unchecked"].is_null(), "{saved}");
    // A quote; its invoice issued as it is, which is a person's check too.
    let quote = id(&b.ok("POST", &format!("{base}/quotes"), Some(doc("2026-03-01"))).await);
    let converted = b.ok("POST", &format!("{base}/quotes/{quote}/convert"), None).await;
    let draft = shown(&mut b, &converted["invoice_id"]).await;
    kept(&draft);
    let issued = b.ok("POST", &format!("{base}/invoices/{}/issue", id(&draft)), None).await;
    assert_eq!(issued["totals"]["tax_total_aed"], "67.50", "1,000 x 1.35 x 5%");
    assert!(issued["rate_unchecked"].is_null(), "{issued}");
    // Retention of an invoice at 1.35, released today.
    let mut certified = doc("2026-03-01");
    certified["retention"] = json!({ "percent": "10", "vat": "on_release" });
    let certified = id(&b.ok("POST", &format!("{base}/invoices"), Some(certified)).await);
    b.ok("POST", &format!("{base}/invoices/{certified}/issue"), None).await;
    let released = b.ok("POST", &format!("{base}/invoices/{certified}/retention/release"), None).await;
    kept(&shown(&mut b, &released["invoice_id"]).await);

    // Schedules: three days due. Every date makes its draft, nothing is issued or booked, neither schedule stops.
    let today = fiscenvo::invoices::today();
    let start = (today - time::Duration::days(14)).to_string();
    let sale = json!({ "template": doc(&start), "frequency": "weekly", "start_date": start, "auto_issue": true });
    let sale = id(&b.ok("POST", &format!("{base}/recurring"), Some(sale)).await);
    let bill = json!({ "frequency": "weekly", "start_date": start, "book": true,
        "bill": { "supplier_name": "Tbilisi Studio", "supplier_country": "GE", "description": "Drawings", "category": "professional_fees",
                  "currency": "GEL", "exchange_rate": "1.35", "net_amount": "1000", "vat_amount": "50", "treatment": "reverse_charge" } });
    let bill = id(&b.ok("POST", &format!("{base}/recurring-bills"), Some(bill)).await);
    let ran = b.ok("POST", &format!("{base}/automation/run"), None).await;
    let r = &ran["sales"]["recurring"];
    assert_eq!(
        (r["created"].as_u64(), r["issued"].as_u64(), r["failed"].as_u64()),
        (Some(6), Some(0), Some(0)),
        "{ran}"
    );
    for (kind, schedule) in [("recurring", &sale), ("recurring-bills", &bill)] {
        let d = b.ok("GET", &format!("{base}/{kind}/{schedule}"), None).await;
        assert_eq!((d["paused"].as_bool(), d["history"].as_array().unwrap().len()), (Some(false), 3), "{d}");
        assert_eq!(d["next_run"], (today + time::Duration::days(7)).to_string());
        assert!(d["last_error"].as_str().unwrap().contains("Check the exchange rate"), "{d}");
        if kind == "recurring" {
            kept(&shown(&mut b, &d["history"][0]["document_id"]).await);
            continue;
        }
        let path = format!("{base}/expenses/{}", d["history"][0]["document_id"].as_str().unwrap());
        let expected = b.ok("GET", &path, None).await;
        assert_eq!(
            (expected["approval"].as_str(), expected["exchange_rate"].as_str(), expected["rate_unchecked"].as_bool()),
            (Some("expected"), Some("1.35"), Some(true)),
            "{expected}"
        );
        let booked = b.ok("POST", &format!("{path}/confirm"), Some(json!({ "document_number": "TS-1" }))).await;
        assert!(booked["rate_unchecked"].is_null() && booked["approval"].is_null(), "{booked}");
    }
}
