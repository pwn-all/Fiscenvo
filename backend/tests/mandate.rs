//! The e-invoicing mandate as it applies to a company (docs/E-INVOICING.md "Your phase and go-live"): the phase from
//! the books or the profile, the deadlines and the worklist, excluded transactions, and changes of registered data.
//! `DATABASE_URL_TEST=postgres://… cargo test --test mandate` (skipped when unset).
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

async fn setup(tag: &str) -> Option<(sqlx::PgPool, Browser)> {
    setup_mail(tag, None).await.map(|(db, b, _)| (db, b))
}

async fn setup_mail(tag: &str, smtp: Option<String>) -> Option<(sqlx::PgPool, Browser, String)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.smtp_url = smtp;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let email = format!("{tag}-{run}@mandate.ae");
    ceo.register("Aisha", &email, "correct horse battery staple").await;
    Some((db, ceo, email))
}

/// A VAT-registered company with quarterly returns from 2025 and its financial year ending in `year_end`.
async fn company(b: &mut Browser, name: &str, year_end: u8) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar =
        json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": year_end });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    base
}

async fn customer(b: &mut Browser, base: &str, name: &str, extra: Value) -> String {
    let mut c = json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": "100765432100003",
                        "allow_duplicate": true,
                        "legal_id_type": "TL", "legal_id": "CN-1234567", "legal_id_authority": "ADDED",
                        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    b.ok("POST", &format!("{base}/customers"), Some(c)).await["id"].as_str().unwrap().to_string()
}

/// A draft of `lines` (as JSON) to `customer`, dated `date` (and supplied on `supply`).
fn draft(customer: &str, date: &str, supply: Option<&str>, lines: Value) -> Value {
    let mut d = json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": "AED",
                        "payment_means": "30", "transaction_flags": "00000000", "lines": lines });
    if let Some(s) = supply {
        d["supply_date"] = json!(s);
    }
    d
}

fn service(price: &str) -> Value {
    json!([{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price,
             "tax_category": "S" }])
}

async fn issue(b: &mut Browser, base: &str, body: Value) -> Value {
    let id = b.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await
}

/// A credit note for all of `invoice`, dated `date`, issued.
async fn credit(b: &mut Browser, base: &str, invoice: &Value, date: &str) -> Value {
    let mut cn = b.ok("POST", &format!("{base}/invoices/{}/credit-note", invoice["id"].as_str().unwrap()), None).await;
    let id = cn["id"].as_str().unwrap().to_string();
    cn["issue_date"] = json!(date);
    b.ok("PUT", &format!("{base}/invoices/{id}"), Some(cn)).await;
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await
}

fn done(readiness: &Value, item: &str) -> bool {
    readiness["checklist"].as_array().unwrap().iter().any(|i| i["item"] == item && i["done"] == true)
}

/// Of `dates`, those still to come: the dashboard reminds of a provider or go-live date until it passes.
fn upcoming(dates: &[(&str, &str)]) -> Vec<(String, String)> {
    let today = fiscenvo::filings::today().to_string();
    dates.iter().filter(|(_, d)| today.as_str() <= *d).map(|(c, d)| (c.to_string(), d.to_string())).collect()
}

fn notices(overview: &Value) -> Vec<(String, String)> {
    overview["notices"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["code"].as_str().unwrap().starts_with("einvoicing"))
        .map(|n| (n["code"].as_str().unwrap().to_string(), n["date"].as_str().unwrap_or_default().to_string()))
        .collect()
}

fn refs(f: &Value, code: &str) -> Value {
    f["checks"].as_array().unwrap().iter().find(|c| c["code"] == code).map(|c| c["refs"].clone()).unwrap_or(json!([]))
}

