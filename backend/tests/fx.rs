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
use serde_json::json;

const PW: &str = "correct horse battery staple";
/// Days the fake Central Bank published (2019-03-16/17 are a weekend; 2019-06-05 it fails).
const PUBLISHED: &[&str] = &["2019-03-13", "2019-03-14", "2019-03-15"];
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    // A date of supply ahead takes today's publication, so its rate, pre-filled, is recognised (review diff agy#31).
    let today = fiscenvo::invoices::today();
    sqlx::query("INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES ('cbuae', $1, 'ISK', 'AED', 0.0266) ON CONFLICT DO NOTHING")
        .bind(today)
        .execute(&db)
        .await
        .unwrap();
    let mut ahead = invoice(Some("0.0266"));
    ahead["currency"] = json!("ISK");
    ahead["issue_date"] = json!((today + time::Duration::days(30)).to_string());
    let ahead = owner.ok("POST", &format!("{base}/invoices"), Some(ahead)).await;
    assert_eq!(ahead["fx_source"], json!({ "provider": "cbuae", "date": today.to_string() }), "{ahead}");
    sqlx::query("DELETE FROM fx_rates WHERE provider = 'cbuae' AND base = 'ISK'").execute(&db).await.unwrap();
    // A malformed provider address is reported without the URL, which can hold a key (review diff agy#15).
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
    let before = calls("oxr");
    let test = owner.ok("POST", &format!("{settings}/test"), None).await;
    assert_eq!((test["provider"].as_str(), test["rate"].as_str()), (Some("openexchangerates"), Some("3.6725")));
    assert_eq!(calls("oxr"), before + 1, "the test asks the provider itself");
    // A rejected key is not taken on the strength of an earlier day in the cache (review diff agy#18).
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

    // --- Project figures in another currency use the company's rate (review agy#42) --------------------------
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