#[tokio::test]
async fn the_phase_follows_the_revenue_of_the_last_financial_year() {
    let Some((_db, mut ceo)) = setup("phase").await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let a = company(&mut ceo, "Falcon Trading LLC", 12).await;
    let oasis = customer(&mut ceo, &a, "Oasis", json!({})).await;
    let profile = format!("{a}/einvoicing/profile");
    let p = ceo.ok("GET", &profile, None).await;
    assert_eq!(p["scope"]["phase"], "standard", "{p}");
    assert_eq!(
        (&p["scope"]["revenue"]["from"], &p["scope"]["revenue"]["to"], &p["scope"]["revenue"]["source"]),
        (&json!("2025-01-01"), &json!("2025-12-31"), &json!("books")),
        "the financial year ended last before 30 October 2026"
    );
    // Books without income that year most likely do not hold it: the go-live is not known until it is entered.
    let readiness = format!("{a}/einvoicing/readiness");
    assert!(!done(&ceo.ok("GET", &readiness, None).await, "phase_known"));

    // AED 50,000,000.00 of sales in 2025: the first phase.
    let inv = issue(&mut ceo, &a, draft(&oasis, "2025-06-15", None, service("50000000"))).await;
    let p = ceo.ok("GET", &profile, None).await;
    assert_eq!(
        (&p["scope"]["phase"], &p["scope"]["asp_by"], &p["scope"]["mandatory_from"]),
        (&json!("large"), &json!("2026-10-30"), &json!("2027-01-01")),
        "{p}"
    );
    let overview = ceo.ok("GET", &format!("{a}/filings"), None).await;
    assert_eq!(notices(&overview), upcoming(&[("einvoicing_golive", "2027-01-01")]));
    // A credit of 0.01 leaves AED 49,999,999.99: the second phase.
    let mut cn = ceo.ok("POST", &format!("{a}/invoices/{}/credit-note", inv["id"].as_str().unwrap()), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    (cn["issue_date"], cn["lines"][0]["unit_price"]) = (json!("2025-06-20"), json!("0.01"));
    ceo.ok("PUT", &format!("{a}/invoices/{cn_id}"), Some(cn)).await;
    ceo.ok("POST", &format!("{a}/invoices/{cn_id}/issue"), None).await;
    let p = ceo.ok("GET", &profile, None).await;
    assert_eq!(
        (&p["scope"]["phase"], &p["scope"]["revenue"]["amount_aed"]),
        (&json!("standard"), &json!("49999999.99"))
    );
    let overview = ceo.ok("GET", &format!("{a}/filings"), None).await;
    assert_eq!(
        notices(&overview),
        upcoming(&[("einvoicing_asp_deadline", "2027-03-31"), ("einvoicing_golive", "2027-07-01")])
    );
    // Once the provider is appointed, only the go-live is left to remind of.
    let mut body = p["profile"].clone();
    body["asp_appointed_on"] = json!("2026-12-01");
    ceo.ok("PUT", &profile, Some(body.clone())).await;
    assert_eq!(
        notices(&ceo.ok("GET", &format!("{a}/filings"), None).await),
        upcoming(&[("einvoicing_golive", "2027-07-01")])
    );

    // The profile: entered Revenue (financial statements), a Government Entity, only consumers, voluntary adoption.
    for (bad, field, code) in [
        (json!({ "phase": "large" }), "phase", "invalid"),
        (json!({ "revenue_aed": "60000000" }), "revenue_year_end", "required"),
        (json!({ "voluntary_from": "2026-06-30" }), "voluntary_from", "out_of_range"),
    ] {
        let (status, err) = ceo.call("PUT", &profile, Some(bad)).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    }
    let entered = json!({ "revenue_aed": "60000000", "revenue_year_end": "2025-12-31", "evidence": "Audited FS 2025" });
    let p = ceo.ok("PUT", &profile, Some(entered)).await;
    assert_eq!((&p["scope"]["phase"], &p["scope"]["revenue"]["source"]), (&json!("large"), &json!("entered")));
    let p = ceo.ok("PUT", &profile, Some(json!({ "phase": "government" }))).await;
    assert_eq!((&p["scope"]["mandatory_from"], &p["scope"]["asp_by"]), (&json!("2027-10-01"), &json!("2027-03-31")));
    let p = ceo.ok("PUT", &profile, Some(json!({ "phase": "b2c_only" }))).await;
    assert_eq!((&p["scope"]["phase"], &p["scope"]["live_from"]), (&json!("b2c_only"), &Value::Null));
    assert!(notices(&ceo.ok("GET", &format!("{a}/filings"), None).await).is_empty(), "not subject: no notices");

    // Voluntary from 1 September 2026: an e-invoice of October not sent is listed; without it, it is not.
    let oct = issue(&mut ceo, &a, draft(&oasis, "2026-10-05", None, service("1000"))).await;
    let q4 = format!("{a}/filings/vat/2026-10-01");
    assert_eq!(refs(&ceo.ok("GET", &q4, None).await, "einvoice_not_sent"), json!([]));
    ceo.ok("PUT", &profile, Some(json!({ "voluntary_from": "2026-09-01" }))).await;
    assert_eq!(refs(&ceo.ok("GET", &q4, None).await, "einvoice_not_sent"), json!([oct["id"]]));

    // Readiness (MoF E-invoicing Guidelines App. 2): what e-invoices still miss.
    let bare = json!({ "kind": "business", "name": "Bare", "legal_name": "Bare LLC",
                       "address": { "street": "Souq", "city": "Sharjah", "emirate": "SHJ", "country": "AE" } });
    let bare = ceo.ok("POST", &format!("{a}/customers"), Some(bare)).await["id"].clone();
    let pump = json!({ "name": "Pump", "item_type": "G", "unit_code": "H87", "price": "100", "currency": "AED",
                       "tax_category": "S" });
    ceo.ok("POST", &format!("{a}/items"), Some(pump)).await;
    let r = ceo.ok("GET", &readiness, None).await;
    assert!(done(&r, "phase_known"), "2025 sales are in the books: {r}");
    let gap = r["customers"].as_array().unwrap().iter().find(|c| c["id"] == bare).cloned();
    assert_eq!(gap.map(|c| c["missing"].clone()), Some(json!(["tin", "legal_id"])), "{r}");
    assert_eq!(r["items"], json!([{ "id": r["items"][0]["id"], "name": "Pump", "missing": ["hs_code"] }]), "{r}");
    assert!(r["checklist"].as_array().unwrap().iter().any(|i| i["item"] == "asp_appointed" && i["done"] == false));

    // A June year end: the year ended 30 June 2026 decides.
    let b = company(&mut ceo, "Gulf Logistics LLC", 6).await;
    let gulf = customer(&mut ceo, &b, "Gulf", json!({})).await;
    issue(&mut ceo, &b, draft(&gulf, "2026-03-01", None, service("60000000"))).await;
    let p = ceo.ok("GET", &format!("{b}/einvoicing/profile"), None).await;
    assert_eq!(
        (&p["scope"]["phase"], &p["scope"]["revenue"]["from"], &p["scope"]["revenue"]["to"]),
        (&json!("large"), &json!("2025-07-01"), &json!("2026-06-30"))
    );
}

#[tokio::test]
async fn july_return_does_not_prime_the_revenue_cache() {
    let Some((_db, mut b)) = setup("julyphase").await else { return };
    let base = company(&mut b, "Falcon", 12).await;
    let buyer = customer(&mut b, &base, "Oasis", json!({})).await;
    // If July had read the books for the phase, June would reuse that zero for ten minutes.
    b.ok("GET", &format!("{base}/filings/vat/2027-07-01"), None).await;
    issue(&mut b, &base, draft(&buyer, "2025-12-31", None, service("50000000"))).await;
    let mut june = draft(&buyer, "2027-06-30", None, service("100"));
    june["issue_date_reason"] = json!("Paper invoice issued during an outage");
    let issued = issue(&mut b, &base, june).await;
    assert!(issued["einvoice_due"].is_string());
}

#[tokio::test]
async fn mandate_rechecks_the_phase_after_a_journal() {
    let Some((_db, mut b)) = setup("journalphase").await else { return };
    let base = company(&mut b, "Falcon", 6).await;
    let buyer = customer(&mut b, &base, "Oasis", json!({})).await;
    issue(&mut b, &base, draft(&buyer, "2026-06-29", None, service("49000000"))).await;
    let profile = b.ok("GET", &format!("{base}/einvoicing/profile"), None).await;
    assert_eq!(profile["scope"]["phase"], "standard");
    let journal = json!({"date":"2026-06-30","memo":"June accrual","lines":[
        {"account":"1010","debit":"1000000"},{"account":"4000","credit":"1000000"}
    ]});
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let invoices = format!("{base}/invoices");
    let mut body = draft(&buyer, "2027-01-02", None, service("100"));
    let inv = b.ok("POST", &invoices, Some(body.clone())).await;
    let (status, err) = b.call("POST", &format!("{invoices}/{}/issue", inv["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (status, err["fields"]["issue_date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("must_be_today"))
    );
    body["issue_date_reason"] = json!("Paper invoice issued during an outage");
    assert!(issue(&mut b, &base, body).await["einvoice_due"].is_string());
}

#[tokio::test]
async fn vat_phase_uses_only_the_revenue_it_needs() {
    let Some((db, mut b)) = setup("vatphase").await else { return };
    let base = company(&mut b, "Falcon", 12).await;
    let buyer = customer(&mut b, &base, "Oasis", json!({})).await;
    let old = b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({
                "date":"2025-03-20","supplier_name":"Gulf", "supplier_trn":"100765432100003", "description":"Paper",
                "category":"office","currency":"AED","net_amount":"2000","vat_amount":"100","treatment":"standard"
            })),
        )
        .await;
    let june = issue(&mut b, &base, draft(&buyer, "2027-06-30", None, service("100"))).await;
    let mut july = draft(&buyer, "2027-07-01", None, service("100"));
    july["issue_date_reason"] = json!("Paper invoice issued during an outage");
    let july = issue(&mut b, &base, july).await;
    // The July posting invalidated the earlier lookup. Prime the cache with the current books.
    b.ok("GET", &format!("{base}/einvoicing/profile"), None).await;
    sqlx::query("UPDATE expenses SET data = decode('00','hex') WHERE id = $1::uuid")
        .bind(old["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2027-07-01"), None).await;
    assert_eq!(refs(&q3, "einvoice_not_sent"), json!([july["id"]]));
    let q2 = format!("{base}/filings/vat/2027-04-01");
    assert_eq!(refs(&b.ok("GET", &q2, None).await, "einvoice_not_sent"), json!([]), "cached standard phase");
    for (amount, expected) in [("50000000.00", json!([june["id"]])), ("49999999.99", json!([]))] {
        b.ok(
            "PUT",
            &format!("{base}/einvoicing/profile"),
            Some(json!({"revenue_aed":amount,"revenue_year_end":"2025-12-31"})),
        )
        .await;
        assert_eq!(refs(&b.ok("GET", &q2, None).await, "einvoice_not_sent"), expected);
    }
}

#[tokio::test]
async fn a_fixed_asset_sold_is_no_revenue() {
    let Some((_db, mut ceo)) = setup("asset").await else { return };
    let c = company(&mut ceo, "Desert Movers LLC", 12).await;
    let buyer = customer(&mut ceo, &c, "Dunes", json!({})).await;
    issue(&mut ceo, &c, draft(&buyer, "2025-05-01", None, service("49980000"))).await;
    let van = ceo
        .ok(
            "POST",
            &format!("{c}/ledger/fixed-assets"),
            Some(json!({ "name": "Van", "acquired": "2025-01-01", "cost": "30000", "residual": "0", "useful_life_months": 60 })),
        )
        .await;
    let line = json!([{ "description": "Van", "item_type": "G", "hs_code": "870421", "quantity": "1", "unit_code": "H87",
                        "unit_price": "30000", "tax_category": "S", "asset_id": van["id"] }]);
    issue(&mut ceo, &c, draft(&buyer, "2025-06-30", None, line)).await;
    // AED 49.98 million of sales and a 30,000 asset sale (only its gain is income): the second phase.
    let p = ceo.ok("GET", &format!("{c}/einvoicing/profile"), None).await;
    let revenue: rust_decimal::Decimal = p["scope"]["revenue"]["amount_aed"].as_str().unwrap().parse().unwrap();
    assert_eq!(p["scope"]["phase"], "standard", "{p}");
    assert!(revenue < rust_decimal::Decimal::from(49_990_000), "{revenue}");
    // The customers report counts the sales, not the van.
    let report = json!({ "name": "Revenue", "source": "customers", "columns": ["customer", "revenue_aed"],
                         "filters": { "customer": [buyer] } });
    let out = ceo.ok("POST", &format!("{c}/custom-reports/preview"), Some(report)).await;
    assert_eq!(out["rows"], json!([["Dunes", "49980000.00"]]), "{out}");
}

#[tokio::test]
async fn deadlines_the_worklist_and_lateness() {
    let Some((db, mut ceo)) = setup("deadline").await else { return };
    let a = company(&mut ceo, "Falcon Trading LLC", 12).await;
    ceo.ok("PUT", &format!("{a}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    let oasis = customer(&mut ceo, &a, "Oasis", json!({})).await;
    // Supplied on 1 November: issued on the 15th in time, on the 16th a day late.
    let on_time = issue(&mut ceo, &a, draft(&oasis, "2026-11-15", Some("2026-11-01"), service("1000"))).await;
    let late = issue(&mut ceo, &a, draft(&oasis, "2026-11-16", Some("2026-11-01"), service("1000"))).await;
    assert_eq!((&on_time["issued_late_days"], &late["issued_late_days"]), (&Value::Null, &json!(1)));
    assert_eq!((&on_time["einvoice_due"], &late["einvoice_due"]), (&json!("2026-11-15"), &json!("2026-11-15")));
    // A credit note for goods returned on 1 November, issued on the 16th.
    let mut cn = ceo.ok("POST", &format!("{a}/invoices/{}/credit-note", late["id"].as_str().unwrap()), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    cn["issue_date"] = json!("2026-11-16");
    cn["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    cn["credit_note"]["event_date"] = json!("2026-11-17");
    let (status, err) = ceo.call("PUT", &format!("{a}/invoices/{cn_id}"), Some(cn.clone())).await;
    assert_eq!(
        (status, err["fields"]["credit_note.event_date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    cn["credit_note"]["event_date"] = json!("2026-11-01");
    ceo.ok("PUT", &format!("{a}/invoices/{cn_id}"), Some(cn)).await;
    let cn = ceo.ok("POST", &format!("{a}/invoices/{cn_id}/issue"), None).await;
    assert_eq!((&cn["issued_late_days"], &cn["einvoice_due"]), (&json!(1), &json!("2026-11-15")));
    let q4 = ceo.ok("GET", &format!("{a}/filings/vat/2026-10-01"), None).await;
    assert_eq!(refs(&q4, "invoice_issued_late"), json!([late["id"]]));
    assert_eq!(refs(&q4, "credit_note_issued_late"), json!([cn["id"]]));

    // A self-billed invoice not sent counts too.
    let copper =
        customer(&mut ceo, &a, "Copper", json!({ "self_billing_agreed": "2026-01-01", "trn": "100555666700003" }))
            .await;
    let sb = json!({ "kind": "self_billed", "customer_id": copper, "issue_date": "2026-11-20", "payment_means": "10",
                     "lines": [{ "description": "Scrap collection", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                 "unit_price": "1000", "tax_category": "S" }] });
    let sb = issue(&mut ceo, &a, sb).await;
    let q4 = ceo.ok("GET", &format!("{a}/filings/vat/2026-10-01"), None).await;
    let not_sent = refs(&q4, "einvoice_not_sent");
    assert!(not_sent.as_array().unwrap().contains(&sb["id"]), "{not_sent}");

    // The worklist: all late (past 15 and 20 November, not sent); a voluntary adopter risks no penalty yet.
    let w = ceo.ok("GET", &format!("{a}/einvoices/worklist"), None).await;
    assert_eq!(w["counts"]["late"], 4, "{w}");
    let kinds: Vec<&str> = w["documents"].as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"self_billed"), "{w}");
    assert_eq!(w["exposure"]["total_aed"], "0.00");
    let list = ceo.ok("GET", &format!("{a}/invoices"), None).await;
    let row = list.as_array().unwrap().iter().find(|i| i["id"] == late["id"]).unwrap();
    assert_eq!((&row["einvoice_late"], &row["einvoice_due"]), (&json!(true), &json!("2026-11-15")));
    let bell = ceo.ok("GET", &format!("{a}/notifications?notices=true"), None).await;
    assert_eq!(bell["einvoices"]["late"], 4, "{bell}");
    let due: Option<time::Date> = sqlx::query_scalar("SELECT einvoice_due FROM invoices WHERE id = $1::uuid")
        .bind(late["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(due.map(|d| d.to_string()).as_deref(), Some("2026-11-15"));
}

#[tokio::test]
async fn a_business_sale_requires_reassessment_of_a_consumer_only_profile() {
    let Some((db, mut b)) = setup("business").await else { return };
    let base = company(&mut b, "Falcon", 12).await;
    let profile = format!("{base}/einvoicing/profile");
    let retail = json!({"phase":"b2c_only"});
    b.ok("PUT", &profile, Some(retail.clone())).await;
    let cid = base.rsplit('/').next().unwrap();
    let old: Vec<u8> = sqlx::query_scalar("SELECT einvoicing_enc FROM companies WHERE id=$1::uuid")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    let consumer = customer(&mut b, &base, "Aisha", json!({"kind":"individual","trn":null})).await;
    assert_eq!(issue(&mut b, &base, draft(&consumer, "2028-01-02", None, service("20"))).await["b2c"], true);
    let tourist = customer(
        &mut b,
        &base,
        "Tourist",
        json!({"kind":"individual","trn":null,"foreign_tax_id":"TIN12345",
        "address":{"street":"Main Street","city":"Berlin","region":"Berlin","country":"DE"}}),
    )
    .await;
    assert_eq!(issue(&mut b, &base, draft(&tourist, "2028-01-02", None, service("500"))).await["b2c"], true);
    let buyer = customer(&mut b, &base, "Oasis", json!({})).await;
    let mut body = draft(&buyer, "2028-01-03", None, service("100"));
    body["issue_date_reason"] = json!("Paper invoice issued during an outage");
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
    let path = format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap());
    let (status, err) = b.call("POST", &path, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("business_transaction")));
    b.ok("PUT", &profile, Some(json!({"phase":"auto"}))).await;
    assert!(b.ok("POST", &path, None).await["einvoice_due"].is_string());
    assert_eq!(b.call("PUT", &profile, Some(retail)).await.0, StatusCode::CONFLICT);
    // A profile saved before the business sale must not hide an existing transmission obligation.
    sqlx::query("UPDATE companies SET einvoicing_enc=$2 WHERE id=$1::uuid")
        .bind(cid)
        .bind(old)
        .execute(&db)
        .await
        .unwrap();
    let work = b.ok("GET", &format!("{base}/einvoices/worklist"), None).await;
    assert_eq!(work["counts"]["to_send"], 1);
}

#[tokio::test]
async fn excluded_transactions_are_not_sent_unless_chosen() {
    let Some((_db, mut ceo)) = setup("excluded").await else { return };
    let a = company(&mut ceo, "Falcon Trading LLC", 12).await;
    ceo.ok("PUT", &format!("{a}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    ceo.ok("PUT", &format!("{a}/einvoicing"), Some(json!({ "provider": "sandbox", "auto_submit": true }))).await;
    // A member of a VAT group has a TIN of its own (its Corporate Tax TRN's), never the group's.
    let mut company = ceo.ok("GET", &a, None).await["profile"].clone();
    (company["vat_group"], company["tin"], company["ct_trn"]) = (json!(true), Value::Null, Value::Null);
    let (status, err) = ceo.call("PUT", &a, Some(json!({ "profile": company.clone() }))).await;
    assert_eq!(
        (status, err["fields"]["profile.tin"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );
    company["ct_trn"] = json!("100222333400003");
    let saved = ceo.ok("PUT", &a, Some(json!({ "profile": company }))).await;
    assert_eq!(saved["profile"]["tin"], "1002223334");
    let conflict = customer(&mut ceo, &a, "Wrong registration", json!({"same_vat_group":true})).await;
    let id =
        ceo.ok("POST", &format!("{a}/invoices"), Some(draft(&conflict, "2027-01-05", None, service("10000")))).await;
    let (status, err) = ceo.call("POST", &format!("{a}/invoices/{}/issue", id["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (status, err["fields"]["customer_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("group_trn_mismatch"))
    );
    let group = customer(
        &mut ceo,
        &a,
        "Falcon Logistics",
        json!({ "same_vat_group": true, "trn":"100123456700003", "tin":"1005555555" }),
    )
    .await;
    let other = customer(&mut ceo, &a, "Oasis", json!({})).await;

    // A draft's old choice is not evidence that the final customer is a member.
    let mut changed = draft(&group, "2028-12-31", None, service("1000"));
    changed["einvoice_excluded"] = json!("tax_group");
    let draft_id =
        ceo.ok("POST", &format!("{a}/invoices"), Some(changed.clone())).await["id"].as_str().unwrap().to_string();
    changed["customer_id"] = json!(other);
    let path = format!("{a}/invoices/{draft_id}");
    ceo.ok("PUT", &path, Some(changed)).await;
    let (status, err) = ceo.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(
        (status, err["fields"]["einvoice_excluded"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    // Only the 24 months from 1 January 2027 qualify (MD 197/2026, Art. 4(1)(f)).
    let before = issue(&mut ceo, &a, draft(&group, "2026-12-31", None, service("1000"))).await;
    assert_eq!(before["einvoice_excluded"], Value::Null);
    let ex = issue(&mut ceo, &a, draft(&group, "2027-01-01", None, service("1000"))).await;
    assert_eq!((&ex["einvoice_excluded"], &ex["einvoice"]["status"]), (&json!("tax_group"), &json!("not_sent")));
    let sent = issue(&mut ceo, &a, draft(&other, "2026-12-01", None, service("1000"))).await;
    assert_eq!(sent["einvoice"]["status"], "accepted", "others go as issued");
    assert_eq!(ex["lines"][0]["tax_category"], "O");
    assert_eq!(ex["totals"]["tax_total"], "0.00");
    assert_eq!(ex["totals"]["tax_inclusive"], "1000.00");
    let ex_id = ex["id"].as_str().unwrap();
    let (status, err) = ceo.call("POST", &format!("{a}/invoices/{ex_id}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("excluded")));
    let bulk = ceo.ok("POST", &format!("{a}/einvoices/submit"), Some(json!({ "ids": [ex_id] }))).await;
    assert_eq!(bulk["results"][0]["error"], "excluded");
    let q1 = ceo.ok("GET", &format!("{a}/filings/vat/2027-01-01"), None).await;
    assert!(!refs(&q1, "einvoice_not_sent").as_array().unwrap().contains(&ex["id"]), "not an e-invoice to send");
    // Sent voluntarily (MD 243/2025 Art. 4(3)): then an e-invoice like any other.
    let v = ceo.ok("POST", &format!("{a}/invoices/{ex_id}/submit?voluntary=true"), None).await;
    assert_eq!((&v["einvoice"]["status"], &v["einvoice_voluntary"]), (&json!("accepted"), &json!(true)));
    assert!(v["einvoice_due"].is_string());
    // A note follows its invoice: an e-invoice when the invoice was sent voluntarily, and excluded as the invoice
    // was, even after the exclusion's window (it counts from the invoice: no 422 for the credit note).
    let vcn = credit(&mut ceo, &a, &ex, "2027-01-10").await;
    assert_eq!((&vcn["einvoice_excluded"], &vcn["einvoice"]["status"]), (&Value::Null, &json!("accepted")), "{vcn}");
    // Sent voluntarily as its invoice was, so it risks no penalty either (MD 243/2025 Art. 4(3)).
    assert_eq!(vcn["einvoice_voluntary"], true, "{vcn}");
    let last = issue(&mut ceo, &a, draft(&group, "2028-12-31", None, service("1000"))).await;
    assert_eq!(last["einvoice_excluded"], "tax_group");
    let cn = credit(&mut ceo, &a, &last, "2029-01-15").await;
    assert_eq!(
        (&cn["einvoice_excluded"], &cn["einvoice"]["status"]),
        (&json!("tax_group"), &json!("not_sent")),
        "{cn}"
    );
    // From 1 January 2029 the same sale is in scope; choosing the exclusion then is refused. (Dated ahead, so with the
    // reason an e-invoice dated another day than it is issued needs.)
    let mut d = draft(&group, "2029-01-01", None, service("1000"));
    d["issue_date_reason"] = json!("Dated as the scenario needs");
    let later = issue(&mut ceo, &a, d).await;
    assert_eq!(later["einvoice_excluded"], Value::Null);
    let mut d = draft(&other, "2029-01-02", None, service("1000"));
    d["einvoice_excluded"] = json!("tax_group");
    let id = ceo.ok("POST", &format!("{a}/invoices"), Some(d)).await["id"].as_str().unwrap().to_string();
    let (status, err) = ceo.call("POST", &format!("{a}/invoices/{id}/issue"), None).await;
    assert_eq!(
        (status, err["fields"]["einvoice_excluded"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("expired"))
    );

    // Exempt financial services are excluded; an ordinary exempt supply (residential rent) is not.
    let exempt = |code: &str| {
        json!([{ "description": "Service", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                       "unit_price": "500", "tax_category": "E", "exemption_code": code }])
    };
    let fin = issue(&mut ceo, &a, draft(&other, "2026-12-02", None, exempt("DL8.46.1"))).await;
    let rent = issue(&mut ceo, &a, draft(&other, "2026-12-02", None, exempt("DL8.46.2"))).await;
    assert_eq!((&fin["einvoice_excluded"], &rent["einvoice_excluded"]), (&json!("financial_services"), &Value::Null));
    let bill = issue(&mut ceo, &a, draft(&other, "2026-09-10", None, exempt("DL8.46.1"))).await;
    let notices = format!("{a}/notifications?notices=true");
    let before = ceo.ok("GET", &notices, None).await["einvoices"]["late"].as_i64().unwrap_or_default();
    ceo.ok("POST", &format!("{a}/invoices/{}/submit?voluntary=true", bill["id"].as_str().unwrap()), None).await;
    let invoices = ceo.ok("GET", &format!("{a}/invoices"), None).await;
    let row = invoices.as_array().unwrap().iter().find(|r| r["id"] == bill["id"]).unwrap();
    assert_eq!(row["einvoice_late"], true);
    assert_eq!(row["einvoice_due"], "2026-09-24");
    assert_eq!(ceo.ok("GET", &notices, None).await["einvoices"]["late"], before + 1);
    let list = ceo.ok("GET", &format!("{a}/einvoices/worklist"), None).await;
    assert_eq!(list["exposure"]["total_aed"], "0.00");
    for (reason, lines) in [("financial_services", service("100")), ("sovereign", service("100"))] {
        let mut d = draft(&other, "2026-12-03", None, lines);
        d["einvoice_excluded"] = json!(reason);
        let id = ceo.ok("POST", &format!("{a}/invoices"), Some(d)).await["id"].as_str().unwrap().to_string();
        let (status, err) = ceo.call("POST", &format!("{a}/invoices/{id}/issue"), None).await;
        assert_eq!(
            (status, err["fields"]["einvoice_excluded"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
        );
    }
}

#[tokio::test]
async fn exclusions_require_evidence_and_respect_customs_limits() {
    let (smtp, inbox) = common::fake_smtp().await;
    let Some((_, mut b, email)) = setup_mail("agent", Some(smtp)).await else { return };
    common::verify_email(&mut b, &inbox, &email).await;
    let a = company(&mut b, "Importer LLC", 12).await;
    let buyer = customer(&mut b, &a, "Oasis", json!({})).await;
    let mut body = draft(&buyer, "2027-06-30", None, service("100"));
    body["issue_date_reason"] = json!("Recorded from signed original");
    body["einvoice_excluded"] = json!("import_agent");
    body["customs_cleared_on"] = json!("2027-06-30");
    body["customs_value_aed"] = json!("1000.01");
    assert_eq!(b.call("POST", &format!("{a}/invoices"), Some(body.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    body["customs_value_aed"] = json!("1000.00");
    body["issue_date"] = json!("2027-07-01");
    let refused = async |b: &mut Browser, draft: Value| {
        let d = b.ok("POST", &format!("{a}/invoices"), Some(draft)).await;
        let (code, err) = b.call("POST", &format!("{a}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        err["fields"].clone()
    };
    assert_eq!(refused(&mut b, body.clone()).await["exclusion_evidence"], "required");
    body["exclusion_evidence"] = json!("Article 50, clearance declaration 123, registered agent");
    let issued = issue(&mut b, &a, body.clone()).await;
    assert_eq!(issued["einvoice_excluded"], "import_agent");
    assert_eq!(issued["totals"]["tax_total"], "5.00");
    assert!(issued["einvoice_due"].is_null());
    body["customs_cleared_on"] = json!("2027-07-01");
    body["issue_date"] = json!("2027-07-01");
    assert_eq!(refused(&mut b, body.clone()).await["einvoice_excluded"], "expired");

    // A schedule repeats the sale, never the clearance of an earlier consignment: its drafts wait for their own.
    let start = (time::OffsetDateTime::now_utc() + time::Duration::hours(4)).date().to_string();
    body["customs_cleared_on"] = json!("2027-06-30");
    let mut schedule = json!({ "template": body, "frequency": "weekly", "start_date": start, "max_runs": 1,
                               "auto_issue": true });
    let (code, err) = b.call("POST", &format!("{a}/recurring"), Some(schedule.clone())).await;
    assert_eq!(
        (code, err["fields"]["auto_issue"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("customs_per_supply"))
    );
    schedule["auto_issue"] = json!(false);
    let r = b.ok("POST", &format!("{a}/recurring"), Some(schedule)).await;
    b.ok("POST", &format!("{a}/automation/run"), None).await;
    let detail = b.ok("GET", &format!("{a}/recurring/{}", r["id"].as_str().unwrap()), None).await;
    let run = format!("{a}/invoices/{}", detail["history"][0]["invoice_id"].as_str().unwrap());
    let made = b.ok("GET", &run, None).await;
    assert_eq!(made["einvoice_excluded"], "import_agent");
    for fact in ["customs_cleared_on", "customs_value_aed", "exclusion_evidence"] {
        assert!(made[fact].is_null(), "{fact}: {made}");
    }
    let (code, err) = b.call("POST", &format!("{run}/issue"), None).await;
    assert_eq!(
        (code, err["fields"]["exclusion_evidence"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );

    let profile = format!("{a}/einvoicing/profile");
    let mut claim = json!({"non_taxable_from":"2026-12-27"});
    assert_eq!(b.call("PUT", &profile, Some(claim.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let mut p = b.ok("GET", &a, None).await["profile"].clone();
    p["legal_form"] = json!("sole_establishment");
    p["vat_registered"] = json!(false);
    p["trn"] = Value::Null;
    p["tin"] = Value::Null;
    b.ok("PUT", &a, Some(json!({"profile":p}))).await;
    let scope = b.ok("PUT", &profile, Some(claim.clone())).await;
    assert_eq!(scope["scope"]["phase"], "non_taxable_individual");
    assert!(scope["scope"]["asp_by"].is_null() && scope["scope"]["mandatory_from"].is_null());
    let list = b.ok("GET", &format!("{a}/einvoices/worklist"), None).await;
    assert_eq!(list["exposure"]["total_aed"], "0.00");
    body["lines"][0]["tax_category"] = json!("O");
    body["customs_cleared_on"] = json!("2027-06-30");
    assert_eq!(refused(&mut b, body).await["einvoice_excluded"], "invalid");
    let mut unsent = Vec::new();
    for reason in ["board_duties", "non_taxable_individual"] {
        let mut d = draft(&buyer, "2027-01-05", None, service("100"));
        d["lines"][0]["tax_category"] = json!("O");
        d["einvoice_excluded"] = json!(reason);
        d["exclusion_evidence"] = json!("Natural person, appointment and VAT status confirmed");
        let s = issue(&mut b, &a, d).await;
        assert_eq!(s["einvoice_excluded"], reason);
        let path = format!("{a}/invoices/{}", s["id"].as_str().unwrap());
        b.ok("POST", &format!("{path}/share"), None).await;
        let mail = b.ok("POST", &format!("{path}/email"), Some(json!({"to":["buyer@example.ae"]}))).await;
        assert_eq!(mail["ok"], true);
        let sent = inbox.lock().unwrap().last().unwrap().clone();
        assert!(sent.contains("application/pdf") && !sent.contains("application/xml"), "{sent}");
        let (code, err) = b.call("POST", &format!("{path}/submit?voluntary=true"), None).await;
        assert_eq!((code, err["fields"]["company.tin"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
        assert_eq!(b.ok("GET", &path, None).await["einvoice_excluded"], reason);
        unsent.push(path);
    }
    let mut p = b.ok("GET", &a, None).await["profile"].clone();
    p["tin"] = json!("1001234567");
    b.ok("PUT", &a, Some(json!({"profile":p}))).await;
    b.ok("PUT", &format!("{a}/einvoicing"), Some(json!({"provider":"sandbox"}))).await;
    for path in unsent {
        let sent = b.ok("POST", &format!("{path}/submit?voluntary=true"), None).await;
        assert_eq!(sent["einvoice"]["status"], "accepted");
        let xml = b.ok("GET", &format!("{path}/xml"), None).await;
        assert!(xml.as_str().unwrap().contains(">1001234567<"));
        assert_eq!(sent["totals"]["tax_total"], "0.00");
    }
    // Goods without an HS code, to be paid to an IBAN the profile does not have yet: both issue. Entered in the item and
    // the profile, they complete the invoice; a line without an item can only be credited and re-issued.
    let mut p = b.ok("GET", &a, None).await["profile"].clone();
    let bank = std::mem::take(&mut p["bank"]);
    b.ok("PUT", &a, Some(json!({"profile":p.clone()}))).await;
    let mut dates = json!({ "name": "Dates", "item_type": "G", "unit_code": "KGM", "price": "1000", "currency": "AED",
                            "tax_category": "O" });
    let item = b.ok("POST", &format!("{a}/items"), Some(dates.clone())).await["id"].as_str().unwrap().to_string();
    let mut goods = Vec::new();
    for item in [json!(item), Value::Null] {
        let lines = json!([{ "description": "Dates", "item_type": "G", "quantity": "1", "unit_code": "KGM",
                             "unit_price": "1000", "tax_category": "O", "item_id": item }]);
        let mut d = draft(&buyer, "2027-01-05", None, lines);
        d["einvoice_excluded"] = json!("non_taxable_individual");
        d["exclusion_evidence"] = json!("Natural person, VAT status confirmed");
        let s = issue(&mut b, &a, d).await;
        goods.push(format!("{a}/invoices/{}", s["id"].as_str().unwrap()));
    }
    let (code, err) = b.call("POST", &format!("{}/submit?voluntary=true", goods[0]), None).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["fields"], json!({ "lines.0.hs_code": "required", "payment_means": "requires_iban" }));
    dates["hs_code"] = json!("080410");
    b.ok("PUT", &format!("{a}/items/{item}"), Some(dates)).await;
    p["bank"] = bank;
    b.ok("PUT", &a, Some(json!({"profile":p}))).await;
    let sent = b.ok("POST", &format!("{}/submit?voluntary=true", goods[0]), None).await;
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["lines"][0]["hs_code"].as_str()),
        (Some("accepted"), Some("080410"))
    );
    let xml = b.ok("GET", &format!("{}/xml", goods[0]), None).await;
    assert!(xml.as_str().unwrap().contains("AE070331234567890123456"), "{xml}");
    let (code, err) = b.call("POST", &format!("{}/submit?voluntary=true", goods[1]), None).await;
    assert_eq!((code, err["error"].as_str()), (StatusCode::CONFLICT, Some("reissue_required")), "{err}");
    assert_eq!(b.ok("GET", &goods[1], None).await["einvoice_excluded"], "non_taxable_individual");
    let mut natural = draft(&buyer, &fiscenvo::invoices::today().to_string(), None, service("100"));
    natural["lines"][0]["tax_category"] = json!("O");
    let original = issue(&mut b, &a, natural.clone()).await;
    assert_eq!(original["einvoice_excluded"], "non_taxable_individual");
    let replacement =
        b.ok("POST", &format!("{a}/invoices/{}/reissue", original["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!(replacement["credit_note"]["einvoice_excluded"], "non_taxable_individual");
    assert!(replacement["draft"]["einvoice_excluded"].is_null());
    let path = format!("{a}/invoices/{}/issue", replacement["draft"]["id"].as_str().unwrap());
    assert_eq!(b.ok("POST", &path, None).await["einvoice_excluded"], "non_taxable_individual");
    claim["vat_due_from"] = json!("2027-08-02");
    let scope = b.ok("PUT", &profile, Some(claim)).await;
    assert_eq!(scope["scope"]["mandatory_from"], "2027-08-02");
    for date in ["2027-08-01", "2027-08-02"] {
        let mut d = draft(&buyer, date, None, service("100"));
        d["lines"][0]["tax_category"] = json!("O");
        d["issue_date_reason"] = json!("Signed original");
        let s = issue(&mut b, &a, d).await;
        assert_eq!(s["einvoice_due"].is_string(), date == "2027-08-02");
        assert_eq!(s["einvoice_excluded"].as_str(), (date == "2027-08-01").then_some("non_taxable_individual"));
    }
    b.ok("PUT", &profile, Some(json!({"non_taxable_from":"2026-12-27","voluntary_from":"2027-01-01"}))).await;
    b.ok("PUT", &format!("{a}/einvoicing"), Some(json!({"provider":"sandbox","auto_submit":true}))).await;
    natural["issue_date"] = json!("2027-01-05");
    natural["issue_date_reason"] = json!("Signed original");
    let adopted = issue(&mut b, &a, natural).await;
    assert!(adopted["einvoice_excluded"].is_null());
    assert_eq!(adopted["einvoice_voluntary"], true);
    assert_eq!(adopted["einvoice"]["status"], "accepted");
    assert_eq!(adopted["einvoice_due"], "2027-01-25"); // 14 weekdays after Tuesday 5 January
    let list = b.ok("GET", &format!("{a}/einvoices/worklist"), None).await;
    assert_eq!(list["exposure"]["total_aed"], "0.00");
    // A dated end to the exclusion can put the first mandatory day on leap day.
    b.ok("PUT", &profile, Some(json!({"non_taxable_from":"2026-12-27","vat_due_from":"2028-02-29"}))).await;
    let mut cargo = draft(&buyer, "2030-03-01", None, service("100"));
    cargo["lines"][0]["tax_category"] = json!("O");
    cargo["einvoice_excluded"] = json!("airway_bill");
    assert_eq!(refused(&mut b, cargo).await["einvoice_excluded"], "expired");
}

#[tokio::test]
async fn changes_of_registered_data_are_reported_to_the_fta_and_the_provider() {
    let Some((db, mut ceo)) = setup("changes").await else { return };
    let a = company(&mut ceo, "Falcon Trading LLC", 12).await;
    let cid: uuid::Uuid = a.trim_start_matches("/api/companies/").parse().unwrap();
    let mut company = ceo.ok("GET", &a, None).await["profile"].clone();
    company["phone"] = json!("+97140000000");
    ceo.ok("PUT", &a, Some(json!({ "profile": company.clone() }))).await;
    let profile = format!("{a}/einvoicing/profile");
    assert_eq!(ceo.ok("GET", &profile, None).await["profile"]["changes"], json!([]), "a phone is not registered data");
    company["address"]["street"] = json!("Al Wasl Road");
    ceo.ok("PUT", &a, Some(json!({ "profile": company }))).await;
    let changes = ceo.ok("GET", &profile, None).await["profile"]["changes"].clone();
    assert_eq!(changes.as_array().unwrap().len(), 1, "{changes}");
    let c = &changes[0];
    let today = fiscenvo::invoices::today();
    let holidays = fiscenvo::filings::holidays(&db, cid).await.unwrap();
    let after = |n| fiscenvo::filings::business_days_after(&holidays, today, n).to_string();
    assert_eq!((&c["fields"], c["fta_due"].as_str()), (&json!(["address"]), Some(after(20).as_str())));
    let overview = ceo.ok("GET", &format!("{a}/filings"), None).await;
    assert!(notices(&overview).contains(&("einvoicing_fta_update".into(), after(20))), "{overview}");

    // The FTA confirmed it today: the provider is told within 5 Business Days.
    let path = format!("{a}/einvoicing/changes/{}", c["id"].as_str().unwrap());
    let (status, err) = ceo.call("PUT", &path, Some(json!({ "asp_notified_on": today.to_string() }))).await;
    assert_eq!(
        (status, err["fields"]["asp_notified_on"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let c = ceo.ok("PUT", &path, Some(json!({ "fta_confirmed_on": today.to_string() }))).await;
    assert_eq!(c["asp_due"].as_str(), Some(after(5).as_str()));
    let overview = ceo.ok("GET", &format!("{a}/filings"), None).await;
    assert!(notices(&overview).contains(&("einvoicing_asp_update".into(), after(5))), "{overview}");
    let c = ceo
        .ok("PUT", &path, Some(json!({ "asp_notified_on": today.to_string(), "evidence": "Email to the provider" })))
        .await;
    assert_eq!(c["open"], false);
    let overview = ceo.ok("GET", &format!("{a}/filings"), None).await;
    assert!(!notices(&overview).iter().any(|(code, _)| code.ends_with("_update")), "{overview}");
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = 'einvoicing.data_change_updated'",
    )
    .bind(cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, 2);

    // A TRN entered here for the first time is no change of data the FTA holds: nothing to report.
    let fresh = json!({ "legal_name": "Dune Traders LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2",
                        "legal_id_authority": "DET", "vat_registered": false,
                        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
                        "bank": { "iban": "AE070331234567890123456" } });
    let dune = ceo.ok("POST", "/api/companies", Some(json!({ "profile": fresh }))).await["company"]["id"]
        .as_str()
        .map(|id| format!("/api/companies/{id}"))
        .unwrap();
    let mut company = ceo.ok("GET", &dune, None).await["profile"].clone();
    (company["vat_registered"], company["trn"]) = (json!(true), json!("100345678900003"));
    ceo.ok("PUT", &dune, Some(json!({ "profile": company }))).await;
    assert_eq!(ceo.ok("GET", &format!("{dune}/einvoicing/profile"), None).await["profile"]["changes"], json!([]));
}

/// The provider and go-live dates of the company's phase are emailed to owners and admins 90, 30 and 7 days before,
/// once per stage, unless reminders are off (Settings → Tax); the provider's notice and email name the phase. What
/// is due depends on today: the test works it out as the app does (the stages are unit-tested on fixed dates).
#[tokio::test]
async fn deadlines_are_emailed_once_per_stage() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = common::fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let email = format!("remind-{run}@mandate.ae");
    ceo.register("Aisha", &email, "correct horse battery staple").await;
    common::verify_email(&mut ceo, &inbox, &email).await;
    let today = fiscenvo::invoices::today();
    let due = |d: time::Date| (0..=90).contains(&(d - today).whole_days());
    let d = |s: &str| time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]")).unwrap();
    for (phase, provider_code, dates) in [
        (json!({ "phase": "government" }), "einvoicing_asp_deadline_government", ["2027-03-31", "2027-10-01"]),
        (
            json!({ "revenue_aed": "60000000", "revenue_year_end": "2025-12-31", "evidence": "Audited FS 2025" }),
            "einvoicing_asp_deadline_large",
            ["2026-10-30", "2027-01-01"],
        ),
    ] {
        let a = company(&mut ceo, &format!("Remind {provider_code} LLC"), 12).await;
        ceo.ok("PUT", &format!("{a}/einvoicing/profile"), Some(phase)).await;
        let shown = notices(&ceo.ok("GET", &format!("{a}/filings"), None).await);
        let ahead = |code: &str, date: &str| today <= d(date) && shown.contains(&(code.to_string(), date.to_string()));
        assert_eq!(ahead(provider_code, dates[0]), today <= d(dates[0]), "{shown:?}");
        assert_eq!(ahead("einvoicing_golive", dates[1]), today <= d(dates[1]), "{shown:?}");
        assert!(!shown.iter().any(|(c, _)| c == "einvoicing_asp_deadline"), "not the second phase's notice: {shown:?}");
        let expected = dates.iter().filter(|s| due(d(s))).count() as u64;

        let off = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                          "reminders": false });
        ceo.ok("PUT", &format!("{a}/tax-settings"), Some(off.clone())).await;
        let r = ceo.ok("POST", &format!("{a}/automation/run"), None).await;
        assert_eq!(r["einvoicing_reminders"]["sent"], 0, "reminders off");
        let mut on = off;
        on["reminders"] = json!(true);
        ceo.ok("PUT", &format!("{a}/tax-settings"), Some(on)).await;
        let r = ceo.ok("POST", &format!("{a}/automation/run"), None).await;
        assert_eq!(r["einvoicing_reminders"]["sent"].as_u64(), Some(expected), "{r}");
        let r = ceo.ok("POST", &format!("{a}/automation/run"), None).await;
        assert_eq!(r["einvoicing_reminders"]["sent"], 0, "once per stage");
        if due(d(dates[1])) {
            let mail =
                common::wait_mail(&inbox, &format!("E-invoicing becomes mandatory for your business on {}", dates[1]))
                    .await;
            assert!(mail.contains("/settings?tab=einvoicing"), "{mail}");
        }
        if due(d(dates[0])) {
            common::wait_mail(&inbox, "(Government Entities)").await;
        }
    }
}

#[tokio::test]
async fn summary_requires_a_supply_date_in_the_month_it_covers() {
    let Some((_, mut b)) = setup("summary").await else { return };
    let base = company(&mut b, "Summary LLC", 12).await;
    let buyer = customer(&mut b, &base, "Oasis", json!({})).await;
    let mut body = draft(&buyer, "2026-04-05", None, service("10000"));
    body["transaction_flags"] = json!("00010000");
    body["period_start"] = json!("2026-03-01");
    body["period_end"] = json!("2026-03-31");
    for (date, code) in [(None, "required"), (Some("2026-04-01"), "out_of_range")] {
        body["supply_date"] = json!(date);
        let (status, err) = b.call("POST", &format!("{base}/invoices"), Some(body.clone())).await;
        assert_eq!((status, err["fields"]["supply_date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)));
    }
    body["supply_date"] = json!("2026-03-31");
    issue(&mut b, &base, body).await;
    let f = b.ok("GET", &format!("{base}/faf?from=2026-01-01&to=2026-03-31"), None).await;
    assert_eq!(f["summary"]["supplies"]["return_vat"], "500.00");
}

#[tokio::test]
async fn payment_before_the_issued_tax_point_requires_an_advance() {
    let Some((_, mut b)) = setup("prepay").await else { return };
    let base = company(&mut b, "Prepay LLC", 12).await;
    let buyer = customer(&mut b, &base, "Oasis", json!({})).await;
    let sale = issue(&mut b, &base, draft(&buyer, "2026-04-02", Some("2026-04-01"), service("1000"))).await;
    let path = format!("{base}/invoices/{}/payments", sale["id"].as_str().unwrap());
    let pay = |date: &str| json!({"date":date,"amount":"525","method":"bank_transfer"});
    let (status, err) = b.call("POST", &path, Some(pay("2026-03-31"))).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("advance_required")));
    b.ok("POST", &path, Some(pay("2026-04-01"))).await;
}

#[tokio::test]
async fn debit_note_vat_follows_discovery() {
    let Some((_, mut b)) = setup("increase").await else { return };
    let base = company(&mut b, "Increase LLC", 12).await;
    let buyer = customer(&mut b, &base, "Oasis", json!({})).await;
    let sale = issue(&mut b, &base, draft(&buyer, "2026-01-31", None, service("1000"))).await;
    let mut note = b.ok("POST", &format!("{base}/invoices/{}/debit-note", sale["id"].as_str().unwrap()), None).await;
    let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
    note["issue_date"] = json!("2026-04-02");
    note["debit_note"]["event_date"] = json!("2026-03-31");
    note["lines"][0]["unit_price"] = json!("10000");
    b.ok("PUT", &path, Some(note)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let f = b.ok("GET", &format!("{base}/faf?from=2026-01-01&to=2026-03-31"), None).await;
    assert_eq!(f["summary"]["supplies"]["return_vat"], "550.00");
    assert_eq!(f["summary"]["ok"], true);
}

/// The PINT AE release (docs/E-INVOICING.md "PINT AE versions"): the company's setting decides the release of the next
/// document issued, which keeps it, so its XML stays as issued after the setting changes. Under the legacy release a
/// service needs its service accounting code, and the readiness list names the services without one.
#[tokio::test]
async fn the_pint_ae_release_follows_the_setting_and_stays_with_the_document() {
    let Some((db, mut ceo)) = setup("pint").await else { return };
    let base = company(&mut ceo, "Falcon Trading LLC", 12).await;
    let cid: uuid::Uuid = base.trim_start_matches("/api/companies/").parse().unwrap();
    let buyer = customer(&mut ceo, &base, "Oasis", json!({})).await;
    let profile = format!("{base}/einvoicing/profile");
    let p = ceo.ok("GET", &profile, None).await;
    assert_eq!(p["profile"]["pint_rules"], "current");
    assert_eq!(p["pint_versions"], json!({ "current": "1.0.5", "legacy": "1.0.4" }));
    let (status, err) = ceo.call("PUT", &profile, Some(json!({ "phase": "auto", "pint_rules": "1.0.3" }))).await;
    assert_eq!((status, err["fields"]["pint_rules"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    // Half a cent off (50% of 1.15): 1.0.5 states the percentage, 1.0.4 cannot take it (ibr-131-ae) and leaves it out.
    let today = fiscenvo::invoices::today().to_string();
    let lines = |code: Option<&str>| {
        json!([{ "description": "Sample service", "item_type": "S", "quantity": "1", "unit_code": "C62",
                 "unit_price": "1.15", "discount_percent": "50", "tax_category": "S", "service_code": code }])
    };
    let stated = "<cbc:MultiplierFactorNumeric>50</cbc:MultiplierFactorNumeric>";
    let first = issue(&mut ceo, &base, draft(&buyer, &today, None, lines(None))).await;
    assert_eq!(first["pint_version"], "1.0.5");
    let first_id = first["id"].as_str().unwrap().to_string();
    let first_xml = xml(&mut ceo, &base, &first_id).await;
    assert!(first_xml.contains(stated) && !first_xml.contains("schemeID=\"SAC\""));

    ceo.ok("PUT", &profile, Some(json!({ "phase": "auto", "pint_rules": "legacy", "voluntary_from": today }))).await;
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = 'einvoicing.profile_updated' \
         AND details->>'pint_rules' = 'legacy'",
    )
    .bind(cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, 1);
    // An item of services without its code is a gap now.
    let item = json!({ "name": "Consulting hour", "item_type": "S", "unit_code": "HUR", "price": "300", "currency": "AED",
                       "tax_category": "S" });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await;
    let gaps = ceo.ok("GET", &format!("{base}/einvoicing/readiness"), None).await["items"].clone();
    assert!(
        gaps.as_array().unwrap().iter().any(|g| g["id"] == item["id"] && g["missing"] == json!(["service_code"])),
        "{gaps}"
    );

    // The next document follows 1.0.4: a service needs its code (ibr-185-ae) …
    let id = ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&buyer, &today, None, lines(None)))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!(
        (status, err["fields"]["lines.0.service_code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );
    let second = issue(&mut ceo, &base, draft(&buyer, &today, None, lines(Some("998313")))).await;
    assert_eq!(second["pint_version"], "1.0.4");
    let second_id = second["id"].as_str().unwrap().to_string();
    let second_xml = xml(&mut ceo, &base, &second_id).await;
    assert!(second_xml.contains("<cbc:ID schemeID=\"SAC\">998313</cbc:ID>") && !second_xml.contains(stated));
    // … while the one issued before keeps its release, byte for byte.
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{first_id}"), None).await["pint_version"], "1.0.5");
    assert_eq!(xml(&mut ceo, &base, &first_id).await, first_xml);

    // Back to the current release: no code asked for, and the legacy document stays as issued.
    ceo.ok("PUT", &profile, Some(json!({ "phase": "auto", "pint_rules": "current" }))).await;
    let third = issue(&mut ceo, &base, draft(&buyer, &today, None, lines(None))).await;
    assert_eq!(third["pint_version"], "1.0.5");
    assert_eq!(xml(&mut ceo, &base, &second_id).await, second_xml);
}

async fn xml(b: &mut Browser, base: &str, id: &str) -> String {
    b.call("GET", &format!("{base}/invoices/{id}/xml"), None).await.1.as_str().unwrap().to_string()
}
