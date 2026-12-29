//! Corporate Tax extensions end to end: the transfer pricing disclosure from tagged counterparties,
//! a Qualifying Free Zone Person's revenue split and de minimis test, and a Tax Group of two
//! companies filing one computation, with the roles each needs. Rules: docs/CORPORATE-TAX.md.
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

async fn company(b: &mut Browser, name: &str, trn: &str) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": trn,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.ok(
        "PUT",
        &format!("/api/companies/{cid}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    cid
}

async fn customer(b: &mut Browser, cid: &str, name: &str, trn: &str) -> String {
    b.ok(
        "POST",
        &format!("/api/companies/{cid}/customers"),
        Some(json!({ "kind": "business", "name": name, "legal_name": name, "trn": trn, "legal_id":"2", "legal_id_type":"TL", "legal_id_authority":"DET",
                     "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Issues an invoice with one line per (item type, net amount); returns its id.
async fn sell(b: &mut Browser, cid: &str, customer: &str, date: &str, lines: &[(&str, &str)]) -> String {
    let lines: Vec<Value> = lines
        .iter()
        .map(|(kind, net)| {
            json!({ "description": "Supply", "item_type": kind, "quantity": "1", "unit_code": "C62",
                    "unit_price": net, "tax_category": "S", "hs_code": (*kind == "G").then_some("847130") })
        })
        .collect();
    let d = b
        .ok(
            "POST",
            &format!("/api/companies/{cid}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": "AED",
                         "issue_date_reason": (date >= "2027-01-01").then_some("Recorded from the original invoice after an outage"),
                         "payment_means": "30", "transaction_flags": "00000000", "lines": lines })),
        )
        .await;
    let id = d["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("/api/companies/{cid}/invoices/{id}/issue"), None).await;
    id
}

async fn spend(b: &mut Browser, cid: &str, date: &str, net: &str, supplier: &str, trn: Option<&str>) -> String {
    let mut e = json!({ "date": date, "supplier_name": supplier, "supplier_country": "AE", "description": "Cost",
                        "category": "professional_fees", "currency": "AED", "net_amount": net, "vat_amount": "0",
                        "treatment": "zero", "recoverable_percent": "100" });
    if let Some(trn) = trn {
        e["supplier_trn"] = json!(trn);
    }
    b.ok("POST", &format!("/api/companies/{cid}/expenses"), Some(e)).await["id"].as_str().unwrap().to_string()
}

async fn invite(owner: &mut Browser, cid: &str, who: &mut Browser, email: &str, role: &str) {
    let inv = owner
        .ok("POST", &format!("/api/companies/{cid}/invitations"), Some(json!({ "email": email, "role": role })))
        .await;
    who.ok("POST", "/api/invitations/accept", Some(json!({ "token": inv["token"] }))).await;
}

async fn bearer(app: &Router, token: &str, method: &str, path: &str, body: Option<Value>) -> StatusCode {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let _ = res.into_body().collect().await;
    status
}

fn has_check(ct_filing: &Value, code: &str) -> bool {
    ct_filing["checks"].as_array().unwrap().iter().any(|c| c["code"] == code)
}

#[tokio::test]
async fn transfer_pricing_qfzp_and_tax_groups() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("ctg-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, PW).await;

    // --- Transfer pricing disclosure ---------------------------------------------------------
    let (trn_a, trn_b, trn_parent, trn_out) =
        ("100123456700003", "100765432100003", "100555666700003", "100999888700003");
    let a = company(&mut ceo, "Falcon Trading LLC", trn_a).await;
    let base = format!("/api/companies/{a}");
    let holding = customer(&mut ceo, &a, "Falcon Holding LLC", trn_parent).await;
    sell(&mut ceo, &a, &holding, "2026-03-10", &[("G", "35000000"), ("S", "500000")]).await;
    let fee = spend(&mut ceo, &a, "2026-04-01", "5500000", "Falcon Holding LLC", Some(trn_parent)).await;
    let director = spend(&mut ceo, &a, "2026-05-01", "600000", "Omar Al Falasi", None).await;

    let mut acct = Browser::new(&app);
    let acct_email = format!("ctg-acct-{run}@falcon.ae");
    acct.register("Sara", &acct_email, PW).await;
    invite(&mut ceo, &a, &mut acct, &acct_email, "accountant").await;
    let mut viewer = Browser::new(&app);
    let viewer_email = format!("ctg-view-{run}@falcon.ae");
    viewer.register("Ali", &viewer_email, PW).await;
    invite(&mut ceo, &a, &mut viewer, &viewer_email, "viewer").await;

    let parties = json!({ "parties": [
        { "name": "Falcon Holding LLC", "customer_id": holding, "trn": trn_parent, "country": "AE",
          "related_party": true, "basis": "ownership" },
        { "name": "Omar Al Falasi", "country": "AE", "connected_person": true, "basis": "director" },
    ]});
    let (status, _) = viewer.call("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewers cannot tag counterparties");
    let (status, err) = acct
        .call(
            "PUT",
            &format!("{base}/ct-profile/related-parties"),
            Some(json!({ "parties": [{ "name": "X", "country": "AE" }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["parties.0.related_party"].as_str(), err["fields"]["parties.0.basis"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"), Some("invalid"))
    );
    let profile = acct.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    let holding_party = profile["related_parties"][0]["id"].as_str().unwrap().to_string();
    // An admin saving the rest of the profile keeps the tags.
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true }))).await;
    let profile = ceo.ok("GET", &format!("{base}/ct-profile"), None).await;
    assert_eq!(profile["related_parties"].as_array().unwrap().len(), 2);

    let ct = format!("{base}/filings/ct/2026-01-01");
    let f = ceo.ok("GET", &ct, None).await;
    let tp = &f["ct"]["transfer_pricing"];
    // 35.5m sales + 5.5m services bought = 41m > 40m: the schedule is required.
    assert_eq!(
        (tp["related_total"].as_str(), tp["related_required"].as_bool()),
        (Some("41000000.00"), Some(true)),
        "{tp}"
    );
    let row = |tp: &Value, kind: &str, income: bool| {
        tp["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["type"] == kind && (r["income"] != "0.00") == income)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        (row(tp, "goods", true)["disclose"].as_bool(), row(tp, "services", true)["disclose"].as_bool()),
        (Some(true), Some(true))
    );
    assert_eq!(tp["by_type"]["services"], "6000000.00", "income and expenditure add up per type");
    // The director was paid 600k: above AED 500,000 for one Connected Person.
    assert_eq!(
        (tp["connected"][0]["value"].as_str(), tp["connected_required"].as_bool()),
        (Some("600000.00"), Some(true))
    );
    assert!(has_check(&f, "ct_tp_disclosure_required") && has_check(&f, "ct_connected_disclosure_required"));
    // The director's expense is from a tagged Connected Person but not flagged: the add-back review sees it.
    assert!(has_check(&f, "ct_connected_unflagged") && has_check(&f, "ct_connected_persons_review"));
    assert_eq!(f["ct"]["connected_persons_paid"], "600000.00");

    // Each document's type is visible and can be changed; loans without documents are added by hand.
    let c = acct.ok("GET", &format!("{ct}/classification"), None).await;
    let fee_txn = c["related"].as_array().unwrap().iter().find(|t| t["id"] == fee.as_str()).unwrap().clone();
    assert_eq!((fee_txn["type"].as_str(), fee_txn["by"].as_str()), (Some("services"), Some("default")));
    let body = json!({ "tp": { fee.clone(): "intellectual_property" },
                       "tp_manual": [{ "party": holding_party, "type": "interest", "income": false, "amount": "1000000",
                                       "description": "Loan interest" }] });
    let (status, _) = viewer.call("PUT", &format!("{ct}/classification"), Some(body.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, err) =
        acct.call("PUT", &format!("{ct}/classification"), Some(json!({ "tp": { fee.clone(): "magic" } }))).await;
    assert_eq!(
        (status, err["fields"][format!("tp.{fee}")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let c = acct.ok("PUT", &format!("{ct}/classification"), Some(body)).await;
    assert!(c["related"].as_array().unwrap().iter().any(|t| t["id"] == fee.as_str() && t["by"] == "document"));
    let tp = ceo.ok("GET", &ct, None).await["ct"]["transfer_pricing"].clone();
    assert_eq!(
        (tp["by_type"]["intellectual_property"].as_str(), tp["related_total"].as_str()),
        (Some("5500000.00"), Some("42000000.00"))
    );
    assert_eq!(row(&tp, "interest", false)["disclose"], false, "AED 1m of interest is below the AED 4m per type");
    // `null` goes back to the default type.
    let c = acct.ok("PUT", &format!("{ct}/classification"), Some(json!({ "tp": { fee.clone(): null } }))).await;
    assert!(c["related"].as_array().unwrap().iter().any(|t| t["id"] == fee.as_str() && t["by"] == "default"), "{c}");

    // Flagging the director's expense makes the tags and flags agree.
    let mut e = ceo.ok("GET", &format!("{base}/expenses/{director}"), None).await;
    e["connected_person"] = json!(true);
    ceo.ok("PUT", &format!("{base}/expenses/{director}"), Some(e)).await;
    assert!(!has_check(&ceo.ok("GET", &ct, None).await, "ct_connected_unflagged"));

    // Exports: CSV, XLSX and PDF of the schedule.
    let (status, csv) = ceo.call("GET", &format!("{ct}/transfer-pricing?format=csv"), None).await;
    let csv = csv.as_str().unwrap().to_string();
    assert!(status.is_success() && csv.contains("Related Party (16.1)") && csv.contains("Omar Al Falasi"), "{csv}");
    let (_, xlsx) = ceo.call("GET", &format!("{ct}/transfer-pricing?format=xlsx"), None).await;
    assert!(xlsx.as_str().unwrap().starts_with("PK"));
    let (_, pdf) = ceo.call("GET", &format!("{ct}/transfer-pricing?format=pdf"), None).await;
    assert!(pdf.as_str().unwrap().starts_with("%PDF"));

    // An API token with read scope can read the schedule but not change the tags.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Reader", "scope": "read", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(bearer(&app, &token, "GET", &format!("{ct}/classification"), None).await, StatusCode::OK);
    let put = Some(json!({ "parties": [] }));
    assert_eq!(
        bearer(&app, &token, "PUT", &format!("{base}/ct-profile/related-parties"), put).await,
        StatusCode::FORBIDDEN
    );

    // --- Qualifying Free Zone Person -----------------------------------------------------------
    let fz = company(&mut ceo, "Falcon FZE", "100222333400003").await;
    let fzb = format!("/api/companies/{fz}");
    ceo.ok("PUT", &format!("{fzb}/ct-profile"), Some(json!({ "resident": true, "qualifying_free_zone": true }))).await;
    let fz_customer = customer(&mut ceo, &fz, "Jafza Trading FZE", "100444555600003").await;
    let mainland = customer(&mut ceo, &fz, "Mainland LLC", trn_out).await;
    sell(&mut ceo, &fz, &fz_customer, "2026-02-01", &[("G", "2000000")]).await;
    let local = sell(&mut ceo, &fz, &mainland, "2026-02-02", &[("S", "90000")]).await;
    spend(&mut ceo, &fz, "2026-02-03", "1000000", "Landlord", None).await;
    let fct = format!("{fzb}/filings/ct/2026-01-01");

    // Nothing is assumed: without rules every dirham is unclassified and counts as non-qualifying.
    let f = ceo.ok("GET", &fct, None).await;
    let q = &f["ct"]["qfzp"];
    assert_eq!((q["unclassified"].as_str(), q["de_minimis_met"].as_bool()), (Some("2090000.00"), Some(false)), "{q}");
    assert!(has_check(&f, "ct_qfzp_unclassified") && has_check(&f, "ct_qfzp_de_minimis_breached"));
    assert_eq!(f["ct"]["tax_due"], "64350.00", "status lost: taxed like anyone else, 9% above the band");

    let rules = json!({ "rules": [{ "by": "customer", "key": fz_customer, "class": "qualifying" }] });
    let (status, _) = viewer.call("PUT", &format!("{fzb}/ct-profile/qfzp-rules"), Some(rules.clone())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not a member of this company");
    ceo.ok("PUT", &format!("{fzb}/ct-profile/qfzp-rules"), Some(rules)).await;
    let c = ceo.ok("GET", &format!("{fct}/classification"), None).await;
    let local_line = c["revenue"].as_array().unwrap().iter().find(|l| l["id"] == local.as_str()).unwrap().clone();
    assert_eq!((local_line["class"].clone(), local_line["by"].as_str()), (Value::Null, Some("none")));
    ceo.ok("PUT", &format!("{fct}/classification"), Some(json!({ "qfzp": { local.clone(): "non_qualifying" } }))).await;
    let f = ceo.ok("GET", &fct, None).await;
    let q = &f["ct"]["qfzp"];
    // 90,000 of 2,090,000 is below 5% (104,500): within the de minimis it is Qualifying Income too
    // (CD 100/2023 Art. 3(1)(d)), so nothing is taxed.
    assert_eq!((q["de_minimis_limit"].as_str(), q["de_minimis_met"].as_bool()), (Some("104500.00"), Some(true)), "{q}");
    assert_eq!((q["taxable_non_qualifying"].as_str(), f["ct"]["tax_due"].as_str()), (Some("0.00"), Some("0.00")));
    assert!(!has_check(&f, "ct_qfzp_unclassified") && !has_check(&f, "ct_qfzp_de_minimis_breached"));
    // The adviser's own figure for the income taxed at 9% replaces the revenue share.
    let f = ceo.ok("PUT", &fct, Some(json!({ "adjustments": { "qfzp_non_qualifying_income": "100000" } }))).await;
    assert_eq!(
        (f["ct"]["qfzp"]["allocation"].as_str(), f["ct"]["tax_due"].as_str()),
        (Some("manual"), Some("9000.00"))
    );
    // Below the AED 375,000 band the normal tax is nil: the credit is limited by the QFZP's own tax
    // (CTL Art. 47(2)), not by the tax it replaces.
    let adj = json!({ "qfzp_non_qualifying_income": "100000", "other_deductions": "800000" });
    let foreign = json!({"foreign_tax":[{"country":"GB","income":"100000","tax_paid":"5000"}]});
    let f = ceo.ok("PUT", &fct, Some(json!({ "adjustments": adj, "ct":foreign }))).await;
    assert_eq!(
        (f["ct"]["tax_due"].as_str(), f["ct"]["foreign_tax_credit"].as_str(), f["ct"]["payable"].as_str()),
        (Some("9000.00"), Some("5000.00"), Some("4000.00"))
    );
    ceo.ok("PUT", &fct, Some(json!({ "adjustments": {}, "ct":{} }))).await;
    // Another 20,000 to the mainland breaches de minimis (110,000 > 105,500).
    sell(&mut ceo, &fz, &mainland, "2026-06-01", &[("S", "20000")]).await;
    let f = ceo.ok("GET", &fct, None).await;
    assert_eq!(f["ct"]["qfzp"]["de_minimis_met"], false);
    assert_eq!(f["ct"]["qfzp"]["status_lost_until"], "2030-12-31");
    assert!(has_check(&f, "ct_qfzp_de_minimis_breached"));
    // `null` takes the choice back: the rules decide again.
    let c = ceo.ok("PUT", &format!("{fct}/classification"), Some(json!({ "qfzp": { local.clone(): null } }))).await;
    let local_line = c["revenue"].as_array().unwrap().iter().find(|l| l["id"] == local.as_str()).unwrap().clone();
    assert_eq!(local_line["by"], "none", "{local_line}");

    // --- Tax Group -------------------------------------------------------------------------------
    let b = company(&mut ceo, "Falcon Logistics LLC", trn_b).await;
    let outside = customer(&mut ceo, &a, "Oasis LLC", trn_out).await;
    let to_b = customer(&mut ceo, &a, "Falcon Logistics LLC", trn_b).await;
    let b_outside = customer(&mut ceo, &b, "Oasis LLC", trn_out).await;
    // The 2025 loss of B becomes a group loss; in 2026 A sells 100k to B, which books A's bill.
    spend(&mut ceo, &b, "2025-06-01", "100000", "Consultant", None).await;
    sell(&mut ceo, &a, &to_b, "2026-07-01", &[("S", "100000")]).await;
    let ic_bill = spend(&mut ceo, &b, "2026-07-02", "100000", "Falcon Trading LLC", Some(trn_a)).await;
    sell(&mut ceo, &b, &b_outside, "2026-07-03", &[("S", "300000")]).await;
    let _ = outside;

    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Group", "companies": [a, b] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let tg = format!("/api/groups/{gid}/tax-group");
    let mut def = json!({ "parent": a, "effective_from": "2025-01-01", "ownership": { b.clone(): "94.99" },
                          "pre_grouping_losses": { b.clone(): "50000" } });
    let (status, err) = ceo.call("PUT", &tg, Some(def.clone())).await;
    assert_eq!(
        (status, err["fields"][format!("tax_group.ownership.{b}")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("ownership_below_95"))
    );
    def["ownership"][&b] = json!("100");
    def["effective_from"] = json!("2025-02-01");
    ceo.ok(
        "PUT",
        &format!("/api/companies/{b}/ct-profile"),
        Some(json!({ "resident": true, "qualifying_free_zone": true })),
    )
    .await;
    let (_, err) = ceo.call("PUT", &tg, Some(def.clone())).await;
    assert_eq!(err["fields"]["companies.1"], "qualifying_free_zone_person", "{err}");
    assert_eq!(err["fields"]["tax_group.effective_from"], "not_period_start");
    ceo.ok("PUT", &format!("/api/companies/{b}/ct-profile"), Some(json!({ "resident": true }))).await;
    def["effective_from"] = json!("2025-01-01");
    let saved = ceo.ok("PUT", &tg, Some(def)).await;
    assert_eq!(saved["tax_group"]["parent"], a.as_str());

    // A's standalone profit 2026: 35.5m + 0.1m − 5.5m − 0.6m (plus the manual interest is not booked).
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["loss_created"], "100000.00", "{}", r["result"]);
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2026-01-01"), None).await;
    assert_eq!(r["period"]["start"], "2026-01-01");
    let starts: Vec<&str> = r["periods"].as_array().unwrap().iter().map(|p| p["start"].as_str().unwrap()).collect();
    assert_eq!(starts[..2], ["2025-01-01", "2026-01-01"], "from the group's start up to today's period");
    let m = r["members"].as_array().unwrap();
    assert_eq!(
        (m[0]["eliminated_income"].as_str(), m[1]["eliminated_costs"].as_str()),
        (Some("100000.00"), Some("100000.00"))
    );
    assert_eq!((m[0]["parent"].as_bool(), m[1]["ownership"].as_str()), (Some(true), Some("100")));
    let a_profit = m[0]["standalone_income"].as_str().unwrap().parse::<f64>().unwrap();
    let res = &r["result"];
    // Group income = A + B (200k); B's 50k pre-grouping loss goes first, then the group's 100k.
    assert_eq!(res["income_before_losses"].as_str().unwrap().parse::<f64>().unwrap(), a_profit + 200000.0);
    assert_eq!(
        (res["pre_grouping_used"].as_str(), res["losses_used"].as_str()),
        (Some("50000.00"), Some("150000.00")),
        "{res}"
    );
    assert_eq!(res["zero_rate_band"], "375000.00", "one band for the group");
    assert_eq!(r["conditions"], json!([]));
    assert_eq!(r["mismatches"], json!([]));
    // The aggregated schedule (B117; FTA Decision 7/2025 Art. 3): the members' lines less their trade with each other;
    // its tax summary adds up; audited aggregated statements are required of every Tax Group from 2025.
    let dec = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    let line = |v: &Value, key: &str| dec(&v.as_array().unwrap().iter().find(|l| l["key"] == key).unwrap()["amount"]);
    let mut members = Vec::new();
    for id in [&a, &b] {
        let f = ceo.ok("GET", &format!("/api/companies/{id}/filings/ct/2026-01-01"), None).await;
        members.push(f["ct"]["accounting_schedule"]["profit_or_loss"].clone());
    }
    let (group, both) = (&r["schedule"]["profit_or_loss"], |k: &str| line(&members[0], k) + line(&members[1], k));
    let hundred = rust_decimal::Decimal::from(100_000);
    assert_eq!(line(group, "operating_revenue"), both("operating_revenue") - hundred, "{group}");
    assert_eq!(line(group, "other_expenses"), both("other_expenses") - hundred, "B's bill from A");
    assert_eq!(line(group, "net_profit"), dec(&r["result"]["accounting_income"]));
    let fp = &r["schedule"]["financial_position"];
    assert_eq!(line(fp, "total_assets"), line(fp, "total_equity_and_liabilities"), "{fp}");
    assert_eq!(r["audit"], json!({ "required": true, "audited": null }));
    let sum = r["tax_summary"].as_array().unwrap();
    let total: rust_decimal::Decimal = sum[..18].iter().map(|l| dec(&l["amount"])).sum();
    assert_eq!(
        (total, dec(&sum[18]["amount"])),
        (dec(&res["income_before_losses"]), dec(&res["income_before_losses"]))
    );
    // Members' own computations stay available.
    let own = ceo.ok("GET", &format!("/api/companies/{b}/filings/ct/2026-01-01"), None).await;
    assert_eq!(own["ct"]["income_before_losses"], "200000.00");
    for (format, magic) in [("csv", "\u{feff}\"Member\""), ("xlsx", "PK"), ("pdf", "%PDF")] {
        let (status, body) = ceo.call("GET", &format!("/api/groups/{gid}/corporate-tax?format={format}"), None).await;
        assert!(status.is_success() && body.as_str().unwrap().starts_with(magic), "{format}");
    }

    // B tags A's bill as entertainment: the group removes the cost with its add-back (CTL Art. 42(1)).
    let bill = format!("/api/companies/{b}/expenses/{ic_bill}");
    let mut e = ceo.ok("GET", &bill, None).await;
    e["deductibility"] = json!("client_entertainment");
    ceo.ok("PUT", &bill, Some(e)).await;
    let tagged = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2026-01-01"), None).await;
    assert_eq!(tagged["result"]["income_before_losses"], res["income_before_losses"], "{}", tagged["members"]);
    assert_eq!(tagged["members"][1]["add_backs"], "0.00");
    // The parent's loss of continuity alone cannot forfeit B's pre-grouping losses (Art. 42(5)).
    let changed = json!({ "ct": { "loss_continuity": false } });
    ceo.ok("PUT", &format!("{base}/filings/ct/2025-01-01"), Some(changed.clone())).await;
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["losses_forfeited"], "0.00");
    // B also fails in 2025, so 2026 uses only the group's 2025 loss.
    ceo.ok("PUT", &format!("/api/companies/{b}/filings/ct/2025-01-01"), Some(changed)).await;
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["losses_forfeited"], "50000.00", "{}", r["result"]);
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2026-01-01"), None).await;
    assert_eq!(
        (r["result"]["pre_grouping_used"].as_str(), r["result"]["losses_used"].as_str()),
        (Some("0.00"), Some("100000.00")),
        "{}",
        r["result"]
    );

    // Only an owner of every member works with a Tax Group.
    let mut omar = Browser::new(&app);
    let omar_email = format!("ctg-omar-{run}@falcon.ae");
    omar.register("Omar", &omar_email, PW).await;
    let c = company(&mut omar, "Desert Rose LLC", "100888777600003").await;
    invite(&mut ceo, &b, &mut omar, &omar_email, "admin").await;
    let og = omar.ok("POST", "/api/groups", Some(json!({ "name": "Rose", "companies": [c, b] }))).await;
    assert_eq!(
        omar.call("GET", &format!("/api/groups/{}/vat-group", og["id"].as_str().unwrap()), None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, err) = omar
        .call(
            "PUT",
            &format!("/api/groups/{}/tax-group", og["id"].as_str().unwrap()),
            Some(json!({ "parent": c, "effective_from": "2026-01-01", "ownership": { b.clone(): "100" } })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["companies.1"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("owner_required"))
    );
    let members = ceo.ok("GET", &format!("/api/companies/{b}/members"), None).await;
    let omar_id = members["members"].as_array().unwrap().iter().find(|m| m["name"] == "Omar").unwrap()["user_id"]
        .as_str()
        .unwrap();
    let member = format!("/api/companies/{b}/members/{omar_id}");
    let pair = format!("/api/groups/{}/intercompany", og["id"].as_str().unwrap());
    ceo.ok("PUT", &format!("{member}/access"), Some(json!({"access":{"purchases":"none"}}))).await;
    assert_eq!(omar.call("GET", &format!("{pair}?as_of=2026-03-31"), None).await.0, StatusCode::FORBIDDEN);
    ceo.ok("PUT", &format!("{member}/role"), Some(json!({"role":"viewer","password":PW}))).await;
    assert_eq!(omar.call("POST", &format!("{pair}/{c}/mirror"), None).await.0, StatusCode::FORBIDDEN);
    let (status, _) = omar.call("GET", &format!("/api/groups/{gid}/corporate-tax"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another user's group does not exist for him");
    assert_eq!(
        bearer(&app, &token, "GET", &format!("/api/groups/{gid}/corporate-tax"), None).await,
        StatusCode::FORBIDDEN
    );
    // Editing the consolidation group keeps the Tax Group; removing a member it needs is refused.
    let (status, err) =
        ceo.call("PUT", &format!("/api/groups/{gid}"), Some(json!({ "name": "Falcon", "companies": [a, fz] }))).await;
    assert_eq!(
        (status, err["fields"]["companies.1"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("qualifying_free_zone_person"))
    );
    let kept =
        ceo.ok("PUT", &format!("/api/groups/{gid}"), Some(json!({ "name": "Falcon", "companies": [a, b] }))).await;
    assert_eq!(kept["tax_group"]["parent"], a.as_str());
    let (status, _) = ceo.call("DELETE", &tg, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = ceo.call("GET", &format!("/api/groups/{gid}/corporate-tax"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let audit: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE company_id = $1::uuid")
        .bind(&b)
        .fetch_all(&db)
        .await
        .unwrap();
    for action in ["tax_group.updated", "tax_group.computed", "tax_group.removed"] {
        assert!(audit.iter().any(|a| a == action), "{action}");
    }
}

#[tokio::test]
async fn representative_files_outside_supplies_and_locks_both_members() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db.clone(), test_config(url))));
    let mut b = Browser::new(&app);
    let run = uuid::Uuid::now_v7();
    b.register("Owner", &format!("vat-{run}@falcon.ae"), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let base = format!("/api/companies/{a}");
    let other = format!("/api/companies/{c}");
    let inside = customer(&mut b, &a, "Falcon East LLC", "100765432100003").await;
    let outside = customer(&mut b, &c, "External LLC", "100999888700003").await;
    let direct = customer(&mut b, &a, "External LLC", "100999888700003").await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let group = format!("/api/groups/{}", g["id"].as_str().unwrap());
    let sale = sell(&mut b, &a, &inside, "2026-03-10", &[("S", "100")]).await;
    let mirror = format!("{group}/intercompany/{sale}/mirror");
    let draft = b.ok("POST", &mirror, None).await;
    assert_eq!(draft["parsed"]["tax"], "5.00");
    assert_eq!(draft["number"], b.ok("GET", &format!("{base}/invoices/{sale}"), None).await["number"]);
    let (status, error) = b.call("POST", &mirror, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"], "already_mirrored");
    let match_list = b.ok("GET", &format!("{group}/intercompany?as_of=2026-03-31"), None).await;
    assert_eq!(match_list["documents"][0]["draft"], draft["id"]);
    assert_eq!(match_list["balances"][0]["receivable"], "105.00");
    let registration = json!({"trn":"100444444400003","representative":a,"members":[
        {"company":a,"joined":"2027-04-01"},{"company":c,"joined":"2027-04-01","left":"2027-06-30"}]});
    b.ok("PUT", &format!("{group}/vat-group"), Some(registration)).await;
    assert_eq!(b.call("DELETE", &group, None).await.0, StatusCode::CONFLICT);
    let mixed = json!({"customer_id":inside,"issue_date":"2027-04-10","payment_means":"30",
        "lines":[{"description":"Supply","item_type":"S","quantity":"1","unit_price":"1000","tax_category":"S"},
        {"description":"Export","item_type":"S","quantity":"1","unit_price":"1000","tax_category":"Z"}],
        "adjustments":[{"charge":false,"tax_category":"S","percent":"10","reason":"Discount"}]});
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(mixed)).await;
    let issued = b.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    assert_eq!(issued["totals"]["tax_exclusive"], "1900.00");
    let internal = sell(&mut b, &a, &inside, "2027-04-10", &[("S", "800")]).await;
    let doc = b.ok("GET", &format!("{base}/invoices/{internal}"), None).await;
    assert_eq!(doc["intra_group"], true);
    assert_eq!(doc["einvoice_excluded"], "tax_group");
    assert_eq!(
        doc["totals"]["tax_total_aed"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap(),
        rust_decimal::Decimal::ZERO
    );
    b.ok("PUT", &format!("{other}/einvoicing/profile"), Some(json!({"voluntary_from":"2026-07-01"}))).await;
    let external = sell(&mut b, &c, &outside, "2027-05-01", &[("S", "200")]).await;
    let xml = b.ok("GET", &format!("{other}/invoices/{external}/xml"), None).await;
    let xml = xml.as_str().unwrap();
    assert!(xml.contains("100444444400003") && xml.contains("1007654321"));
    // Suppliers address the member as the group, by the group's TRN and its own TIN: its buyer while it is a member.
    let bill = |date: &str| {
        format!(
            r#"<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2"><cbc:CustomizationID>urn:peppol:pint:billing-1@ae-1</cbc:CustomizationID><cbc:ID>EXT-{date}</cbc:ID><cbc:IssueDate>{date}</cbc:IssueDate><cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode><cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode><cac:AccountingSupplierParty><cac:Party><cac:PartyTaxScheme><cbc:CompanyID>100999888700003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme><cac:PartyLegalEntity><cbc:RegistrationName>External LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingSupplierParty><cac:AccountingCustomerParty><cac:Party><cbc:EndpointID schemeID="0235">1007654321</cbc:EndpointID><cac:PartyTaxScheme><cbc:CompanyID>100444444400003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme><cac:PartyLegalEntity><cbc:RegistrationName>Falcon East LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingCustomerParty><cac:TaxTotal><cbc:TaxAmount currencyID="AED">5.00</cbc:TaxAmount></cac:TaxTotal><cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID="AED">100.00</cbc:LineExtensionAmount><cbc:TaxExclusiveAmount currencyID="AED">100.00</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount currencyID="AED">105.00</cbc:TaxInclusiveAmount><cbc:PayableAmount currencyID="AED">105.00</cbc:PayableAmount></cac:LegalMonetaryTotal><cac:InvoiceLine><cbc:ID>1</cbc:ID><cbc:InvoicedQuantity unitCode="C62">1</cbc:InvoicedQuantity><cbc:LineExtensionAmount currencyID="AED">100.00</cbc:LineExtensionAmount><cac:Item><cbc:Name>Service</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine></Invoice>"#
        )
    };
    let got = b.ok("POST", &format!("{other}/inbound"), Some(json!({ "xml": bill("2027-05-01") }))).await;
    assert_eq!(got["blocking"], json!([]), "{got}");
    let got = b.ok("POST", &format!("{other}/inbound"), Some(json!({ "xml": bill("2027-07-01") }))).await;
    assert_eq!(got["blocking"], json!(["buyer_not_us"]), "after it left: {got}");
    spend(&mut b, &c, "2027-05-01", "25", "External LLC", Some("100999888700003")).await;
    sell(&mut b, &a, &direct, "2027-05-02", &[("S", "100")]).await;
    sell(&mut b, &c, &outside, "2027-07-01", &[("S", "600")]).await;
    let mut internal_bill = json!({"date":"2027-04-10","supplier_name":"Falcon Trading LLC","supplier_country":"AE","supplier_trn":"100123456700003","document_number":doc["number"],
        "description":"Supply","category":"professional_fees","currency":"AED","net_amount":"800","vat_amount":"0","treatment":"zero","recoverable_percent":"100"});
    let expenses = format!("{other}/expenses");
    assert_eq!(b.call("POST", &expenses, Some(internal_bill.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    internal_bill["treatment"] = json!("out_of_scope");
    let purchase = b.ok("POST", &expenses, Some(internal_bill)).await;
    assert_eq!(purchase["intra_group"], true);
    let vat = format!("{base}/filings/vat/2027-04-01");
    assert_eq!(b.call("POST", &format!("{other}/filings/vat/2027-04-01/approve"), None).await.0, StatusCode::CONFLICT);
    let r = b.ok("GET", &vat, None).await;
    let missing = r["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "einvoice_not_sent")
        .expect("member live before representative");
    assert_eq!(missing["refs"], json!([external]));
    assert_eq!(r["ref_companies"][&external], c);
    assert_eq!(r["vat"]["group_trn"], "100444444400003");
    assert_eq!(r["vat"]["boxes"][1]["amount"], "300.00");
    assert_eq!(r["vat"]["documents"]["invoices"], 2);
    assert_eq!(r["vat"]["documents"]["expenses"], 1);
    let (status, err) = b.call("GET", &format!("{base}/faf?from=2027-04-01&to=2027-07-31"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_membership_changed")));
    let faf = b.ok("GET", &format!("{base}/faf?from=2027-04-01&to=2027-06-30"), None).await;
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
    assert_eq!(faf["summary"]["supplies"]["lines"], 2);
    for id in ["M1-1100", "M2-1100", "100444444400003"] {
        assert!(faf["content"].as_str().unwrap().contains(id))
    }
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{vat}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{vat}/approve"), None).await;
    b.ok("POST", &format!("{vat}/mark-filed"), Some(json!({"reference":"VAT-G","filed_at":"2027-07-15"}))).await;
    assert!(
        fiscenvo::filings::is_locked(&db, c.parse().unwrap(), Some(time::macros::date!(2027 - 06 - 30))).await.unwrap()
    );
    assert_eq!(b.ok("GET", &format!("{base}/filings/vat/2027-07-01"), None).await["vat"]["documents"]["invoices"], 0);
    // The member's periods in the group are the representative's: no reminders for them (plaintext, like the calendar).
    let window = |id: &str| {
        sqlx::query_as::<_, (Option<time::Date>, Option<time::Date>)>(
            "SELECT vat_group_from, vat_group_until FROM companies WHERE id = $1",
        )
        .bind(uuid::Uuid::parse_str(id).unwrap())
    };
    let (from, until) = window(&c).fetch_one(&db).await.unwrap();
    assert_eq!((from, until), (Some(time::macros::date!(2027 - 04 - 01)), Some(time::macros::date!(2027 - 06 - 30))));
    assert_eq!(window(&a).fetch_one(&db).await.unwrap(), (None, None));
}

async fn refused(b: &mut Browser, path: &str, body: Value) -> Value {
    let (status, err) = b.call("PUT", path, Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    err["fields"].clone()
}

#[tokio::test]
async fn vat_group_registration_is_checked() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    let run = uuid::Uuid::now_v7();
    b.register("Owner", &format!("vgr-{run}@falcon.ae"), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let path = format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap());
    let body = |trn: &str, joined: &str, left: Option<&str>| json!({"trn":trn,"representative":a,"members":[{"company":a,"joined":"2026-04-01"},{"company":c,"joined":joined,"left":left}]});
    let at = |field: &str| format!("members.{c}.{field}");
    let f = refused(&mut b, &path, body("123", "2026-04-01", None)).await;
    assert_eq!(f["trn"], "invalid_trn");
    let only = json!({"trn":"100444444400003","representative":a,"members":[{"company":a,"joined":"2026-04-01"}]});
    assert_eq!(refused(&mut b, &path, only).await["members"], "vat_group_members");
    assert_eq!(
        refused(&mut b, &path, body("100444444400003", "2026-04-02", None)).await[at("joined")],
        "not_period_start"
    );
    let f = refused(&mut b, &path, body("100444444400003", "2026-04-01", Some("2026-05-31"))).await;
    assert_eq!(f[at("left")], "not_period_end");
    // The group TRN is not a member's own: its TIN would be the group's (MoF E-invoicing Guidelines §2).
    assert_eq!(refused(&mut b, &path, body("100765432100003", "2026-04-01", None)).await[at("tin")], "vat_group_tin");
    let monthly = json!({ "vat_period_months": 1, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings"), Some(monthly)).await;
    // Months until it joins do not make the group's quarter start on 1 May.
    assert_eq!(
        refused(&mut b, &path, body("100444444400003", "2026-05-01", None)).await[at("joined")],
        "not_period_start"
    );
    let quarterly = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings"), Some(quarterly.clone())).await;
    b.ok("PUT", &path, Some(body("100444444400003", "2026-04-01", None))).await;
    let stored = b.ok("GET", &path, None).await;
    assert_eq!(
        (stored["members"][1]["trn"].as_str(), stored["group_id"].as_str()),
        (Some("100765432100003"), g["id"].as_str())
    );
    // The member keeps its own TRN on its profile: its TIN is its own, not taken for the group's.
    let ready = b.ok("GET", &format!("/api/companies/{c}/einvoicing/readiness"), None).await;
    assert!(ready["checklist"].as_array().unwrap().iter().any(|i| i["item"] == "tin" && i["done"] == true), "{ready}");
    let (status, err) = b.call("PUT", &path, Some(body("100444444400003", "2026-07-01", None))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_history")));
    b.ok("PUT", &path, Some(body("100444444400003", "2026-04-01", Some("2026-09-30")))).await;
    let (status, _) = b.call("PUT", &path, Some(body("100444444400003", "2026-04-01", Some("2026-12-31")))).await;
    assert_eq!(status, StatusCode::CONFLICT, "a last day stays");
    // The member's registration data and calendar stay while it is registered.
    let mut profile = b.ok("GET", &format!("/api/companies/{c}"), None).await["profile"].clone();
    assert_eq!(profile["vat_group"], true);
    profile["vat_group"] = json!(false);
    let f = refused(&mut b, &format!("/api/companies/{c}"), json!({ "profile": profile })).await;
    assert_eq!(f["profile.trn"], "vat_group_history");
    let shifted = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-02-01", "ct_year_end_month": 12 });
    let f = refused(&mut b, &format!("/api/companies/{c}/tax-settings"), shifted).await;
    assert_eq!(f["vat_first_period_start"], "vat_group_history");
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings"), Some(quarterly)).await;
    // Only an owner of every member opens the group's return; a member's own return is the representative's.
    let (status, err) = b.call("GET", &format!("/api/companies/{c}/filings/vat/2026-04-01"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_representative")));
    assert_eq!(b.ok("GET", &format!("/api/companies/{c}/filings/vat/2026-10-01"), None).await["status"], "open");
    let mut clerk = Browser::new(&app);
    let email = format!("clerk-{run}@falcon.ae");
    clerk.register("Clerk", &email, PW).await;
    invite(&mut b, &a, &mut clerk, &email, "accountant").await;
    let (status, err) = clerk.call("GET", &format!("/api/companies/{a}/filings/vat/2026-04-01"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("vat_group_owner")));
    // A member's owner may grant the representative's return its key, in a session of its own (the representative has
    // nothing to grant): the clerk then prepares the return and the FAF, and so does a token of the representative;
    // revoking ends it.
    let grant = format!("/api/companies/{c}/vat-group/grant");
    assert_eq!(
        b.ok("GET", &grant, None).await,
        json!({ "available": true, "on": false, "member": true, "representative": a })
    );
    let (status, err) =
        b.call("PUT", &format!("/api/companies/{a}/vat-group/grant"), Some(json!({ "on": true }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_vat_group_member")));
    assert_ne!(
        clerk.call("PUT", &grant, Some(json!({ "on": true }))).await.0,
        StatusCode::OK,
        "not the member's owner"
    );
    assert_eq!(b.ok("PUT", &grant, Some(json!({ "on": true }))).await["on"], true);
    let vat = format!("/api/companies/{a}/filings/vat/2026-04-01");
    assert_eq!(clerk.ok("GET", &vat, None).await["vat"]["group_trn"], "100444444400003");
    let faf = clerk.ok("GET", &format!("/api/companies/{a}/faf?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
    b.ok("PUT", &format!("/api/companies/{a}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = b
        .ok(
            "POST",
            &format!("/api/companies/{a}/tokens"),
            Some(json!({ "name": "Reader", "scope": "read", "expires_days": 30 })),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(bearer(&app, &token, "GET", &vat, None).await, StatusCode::OK);
    assert_ne!(bearer(&app, &token, "PUT", &grant, Some(json!({ "on": false }))).await, StatusCode::OK);
    assert_eq!(b.ok("PUT", &grant, Some(json!({ "on": false }))).await["on"], false);
    let (status, err) = clerk.call("GET", &vat, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("vat_group_owner")));
    assert_eq!(bearer(&app, &token, "GET", &vat, None).await, StatusCode::FORBIDDEN);
    // A company without a VAT calendar cannot join.
    let bare = json!({ "profile": { "legal_name": "Falcon West LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100555666700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } } });
    let d = b.ok("POST", "/api/companies", Some(bare)).await["company"]["id"].as_str().unwrap().to_string();
    let e = company(&mut b, "Falcon North LLC", "100777888900003").await;
    // The consolidation group of a registered VAT group keeps its companies: the VAT group needs every one of them
    // (a company joining the VAT group later is added to it first).
    let grouped = format!("/api/groups/{}", g["id"].as_str().unwrap());
    let (status, err) = b.call("PUT", &grouped, Some(json!({"name":"Trading","companies":[a,e]}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_history")));
    let g2 = b.ok("POST", "/api/groups", Some(json!({"name":"West","companies":[d,e]}))).await;
    let west = json!({"trn":"100444555600003","representative":e,"members":[{"company":d,"joined":"2026-04-01"},{"company":e,"joined":"2026-04-01"}]});
    let f = refused(&mut b, &format!("/api/groups/{}/vat-group", g2["id"].as_str().unwrap()), west).await;
    assert_eq!(f[format!("members.{d}.calendar")], "no_calendar");
    // A member whose registration ends mid-quarter leaves at the end of one of the group's periods, not on its own last
    // day: the group's return holds each member for whole periods (Executive Regulation Art. 11(2)(a)).
    let ending = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "vat_final_period_end": "2026-08-15",
                         "ct_year_end_month": 12 });
    b.ok("PUT", &format!("/api/companies/{d}/tax-settings"), Some(ending)).await;
    let mid = json!({"trn":"100444555600003","representative":e,"members":[
        {"company":d,"joined":"2026-04-01","left":"2026-08-15"},{"company":e,"joined":"2026-04-01"}]});
    let f = refused(&mut b, &format!("/api/groups/{}/vat-group", g2["id"].as_str().unwrap()), mid).await;
    assert_eq!(f[format!("members.{d}.left")], "not_period_end");
}

/// A VAT group of Falcon Trading (the representative) and Falcon East from 1 April 2026, registered by one owner, with
/// Falcon North outside it: the pool, the browser, the companies and the consolidation group's path.
async fn vat_group_of_two(run: &str) -> (sqlx::PgPool, Browser, [String; 3], String) {
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("{run}-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let d = company(&mut b, "Falcon North LLC", "100777888900003").await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let group = format!("/api/groups/{}", g["id"].as_str().unwrap());
    b.ok(
        "PUT",
        &format!("{group}/vat-group"),
        Some(registration(&a, &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", None, false)])),
    )
    .await;
    (db, b, [a, c, d], group)
}

/// The registration of `members` (company, first day, last day, the FTA set a day) with `rep` as representative.
fn registration(rep: &str, members: &[(&str, &str, Option<&str>, bool)]) -> Value {
    let members: Vec<Value> = members
        .iter()
        .map(|(id, joined, left, fta)| json!({"company":id,"joined":joined,"left":left,"fta_set":fta}))
        .collect();
    json!({"trn":"100444444400003","representative":rep,"members":members})
}

fn tax_settings(defer: bool) -> Value {
    json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12, "defer_unverified_vat": defer })
}

/// The representative's "defer input VAT until verified" decides a member's days in the group: the member's settings
/// show it, another value is refused, and once the member left its own setting is its own again.
#[tokio::test]
async fn the_representative_decides_deferral_for_members() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_db, mut b, [a, c, _], group) = vat_group_of_two("vgd").await;
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(tax_settings(true))).await;
    let mine = b.ok("GET", &format!("/api/companies/{c}/tax-settings"), None).await;
    assert_eq!((&mine["defer_unverified_vat"], &mine["defer_set_by_group"]), (&json!(true), &json!(true)));
    let (status, err) = b.call("PUT", &format!("/api/companies/{c}/tax-settings"), Some(tax_settings(false))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_setting")));
    // Saved back as shown: nothing changes.
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings"), Some(tax_settings(true))).await;
    let left = registration(&a, &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", Some("2026-06-30"), false)]);
    b.ok("PUT", &format!("{group}/vat-group"), Some(left)).await;
    let own = b.ok("PUT", &format!("/api/companies/{c}/tax-settings"), Some(tax_settings(false))).await;
    assert_eq!((&own["defer_unverified_vat"], own.get("defer_set_by_group")), (&json!(false), None));
}

#[tokio::test]
async fn group_refund_includes_members_in_value_order() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_, mut b, [a, c, _], _) = vat_group_of_two("vat-refund").await;
    for (company, number, net, vat) in [(&a, "REP-1", "2000", "100"), (&c, "MEM-1", "100000", "5000")] {
        let d = json!({"date":"2026-05-10","supplier_name":"Office Mart","supplier_trn":"100111222333003",
            "supplier_country":"AE","description":"Office supplies","category":"office","currency":"AED",
            "net_amount":net,"vat_amount":vat,"treatment":"standard","recoverable_percent":"100","document_number":number});
        b.ok("POST", &format!("/api/companies/{company}/expenses"), Some(d)).await;
    }
    let path = |id: &str| format!("/api/companies/{id}/filings/vat/2026-04-01/refund-documents?format=csv");
    let res = b.app.clone().oneshot(b.request("GET", &path(&a), "", true)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let csv = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(csv.find("MEM-1").unwrap() < csv.find("REP-1").unwrap());
    assert!(csv.lines().any(|l| l.contains(&c) && l.contains("5000.00")));
    assert!(csv.lines().any(|l| l.contains(&a) && l.contains("100.00")));
    assert_eq!(b.call("GET", &path(&c), None).await.1["error"], "vat_representative");
}

/// A member that moved here on 15 May, within the group's quarter: the representative's return asks for its previous
/// app's figures of 1 April to 15 May and counts them, as it does its documents.
#[tokio::test]
async fn a_members_previous_app_reaches_the_groups_return() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_db, mut b, [a, c, _], _) = vat_group_of_two("vgm").await;
    let opening = json!({ "date": "2026-05-15", "memo": "Opening balances",
        "lines": [{ "account": "1100", "debit": "1050" }, { "account": "3000", "credit": "1050" }] });
    b.ok("POST", &format!("/api/companies/{c}/ledger/journals"), Some(opening)).await;
    let buyer = customer(&mut b, &c, "External LLC", "100999888700003").await;
    let old = json!([{ "number": "OLD-1", "date": "2026-04-10", "contact": "External LLC", "trn": "100999888700003",
                       "open": "1050" }]);
    let old = json!({ "cutover": "2026-05-15", "kind": "invoices", "vat": "included", "rows": old });
    b.ok("POST", &format!("/api/companies/{c}/opening-items/import"), Some(old)).await;
    let list = b.ok("GET", &format!("/api/companies/{c}/invoices"), None).await;
    let off = format!("/api/companies/{c}/invoices/{}/write-offs", list[0]["id"].as_str().unwrap());
    sell(&mut b, &c, &buyer, "2026-06-20", &[("S", "200")]).await;
    let q2 = format!("/api/companies/{a}/filings/vat/2026-04-01");
    let r = b.ok("GET", &q2, None).await;
    assert_eq!(r["previous_app_days"], json!([{ "company": c, "from": "2026-04-01", "to": "2026-05-15" }]));
    let own = r["checks"].as_array().unwrap().iter().find(|x| x["code"] == "previous_app_figures_missing").unwrap();
    assert_eq!(own["refs"], json!([c]));
    let figures = |company: &str| json!({ "previous_app": { company: { "1b": { "amount": "1000", "vat": "50" } } } });
    let (status, err) = b.call("PUT", &q2, Some(figures(&a))).await;
    assert_eq!(
        (status, &err["fields"][format!("previous_app.{a}")]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid"))
    );
    let r = b.ok("PUT", &q2, Some(figures(&c))).await;
    assert_eq!(vat_box(&r, "1b"), ("1200.00".into(), "60.00".into()));
    assert_eq!(r["vat"]["previous_app"][0]["company"], c.as_str());
    // The member's open invoice of April is in this return: its bad debt waits for it, and for its settlement.
    let w = json!({ "date": "2026-10-11", "notified_on": "2026-10-11", "previous_return_settled": true });
    let (_, err) = b.call("POST", &off, Some(w.clone())).await;
    assert_eq!(err["error"], "vat_not_reported", "{err}");
    file(&mut b, &q2, "2026-07-20").await;
    let (_, err) = b.call("POST", &off, Some(w.clone())).await;
    assert_eq!(err["error"], "vat_unpaid", "{err}");
    let pay = json!({ "entry": "payment", "kind": "vat", "amount": "60", "on_date": "2026-07-25", "period_start": "2026-04-01" });
    b.ok("POST", &format!("/api/companies/{a}/tax-account/entries"), Some(pay)).await;
    let done = b.ok("POST", &off, Some(w)).await;
    assert_eq!(done["bad_debts"][0]["vat"], "50.00", "{done}");
}

/// The group's change to months from July 2027 reaches a member while it is one: recorded as having left on 31 March, it
/// keeps its quarters, and a change of its own is not taken away by saving the group again.
#[tokio::test]
async fn a_member_recorded_as_having_left_loses_the_groups_later_change() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_db, mut b, [a, c, _], group) = vat_group_of_two("vgp").await;
    let changed = |changes: Value| {
        let mut s = tax_settings(false);
        s["vat_changes"] = changes;
        s
    };
    let months = json!([{ "start": "2027-07-01", "months": 1 }]);
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(changed(months.clone()))).await;
    let own = format!("/api/companies/{c}/tax-settings");
    assert_eq!(b.ok("GET", &own, None).await["vat_changes"], months);
    let left = registration(&a, &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", Some("2027-03-31"), false)]);
    b.ok("PUT", &format!("{group}/vat-group"), Some(left.clone())).await;
    assert_eq!(b.ok("GET", &own, None).await["vat_changes"], json!([]));
    let q3 = b.ok("GET", &format!("/api/companies/{c}/filings/vat/2027-07-01"), None).await;
    assert_eq!(q3["period_end"], "2027-09-30");
    b.ok("PUT", &own, Some(changed(months.clone()))).await;
    b.ok("PUT", &format!("{group}/vat-group"), Some(left)).await;
    assert_eq!(b.ok("GET", &own, None).await["vat_changes"], months);
}

/// A company joins a registered VAT group later: added to the consolidation group (a member stays), then registered
/// from its first day; the group's return of that period takes its documents.
#[tokio::test]
async fn a_company_joins_a_registered_vat_group_later() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_db, mut b, [a, c, d], group) = vat_group_of_two("vgl").await;
    let (status, err) = b.call("PUT", &group, Some(json!({"name":"Trading","companies":[a,d]}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_history")));
    b.ok("PUT", &group, Some(json!({"name":"Trading","companies":[a,c,d]}))).await;
    // The group's return of April to June filed (North has none of its own): North joins after it, not into it.
    file(&mut b, &format!("/api/companies/{a}/filings/vat/2026-04-01"), "2026-07-20").await;
    let joining = |day: &str| {
        registration(&a, &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", None, false), (&d, day, None, false)])
    };
    let f = refused(&mut b, &format!("{group}/vat-group"), joining("2026-04-01")).await;
    assert_eq!(f[format!("members.{d}.joined")], "period_locked", "{f}");
    let three = joining("2026-07-01");
    b.ok("PUT", &format!("{group}/vat-group"), Some(three)).await;
    let north = customer(&mut b, &d, "External LLC", "100999888700003").await;
    sell(&mut b, &d, &north, "2026-06-20", &[("S", "200")]).await;
    sell(&mut b, &d, &north, "2026-07-20", &[("S", "1000")]).await;
    let q3 = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-07-01"), None).await;
    assert_eq!((&q3["vat"]["documents"]["invoices"], &q3["vat"]["boxes"][1]["amount"]), (&json!(1), &json!("1000.00")));
    let q2 = b.ok("GET", &format!("/api/companies/{d}/filings/vat/2026-04-01"), None).await;
    assert_eq!(q2["vat"]["boxes"][1]["amount"], "200.00", "its own return before it joined");
    let (status, err) = b.call("GET", &format!("/api/companies/{d}/filings/vat/2026-07-01"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_representative")));
}

/// A VAT group is one taxable person (Executive Regulation Art. 12): the supplies it receives from a supplier are every
/// member's (FTA Decision 13/2026 Art. 6(2)). Falcon Trading bought 60,000 from Echo Trading and Falcon East 40,000.01:
/// East's purchase of 5,000 is no longer under the AED 10,000 exception, in the group's return and, once that is
/// approved, on East's own screen (before, East counts its own purchases only).
#[tokio::test]
async fn a_groups_purchases_from_one_supplier_count_together() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_db, mut b, [a, c, _], _) = vat_group_of_two("vgv").await;
    let buy = async |b: &mut Browser, cid: &str, date: &str, net: &str| {
        let vat =
            (net.parse::<rust_decimal::Decimal>().unwrap() * rust_decimal::Decimal::new(5, 2)).round_dp(2).to_string();
        let body = json!({ "date": date, "supplier_name": "Echo Trading", "supplier_trn": "100000000005003", "description": "Goods",
            "category": "cost_of_sales", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
            "document_number": format!("E-{date}") });
        b.ok("POST", &format!("/api/companies/{cid}/expenses"), Some(body)).await["id"].as_str().unwrap().to_string()
    };
    buy(&mut b, &a, "2026-10-05", "60000").await;
    buy(&mut b, &c, "2026-10-06", "40000.01").await;
    let small = buy(&mut b, &c, "2026-11-10", "5000").await;
    let q4 = format!("/api/companies/{a}/filings/vat/2026-10-01");
    let r = b.ok("GET", &q4, None).await;
    let refs = |r: &Value, code: &str| -> Vec<String> {
        let c = r["checks"].as_array().unwrap().iter().find(|c| c["code"] == code).cloned().unwrap_or_default();
        c["refs"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
    };
    assert!(refs(&r, "input_tax_supplier_unverified").contains(&small), "{}", r["checks"]);
    let state = format!("/api/companies/{c}/expenses/{small}/verification");
    let need = |v: &Value| (v["need"].as_str().unwrap().to_string(), v["previous"].as_str().unwrap().to_string());
    assert_eq!(need(&b.ok("GET", &state, None).await), ("none".into(), "40000.01".into()));
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{q4}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{q4}/approve"), None).await;
    assert_eq!(need(&b.ok("GET", &state, None).await), ("standard".into(), "100000.01".into()));
}

/// Confirms every checklist item of the return at `path`, approves it and marks it filed on `filed_at`.
async fn file(b: &mut Browser, path: &str, filed_at: &str) {
    let r = b.ok("GET", path, None).await;
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{path}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{path}/approve"), None).await;
    b.ok("POST", &format!("{path}/mark-filed"), Some(json!({"reference":"VAT-F","filed_at":filed_at}))).await;
}

/// A member joins on 15 November, a day the FTA set within the quarter (Executive Regulation Art. 11(2)(b)): the group's
/// return takes the input tax changes of its days in the group only, its own return those before; and its purchase of
/// those days is deferred under the representative's "defer input VAT until verified" (FTA Decision 13/2026), whatever
/// its own setting, also once its own return of the days before is filed.
#[tokio::test]
async fn a_member_joining_on_a_day_the_fta_set_brings_only_its_days() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgm-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(tax_settings(true))).await;
    // East's bill of 1 April, due on the 15th and never paid: six months on, on 16 October, its VAT is taken back.
    let old = json!({ "date": "2026-04-01", "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100999888700003",
        "supplier_country": "AE", "description": "Purchase", "category": "office", "currency": "AED", "net_amount": "1000",
        "vat_amount": "50", "treatment": "standard", "recoverable_percent": "100", "due_date": "2026-04-15",
        "document_number": "G-1" });
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(old)).await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let joins = registration(&a, &[(&a, "2026-04-01", None, false), (&c, "2026-11-15", None, true)]);
    b.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(joins)).await;
    // Bought in the group from a supplier not verified.
    let bought = json!({ "date": "2026-11-20", "supplier_name": "Echo Trading", "supplier_trn": "100000000005003",
        "description": "Goods", "category": "cost_of_sales", "currency": "AED", "net_amount": "12000", "vat_amount": "600",
        "treatment": "standard", "document_number": "E-1" });
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(bought)).await;
    let adjustment = |f: &Value| {
        let row = f["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        row["adjustment"].as_str().unwrap().to_string()
    };
    let own = format!("/api/companies/{c}/filings/vat/2026-10-01");
    assert_eq!(adjustment(&b.ok("GET", &own, None).await), "-50.00", "its own days: October's take-back");
    let q4 = format!("/api/companies/{a}/filings/vat/2026-10-01");
    let r = b.ok("GET", &q4, None).await;
    assert_eq!(
        (adjustment(&r).as_str(), r["deferred_input_tax"].as_str()),
        ("-600.00", Some("600.00")),
        "{}",
        r["vat"]
    );
    let short = b.ok("GET", &own, None).await;
    assert_eq!(short["reporting_end"], "2026-11-14");
    assert_eq!(short["due_date"], "2026-12-14");
    // The quarter is still open, but East's own period ended on 14 November.
    file(&mut b, &own, "2026-11-15").await;
    let due:time::Date=sqlx::query_scalar("SELECT due_on FROM tax_account_entries WHERE company_id=$1 AND kind='vat' AND entry='assessed' AND period_start='2026-10-01'")
        .bind(c.parse::<uuid::Uuid>().unwrap()).fetch_one(&db).await.unwrap();
    assert_eq!(due, time::macros::date!(2026 - 12 - 14));
    let r = b.ok("GET", &q4, None).await;
    assert_eq!(adjustment(&r), "-600.00", "East's own filed return decides only its own days: {}", r["vat"]);
    // Its own return filed closes its own days only: the group's are open until the group's return is filed.
    let locked = |day| fiscenvo::filings::is_locked(&db, c.parse().unwrap(), Some(day));
    assert!(locked(time::macros::date!(2026 - 11 - 14)).await.unwrap());
    assert!(!locked(time::macros::date!(2026 - 11 - 15)).await.unwrap());
}

/// A member leaving on a day the FTA set within the current quarter has a return of its own days after it: its tax
/// calendar lists that quarter.
#[tokio::test]
async fn a_member_leaving_within_a_quarter_keeps_it_in_its_calendar() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_db, mut b, [a, c, _], group) = vat_group_of_two("vgc").await;
    let leaves = registration(&a, &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", Some("2026-11-15"), true)]);
    b.ok("PUT", &format!("{group}/vat-group"), Some(leaves)).await;
    let starts = |o: &Value| -> Vec<String> {
        o["vat"].as_array().unwrap().iter().map(|p| p["period_start"].as_str().unwrap().to_string()).collect()
    };
    let own = b.ok("GET", &format!("/api/companies/{c}/filings"), None).await;
    assert!(starts(&own).contains(&"2026-10-01".to_string()), "{}", own["vat"]);

    // Directive 2/2026: the group declared both supplies. After leaving on
    // 15 November the member takes both reductions on its own return.
    let buyer = customer(&mut b, &c, "External LLC", "100999888700003").await;
    let sale = sell(&mut b, &c, &buyer, "2026-04-10", &[("S", "1000")]).await;
    let debt = sell(&mut b, &c, &buyer, "2026-04-12", &[("S", "2000")]).await;
    let q2 = format!("/api/companies/{a}/filings/vat/2026-04-01");
    file(&mut b, &q2, "2026-07-20").await;
    let pay = json!({"entry":"payment","kind":"vat","amount":"150","on_date":"2026-07-25","period_start":"2026-04-01"});
    b.ok("POST", &format!("/api/companies/{a}/tax-account/entries"), Some(pay)).await;
    let docs = format!("/api/companies/{c}/invoices");
    let mut cn = b.ok("POST", &format!("{docs}/{sale}/credit-note"), None).await;
    let path = format!("{docs}/{}", cn["id"].as_str().unwrap());
    cn["issue_date"] = json!("2026-11-16");
    cn["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    b.ok("PUT", &path, Some(cn)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let off = json!({"date":"2026-11-17","notified_on":"2026-11-17","reason":"Customer insolvent"});
    b.ok("POST", &format!("{docs}/{debt}/write-offs"), Some(off)).await;
    let own = b.ok("GET", &format!("/api/companies/{c}/filings/vat/2026-10-01"), None).await;
    let rep = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-10-01"), None).await;
    assert_eq!(vat_box(&own, "1b"), ("-1000.00".into(), "-50.00".into()));
    assert_eq!(own["vat"]["bad_debt_relief"]["1b"], "-100.00");
    // Box 12 has VAT only, without an amount column.
    for (filing, due) in [(&own, "-150.00"), (&rep, "0.00")] {
        let total = filing["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "12").unwrap();
        assert_eq!(total["vat"], due);
    }
}

/// A member leaves on a day the FTA set within a period (Executive Regulation Art. 11(2)(b)): the group's return takes
/// its documents of its days in the group, its own return the rest, and filing the group's locks only those days.
#[tokio::test]
async fn a_member_leaves_on_a_day_the_fta_set() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (db, mut b, [a, c, _], group) = vat_group_of_two("vgf").await;
    let path = format!("{group}/vat-group");
    let leaves =
        |fta: bool| registration(&a, &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", Some("2026-08-15"), fta)]);
    let at = |id: &str, f: &str| format!("members.{id}.{f}");
    // Refused unless the FTA set the day, and never for the representative.
    assert_eq!(refused(&mut b, &path, leaves(false)).await[at(&c, "left")], "not_period_end");
    let mut rep_fta = leaves(true);
    rep_fta["members"][0]["fta_set"] = json!(true);
    assert_eq!(refused(&mut b, &path, rep_fta).await[at(&a, "fta_set")], "invalid");
    b.ok("PUT", &path, Some(leaves(true))).await;
    let east = customer(&mut b, &c, "External LLC", "100999888700003").await;
    let direct = customer(&mut b, &a, "External LLC", "100999888700003").await;
    sell(&mut b, &c, &east, "2026-08-10", &[("S", "100")]).await;
    let after = sell(&mut b, &c, &east, "2026-09-10", &[("S", "300")]).await;
    sell(&mut b, &a, &direct, "2026-07-20", &[("S", "1000")]).await;
    let q3 = format!("/api/companies/{a}/filings/vat/2026-07-01");
    let r = b.ok("GET", &q3, None).await;
    // The group: its own sale and East's to 15 August; East's own return: its days after.
    assert_eq!((&r["vat"]["documents"]["invoices"], &r["vat"]["boxes"][1]["amount"]), (&json!(2), &json!("1100.00")));
    let own = b.ok("GET", &format!("/api/companies/{c}/filings/vat/2026-07-01"), None).await;
    assert_eq!(
        (&own["vat"]["documents"]["invoices"], &own["vat"]["boxes"][1]["amount"]),
        (&json!(1), &json!("300.00"))
    );
    assert_eq!(own["vat_accounts"]["ok"], true, "{}", own["vat_accounts"]);
    assert_eq!(r["vat_accounts"]["ok"], true, "{}", r["vat_accounts"]);
    // The audit file still covers dates no member joined or left within.
    let (status, err) = b.call("GET", &format!("/api/companies/{a}/faf?from=2026-07-01&to=2026-09-30"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_group_membership_changed")));
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{q3}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{q3}/approve"), None).await;
    b.ok("POST", &format!("{q3}/mark-filed"), Some(json!({"reference":"VAT-G","filed_at":"2026-10-20"}))).await;
    // Archived on filing: an audit file for each part of the quarter, East in the group and not.
    let archive = b.ok("GET", &format!("/api/companies/{a}/filings/archive"), None).await;
    let names: Vec<String> = archive["periods"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["name"] == "VAT 2026-07-01 – 2026-09-30")
        .flat_map(|p| p["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()))
        .collect();
    for want in
        ["_FAF_2026-07-01_2026-08-15.csv", "_FAF_2026-08-16_2026-09-30.csv", "VAT201-2026-07-01-2026-09-30.json"]
    {
        assert!(names.iter().any(|n| n.ends_with(want)), "{want}: {names:?}");
    }
    let locked = |id: &str, day| fiscenvo::filings::is_locked(&db, id.parse().unwrap(), Some(day));
    assert!(locked(&c, time::macros::date!(2026 - 08 - 15)).await.unwrap());
    assert!(!locked(&c, time::macros::date!(2026 - 08 - 16)).await.unwrap());
    assert_eq!(b.ok("GET", &format!("/api/companies/{c}/invoices/{after}"), None).await["status"], "issued");

    // Marked by mistake: taken back, the group's return is approved as it was and the days open at every member.
    let before = b.ok("GET", &q3, None).await;
    let taken = b.ok("POST", &format!("{q3}/take-back"), Some(json!({ "reason": "Never filed on EmaraTax" }))).await;
    assert_eq!((taken["status"].as_str(), &taken["vat"]["payable"]), (Some("approved"), &before["vat"]["payable"]));
    for id in [&a, &c] {
        assert!(!locked(id, time::macros::date!(2026 - 08 - 15)).await.unwrap(), "{id}");
    }
    let days: i64 = sqlx::query_scalar("SELECT count(*) FROM vat_group_periods WHERE company_id = ANY($1::uuid[])")
        .bind([&a, &c].map(|x| x.parse::<uuid::Uuid>().unwrap()).to_vec())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(days, 0);
    // Filed for good, it locks them again.
    b.ok("POST", &format!("{q3}/mark-filed"), Some(json!({"reference":"VAT-G2","filed_at":"2026-10-21"}))).await;
    assert!(locked(&c, time::macros::date!(2026 - 08 - 15)).await.unwrap());
}

/// A member leaves on 31 August, a day the FTA set, and the group ends on 30 September. What the member buys in September is
/// its own: the group's last return names the representative's goods only.
#[tokio::test]
async fn the_last_return_of_a_group_names_what_its_last_members_own() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_db, mut b, [a, c, _], group) = vat_group_of_two("vgo").await;
    let ends = registration(
        &a,
        &[(&a, "2026-04-01", Some("2026-09-30"), false), (&c, "2026-04-01", Some("2026-08-31"), true)],
    );
    b.ok("PUT", &format!("{group}/vat-group"), Some(ends)).await;
    let cal = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "vat_final_period_end": "2026-09-30",
                      "ct_year_end_month": 12 });
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(cal)).await;
    let buy = async |b: &mut Browser, id: &str, cost: &str| {
        let press = json!({ "name": "Press", "acquired": "2026-09-10", "cost": cost, "residual": "0", "useful_life_months": 60 });
        b.ok("POST", &format!("/api/companies/{id}/ledger/fixed-assets"), Some(press)).await;
        let ret = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-07-01"), None).await;
        let checks = ret["checks"].as_array().unwrap();
        checks.iter().find(|x| x["code"] == "goods_owned_at_deregistration").map(|x| x["detail"].clone())
    };
    assert_eq!(buy(&mut b, &c, "200000").await, None, "it left before");
    let owned = buy(&mut b, &a, "1000").await.expect("the representative owns it on the last day");
    assert_eq!(owned.as_array().unwrap().len(), 1, "{owned}");
    assert_eq!((owned[0]["company"].as_str(), owned[0]["assets"].as_str()), (Some(a.as_str()), Some("1000")));
}

#[tokio::test]
async fn assigned_calendar_and_emirate_split() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("shop-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let base = format!("/api/companies/{a}");
    let customer = customer(&mut b, &a, "External LLC", "100999888700003").await;
    let mut cal = json!({"vat_period_months":3,"vat_first_period_start":"2026-03-15","vat_first_period_end":"2026-05-20","vat_final_period_end":"2026-09-10","ct_year_end_month":12});
    let f = refused(&mut b, &format!("{base}/tax-settings"), cal.clone()).await;
    assert_eq!(f["vat_first_period_end"], "not_month_end");
    cal["vat_first_period_end"] = json!("2026-05-31");
    b.ok("PUT", &format!("{base}/tax-settings"), Some(cal)).await;
    // Registered 15 March, quarterly as assigned: no gap, no overlap, nothing before registration or after the last day.
    for (a, e) in [("2026-03-15", "2026-05-31"), ("2026-06-01", "2026-08-31"), ("2026-09-01", "2026-09-10")] {
        assert_eq!(b.ok("GET", &format!("{base}/filings/vat/{a}"), None).await["period_end"], e);
    }
    for outside in ["2026-01-01", "2026-03-01", "2026-09-11", "2026-10-01"] {
        assert_eq!(b.call("GET", &format!("{base}/filings/vat/{outside}"), None).await.0, StatusCode::NOT_FOUND);
    }
    let body = json!({"customer_id":customer,"kind":"invoice","issue_date":"2026-04-01","transaction_flags":"00000010","currency":"AED","payment_means":"30",
        "delivery":{"address":{"street":"Street","city":"Sharjah","country":"AE","emirate":"SHJ"}},"lines":[{"item_type":"S","description":"Digital service","quantity":"1","unit_code":"C62","unit_price":"100","tax_category":"S"}]});
    let id = b.ok("POST", &format!("{base}/invoices"), Some(body.clone())).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    // An e-commerce sale without a UAE delivery emirate (delivered abroad) stays in the establishment's emirate, listed.
    let mut plain = body.clone();
    plain["delivery"] = json!({"address":{"street":"Way 3301","city":"Muscat","country":"OM","region":"Muscat"}});
    let id = b.ok("POST", &format!("{base}/invoices"), Some(plain)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let vat = format!("{base}/filings/vat/2026-03-15");
    // Outside a window box 1 follows the establishment (Dubai, 1b).
    let r = b.ok("GET", &vat, None).await;
    assert_eq!((r["vat"]["boxes"][1]["amount"].as_str(), r["vat"]["emirate_split"].is_null()), (Some("200.00"), true));
    let recovery = format!("{base}/tax-settings/recovery");
    let year = |taxable: &str, qualifying: bool| json!({"ecommerce":[{"exceeded_on":"2025-12-10","taxable":taxable,"qualifying":qualifying}]});
    // Exactly AED 100,000,000.00 is not above the threshold (Art. 72(4)); unconfirmed years change nothing.
    assert_eq!(refused(&mut b, &recovery, year("100000000.00", true)).await["ecommerce.taxable"], "out_of_range");
    b.ok("PUT", &recovery, Some(year("100000000.00", false))).await;
    assert!(b.ok("GET", &vat, None).await["vat"]["emirate_split"].is_null());
    b.ok("PUT", &recovery, Some(year("100000000.01", true))).await;
    let f = refused(&mut b, &vat, json!({"adjustments":{"1c_online":"0.25"}})).await;
    assert_eq!(f["adjustments.1c_online"], "out_of_range");
    let r = b.ok("PUT", &vat, Some(json!({"adjustments":{"1c_online":"-1.25","1c":"-0.25"}}))).await;
    // Within the window the Sharjah delivery moves to 1c; each box is its e-commerce row plus the other supplies' row.
    let rows = r["vat"]["emirate_split"].as_array().unwrap();
    let row = |id: &str| rows.iter().find(|x| x["box"] == id).unwrap().clone();
    assert_eq!(
        (r["vat"]["boxes"][1]["amount"].as_str(), r["vat"]["boxes"][2]["amount"].as_str()),
        (Some("100.00"), Some("100.00"))
    );
    assert_eq!(
        (row("1c_online")["vat"].as_str(), row("1c_online")["adjustment"].as_str()),
        (Some("5.00"), Some("-1.25"))
    );
    assert_eq!(
        (row("1c_other")["amount"].as_str(), row("1c_other")["adjustment"].as_str()),
        (Some("0.00"), Some("-0.25"))
    );
    assert_eq!(r["vat"]["boxes"][2]["adjustment"], "-1.50");
    assert_eq!(row("1b_online")["amount"], "100.00");
    let missing = r["checks"].as_array().unwrap().iter().find(|c| c["code"] == "delivery_emirate_missing").unwrap();
    assert_eq!(missing["refs"], json!([id]));
    // The offline template has no rows for that split: refused rather than filled in the wrong cells.
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{vat}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{vat}/approve"), None).await;
    let template = include_bytes!("fixtures/emaratax/vat201-template.xlsx");
    let file =
        format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(template));
    let (status, err) = b.call("POST", &format!("{vat}/emaratax-template"), Some(json!({ "file": file }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("template_ecommerce")));
}

#[tokio::test]
async fn group_apportions_residual_input_tax_over_all_members() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgp-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon Homes LLC", "100765432100003").await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let registration = json!({"trn":"100444444400003","representative":a,"members":[
        {"company":a,"joined":"2026-04-01"},{"company":c,"joined":"2026-04-01"}]});
    b.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(registration)).await;
    // The representative's partial exemption settings apply to the whole group (one taxable person).
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let buy = |date: &str, net: &str, vat: &str, attribution: &str| {
        json!({ "date": date, "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100999888700003",
            "supplier_country": "AE", "description": "Purchase", "category": "office", "currency": "AED",
            "net_amount": net, "vat_amount": vat, "treatment": "standard", "recoverable_percent": "100",
            "attribution": attribution })
    };
    b.ok("POST", &format!("/api/companies/{a}/expenses"), Some(buy("2026-04-10", "2000", "100", "taxable"))).await;
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(buy("2026-04-11", "6000", "300", "exempt"))).await;
    let mut bill = buy("2026-05-02", "4000", "200", "residual");
    bill["due_date"] = json!("2026-06-30");
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(bill)).await;
    let f = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-04-01"), None).await;
    let r = &f["vat"]["recovery"];
    // 100 / (100 + 300) = 25% over both members, of the member's 200 residual = 50.
    let d = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap().normalize().to_string();
    assert_eq!([&r["percent"], &r["input_tax"]["residual"], &r["recoverable"]].map(d), ["25", "200", "50"], "{r}");
    let box9 = f["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
    assert_eq!(d(&box9["vat"]), "150", "100 + 25% of 200");
    // Read as the group, the member's books keep the 50 the group recovered and expense the other 150, not its own 0%'s
    // 200: nothing is left to explain.
    let accounts = &f["vat_accounts"];
    assert_eq!(
        (accounts["input"]["books"].as_str(), accounts["input"]["entered"].as_str(), accounts["ok"].as_bool()),
        (Some("150.00"), Some("0.00"), Some(true)),
        "{accounts}"
    );
    let faf = b.ok("GET", &format!("/api/companies/{a}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!((faf["vat_accounts"]["ok"].as_bool(), faf["ok"].as_bool()), (Some(true), Some(true)), "{faf}");
    // Due 30 June and unpaid when its six months end on 30 December: the group's 25% of it is taken back on the 31st.
    let later = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-10-01"), None).await;
    assert_eq!(d(&later["vat"]["input_vat"]["box9"]), "-50", "use the group percentage for the unpaid bill");
    assert_eq!(later["vat_accounts"]["ok"], true, "{}", later["vat_accounts"]);
    let faf = b.ok("GET", &format!("/api/companies/{a}/faf/check?from=2026-10-01&to=2026-12-31"), None).await;
    assert_eq!(faf["vat_accounts"]["ok"], true, "{}", faf["vat_accounts"]);
    // A member on the cash basis: its books are read on its own basis, and still reconcile.
    b.ok("PUT", &format!("/api/companies/{c}/ledger/settings"), Some(json!({ "basis": "cash" }))).await;
    let f = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-04-01"), None).await;
    assert_eq!(f["vat_accounts"]["ok"], true, "{}", f["vat_accounts"]);
    assert_eq!(d(&f["vat_accounts"]["input"]["timing"]), "50", "only the recoverable share is outstanding");
    let faf = b.ok("GET", &format!("/api/companies/{a}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(faf["vat_accounts"]["ok"], true, "{}", faf["vat_accounts"]);
    // The input tax change of the unpaid bill (Art. 54(2)) with the member on the cash basis and the representative on
    // accrual: the same 50 taken back, and both the return and the audit file still reconcile.
    let later = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-10-01"), None).await;
    assert_eq!(d(&later["vat"]["input_vat"]["box9"]), "-50");
    assert_eq!(later["vat_accounts"]["ok"], true, "{}", later["vat_accounts"]);
    let faf = b.ok("GET", &format!("/api/companies/{a}/faf/check?from=2026-10-01&to=2026-12-31"), None).await;
    assert_eq!(faf["vat_accounts"]["ok"], true, "{}", faf["vat_accounts"]);
}

/// The group's percentage reaches each member's own records (Executive Regulation Art. 12(1)(g): one taxable person):
/// its books post their share of the group's yearly wash-up, so the reconciliation has nothing to explain; once the
/// group's return is approved the member's bill shows what the group recovered; and after it leaves its own return
/// takes back what the group recovered of an unpaid bill (Art. 54(2)), not its own percentage's nothing.
#[tokio::test]
async fn the_groups_percentage_reaches_its_members_books_bills_and_later_returns() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgw-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon Homes LLC", "100765432100003").await;
    let group = vat_group(&mut b, &a, &c, "2025-04-01").await;
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let buy = |date: &str, net: &str, vat: &str, attribution: &str| {
        json!({ "date": date, "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100999888700003",
            "supplier_country": "AE", "description": "Purchase", "category": "office", "currency": "AED",
            "net_amount": net, "vat_amount": vat, "treatment": "standard", "recoverable_percent": "100",
            "attribution": attribution })
    };
    // Q2 2025: 100 taxable, 100 exempt: 50% of the member's 200. Q3: 300 taxable only: 100% of its 100. The tax year
    // (April to March): 400 / 500 = 80% of 300 = 240 against 200 recovered: 40 more, in the return holding 1 April.
    b.ok("POST", &format!("/api/companies/{a}/expenses"), Some(buy("2025-04-10", "2000", "100", "taxable"))).await;
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(buy("2025-04-11", "2000", "100", "exempt"))).await;
    let mut bill = buy("2025-05-02", "4000", "200", "residual");
    bill["due_date"] = json!("2025-06-30");
    let bill =
        b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(bill)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("/api/companies/{a}/expenses"), Some(buy("2025-07-10", "6000", "300", "taxable"))).await;
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(buy("2025-07-11", "2000", "100", "residual"))).await;
    let d = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap().normalize().to_string();
    let washup = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-04-01"), None).await;
    assert_eq!(d(&washup["vat"]["recovery"]["annual"]["adjustment"]), "40", "{}", washup["vat"]["recovery"]);
    // The member's books, read as the group, post its share of it: nothing is left as entered.
    let accounts = &washup["vat_accounts"];
    assert_eq!(
        (accounts["input"]["entered"].as_str(), accounts["ok"].as_bool()),
        (Some("0.00"), Some(true)),
        "{accounts}"
    );
    let faf = b.ok("GET", &format!("/api/companies/{a}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(faf["vat_accounts"]["ok"], true, "{}", faf["vat_accounts"]);

    // Approved, the group's Q2 return is kept by each member: the bill's own screen shows the group's 50% of it taken
    // back once unpaid six months after it was due (its own 0% would show nothing).
    let changes = |e: &Value| -> String {
        let total: rust_decimal::Decimal = e["input_vat_changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["box9"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap())
            .sum();
        total.normalize().to_string()
    };
    let q2 = format!("/api/companies/{a}/filings/vat/2025-04-01");
    let r = b.ok("GET", &q2, None).await;
    assert_eq!(d(&r["vat"]["recovery"]["percent"]), "50");
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{q2}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{q2}/approve"), None).await;
    let own = b.ok("GET", &format!("/api/companies/{c}/expenses/{bill}"), None).await;
    assert_eq!(changes(&own), "-100", "{}", own["input_vat_changes"]);
    let listed = b.ok("GET", &format!("/api/companies/{c}/expenses?from=2025-05-01&to=2025-05-31"), None).await;
    assert_eq!(changes(&listed[0]), "-100", "the list, worked out for its period only");
    // Reopened, the group's figures are not final: the bill shows the member's own 0% again until approved again.
    b.ok("POST", &format!("{q2}/reopen"), None).await;
    assert_eq!(changes(&b.ok("GET", &format!("/api/companies/{c}/expenses/{bill}"), None).await), "0");
    b.ok("POST", &format!("{q2}/approve"), None).await;
    assert_eq!(changes(&b.ok("GET", &format!("/api/companies/{c}/expenses/{bill}"), None).await), "-100");

    // It leaves the group after Q3; its own Q4 return takes back what the group recovered.
    let registration = json!({"trn":"100444444400003","representative":a,"members":[
        {"company":a,"joined":"2025-04-01"},{"company":c,"joined":"2025-04-01","left":"2025-09-30"}]});
    b.ok("PUT", &format!("{group}/vat-group"), Some(registration)).await;
    let q4 = b.ok("GET", &format!("/api/companies/{c}/filings/vat/2025-10-01"), None).await;
    assert_eq!(d(&q4["vat"]["input_vat"]["box9"]), "-100", "{}", q4["vat"]["input_vat"]);
    // The tax year that ended as it left (April to September) was the group's, which washes its purchases up with the
    // rest (Executive Regulation Art. 55(4)(c)): its own return does not again.
    assert!(q4["vat"]["recovery"]["annual"].is_null(), "{}", q4["vat"]["recovery"]);

    // The group's return holding 1 April 2026 washes that year up with the member's purchases of its days in: the 40 are
    // all its purchases'. Approved, the member that left keeps its share, read with its owner's key, and its own books
    // post it on that day (Art. 12(1)(g)); the group's return and the member's own return of those days both reconcile.
    let gl = |b: &mut Browser| {
        let path =
            format!("/api/companies/{c}/ledger/reports/general-ledger?account=7260&from=2026-04-01&to=2026-04-01");
        let mut b = b.clone();
        async move { b.ok("GET", &path, None).await }
    };
    let q2_26 = format!("/api/companies/{a}/filings/vat/2026-04-01");
    let r = b.ok("GET", &q2_26, None).await;
    assert_eq!(d(&r["vat"]["recovery"]["annual"]["adjustment"]), "40", "{}", r["vat"]["recovery"]);
    assert_eq!(r["vat_accounts"]["ok"], true, "{}", r["vat_accounts"]);
    for item in r["checklist"].as_array().unwrap() {
        b.ok(
            "POST",
            &format!("{q2_26}/confirm"),
            Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})),
        )
        .await;
    }
    b.ok("POST", &format!("{q2_26}/approve"), None).await;
    let posted = gl(&mut b).await;
    let line = posted["lines"].as_array().unwrap().iter().find(|l| l["memo"].as_str().unwrap().contains("VAT group"));
    assert_eq!(line.map(|l| d(&l["credit"])).as_deref(), Some("40"), "{posted}");
    let r = b.ok("GET", &q2_26, None).await;
    assert_eq!(r["vat_accounts"]["ok"], true, "{}", r["vat_accounts"]);
    let own = b.ok("GET", &format!("/api/companies/{c}/filings/vat/2026-04-01"), None).await;
    assert!(own["vat"]["recovery"]["annual"].is_null(), "{}", own["vat"]["recovery"]);
    assert_eq!(own["vat_accounts"]["ok"], true, "{}", own["vat_accounts"]);
    // Reopened, the share has no effect; approved again, it posts again.
    b.ok("POST", &format!("{q2_26}/reopen"), None).await;
    assert!(gl(&mut b).await["lines"].as_array().unwrap().is_empty());
    b.ok("POST", &format!("{q2_26}/approve"), None).await;
    assert_eq!(gl(&mut b).await["lines"].as_array().unwrap().len(), 1);
}

/// The group's Q3 return gives Falcon Homes' residual bill the group's 50%; reopened, Homes is recorded as having left
/// at the end of Q2. Approved again, the return has nothing of Homes' to keep: its bill shows its own figures again, not
/// the first approval's (`vat_group::keep_shares`).
#[tokio::test]
async fn a_member_that_left_keeps_nothing_of_a_return_approved_again() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgs-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon Homes LLC", "100765432100003").await;
    let group = vat_group(&mut b, &a, &c, "2025-04-01").await;
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let buy = |date: &str, net: &str, vat: &str, attribution: &str| {
        json!({ "date": date, "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100999888700003",
            "supplier_country": "AE", "description": "Purchase", "category": "office", "currency": "AED",
            "net_amount": net, "vat_amount": vat, "treatment": "standard", "recoverable_percent": "100",
            "attribution": attribution, "due_date": "2025-09-30" })
    };
    b.ok("POST", &format!("/api/companies/{a}/expenses"), Some(buy("2025-07-10", "2000", "100", "taxable"))).await;
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(buy("2025-07-11", "2000", "100", "exempt"))).await;
    let bill = b
        .ok("POST", &format!("/api/companies/{c}/expenses"), Some(buy("2025-08-02", "4000", "200", "residual")))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let changes = async |b: &mut Browser| b.ok("GET", &format!("/api/companies/{c}/expenses/{bill}"), None).await;
    let changes = async |b: &mut Browser| changes(b).await["input_vat_changes"].clone();
    let own = changes(&mut b).await;
    let q3 = format!("/api/companies/{a}/filings/vat/2025-07-01");
    let r = b.ok("GET", &q3, None).await;
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{q3}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{q3}/approve"), None).await;
    let shared = changes(&mut b).await;
    assert_ne!(shared, own, "the group's 50% taken back six months after the bill was due");
    b.ok("POST", &format!("{q3}/reopen"), None).await;
    let left = json!({"trn":"100444444400003","representative":a,"members":[
        {"company":a,"joined":"2025-04-01"},{"company":c,"joined":"2025-04-01","left":"2025-06-30"}]});
    b.ok("PUT", &format!("{group}/vat-group"), Some(left)).await;
    b.ok("POST", &format!("{q3}/approve"), None).await;
    assert_eq!(changes(&mut b).await, own, "its own return's figures, not the group's of its first approval");
}

/// A bill from before the company joined: its own Q1 return recovered 25 of its 50 residual VAT at 50%; unpaid when its
/// six months end on 30 September, the group's Q4 return takes back those 25 (Executive Regulation Art. 54(2)).
#[tokio::test]
async fn joining_a_group_keeps_the_residual_vat_recovered_before() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgj-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon Homes LLC", "100765432100003").await;
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let buy = |date: &str, attribution: &str| {
        json!({ "date": date, "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100999888700003",
            "supplier_country": "AE", "description": "Purchase", "category": "office", "currency": "AED",
            "net_amount": "1000", "vat_amount": "50", "treatment": "standard", "recoverable_percent": "100",
            "attribution": attribution })
    };
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(buy("2026-01-10", "taxable"))).await;
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(buy("2026-01-11", "exempt"))).await;
    let mut bill = buy("2026-02-02", "residual");
    bill["due_date"] = json!("2026-03-31");
    b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(bill)).await;
    let q1 = format!("/api/companies/{c}/filings/vat/2026-01-01");
    let r = b.ok("GET", &q1, None).await;
    let d = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap().normalize().to_string();
    assert_eq!(d(&r["vat"]["recovery"]["recoverable"]), "25", "{}", r["vat"]["recovery"]);
    for item in r["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{q1}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{q1}/approve"), None).await;
    b.ok("POST", &format!("{q1}/mark-filed"), Some(json!({"reference":"VAT-C","filed_at":"2026-04-20"}))).await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let registration = json!({"trn":"100444444400003","representative":a,"members":[
        {"company":a,"joined":"2026-04-01"},{"company":c,"joined":"2026-04-01"}]});
    b.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(registration)).await;
    let q4 = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-10-01"), None).await;
    let box9 = q4["vat"]["input_vat"]["box9"].as_str().map(|x| d(&json!(x)));
    assert_eq!(box9.as_deref(), Some("-25"), "{}", q4["vat"]);
    assert_eq!(q4["vat_accounts"]["ok"], true, "{}", q4["vat_accounts"]);
}

/// Confirms, approves and files the VAT return of company `id` of the period from `start`.
async fn file_vat_return(b: &mut Browser, id: &str, start: &str, filed_at: &str) {
    let path = format!("/api/companies/{id}/filings/vat/{start}");
    let r = b.ok("GET", &path, None).await;
    for item in r["checklist"].as_array().unwrap() {
        let done = json!({"item":item["item"],"confirmed":true,"note":"Reviewed"});
        b.ok("POST", &format!("{path}/confirm"), Some(done)).await;
    }
    b.ok("POST", &format!("{path}/approve"), None).await;
    b.ok("POST", &format!("{path}/mark-filed"), Some(json!({"reference":"VAT-1","filed_at":filed_at}))).await;
}

/// Joining a VAT group ends the member's tax year the day before (Executive Regulation Art. 55(4)(b)): its yearly
/// correction is in the first return after it, the group's (55(9)-(10)). 20,000 for taxable supplies and 100,000 shared,
/// recovered at 100%, then 60,000 for exempt supplies: 25% of the shared tax, 25,000, was recoverable, so 75,000 goes
/// back. A group that filed its first return without it is told the amount until it corrects that return.
#[tokio::test]
async fn the_group_reports_the_last_tax_year_of_a_member_that_joined() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db.clone(), test_config(url))));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgy-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let (a, recovery) = (made["company"]["id"].as_str().unwrap().to_string(), made["recovery_key"].as_str().unwrap());
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(calendar)).await;
    let c = company(&mut b, "Falcon Homes LLC", "100765432100003").await;
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    for (date, net, vat, attribution) in [
        ("2026-04-10", "400000", "20000", "taxable"),
        ("2026-04-10", "2000000", "100000", "residual"),
        ("2026-08-10", "1200000", "60000", "exempt"),
    ] {
        let bill = json!({ "date": date, "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100999888700003",
            "supplier_country": "AE", "description": "Purchase", "category": "office", "currency": "AED",
            "net_amount": net, "vat_amount": vat, "treatment": "standard", "recoverable_percent": "100",
            "attribution": attribution });
        b.ok("POST", &format!("/api/companies/{c}/expenses"), Some(bill)).await;
    }
    let d = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    let box9 = |r: &Value| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        d(&row["vat"]) + d(&row["adjustment"])
    };
    let mut recovered = rust_decimal::Decimal::ZERO;
    for (start, filed) in [
        ("2026-04-01", "2026-07-20"),
        ("2026-07-01", "2026-10-20"),
        ("2026-10-01", "2027-01-20"),
        ("2027-01-01", "2027-04-20"),
    ] {
        recovered += box9(&b.ok("GET", &format!("/api/companies/{c}/filings/vat/{start}"), None).await);
        file_vat_return(&mut b, &c, start, filed).await;
    }
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let path = format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap());
    let members = [(a.as_str(), "2027-04-01", None, false), (c.as_str(), "2027-04-01", None, false)];
    b.ok("PUT", &path, Some(registration(&a, &members))).await;
    let vat = format!("/api/companies/{a}/filings/vat");
    let first = b.ok("GET", &format!("{vat}/2027-04-01"), None).await;
    let years = first["vat"]["member_years"].as_array().unwrap();
    assert_eq!(years.len(), 1, "{}", first["vat"]);
    assert_eq!((years[0]["company"].as_str(), d(&years[0]["adjustment"])), (Some(c.as_str()), (-75000).into()));
    assert_eq!((d(&years[0]["annual"]["percent"]), d(&years[0]["annual"]["recoverable"])), (25.into(), 25000.into()));
    recovered += box9(&first);
    assert_eq!(recovered, 45000.into(), "the 20,000 and 25% of the 100,000, over all returns");
    let input = &first["vat_accounts"]["input"];
    assert_eq!(
        (d(&input["books"]), d(&input["entered"]), d(&input["return"])),
        ((-75000).into(), 0.into(), (-75000).into())
    );
    assert_eq!(first["vat_accounts"]["ok"], true, "{input}");

    file_vat_return(&mut b, &a, "2027-04-01", "2027-07-20").await;
    let unreported = |r: &Value| {
        r["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["code"] == "member_year_unreported")
            .map(|x| x["detail"].clone())
    };
    let next = format!("{vat}/2027-07-01");
    let r = b.ok("GET", &next, None).await;
    assert_eq!((unreported(&r), r["vat"]["member_years"].is_null()), (None, true));

    // As an older version filed it: without the member's year.
    let cid: uuid::Uuid = a.parse().unwrap();
    let start = time::macros::date!(2027 - 04 - 01);
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = fiscenvo::crypto::parse_recovery_key(recovery).unwrap();
    let aad = fiscenvo::company::recovery_aad(cid, 1);
    let dek = fiscenvo::crypto::open_sealed_key(&fiscenvo::crypto::recovery_secret(&raw), &aad, &wrapped).unwrap();
    let at = fiscenvo::filings::aad_for(cid, "vat", start);
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM filings WHERE company_id = $1 AND kind = 'vat' AND period_start = $2")
            .bind(cid)
            .bind(start)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut data: Value =
        serde_json::from_slice(&fiscenvo::crypto::decrypt(&dek, at.as_bytes(), &sealed).unwrap()).unwrap();
    data["approved"]["figures"].as_object_mut().unwrap().remove("member_years").expect("reported");
    sqlx::query("UPDATE filings SET data = $3 WHERE company_id = $1 AND kind = 'vat' AND period_start = $2")
        .bind(cid)
        .bind(start)
        .bind(fiscenvo::crypto::encrypt(&dek, at.as_bytes(), &serde_json::to_vec(&data).unwrap()))
        .execute(&db)
        .await
        .unwrap();
    let r = b.ok("GET", &next, None).await;
    let detail = unreported(&r).expect("named in the next return");
    assert_eq!((detail[0]["company"].as_str(), d(&detail[0]["amount"])), (Some(c.as_str()), (-75000).into()));
    let fix =
        json!([{ "period": "2027-04-01", "box": "9", "amount": "0", "vat": "-75000", "note": "Yearly correction" }]);
    assert_eq!(unreported(&b.ok("PUT", &next, Some(json!({ "corrections": fix }))).await), None, "corrected");
}

/// Companies on different quarters form a VAT group: the member takes the representative's from the day it joins, its
/// own period before ends the day before (Executive Regulation Art. 11(2), 62).
#[tokio::test]
async fn a_member_on_other_quarters_joins_a_vat_group() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgs-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let calendar = |changes: Value| json!({ "vat_period_months": 3, "vat_first_period_start": "2026-02-01", "ct_year_end_month": 12, "vat_changes": changes });
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings"), Some(calendar(json!([])))).await;
    file_vat_return(&mut b, &a, "2026-01-01", "2026-04-20").await;
    file_vat_return(&mut b, &c, "2026-02-01", "2026-05-20").await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let path = format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap());
    // Within the group's quarter only on a day the FTA set.
    let august = |fta: bool| registration(&a, &[(&a, "2026-07-01", None, false), (&c, "2026-08-01", None, fta)]);
    assert_eq!(refused(&mut b, &path, august(false)).await[format!("members.{c}.joined")], "not_period_start");
    b.ok("PUT", &path, Some(august(true))).await;
    let mine = b.ok("GET", &format!("/api/companies/{c}/tax-settings"), None).await;
    assert_eq!(mine["vat_changes"], json!([{ "start": "2026-08-01", "months": 3, "end": "2026-09-30" }]), "{mine}");
    let own = b.ok("GET", &format!("/api/companies/{c}/filings/vat/2026-05-01"), None).await;
    assert_eq!((own["period_end"].as_str(), own["due_date"].as_str()), (Some("2026-07-31"), Some("2026-08-31")));
    let (_, err) = b.call("GET", &format!("/api/companies/{c}/filings/vat/2026-08-01"), None).await;
    assert_eq!(err["error"], "vat_representative");
    let external = customer(&mut b, &c, "External LLC", "100999888700003").await;
    sell(&mut b, &c, &external, "2026-07-31", &[("S", "100")]).await;
    sell(&mut b, &c, &external, "2026-08-01", &[("S", "200")]).await;
    let q3 = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-07-01"), None).await;
    assert_eq!(q3["vat"]["boxes"][1]["amount"], "200.00", "{}", q3["vat"]);

    // The FTA changes the group's periods: the representative records it for every member, a member alone cannot.
    let monthly = json!({ "start": "2026-10-01", "months": 1 });
    let alone = calendar(json!([{ "start": "2026-08-01", "months": 3, "end": "2026-09-30" }, monthly]));
    let f = refused(&mut b, &format!("/api/companies/{c}/tax-settings"), alone).await;
    assert_eq!(f["vat_changes.1.start"], "vat_group_history");
    let group = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                        "vat_changes": [monthly] });
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(group)).await;
    let mine = b.ok("GET", &format!("/api/companies/{c}/tax-settings"), None).await;
    assert_eq!(mine["vat_changes"][1], monthly, "{mine}");
    let october = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-10-01"), None).await;
    assert_eq!(october["period_end"], "2026-10-31");
}

/// Transfer pricing values and the local file (CT Law Art. 34, 36, 55; MD 97/2023), a Connected Person tested with
/// its Related Parties, losses moved between two companies of the group (Art. 38), and a Tax Group's filed returns
/// carrying the group's losses forward (B133).
#[tokio::test]
async fn tp_values_loss_transfers_and_filed_group_returns() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ctv-{run}@falcon.ae"), PW).await;

    // --- Transfer pricing values ----------------------------------------------------------------
    let a = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let base = format!("/api/companies/{a}");
    let india = customer(&mut ceo, &a, "Falcon India Pvt Ltd", "100666777800003").await;
    sell(&mut ceo, &a, &india, "2026-03-10", &[("S", "1000000")]).await;
    spend(&mut ceo, &a, "2026-04-01", "300000", "Omar Al Falasi", None).await;
    spend(&mut ceo, &a, "2026-04-02", "300000", "Falasi Consulting LLC", Some("100888999000003")).await;
    spend(&mut ceo, &a, "2026-04-03", "200000", "Falcon Properties LLC", Some("100777666500003")).await;
    let parties = json!({ "parties": [
        { "name": "Falcon India Pvt Ltd", "customer_id": india, "country": "IN", "related_party": true, "basis": "ownership" },
        { "name": "Omar Al Falasi", "country": "AE", "connected_person": true, "basis": "director" },
        { "name": "Falasi Consulting LLC", "trn": "100888999000003", "country": "AE", "connected_person": true, "basis": "related_to_owner_or_director" },
        { "name": "Falcon Properties LLC", "trn": "100777666500003", "country": "AE", "related_party": true, "basis": "control" },
    ]});
    let p = ceo.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    let id = |i: usize| p["related_parties"][i]["id"].as_str().unwrap().to_string();
    let (india_p, omar, consulting, properties) = (id(0), id(1), id(2), id(3));
    let ct = format!("{base}/filings/ct/2026-01-01");
    let f = ceo.ok("GET", &ct, None).await;
    assert!(!f["ct"]["transfer_pricing"]["connected_required"].as_bool().unwrap(), "300,000 each, tested alone");
    // Omar together with his company: 600,000 is above AED 500,000 (CTGTXR1 §16.2).
    let mut linked = p["related_parties"].clone();
    linked[1]["related_parties"] = json!([consulting]);
    let (status, err) = ceo
        .call("PUT", &format!("{base}/ct-profile/related-parties"), Some(json!({ "parties": [{ "name": "X", "country": "AE", "connected_person": true, "basis": "director", "related_parties": [omar] }] })))
        .await;
    assert_eq!(
        (status, err["fields"]["parties.0.related_parties"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    ceo.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(json!({ "parties": linked }))).await;
    let tp = ceo.ok("GET", &ct, None).await["ct"]["transfer_pricing"].clone();
    let row = tp["connected"].as_array().unwrap().iter().find(|c| c["party"] == omar.as_str()).unwrap().clone();
    assert_eq!(
        (row["value"].as_str(), row["related"].as_str(), row["disclose"].as_bool()),
        (Some("600000.00"), Some("300000.00"), Some(true)),
        "{tp}"
    );

    // Recorded values: the Indian sale is worth 1.2m at arm's length (+200,000), the rent 250,000 (a downward
    // 50,000, disclosed under CTP011), the consulting 250,000 of market value (+50,000, Art. 36).
    let accrued =
        |f: &Value| f["ct"]["income_before_losses"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    let plain = accrued(&ceo.ok("GET", &ct, None).await);
    let values = json!({ "tp_values": {
        format!("{india_p}:services"): { "method": "tnmm", "market_income": "1200000", "evidence": "Benchmark 2026" },
        format!("{properties}:services"): { "method": "cup", "market_expenditure": "250000" },
        format!("{consulting}:connected"): { "market_expenditure": "250000" },
    } });
    let (status, err) = ceo
        .call(
            "PUT",
            &format!("{ct}/classification"),
            Some(json!({ "tp_values": { format!("{india_p}:services"): { "method": "magic" } } })),
        )
        .await;
    assert_eq!(
        (status, err["fields"][format!("tp_values.{india_p}:services.method")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    ceo.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
    let f = ceo.ok("GET", &ct, None).await;
    let tp = &f["ct"]["transfer_pricing"];
    assert_eq!((tp["upward"].as_str(), tp["downward_pending"].as_str()), (Some("250000.00"), Some("50000.00")), "{tp}");
    assert_eq!(f["ct"]["add_backs"]["transfer_pricing"], "250000.00");
    assert_eq!(accrued(&f) - plain, rust_decimal::Decimal::from(200000));
    assert!(has_check(&f, "ct_tp_evidence_missing"));
    assert_eq!(tp["downward"], "50000.00");
    let approved = json!({ "tp_values": { format!("{properties}:services"): { "method": "cup", "market_expenditure": "250000", "downward_approved": true } } });
    ceo.ok("PUT", &format!("{ct}/classification"), Some(approved)).await;
    let f = ceo.ok("GET", &ct, None).await;
    assert!(!has_check(&f, "ct_tp_evidence_missing"));
    assert_eq!(accrued(&f) - plain, rust_decimal::Decimal::from(200000), "confirmation leaves the deduction unchanged");
    let (_, csv) = ceo.call("GET", &format!("{ct}/transfer-pricing?format=csv"), None).await;
    let csv = csv.as_str().unwrap();
    assert!(csv.contains("tnmm") && csv.contains("1200000") && csv.contains("Benchmark 2026"), "{csv}");

    // A group member with AED 3.15bn of consolidated revenue keeps a master file and a local file (MD 97/2023
    // Art. 2(1)(a)); the local file lists the non-resident party, not the resident one taxed like the company.
    ceo.ok(
        "PUT",
        &format!("{base}/ct-profile"),
        Some(json!({ "resident": true, "mne_member": true, "mne_group_revenue": "3150000000" })),
    )
    .await;
    let f = ceo.ok("GET", &ct, None).await;
    let doc =
        f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_tp_documentation_required").cloned().unwrap();
    assert_eq!(doc["refs"], json!(["mne_group"]));
    let (status, csv) = ceo.call("GET", &format!("{ct}/local-file?format=csv"), None).await;
    let csv = csv.as_str().unwrap();
    assert!(
        status.is_success() && csv.contains("Falcon India Pvt Ltd") && !csv.contains("Falcon Properties LLC"),
        "{csv}"
    );

    // --- Losses moved between two companies of the group (Art. 38) ------------------------------
    // L lost 1,000,000 in 2025; P earns 800,000 in 2026: 600,000 (75%) can move.
    let l = company(&mut ceo, "Falcon Ventures LLC", "100234234200003").await;
    let pco = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    spend(&mut ceo, &l, "2025-05-01", "1000000", "Consultant", None).await;
    let pc = customer(&mut ceo, &pco, "Oasis LLC", "100999888700003").await;
    sell(&mut ceo, &pco, &pc, "2026-05-01", &[("S", "800000")]).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Ventures", "companies": [l, pco] }))).await;
    let transfers = format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap());
    let body = |amount: &str, ownership: &str| json!({ "from": l, "to": pco, "period_start": "2026-01-01", "amount": amount, "ownership": ownership, "owner":"Holding","held_since":"2023-06-01","confirmed": true });
    let (status, err) = ceo.call("PUT", &transfers, Some(body("600000", "74.99"))).await;
    assert_eq!((status, err["fields"]["ownership"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let (status, err) = ceo.call("PUT", &transfers, Some(json!({ "from": l, "to": pco, "period_start": "2026-02-01", "amount": "1", "ownership": "100", "confirmed": false }))).await;
    assert_eq!(
        (status, err["fields"]["confirmed"].as_str(), err["fields"]["period_start"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"), Some("not_period_start"))
    );
    ceo.ok(
        "PUT",
        &format!("/api/companies/{l}/ct-profile"),
        Some(json!({ "resident": true, "qualifying_free_zone": true })),
    )
    .await;
    let (_, err) = ceo.call("PUT", &transfers, Some(body("600000", "100"))).await;
    assert_eq!(err["fields"]["from"], "qualifying_free_zone_person", "{err}");
    ceo.ok("PUT", &format!("/api/companies/{l}/ct-profile"), Some(json!({ "resident": true }))).await;
    let mut late = body("600000", "100");
    late["held_since"] = json!("2025-01-02");
    let (status, err) = ceo.call("PUT", &transfers, Some(late)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"]["amount"], "exceeds_available", "the loss is of the year that began a day before: {err}");
    let listed = ceo.ok("PUT", &transfers, Some(body("600000", "100"))).await;
    assert_eq!(listed["transfers"][0]["amount"], "600000.00");
    let lct = format!("/api/companies/{l}/filings/ct/2026-01-01");
    let pct = format!("/api/companies/{pco}/filings/ct/2026-01-01");
    let fp = ceo.ok("GET", &pct, None).await;
    let r = &fp["ct"]["ct_result"];
    assert_eq!(
        (r["losses_received"].as_str(), fp["ct"]["taxable_income"].as_str(), fp["ct"]["tax_due"].as_str()),
        (Some("600000.00"), Some("200000.00"), Some("0.00")),
        "{r}"
    );
    assert_eq!(fp["ct"]["loss_transfers"]["lines"][0]["name"], "Falcon Ventures LLC");
    let fl = ceo.ok("GET", &lct, None).await;
    assert_eq!(
        (fl["ct"]["ct_result"]["losses_transferred"].as_str(), fl["ct"]["losses"]["carried_forward"].as_str()),
        (Some("600000.00"), Some("400000.00"))
    );
    // The return keeps the transfer whatever its own save sends; only the group writes it.
    ceo.ok("PUT", &pct, Some(json!({ "ct": { "loss_transfers": [] } }))).await;
    assert_eq!(ceo.ok("GET", &pct, None).await["ct"]["ct_result"]["losses_received"], "600000.00");
    // More than P can take is lost (CTGTXR1 17.3.4): it is told.
    ceo.ok("PUT", &transfers, Some(body("700000", "100"))).await;
    let fp = ceo.ok("GET", &pct, None).await;
    assert_eq!(fp["ct"]["ct_result"]["losses_received_unused"], "100000.00");
    assert!(has_check(&fp, "ct_loss_transfer_unused"));
    // Never more than L has left after its own use (Art. 38(2)(c); CTGTXR1 17.3.4): 1,000,000, not a fils more.
    let (status, err) = ceo.call("PUT", &transfers, Some(body("1000000.01", "100"))).await;
    assert_eq!(
        (status, err["fields"]["amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_available"))
    );
    assert_eq!(ceo.ok("GET", &lct, None).await["ct"]["ct_result"]["losses_transferred"], "700000.00", "unchanged");
    ceo.ok("PUT", &transfers, Some(body("1000000", "100"))).await;
    assert_eq!(ceo.ok("GET", &pct, None).await["ct"]["ct_result"]["losses_received_unused"], "400000.00");
    // An approved return is not rewritten.
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{pct}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{pct}/approve"), None).await;
    let (status, _) = ceo.call("PUT", &transfers, Some(body("0", "100"))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // --- A Tax Group's filed return keeps what it carried forward (B133) ------------------------
    let tg = format!("/api/groups/{}/tax-group", g["id"].as_str().unwrap());
    ceo.ok(
        "PUT",
        &tg,
        Some(json!({ "parent": l, "effective_from": "2025-01-01", "ownership": { pco.clone(): "100" } })),
    )
    .await;
    let (status, err) = ceo.call("PUT", &transfers, Some(body("1", "100"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_members")));
    let report = format!("/api/groups/{}/corporate-tax", g["id"].as_str().unwrap());
    let filed = format!("{report}/filed");
    let y26 = format!("{report}?start=2026-01-01");
    let (status, err) =
        ceo.call("POST", &filed, Some(json!({ "start": "2025-01-01", "filed_on": "2025-12-31" }))).await;
    assert_eq!((status, err["fields"]["filed_on"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let (status, err) =
        ceo.call("POST", &filed, Some(json!({ "start": "2025-01-01", "filed_on": "2026-02-30" }))).await;
    assert_eq!((status, err["fields"]["filed_on"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_date")));
    // Only a Tax Period's first day names a return.
    let (status, err) = ceo.call("GET", &format!("{report}?start=2025-02-01"), None).await;
    assert_eq!((status, err["fields"]["start"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    ceo.ok(
        "POST",
        &filed,
        Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30", "reference": "CT-GRP-2025" })),
    )
    .await;
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(
        (r25["filed"]["reference"].as_str(), r25["result"]["loss_created"].as_str()),
        (Some("CT-GRP-2025"), Some("1000000.00"))
    );
    let (status, _) = ceo.call("POST", &filed, Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "filed once");
    // 2026: 2,000,000 of group income, room for 1,500,000 of losses: the whole 1,000,000 of 2025 is used.
    sell(&mut ceo, &pco, &pc, "2026-06-01", &[("S", "1200000")]).await;
    let used = |r: &Value| r["result"]["losses_used"].as_str().unwrap().to_string();
    let r26 = ceo.ok("GET", &y26, None).await;
    assert_eq!(
        (used(&r26).as_str(), r26["periods"][0]["filed"].as_bool()),
        ("1000000.00", Some(true)),
        "{}",
        r26["result"]
    );
    // A cost booked into 2025 afterwards changes neither the filed 2025 (its schedule as filed, B117) nor the pool 2026
    // starts from.
    let schedule = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await["schedule"].clone();
    assert!(schedule["profit_or_loss"].is_array(), "{schedule}");
    spend(&mut ceo, &pco, "2025-06-01", "50000", "Late bill", None).await;
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["result"]["loss_created"], "1000000.00");
    assert_eq!(r25["schedule"], schedule, "the schedule as filed");
    assert_eq!(used(&ceo.ok("GET", &y26, None).await), "1000000.00");
    // Taken back, 2025 is computed from the books again and its larger loss reaches 2026.
    let (status, _) = ceo.call("DELETE", &format!("{filed}?start=2025-01-01"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await["result"]["loss_created"],
        "1050000.00"
    );
    assert_eq!(used(&ceo.ok("GET", &y26, None).await), "1050000.00");

    // Two requests marking the same return filed at once: one wins, the other is told; the group keeps one filing.
    let mut tab = ceo.clone();
    let body = json!({ "start": "2025-01-01", "filed_on": "2026-06-30" });
    let (x, y) = tokio::join!(ceo.call("POST", &filed, Some(body.clone())), tab.call("POST", &filed, Some(body)));
    let mut outcomes = [x.0.as_u16(), y.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", x.1, y.1);
    let groups = ceo.ok("GET", "/api/groups", None).await;
    let mine = groups.as_array().unwrap().iter().find(|x| x["id"] == g["id"]).unwrap().clone();
    assert_eq!(mine["tax_group"]["filed"].as_array().unwrap().len(), 1, "{mine}");

    // A member's transfer pricing values count on its dealings outside the group (Art. 34): Oasis's 2,000,000 worth
    // 2,100,000 adds 100,000; a sale to L, removed with the group's eliminations (Art. 42(1)), adds nothing whatever
    // its value.
    let income = |r: &Value| r["result"]["income_before_losses"].as_str().unwrap().parse::<f64>().unwrap();
    let lc = customer(&mut ceo, &pco, "Falcon Ventures LLC", "100234234200003").await;
    sell(&mut ceo, &pco, &lc, "2026-07-01", &[("S", "100000")]).await;
    let plain = income(&ceo.ok("GET", &y26, None).await);
    let parties = json!({ "parties": [
        { "name": "Oasis LLC", "customer_id": pc, "country": "AE", "related_party": true, "basis": "control" },
        { "name": "Falcon Ventures LLC", "customer_id": lc, "country": "AE", "related_party": true, "basis": "ownership" },
    ]});
    let p = ceo.ok("PUT", &format!("/api/companies/{pco}/ct-profile/related-parties"), Some(parties)).await;
    let party = |i: usize| p["related_parties"][i]["id"].as_str().unwrap().to_string();
    let values = json!({ "tp_values": {
        format!("{}:services", party(0)): { "method": "cup", "market_income": "2100000" },
        format!("{}:services", party(1)): { "method": "cup", "market_income": "500000" },
    } });
    ceo.ok("POST", &format!("{pct}/reopen"), None).await;
    ceo.ok("PUT", &format!("{pct}/classification"), Some(values)).await;
    assert_eq!(income(&ceo.ok("GET", &y26, None).await) - plain, 100000.0);
}

/// A loss moves only between companies of the group, the giver and the receiver two different ones, both owned by the
/// person moving it (an accountant of the receiver cannot take the receiver's tax into account), for a Tax Period's first
/// day, between financial years that end together (Art. 38(1)(g)); a receiver that becomes a Qualifying Free Zone Person
/// is told its return cannot use it, and the transfer can be taken back.
#[tokio::test]
async fn loss_transfers_need_both_owners_and_one_financial_year() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ltr-{run}@falcon.ae"), PW).await;
    let mut other = Browser::new(&app);
    let other_email = format!("ltr-other-{run}@falcon.ae");
    other.register("Omar", &other_email, PW).await;
    let l = company(&mut ceo, "Falcon Ventures LLC", "100234234200003").await;
    let m = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let march = company(&mut ceo, "Falcon March LLC", "100456456400003").await;
    ceo.ok(
        "PUT",
        &format!("/api/companies/{march}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 3 })),
    )
    .await;
    // Omar's company, where Aisha is only an accountant.
    let theirs = company(&mut other, "Oasis Partner LLC", "100567567500003").await;
    invite(&mut other, &theirs, &mut ceo, &format!("ltr-{run}@falcon.ae"), "accountant").await;
    spend(&mut ceo, &l, "2025-05-01", "1000000", "Consultant", None).await;
    let mc = customer(&mut ceo, &m, "Oasis LLC", "100999888700003").await;
    sell(&mut ceo, &m, &mc, "2026-05-01", &[("S", "800000")]).await;

    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [l, m, march, theirs] }))).await;
    let transfers = format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap());
    let body = |from: &str, to: &str, start: &str, amount: &str| json!({ "from": from, "to": to, "period_start": start, "amount": amount, "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true });
    let stranger = uuid::Uuid::now_v7().to_string();
    for (req, field, code) in [
        (body(&stranger, &m, "2026-01-01", "1"), "from", "invalid"),
        (body(&l, &l, "2026-01-01", "1"), "to", "invalid"),
        (body(&l, &m, "2026-13-01", "1"), "period_start", "invalid_date"),
        (body(&l, &march, "2026-01-01", "1"), "to", "financial_year_differs"),
    ] {
        let (status, err) = ceo.call("PUT", &transfers, Some(req)).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    }
    let (status, err) = ceo.call("PUT", &transfers, Some(body(&l, &theirs, "2026-01-01", "1"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("company_access")), "{err}");

    // Owning both companies is enough, in a group holding one she does not own: the answer and the list show the
    // transfers of her own companies.
    let listed = ceo.ok("PUT", &transfers, Some(body(&l, &m, "2026-01-01", "300000"))).await;
    let mine = json!([{ "from": l, "to": m, "amount": "300000.00", "ownership": "100.00","owner":"Holding","held_since":"2023-06-01" }]);
    assert_eq!(listed["transfers"], mine, "{listed}");
    assert_eq!(ceo.ok("GET", &format!("{transfers}?start=2026-01-01"), None).await["transfers"], mine);
    let mct = format!("/api/companies/{m}/filings/ct/2026-01-01");
    assert_eq!(ceo.ok("GET", &mct, None).await["ct"]["ct_result"]["losses_received"], "300000.00");
    ceo.ok(
        "PUT",
        &format!("/api/companies/{m}/ct-profile"),
        Some(json!({ "resident": true, "qualifying_free_zone": true })),
    )
    .await;
    let f = ceo.ok("GET", &mct, None).await;
    let barred = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_loss_transfer_not_allowed").cloned();
    assert_eq!(barred.map(|c| c["severity"].clone()), Some(json!("error")), "{}", f["checks"]);
    // Taken back (an amount of zero needs no conditions): both returns lose it.
    let listed = ceo.ok("PUT", &transfers, Some(body(&l, &m, "2026-01-01", "0"))).await;
    assert_eq!(listed["transfers"], json!([]), "{listed}");
    let f = ceo.ok("GET", &mct, None).await;
    assert!(!has_check(&f, "ct_loss_transfer_not_allowed"), "{}", f["checks"]);
    let lct = ceo.ok("GET", &format!("/api/companies/{l}/filings/ct/2026-01-01"), None).await;
    let r = &lct["ct"]["ct_result"];
    assert_eq!(
        (r["losses_transferred"].as_str(), r["losses_after"][0]["amount"].as_str()),
        (None, Some("1000000.00")),
        "{r}"
    );
}

/// Bad debt relief of a VAT group member (Decree-Law Art. 64(1)(a)): its supply was reported in the representative's
/// return, so the relief waits for that return to be filed and settled, not for a return of the member's own.
#[tokio::test]
async fn a_members_bad_debt_waits_for_the_representatives_return() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (db, mut b, [a, c, _], _) = vat_group_of_two("vgbd").await;
    let outside = customer(&mut b, &c, "External LLC", "100999888700003").await;
    let sale = sell(&mut b, &c, &outside, "2026-04-10", &[("S", "1000")]).await;
    let off = format!("/api/companies/{c}/invoices/{sale}/write-offs");
    let w = json!({ "date": "2026-10-11", "notified_on": "2026-10-11", "reason": "Customer insolvent" });
    let (status, err) = b.call("POST", &off, Some(w.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_not_reported")), "{err}");
    let q2 = format!("/api/companies/{a}/filings/vat/2026-04-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q2}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{q2}/approve"), None).await;
    b.ok("POST", &format!("{q2}/mark-filed"), Some(json!({ "reference": "VG-Q2", "filed_at": "2026-07-20" }))).await;
    let (status, err) = b.call("POST", &off, Some(w.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_unpaid")), "{err}");
    let acc = b.ok("GET", &format!("/api/companies/{a}/tax-account"), None).await;
    let owed = acc["obligations"][0]["outstanding"].clone();
    assert_eq!(owed, "50.00", "the member's 50 of VAT is in the representative's return: {acc}");
    let pay = json!({ "entry": "payment", "kind": "vat", "amount": owed, "on_date": "2026-07-25", "period_start": "2026-04-01" });
    let account = format!("/api/companies/{a}/tax-account");
    b.ok("POST", &format!("{account}/entries"), Some(pay)).await;
    // Paid too much later on: the return was settled in July all the same, when the member asks about October.
    let more = json!({ "entry": "payment", "kind": "vat", "amount": "10", "on_date": "2026-10-20", "period_start": "2026-04-01" });
    let paid = b.ok("POST", &format!("{account}/entries"), Some(more)).await;
    let mut part = w.clone();
    part["amount"] = json!("525");
    let written = b.ok("POST", &off, Some(part)).await;
    assert_eq!(written["totals"]["due"], "525.00", "{written}");
    // The account as an older version left it, sealed by the representative's next write, a bank fee: marked with it.
    for e in paid["entries"].as_array().unwrap() {
        sqlx::query(
            "UPDATE tax_account_entries SET data = NULL, amount = $2::numeric, settled_on = NULL, credit_until = NULL, \
             settled_changes = NULL WHERE id = $1::uuid",
        )
        .bind(e["id"].as_str().unwrap())
        .bind(e["amount"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    }
    let bank = format!("/api/companies/{a}/bank");
    let main = json!({ "name": "Main", "iban": "AE070331234567890123456" });
    let main = b.ok("POST", &format!("{bank}/accounts"), Some(main)).await["id"].as_str().unwrap().to_string();
    let statement = json!({ "content": "Date,Description,Amount\n2026-08-03,FEE,-25.00\n" });
    b.ok("POST", &format!("{bank}/accounts/{main}/import"), Some(statement)).await;
    let fee = b.ok("GET", &format!("{bank}/transactions?account_id={main}"), None).await["items"][0]["id"].clone();
    let fee = format!("{bank}/transactions/{}/categorise", fee.as_str().unwrap());
    b.ok("POST", &fee, Some(json!({ "account": "7100" }))).await;
    let marks: (i64, Option<Vec<time::Date>>) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE data IS NULL), max(settled_changes) FROM tax_account_entries WHERE company_id = $1::uuid",
    )
    .bind(&a)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(marks, (0, Some(vec![time::macros::date!(2026 - 07 - 25)])));
    assert_eq!(b.ok("GET", &account, None).await["available"]["vat"], "10.00");
    let written = b.ok("POST", &off, Some(w)).await;
    assert_eq!(
        (written["payment_status"].as_str(), written["totals"]["due"].as_str()),
        (Some("written_off"), Some("0.00"))
    );
    // The member files no return of its own for its days in the group.
    let o = b.ok("GET", &format!("/api/companies/{c}/filings"), None).await;
    let own: Vec<&str> = o["vat"].as_array().unwrap().iter().filter_map(|p| p["period_start"].as_str()).collect();
    assert!(own.iter().all(|p| *p < "2026-04-01"), "{own:?}");
}

/// Registers `a` (representative) and `c` as a VAT group from `joined`; returns the group's path.
async fn vat_group(b: &mut Browser, a: &str, c: &str, joined: &str) -> String {
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let group = format!("/api/groups/{}", g["id"].as_str().unwrap());
    let registration = json!({"trn":"100444444400003","representative":a,"members":[
        {"company":a,"joined":joined},{"company":c,"joined":joined}]});
    b.ok("PUT", &format!("{group}/vat-group"), Some(registration)).await;
    group
}

fn vat_box(f: &Value, id: &str) -> (String, String) {
    let row = f["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == id).unwrap().clone();
    (row["amount"].as_str().unwrap().into(), row["vat"].as_str().unwrap_or_default().into())
}

#[tokio::test]
async fn reissuing_a_sale_to_a_buyer_who_joined_later_keeps_its_vat() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_, mut b, [a, c, d], group) = vat_group_of_two("vg-copy").await;
    b.ok("PUT", &group, Some(json!({"name":"Trading","companies":[a,c,d]}))).await;
    let members = registration(
        &a,
        &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", None, false), (&d, "2026-07-01", None, false)],
    );
    b.ok("PUT", &format!("{group}/vat-group"), Some(members)).await;
    let north = customer(&mut b, &a, "Falcon North LLC", "100777888900003").await;
    let path = format!("/api/companies/{a}/invoices");
    for renamed in [false, true] {
        let sale = sell(&mut b, &a, &north, "2026-06-28", &[("S", "10000")]).await;
        if renamed {
            // Its card names the group since it joined.
            let card = format!("/api/companies/{a}/customers/{north}");
            let mut data = b.ok("GET", &card, None).await;
            data["trn"] = json!("100444444400003");
            b.ok("PUT", &card, Some(data)).await;
        }
        let pair = b.ok("POST", &format!("{path}/{sale}/reissue"), Some(json!({}))).await;
        let draft = pair["draft"]["id"].as_str().unwrap();
        let copy = b.ok("POST", &format!("{path}/{draft}/issue"), None).await;
        assert_eq!(copy["supply_dropped"], "2026-06-28");
        for doc in [&pair["credit_note"], &copy] {
            assert_eq!(doc["lines"][0]["tax_category"], "S");
            assert_eq!(doc["totals"]["tax_total_aed"], "500.00");
        }
        let day = copy["issue_date"].as_str().unwrap();
        let report = b.ok("GET", &format!("/api/companies/{a}/reports/vat?from={day}&to={day}"), None).await;
        assert_eq!(report["boxes"]["box1_standard"]["vat"], "0.00");
    }
}

/// North buys from Trading with VAT in June: a job of 100,000 with 10% retention left off the bill, and an advance of
/// 4,000. It joins the VAT group on 1 July: the retention is released, and the advance deducted, out of scope of VAT, up
/// to what is left of each.
#[tokio::test]
async fn retention_and_advances_from_before_the_buyer_joined_are_used_in_the_group() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_, mut b, [a, c, d], group) = vat_group_of_two("vg-held").await;
    b.ok("PUT", &group, Some(json!({"name":"Trading","companies":[a,c,d]}))).await;
    let members = registration(
        &a,
        &[(&a, "2026-04-01", None, false), (&c, "2026-04-01", None, false), (&d, "2026-07-01", None, false)],
    );
    b.ok("PUT", &format!("{group}/vat-group"), Some(members)).await;
    let north = customer(&mut b, &a, "Falcon North LLC", "100777888900003").await;
    let path = format!("/api/companies/{a}/invoices");
    let draft = async |b: &mut Browser, date: &str, lines: Value, more: Value| {
        let mut body = json!({"kind":"invoice","customer_id":north,"issue_date":date,"currency":"AED","payment_means":"30",
            "transaction_flags":"00000000","lines":lines});
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let made = b.ok("POST", &path, Some(body)).await;
        format!("{path}/{}", made["id"].as_str().unwrap())
    };
    let work = |price: &str| json!({"description":"Fit-out","item_type":"S","quantity":"1","unit_code":"C62","unit_price":price,"tax_category":"S"});
    let june = "2026-06-10";
    let job =
        draft(&mut b, june, json!([work("100000")]), json!({"retention":{"percent":"10","vat":"on_release"}})).await;
    let issued = b.ok("POST", &format!("{job}/issue"), None).await;
    assert_eq!(issued["totals"]["tax_total_aed"], "4500.00");
    let advance = draft(&mut b, june, json!([work("4000")]), json!({"deposit":true})).await;
    let issued = b.ok("POST", &format!("{advance}/issue"), None).await;
    assert_eq!(issued["totals"]["tax_total_aed"], "200.00");

    let made = b.ok("POST", &format!("{job}/retention/release"), Some(json!({"amount":"10000"}))).await;
    let release = format!("{path}/{}", made["invoice_id"].as_str().unwrap());
    let issued = b.ok("POST", &format!("{release}/issue"), None).await;
    assert_eq!(
        (&issued["lines"][0]["tax_category"], &issued["totals"]["tax_total_aed"]),
        (&json!("O"), &json!("0.00"))
    );

    let id = advance.rsplit('/').next().unwrap();
    let less = |amount: &str| {
        json!({"description":"Less advance","item_type":"S","quantity":"-1","unit_code":"C62","unit_price":amount,
               "tax_category":"S","deposit_id":id})
    };
    let over = draft(&mut b, "2026-07-10", json!([work("50000"), less("4000.01")]), json!({})).await;
    let (status, err) = b.call("POST", &format!("{over}/issue"), None).await;
    assert_eq!(
        (status, &err["fields"]["lines.1.unit_price"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("out_of_range"))
    );
    b.ok("DELETE", &over, None).await;
    let bill = draft(&mut b, "2026-07-10", json!([work("50000"), less("4000")]), json!({})).await;
    let issued = b.ok("POST", &format!("{bill}/issue"), None).await;
    let totals = &issued["totals"];
    assert_eq!((&totals["due"], &totals["tax_total_aed"]), (&json!("46000.00"), &json!("0.00")), "{totals}");
    let day = fiscenvo::invoices::today();
    let trial = b.ok("GET", &format!("/api/companies/{a}/ledger/reports/trial-balance?as_of={day}"), None).await;
    for code in ["1105", "2400"] {
        let row = trial["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
        assert!(row.is_none_or(|r| r["debit"] == r["credit"]), "nothing stays held or prepaid: {row:?}");
    }
    // The advance is used up: neither another bill takes it nor a credit note gives it back.
    let more = draft(&mut b, "2026-07-11", json!([work("50000"), less("1")]), json!({})).await;
    let back = b.ok("POST", &format!("{advance}/credit-note"), None).await;
    let back = format!("{path}/{}", back["id"].as_str().unwrap());
    for (doc, line) in [(more, 1), (back, 0)] {
        let (status, err) = b.call("POST", &format!("{doc}/issue"), None).await;
        let field = err["fields"][format!("lines.{line}.unit_price")].clone();
        assert_eq!((status, field), (StatusCode::UNPROCESSABLE_ENTITY, json!("out_of_range")), "{err}");
    }
}

#[tokio::test]
async fn a_late_sale_follows_membership_on_delivery_and_stays_with_its_filer() {
    if std::env::var("DATABASE_URL_TEST").is_err() {
        return;
    }
    let (_, mut b, [a, c, d], group) = vat_group_of_two("vg-late").await;
    b.ok("PUT", &group, Some(json!({"name":"Trading","companies":[a,c,d]}))).await;
    let members = registration(
        &a,
        &[
            (&a, "2026-04-01", None, false),
            (&c, "2026-04-01", Some("2026-06-30"), false),
            (&d, "2026-07-01", None, false),
        ],
    );
    b.ok("PUT", &format!("{group}/vat-group"), Some(members)).await;
    file_vat_return(&mut b, &a, "2026-04-01", "2026-07-20").await;
    file_vat_return(&mut b, &d, "2026-04-01", "2026-07-20").await;
    let late = async |b: &mut Browser, seller: &str, buyer: &str| {
        let path = format!("/api/companies/{seller}/invoices");
        let body = json!({"kind":"invoice","customer_id":buyer,"issue_date":"2026-07-21","supply_date":"2026-06-28",
            "currency":"AED","payment_means":"30","transaction_flags":"00000000",
            "lines":[{"description":"Work","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"10000","tax_category":"S"}]});
        let draft = b.ok("POST", &path, Some(body)).await;
        format!("{path}/{}", draft["id"].as_str().unwrap())
    };
    // North joins on 1 July. Trading's June sale to North belongs to the group and bears VAT.
    let north = customer(&mut b, &a, "Falcon North LLC", "100777888900003").await;
    let path = late(&mut b, &a, &north).await;
    b.ok("POST", &format!("{path}/late-supply"), None).await;
    let sale = b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(sale["lines"][0]["tax_category"], "S");
    let q3 = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&q3, "1b").1, "500.00");

    // North's own June return and East's last group return each need a disclosure.
    for seller in [&d, &c] {
        let trading = customer(&mut b, seller, "Falcon Trading LLC", "100123456700003").await;
        let path = late(&mut b, seller, &trading).await;
        for action in ["issue", "late-supply"] {
            let (status, err) = b.call("POST", &format!("{path}/{action}"), None).await;
            assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("other_filer")), "{err}");
            let message = err["message"].as_str().unwrap();
            assert!(message.contains("voluntary disclosure") && !message.contains("/late-supply"), "{message}");
        }
    }
}

#[tokio::test]
async fn vat_summary_excludes_sales_inside_effective_membership() {
    let Some((mut b, _)) = owner("vg-summary").await else { return };
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let base = format!("/api/companies/{a}");
    let buyer = customer(&mut b, &a, "Falcon East LLC", "100765432100003").await;
    let id = sell(&mut b, &a, &buyer, "2026-04-10", &[("S", "1000")]).await;
    let invoice = b.ok("GET", &format!("{base}/invoices/{id}"), None).await;
    assert_eq!(invoice["totals"]["tax_total_aed"], "50.00");
    vat_group(&mut b, &a, &c, "2026-04-01").await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let report = b.ok("GET", &format!("{base}/reports/vat?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(vat_box(&q2, "8").1, "0.00");
    assert_eq!(report["boxes"]["box1_standard"], json!({"taxable":"0.00","vat":"0.00"}));
    assert_eq!(report["internal_vat"], json!([invoice["number"]]));
}

/// Supplies between members are disregarded from the day they join (Decree-Law Art. 14(4)), by the date of supply: one
/// made before stays taxable on both sides whatever day its invoice is received or its note issued.
#[tokio::test]
async fn supplies_made_before_joining_stay_taxable_on_both_sides() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgj-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let inside = customer(&mut b, &a, "Falcon East LLC", "100765432100003").await;
    // Sold on 10 March, before the registration is recorded.
    let early = sell(&mut b, &a, &inside, "2026-03-10", &[("S", "1000")]).await;
    vat_group(&mut b, &a, &c, "2026-04-01").await;
    // Supplied on 28 March, invoiced on 5 April with the registration recorded: taxable, in March's return.
    let late = json!({ "kind": "invoice", "customer_id": inside, "issue_date": "2026-04-05", "supply_date": "2026-03-28",
        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Supply", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let late =
        b.ok("POST", &format!("/api/companies/{a}/invoices"), Some(late)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("/api/companies/{a}/invoices/{late}/issue"), None).await;
    let issued = b.ok("GET", &format!("/api/companies/{a}/invoices/{late}"), None).await;
    assert_eq!(
        (issued["intra_group"].as_bool(), issued["totals"]["tax_total_aed"].as_str()),
        (None, Some("50.00")),
        "{issued}"
    );
    // Both credited in full in the group: each note lowers the group's output tax.
    for (invoice, date) in [(&early, "2026-04-15"), (&late, "2026-04-20")] {
        let cn = b.ok("POST", &format!("/api/companies/{a}/invoices/{invoice}/credit-note"), None).await;
        let mut input = cn.clone();
        input["issue_date"] = json!(date);
        input["credit_note"]["reason_code"] = json!("DL8.61.1.D");
        let path = format!("/api/companies/{a}/invoices/{}", cn["id"].as_str().unwrap());
        b.ok("PUT", &path, Some(input)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    }
    // The member's side: the March invoice received on 2 April is recovered; the supplier's note of 15 April, charging
    // VAT, is for a supply made before and lowers it. A bill of a supply made in the group charging VAT is refused.
    let bill = |date: &str, credit: bool| {
        json!({ "date": date, "supplier_name": "Falcon Trading LLC", "supplier_country": "AE", "supplier_trn": "100123456700003",
            "document_number": format!("FT-{date}"), "description": "Supply", "category": "office", "currency": "AED",
            "net_amount": "1000", "vat_amount": "50", "treatment": "standard", "recoverable_percent": "100", "credit_note": credit,
            "original_document": credit.then_some("INV-00001") })
    };
    let mut received = bill("2026-03-28", false);
    received["received_on"] = json!("2026-04-02");
    let expenses = format!("/api/companies/{c}/expenses");
    let got = b.ok("POST", &expenses, Some(received)).await;
    assert!(got.get("intra_group").is_none(), "{got}");
    b.ok("POST", &expenses, Some(bill("2026-04-15", true))).await;
    // Multi-line supplier credit note charging VAT (pre-group supply) is also accepted and kept.
    let multi_cn = json!({ "date": "2026-04-20", "supplier_name": "Falcon Trading LLC", "supplier_country": "AE",
        "supplier_trn": "100123456700003", "document_number": "FT-MULTI", "description": "Credit", "category": "office",
        "currency": "AED", "credit_note": true, "original_document": "INV-00002",
        "lines": [{ "description": "Supply", "category": "office", "net_amount": "200", "vat_amount": "10",
            "treatment": "standard", "recoverable_percent": "100" }] });
    let got_multi = b.ok("POST", &expenses, Some(multi_cn)).await;
    assert!(got_multi.get("intra_group").is_none(), "{got_multi}");
    let (status, err) = b.call("POST", &expenses, Some(bill("2026-04-10", false))).await;
    assert_eq!((status, err["fields"]["treatment"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_scope")));
    let q2 = b.ok("GET", &format!("/api/companies/{a}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&q2, "8").1, "-100.00", "two credit notes: {}", q2["vat"]);
    assert_eq!(vat_box(&q2, "9").1, "-10.00", "50 recovered, 50 + 10 given back: {}", q2["vat"]);
    assert_eq!(q2["vat"]["payable"], "-90.00");
    // Supplied on 30 March, invoiced on 6 April (a received e-invoice's date of supply): taxable, also when edited
    // without it (it stays).
    let mut supplied = bill("2026-04-06", false);
    supplied["supply_date"] = json!("2026-03-30");
    let got = b.ok("POST", &expenses, Some(supplied)).await;
    assert!(got.get("intra_group").is_none(), "{got}");
    let mut edited = bill("2026-04-06", false);
    edited["description"] = json!("Supply of March");
    b.ok("PUT", &format!("{expenses}/{}", got["id"].as_str().unwrap()), Some(edited)).await;
}

/// FTA Decision 13/2026: a member's purchase deferred in the group's filed return until its supplier is verified is
/// released by the group's next return, as the representative's filed return records it (B177).
#[tokio::test]
async fn a_member_purchase_deferred_by_the_group_is_released_by_the_group() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgd-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    // Only the representative enables defer_unverified_vat: its policy and filed returns govern the whole group.
    let defer = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(defer)).await;
    vat_group(&mut b, &a, &c, "2026-10-01").await;
    let other = format!("/api/companies/{c}");
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let echo = b
        .ok(
            "POST",
            &format!("{other}/suppliers"),
            Some(json!({ "name": "Echo Trading", "trn": "100000000005003", "address": dubai })),
        )
        .await;
    // Bought in the quarter before today's (from the group's start), verified today: the next return releases it.
    let quarter = |d: time::Date| {
        let month = time::Month::try_from((u8::from(d.month()) - 1) / 3 * 3 + 1).unwrap();
        time::Date::from_calendar_date(d.year(), month, 1).unwrap()
    };
    let joined = time::Date::from_calendar_date(2026, time::Month::October, 1).unwrap();
    let period = quarter(quarter(fiscenvo::filings::today()).previous_day().unwrap()).max(joined);
    let next = quarter(period + time::Duration::days(100));
    let purchase = json!({ "date": period.replace_day(5).unwrap().to_string(), "supplier_name": "Echo Trading", "supplier_trn": "100000000005003", "description": "Goods",
        "category": "cost_of_sales", "currency": "AED", "net_amount": "12000", "vat_amount": "600", "treatment": "standard",
        "document_number": "E-1" });
    let bought = b.ok("POST", &format!("{other}/expenses"), Some(purchase)).await["id"].as_str().unwrap().to_string();
    let adjustment = |f: &Value| {
        let row = f["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        row["adjustment"].as_str().unwrap().to_string()
    };
    let q4 = format!("/api/companies/{a}/filings/vat/{period}");
    assert_eq!(adjustment(&b.ok("GET", &q4, None).await), "-600.00", "the member's unverified input tax waits");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q4}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{q4}/approve"), None).await;
    b.ok("POST", &format!("{q4}/mark-filed"), Some(json!({ "reference": "VAT-G", "filed_at": next.to_string() })))
        .await;
    // Verified after the group filed: the group's next return takes it back, once.
    let check = json!({ "performed_on": fiscenvo::filings::today().to_string(), "person": "legal", "incorporation": true,
                        "identity_document": true, "premises": "visit", "premises_fit": true });
    b.ok("POST", &format!("{other}/suppliers/{}/checks", echo["id"].as_str().unwrap()), Some(check)).await;
    let supply = json!({ "commercial_reason": "Our regular wholesaler", "market_price": true, "licensed_activity": true, "goods_origin": true });
    b.ok("PUT", &format!("{other}/expenses/{bought}/verification"), Some(supply)).await;
    let q1 = b.ok("GET", &format!("/api/companies/{a}/filings/vat/{next}"), None).await;
    assert_eq!(
        (adjustment(&q1).as_str(), q1["released_input_tax"].as_str()),
        ("600.00", Some("600.00")),
        "{}",
        q1["vat"]
    );
    // The member's own books follow the group's filed return without the representative's key: the 600 stays in 1310
    // to the period's end, released with the next.
    let suspended = async |b: &mut Browser, as_of: time::Date| {
        let tb = b.ok("GET", &format!("{other}/ledger/reports/trial-balance?as_of={as_of}&basis=accrual"), None).await;
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "1310").cloned();
        let n = |v: &Value| v.as_str().unwrap_or("0").parse::<rust_decimal::Decimal>().unwrap();
        row.map_or("0.00".to_string(), |r| format!("{:.2}", n(&r["debit"]) - n(&r["credit"])))
    };
    let end = next.previous_day().unwrap();
    assert_eq!(suspended(&mut b, end).await, "600.00");
    assert_eq!(suspended(&mut b, next + time::Duration::days(95)).await, "0.00");
    assert_eq!(q1["vat_accounts"]["ok"], true, "{}", q1["vat_accounts"]);
    assert_eq!(adjustment(&b.ok("GET", &q4, None).await), "-600.00", "the filed return stays as filed");
}

/// Filing a VAT group's return locks every member's company row with the representative's in id order, as a change to
/// the registration does (`vat_group::put`): the two never deadlock, whichever comes first.
#[tokio::test]
async fn filing_a_group_return_locks_its_members_in_one_order() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgl-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    // The member first: the lower id (UUID v7), which a registration change locks first.
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let (member, representative) = (uuid::Uuid::parse_str(&c).unwrap(), uuid::Uuid::parse_str(&a).unwrap());
    assert!(member < representative);
    vat_group(&mut b, &a, &c, "2026-04-01").await;
    let vat = format!("/api/companies/{a}/filings/vat/2026-04-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{vat}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{vat}/approve"), None).await;
    // A registration change holding the member's row, about to take the representative's.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT id FROM companies WHERE id = $1 FOR UPDATE").bind(member).execute(&mut *tx).await.unwrap();
    let mut filer = b.clone();
    let mark = format!("{vat}/mark-filed");
    let (filed, locked) = tokio::join!(
        filer.call("POST", &mark, Some(json!({ "reference": "VAT-G", "filed_at": "2026-07-15" }))),
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await; // the filing waits for a row by then
            let got = sqlx::query("SELECT id FROM companies WHERE id = $1 FOR UPDATE")
                .bind(representative)
                .execute(&mut *tx)
                .await;
            let ok = got.is_ok();
            if ok {
                tx.commit().await.unwrap();
            }
            got.map(|_| ()).map_err(|e| e.to_string())
        }
    );
    assert_eq!(locked, Ok(()), "no deadlock");
    assert_eq!(filed.0, StatusCode::OK, "{}", filed.1);
}

/// A VAT group's return holds every member's checks, and its files carry the group TRN and every member's suppliers: the
/// FTA Audit File's master files and the filled EmaraTax template. A member closing its books keeps its own audit
/// file: the group's is kept with the group's return.
#[tokio::test]
async fn the_group_return_and_its_files_carry_every_member() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgf-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let other = format!("/api/companies/{c}");
    // The member issues reverse-charge sales without their conditions when it must, warned (Decree-Law Art. 48(4)).
    let mut settings = b.ok("GET", &format!("{other}/tax-settings"), None).await;
    settings["rc_declarations"] = json!("warn");
    b.ok("PUT", &format!("{other}/tax-settings"), Some(settings)).await;
    vat_group(&mut b, &a, &c, "2026-04-01").await;
    let buyer = customer(&mut b, &c, "Gulf Metals LLC", "100888777600003").await;
    let item = b.ok("POST", &format!("{other}/items"), Some(json!({ "name": "Handset", "sku": "MEM-SKU-1", "item_type": "G", "unit_code": "C62", "unit_price": "10000", "tax_category": "AE" }))).await;
    let rc = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-05-05", "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "lines": [{ "item_id": item["id"], "description": "Phones", "item_type": "G", "hs_code": "851712", "quantity": "1",
        "unit_code": "C62", "unit_price": "10000", "tax_category": "AE", "rc_goods_type": "DL8.48.8.2", "gtin": "04012345123456" }] });
    let rc = b.ok("POST", &format!("{other}/invoices"), Some(rc)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{other}/invoices/{rc}/issue"), None).await;
    let sharjah = json!({ "street": "Industrial 2", "city": "Sharjah", "emirate": "SHJ", "country": "AE" });
    let gulf = b
        .ok(
            "POST",
            &format!("{other}/suppliers"),
            Some(json!({ "name": "Gulf Supplies LLC", "trn": "100999888700003", "address": sharjah })),
        )
        .await;
    let purchase = json!({ "date": "2026-05-02", "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100999888700003", "supplier_country": "AE",
        "description": "Purchase", "category": "office", "currency": "AED", "net_amount": "2000", "vat_amount": "100",
        "treatment": "standard", "recoverable_percent": "100", "document_number": "GS-1" });
    b.ok("POST", &format!("{other}/expenses"), Some(purchase)).await;

    let base = format!("/api/companies/{a}");
    let q2 = format!("{base}/filings/vat/2026-04-01");
    let f = b.ok("GET", &q2, None).await;
    let unmet =
        f["checks"].as_array().unwrap().iter().find(|x| x["code"] == "domestic_reverse_charge_conditions").cloned();
    assert_eq!(unmet.map(|x| x["refs"].clone()), Some(json!([rc])), "{}", f["checks"]);
    let master = b.ok("GET", &format!("{base}/faf/master-files?from=2026-04-01&to=2026-06-30"), None).await;
    assert!(master["name"].as_str().unwrap().starts_with("100444444400003_FAF_master_"), "{}", master["name"]);
    let content = master["content"].as_str().unwrap();
    assert!(content.lines().nth(1).unwrap().contains(",100444444400003,"), "the company table: {content}");
    let supplier = gulf["id"].as_str().unwrap();
    assert!(
        content.lines().any(|l| l.starts_with(supplier) && l.contains(",SHJ,")),
        "the member's supplier: {content}"
    );
    assert!(content.lines().any(|l| l.contains(",MEM-SKU-1,")), "the member's product: {content}");
    assert_eq!(master["summary"]["file"]["ok"], true, "{}", master["summary"]);

    for item in f["checklist"].as_array().unwrap() {
        b.ok("POST", &format!("{q2}/confirm"), Some(json!({"item":item["item"],"confirmed":true,"note":"Reviewed"})))
            .await;
    }
    b.ok("POST", &format!("{q2}/approve"), None).await;
    let template = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        include_bytes!("fixtures/emaratax/vat201-template.xlsx"),
    );
    let file = json!({ "file": format!("data:application/octet-stream;base64,{template}") });
    assert_eq!(b.call("POST", &format!("{q2}/emaratax-template"), Some(file)).await.0, StatusCode::OK);
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    let names: Vec<String> = archive["periods"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap_or_default().to_string()))
        .collect();
    assert!(names.contains(&"VAT201-100444444400003-2026-04-01-2026-06-30.xlsx".to_string()), "{names:?}");

    // The member closes its books to June: its own audit file, seal and audit trail are archived.
    let closed = b
        .ok(
            "POST",
            &format!("{other}/close/2026-06-30/close"),
            Some(json!({ "reason": "The group's return is the representative's" })),
        )
        .await;
    assert_eq!(closed["closed"], true, "{closed}");
    let archive = b.ok("GET", &format!("{other}/filings/archive"), None).await;
    let books = archive["periods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"].as_str().unwrap().starts_with("Books closed"))
        .unwrap()
        .clone();
    let files: Vec<&str> = books["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert!(files.iter().any(|n| n.starts_with("100765432100003_FAF_") && n.ends_with(".csv")), "{files:?}");
    assert!(
        files.iter().any(|n| n.ends_with(".csv.seal")) && files.iter().any(|n| n.starts_with("audit-trail-")),
        "{files:?}"
    );
}

fn journal(date: &str, debit: &str, credit: &str, amount: &str) -> Value {
    json!({ "date": date, "memo": "Entry", "lines": [{ "account": debit, "debit": amount }, { "account": credit, "credit": amount }] })
}

/// A browser of a new owner on the test database, with the database.
async fn owner(prefix: &str) -> Option<(Browser, sqlx::PgPool)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("{prefix}-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    Some((b, db))
}

/// A voluntary disclosure of a filed group return (Tax Procedures Law Art. 10) works the group's losses and each
/// member's pre-grouping losses out again (CT Law Art. 37, 42(3); MD 301/2024 Art. 7): 2025 filed on 1,200,000 (the
/// Subsidiary's 200,000 using 200,000 of its 500,000 pre-grouping losses), corrected by +400,000 for the Parent and
/// -150,000 for the Subsidiary (1,450,000), is taxed on 1,400,000 (92,250, 36,000 more), the Subsidiary using 50,000;
/// 2026 then starts from the 450,000 it has left, not 300,000. A member's own disclosure from before it joined is
/// reported against what is declared for it.
#[tokio::test]
async fn a_group_return_is_corrected_by_a_voluntary_disclosure() {
    let Some((mut ceo, _)) = owner("ctg-vd").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    // The Subsidiary's own 2024 return, filed with a loss of 500,000, later corrected to 600,000.
    let s24 = format!("/api/companies/{s}/filings/ct/2024-01-01");
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-06-30", "6300", "1010", "500000")),
    )
    .await;
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{s24}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{s24}/approve"), None).await;
    ceo.ok("POST", &format!("{s24}/mark-filed"), Some(json!({ "reference": "CT-S-24", "filed_at": "2025-09-01" })))
        .await;
    for (date, debit, credit, amount, cid) in [
        ("2025-03-31", "1010", "4000", "1000000", &p),
        ("2025-03-31", "1010", "4000", "200000", &s),
        ("2026-03-31", "1010", "4000", "1000000", &s),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "500000" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let vd = format!("{report}/disclosures");
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(
        (r25["result"]["pre_grouping_used"].as_str(), r25["result"]["tax"].as_str()),
        (Some("200000.00"), Some("56250.00")),
        "{}",
        r25["result"]
    );
    assert_eq!(r25["pre_grouping_changed"], json!([]));
    let body = |rows: Value, on: &str| {
        json!({ "start": "2025-01-01", "rows": rows, "reason": "Sales booked to the wrong member",
                                               "aware_on": "2026-11-20", "submitted_on": on, "reference": format!("VD-G-{on}") })
    };
    let rows =
        json!([{ "company": p, "amount": "400000" }, { "company": s, "amount": "-150000", "note": "Duplicate sale" }]);
    // Only a return marked filed is disclosed.
    let (status, err) = ceo.call("POST", &format!("{vd}?preview=true"), Some(body(rows.clone(), "2026-12-01"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_filed")), "{err}");
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let other = json!([{ "company": uuid::Uuid::now_v7(), "amount": "1" }]);
    let (status, err) = ceo.call("POST", &format!("{vd}?preview=true"), Some(body(other, "2026-12-01"))).await;
    assert_eq!((status, err["fields"]["rows.0.company"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let mut unaware = body(rows.clone(), "2026-12-01");
    unaware["aware_on"] = json!("2026-11-31");
    for (path, bad, field) in [
        (format!("{vd}?preview=true"), unaware, "aware_on"),
        (format!("{vd}?preview=true"), body(json!([]), "2026-12-01"), "rows"),
        (vd.clone(), body(rows.clone(), "2026-12-32"), "submitted_on"),
    ] {
        let (status, err) = ceo.call("POST", &path, Some(bad)).await;
        let code = if field == "rows" { "required" } else { "invalid_date" };
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    }

    let seen = ceo.ok("POST", &format!("{vd}?preview=true"), Some(body(rows.clone(), "2026-12-01"))).await;
    let figures = |f: &Value| {
        [
            "/income_before_losses",
            "/ct_result/pre_grouping_used",
            "/losses/carried_forward",
            "/taxable_income",
            "/tax_due",
        ]
        .map(|p| f.pointer(p).and_then(Value::as_str).unwrap_or("-").to_string())
    };
    assert_eq!(figures(&seen["before"]), ["1200000.00", "200000.00", "0.00", "1000000.00", "56250.00"]);
    assert_eq!(
        figures(&seen["after"]),
        ["1450000.00", "50000.00", "0.00", "1400000.00", "92250.00"],
        "{}",
        seen["after"]
    );
    // Due 30 September 2026, disclosed 1 December: three months or part at 1%.
    assert_eq!(
        (seen["difference"].as_str(), seen["route"].as_str(), seen["penalty"]["amount"].as_str()),
        (Some("36000.00"), Some("required"), Some("1080.00"))
    );
    assert_eq!(seen["lines"][1]["pre_grouping_used"], "50000.00");
    // The preview dates the penalty on the submission day entered: 20 November is two months or part.
    let earlier = ceo.ok("POST", &format!("{vd}?preview=true"), Some(body(rows.clone(), "2026-11-20"))).await;
    assert_eq!(
        (
            earlier["submitted_on"].as_str(),
            earlier["penalty"]["months"].as_u64(),
            earlier["penalty"]["amount"].as_str()
        ),
        (Some("2026-11-20"), Some(2), Some("720.00")),
        "{earlier}"
    );
    // A day no submission may have (before the error was found) is left out, not refused: today's penalty is shown.
    let early = ceo.ok("POST", &format!("{vd}?preview=true"), Some(body(rows.clone(), "2026-11-19"))).await;
    assert_eq!(early["submitted_on"], Value::Null);
    // A preview records nothing; the submission needs its reference.
    let y2026 = format!("{report}?start=2026-01-01");
    assert_eq!(ceo.ok("GET", &y2026, None).await["result"]["pre_grouping_used"], "300000.00");
    let mut missing = body(rows.clone(), "2026-12-01");
    missing["reference"] = json!(" ");
    let (status, err) = ceo.call("POST", &vd, Some(missing)).await;
    assert_eq!((status, err["fields"]["reference"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let recorded = ceo.ok("POST", &vd, Some(body(rows, "2026-12-01"))).await;
    assert_eq!(
        (recorded["submitted_on"].as_str(), recorded["difference"].as_str()),
        (Some("2026-12-01"), Some("36000.00"))
    );

    // 2026 starts from the Subsidiary's 450,000 left: 75% of its 1,000,000 has room for all of it.
    let r26 = ceo.ok("GET", &y2026, None).await;
    assert_eq!(
        (r26["result"]["pre_grouping_used"].as_str(), r26["result"]["taxable_income"].as_str()),
        (Some("450000.00"), Some("550000.00")),
        "{}",
        r26["result"]
    );
    assert_eq!(r26["losses_changed"], json!([]));
    // The filed return shows its disclosure; it stays filed; the next disclosure starts from this one, in order.
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["disclosures"][0]["reference"], "VD-G-2026-12-01", "{}", r25["disclosures"]);
    assert_eq!(r25["result"]["tax"], "56250.00", "the return as filed");
    let (status, err) = ceo.call("DELETE", &format!("{report}/filed?start=2025-01-01"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("disclosed")));
    let back = json!([{ "company": p, "amount": "-400000" }]);
    let (status, err) = ceo.call("POST", &vd, Some(body(back.clone(), "2026-11-30"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("disclosure_order")));
    let seen = ceo.ok("POST", &format!("{vd}?preview=true"), Some(body(back, "2026-12-02"))).await;
    assert_eq!(figures(&seen["before"])[4], "92250.00");
    assert_eq!(figures(&seen["after"])[..2], ["1050000.00", "50000.00"]);

    // The Subsidiary's own 2024 return, disclosed: it brings 600,000 into the group, 500,000 is declared.
    let d = ceo
        .ok(
            "POST",
            &format!("{s24}/disclosures"),
            Some(json!({ "rows": [{ "box": "taxable_income", "amount": "-100000" }], "reason": "Costs left out",
                         "aware_on": "2026-12-01" })),
        )
        .await;
    let did = d["id"].as_str().unwrap();
    ceo.ok("POST", &format!("/api/companies/{s}/disclosures/{did}/approve"), None).await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/disclosures/{did}/submit"),
        Some(json!({ "reference": "VD-S-24", "submitted_on": "2026-12-01", "tax_assessment":{"issued":false} })),
    )
    .await;
    let r26 = ceo.ok("GET", &report, None).await;
    assert_eq!(
        r26["pre_grouping_changed"],
        json!([{ "company": s, "declared": "500000.00", "corrected": "600000.00" }])
    );
}

/// An R&D Tax Credit claimed in a group return filed after its due date is not considered unless the FTA accepted the
/// late claim (Cabinet Decision 215/2025 Art. 9(3)). The Parent's short first Tax Period (January 2026, due 2 November
/// 2026) is set in the database: the API keeps a first period to 6-18 months.
#[tokio::test]
async fn a_late_rd_claim_in_a_group_return_needs_the_ftas_acceptance() {
    let Some((mut ceo, db)) = owner("ctg-rd").await else { return };
    let p = company(&mut ceo, "Falcon Labs LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    sqlx::query(
        "UPDATE companies SET ct_first_period_start = '2026-01-01', ct_first_period_end = '2026-01-31' WHERE id = $1::uuid",
    )
    .bind(&p)
    .execute(&db)
    .await
    .unwrap();
    let base = format!("/api/companies/{p}");
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-01-01" } });
    let pid = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    let ct = format!("{base}/filings/ct/2026-01-01");
    let claim = |late: bool| {
        json!({ "adjustments": {}, "ct": { "audited": true, "rd": { "staff": "2", "accepted_late": late,
        "projects": [{ "project_id": pid, "consumables": "600000" }] } } })
    };
    ceo.ok("PUT", &ct, Some(claim(false))).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Labs", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2026-01-01", "ownership": { s.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let r = ceo.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(
        (r["period"]["end"].as_str(), r["period"]["due"].as_str(), r["result"]["rd"]["credit"].as_str()),
        (Some("2026-01-31"), Some("2026-11-02"), Some("90000.00")),
        "{}",
        r["result"]
    );
    let filed = json!({ "start": "2026-01-01", "filed_on": "2026-12-01", "reference": "CT-G-26" });
    let mut unaudited = claim(false);
    unaudited["ct"]["audited"] = json!(false);
    ceo.ok("PUT", &ct, Some(unaudited)).await;
    let (status, err) = ceo.call("POST", &format!("{report}/filed"), Some(filed.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("ct_rd_audit_required")), "{err}");
    ceo.ok("PUT", &ct, Some(claim(false))).await;
    let (status, err) = ceo.call("POST", &format!("{report}/filed"), Some(filed.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("rd_claim_late")), "{err}");
    // Not marked filed after its due date, the claim is late in the next period's figures too: none of it reaches them.
    let next = format!("{report}?start=2026-02-01");
    let brought = |r: &Value| r["result"]["rd"]["brought_forward"].as_str().map(String::from);
    assert_eq!(brought(&ceo.ok("GET", &next, None).await), None);
    // Filed by the due date, the claim stands as it is.
    let on_time = json!({ "start": "2026-01-01", "filed_on": "2026-11-02", "reference": "CT-G-26" });
    ceo.ok("POST", &format!("{report}/filed"), Some(on_time)).await;
    assert_eq!(brought(&ceo.ok("GET", &next, None).await).as_deref(), Some("90000.00"));
    ceo.ok("DELETE", &format!("{report}/filed?start=2026-01-01"), None).await;
    // The FTA accepted the late claim (confirmed in the member's return): the group return is marked filed with it.
    ceo.ok("PUT", &ct, Some(claim(true))).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(filed)).await;
    let r = ceo.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(
        (r["filed"]["reference"].as_str(), r["result"]["rd"]["credit"].as_str()),
        (Some("CT-G-26"), Some("90000.00"))
    );
}

/// Art. 36(6): Clause 1, which limits what is paid to a Connected Person to its Market Value, does not apply to a company
/// whose shares are listed on a Recognised Stock Exchange nor to one under the regulatory oversight of a competent
/// authority in the State: the 50,000 paid above Market Value is not added back, a manual add-back is dropped with a
/// warning, and the payments are still disclosed.
#[tokio::test]
async fn listed_or_regulated_companies_pay_connected_persons_without_the_market_value_limit() {
    let Some((mut ceo, _)) = owner("ctg-36").await else { return };
    let a = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let base = format!("/api/companies/{a}");
    spend(&mut ceo, &a, "2026-04-02", "600000", "Falasi Consulting LLC", Some("100888999000003")).await;
    let parties = json!({ "parties": [{ "name": "Falasi Consulting LLC", "trn": "100888999000003", "country": "AE",
                                         "connected_person": true, "basis": "related_to_owner_or_director" }] });
    let party = ceo.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await["related_parties"][0]
        ["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ct = format!("{base}/filings/ct/2026-01-01");
    let values = json!({ "tp_values": { format!("{party}:connected"): { "market_expenditure": "550000" } } });
    ceo.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
    let seen = |f: &Value| {
        let tp = &f["ct"]["transfer_pricing"];
        (
            tp["upward"].as_str().unwrap_or("0").to_string(),
            tp["connected_required"].as_bool(),
            f["ct"]["add_backs"]["transfer_pricing"].clone(),
        )
    };
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!(seen(&f), ("50000.00".into(), Some(true), json!("50000.00")), "{}", f["ct"]["transfer_pricing"]);
    for flag in ["listed", "regulated"] {
        let mut profile = ceo.ok("GET", &format!("{base}/ct-profile"), None).await;
        profile[flag] = json!(true);
        ceo.ok("PUT", &format!("{base}/ct-profile"), Some(profile.clone())).await;
        let f = ceo.ok("PUT", &ct, Some(json!({ "adjustments": { "connected_excess": "10000" }, "ct": {} }))).await;
        assert_eq!(seen(&f), ("0".into(), Some(true), Value::Null), "{flag}: {}", f["ct"]["transfer_pricing"]);
        assert_eq!(f["ct"]["add_backs"]["connected_excess"], "0.00", "{flag}");
        assert!(has_check(&f, "ct_connected_excess_exempt") && !has_check(&f, "ct_connected_persons_review"), "{flag}");
        profile[flag] = json!(false);
        ceo.ok("PUT", &format!("{base}/ct-profile"), Some(profile)).await;
    }
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!(f["ct"]["add_backs"]["connected_excess"], "10000.00", "unlisted and unregulated: the add-back counts");
}

/// A Tax Group of Falcon Holding (Parent) and Falcon Services, from 2024, the Subsidiary with 300,000 of pre-grouping
/// losses: 2024 (100,000 and 200,000 of income) and 2025 (500,000 and 300,000) marked filed, the Subsidiary using
/// 200,000 and then its last 100,000; `others` are Subsidiaries without income. Returns the companies, the group and its
/// report's path.
async fn filed_group(ceo: &mut Browser, others: &[&str]) -> (String, String, String, String) {
    let p = company(ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(ceo, "Falcon Services LLC", "100345345300003").await;
    for (date, amount, cid) in [
        ("2024-03-31", "100000", &p),
        ("2024-03-31", "200000", &s),
        ("2025-03-31", "500000", &p),
        ("2025-03-31", "300000", &s),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let companies: Vec<&str> = [p.as_str(), s.as_str()].into_iter().chain(others.iter().copied()).collect();
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": companies }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let ownership: serde_json::Map<String, Value> =
        companies[1..].iter().map(|c| (c.to_string(), json!("100"))).collect();
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    for (start, filed_on, used) in
        [("2024-01-01", "2025-06-30", "200000.00"), ("2025-01-01", "2026-06-30", "100000.00")]
    {
        let r = ceo.ok("GET", &format!("{report}?start={start}"), None).await;
        assert_eq!(line(&r, &s, "pre_grouping_used").as_deref(), Some(used), "{start}: {}", r["members"]);
        ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": start, "filed_on": filed_on }))).await;
    }
    (p, s, gid, report)
}

/// Changes the consolidation group: a member of its Tax Group left out has its first day outside the day after its last
/// group return marked filed (its first day in the group without one), unless the body gives another.
async fn take_out(b: &mut Browser, gid: &str, mut body: Value) -> Value {
    let groups = b.ok("GET", "/api/groups", None).await;
    let g = groups.as_array().unwrap().iter().find(|g| g["id"] == gid).unwrap();
    let ids =
        |v: &Value| -> Vec<String> { v.as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect() };
    let (before, after, tg) = (ids(&g["companies"]), ids(&body["companies"]), &g["tax_group"]);
    for c in before.iter().filter(|c| tg.is_object() && !after.contains(c)) {
        let since = tg["joined_on"][c].as_str().or(tg["effective_from"].as_str()).unwrap();
        // Lines filed before they named their member are those of the companies at their place.
        let named = |i: usize, l: &Value| l["company"].as_str().or(before.get(i).map(String::as_str)) == Some(c);
        let with_it = |f: &&Value| f["lines"].as_array().unwrap().iter().enumerate().any(|(i, l)| named(i, l));
        let filed = tg["filed"].as_array().into_iter().flatten().filter(with_it);
        let last = filed.filter(|f| f["start"].as_str() >= Some(since)).filter_map(|f| f["end"].as_str()).max();
        let day = last.map(|d| fiscenvo::validate::parse_date(d).unwrap().next_day().unwrap().to_string());
        if body["left_on"][c].is_null() {
            body["left_on"][c] = json!(day.as_deref().unwrap_or(since));
        }
    }
    b.ok("PUT", &format!("/api/groups/{gid}"), Some(body)).await
}

/// A member's line of a group report.
fn line(r: &Value, company: &str, key: &str) -> Option<String> {
    let members = r["members"].as_array().unwrap();
    members.iter().find(|m| m["company"] == company).map(|m| m[key].as_str().unwrap_or("-").to_string())
}

/// A disclosure of 2024 giving the Subsidiary back the 200,000 of pre-grouping losses it used leaves it the 300,000 in
/// 2025, whose filed return used only 100,000 of them though the Subsidiary's 300,000 of income had room for all:
/// pre-grouping losses go first within the 75% and must be used (CT Law Art. 37(2), (4), 42(5); MD 301/2024 Art. 7), so
/// the report says 2025 needs its own disclosure, and 2026 starts from the 200,000 left as filed.
#[tokio::test]
async fn a_filed_group_return_must_use_pre_grouping_losses_restored_since() {
    let Some((mut ceo, _)) = owner("ctg-pre").await else { return };
    let (_, s, _, report) = filed_group(&mut ceo, &[]).await;
    assert_eq!(ceo.ok("GET", &report, None).await["losses_changed"], json!([]));
    let vd = json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-200000" }], "reason": "Duplicate sale", "tax_assessment":{"issued":false},
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-24" });
    ceo.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    let r26 = ceo.ok("GET", &report, None).await;
    assert_eq!(r26["losses_changed"], json!(["2025-01-01"]), "{}", r26["result"]);
    assert_eq!(line(&r26, &s, "pre_grouping_available").as_deref(), Some("200000.00"), "{}", r26["members"]);
}

/// The group's companies listed the other way round after its returns were filed: each filed line stays its member's
/// (the report, and what a disclosure of 2024 passes through 2025 to 2026).
#[tokio::test]
async fn filed_group_returns_keep_their_members_lines_in_another_order() {
    let Some((mut ceo, _)) = owner("ctg-order").await else { return };
    let (p, s, gid, report) = filed_group(&mut ceo, &[]).await;
    ceo.ok("PUT", &format!("/api/groups/{gid}"), Some(json!({ "name": "Falcon", "companies": [s, p] }))).await;
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(
        (line(&r25, &s, "pre_grouping_used"), line(&r25, &p, "pre_grouping_used")),
        (Some("100000.00".into()), Some("0.00".into())),
        "{}",
        r25["members"]
    );
    assert_eq!(line(&r25, &p, "name").as_deref(), Some("Falcon Holding LLC"));
    let vd = json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-200000" }], "reason": "Duplicate sale", "tax_assessment":{"issued":false},
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-24" });
    ceo.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    let r26 = ceo.ok("GET", &report, None).await;
    assert_eq!(line(&r26, &s, "pre_grouping_available").as_deref(), Some("200000.00"), "{}", r26["members"]);
}

/// The returns marked filed are kept: neither the Tax Group nor its consolidation group is removed with them; taken back,
/// the Tax Group goes.
#[tokio::test]
async fn a_tax_group_with_filed_returns_is_not_removed() {
    let Some((mut ceo, _)) = owner("ctg-keep").await else { return };
    let (_, _, gid, report) = filed_group(&mut ceo, &[]).await;
    for path in [format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}")] {
        let (status, err) = ceo.call("DELETE", &path, None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_filed")), "{path}");
    }
    let groups = ceo.ok("GET", "/api/groups", None).await;
    let kept = groups.as_array().unwrap().iter().find(|x| x["id"] == gid.as_str()).unwrap();
    assert_eq!(kept["tax_group"]["filed"].as_array().map(Vec::len), Some(2));
    for start in ["2024-01-01", "2025-01-01"] {
        ceo.ok("DELETE", &format!("{report}/filed?start={start}"), None).await;
    }
    let (status, _) = ceo.call("DELETE", &format!("/api/groups/{gid}/tax-group"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// A Tax Group return marked filed while its group is being removed keeps the group: the removal checks the filed
/// returns under the group's row lock, after the marking that took the lock first.
#[tokio::test]
async fn a_return_marked_filed_during_the_removal_keeps_the_group() {
    let Some((mut ceo, db)) = owner("ctg-race").await else { return };
    let (_, _, gid, report) = filed_group(&mut ceo, &[]).await;
    for start in ["2024-01-01", "2025-01-01"] {
        ceo.ok("DELETE", &format!("{report}/filed?start={start}"), None).await;
    }
    // The row held here: both requests wait for it, the marking first.
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    let id: uuid::Uuid = gid.parse().unwrap();
    // The group is kept by its companies (`tax_group_records`).
    sqlx::query("SELECT 1 FROM tax_group_records WHERE group_id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *hold)
        .await
        .unwrap();
    let mut marker = ceo.clone();
    let filed = format!("{report}/filed");
    let mark = tokio::spawn(async move {
        marker.call("POST", &filed, Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await
    });
    // Behind this row's holder only: another test's requests blocked on another group do not count.
    common::wait_behind(&db, holder, 1).await;
    let mut remover = ceo.clone();
    let path = format!("/api/groups/{gid}");
    let remove = tokio::spawn(async move { remover.call("DELETE", &path, None).await });
    common::wait_behind(&db, holder, 2).await;
    hold.commit().await.unwrap();
    assert_eq!(mark.await.unwrap().0, StatusCode::OK);
    let (status, err) = remove.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_filed")));
    let groups = ceo.ok("GET", "/api/groups", None).await;
    assert!(groups.as_array().unwrap().iter().any(|x| x["id"] == gid.as_str()), "{groups}");
}

// These late-claim tests simulate the clock passing a deadline by moving the
// period end in SQL. The saved return now has its own protected boundaries.
async fn shorten_approved_rd_period(db: &sqlx::PgPool, company: &str) {
    let count = sqlx::query(
        "UPDATE filings SET period_end='2026-01-31', due_date='2026-11-02'
         WHERE company_id=$1::uuid AND kind='ct' AND period_start='2026-01-01' AND status='approved'",
    )
    .bind(company)
    .execute(db)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(count, 1);
}

/// A Corporate Tax return approved with an R&D claim before its due date and sent to the integrator after it is refused
/// before the integrator has it, as marking it filed is (Cabinet Decision 215/2025 Art. 9(3)). The short first Tax
/// Period is set in the database (the API keeps a first period to 6-18 months): January to June 2026, due 31 March 2027,
/// when it is approved; January alone, due 2 November 2026, when it is sent.
#[tokio::test]
async fn an_integrator_is_not_sent_a_late_rd_claim() {
    let Some((mut ceo, db)) = owner("ctg-rd-send").await else { return };
    let p = company(&mut ceo, "Falcon Labs LLC", "100123456700003").await;
    let first = |end: &'static str| {
        sqlx::query(
            "UPDATE companies SET ct_first_period_start = '2026-01-01', ct_first_period_end = $2::date WHERE id = $1::uuid",
        )
        .bind(p.clone())
        .bind(end)
    };
    first("2026-06-30").execute(&db).await.unwrap();
    let base = format!("/api/companies/{p}");
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-01-01" } });
    let pid = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-03-31", "1010", "4000", "2000000"))).await;
    let ct = format!("{base}/filings/ct/2026-01-01");
    let claim = json!({ "adjustments": {}, "ct": { "audited": true, "rd": { "staff": "2", "projects": [{ "project_id": pid, "consumables": "600000" }] } } });
    let f = ceo.ok("PUT", &ct, Some(claim)).await;
    assert_eq!(
        (f["due_date"].as_str(), f["ct"]["rd"]["credit"].as_str()),
        (Some("2027-03-31"), Some("90000.00")),
        "{}",
        f["ct"]["rd"]
    );
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{ct}/approve"), None).await;
    ceo.ok(
        "PUT",
        &format!("{base}/filing-provider"),
        Some(json!({ "provider": "http", "endpoint_url": "https://bridge.example.com" })),
    )
    .await;
    first("2026-01-31").execute(&db).await.unwrap();
    shorten_approved_rd_period(&db, &p).await;
    let (status, err) = ceo.call("POST", &format!("{ct}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("rd_claim_late")), "{err}");
    assert_eq!(ceo.ok("GET", &ct, None).await["status"], "approved");
}

/// A claim approved before its return's due date but neither sent nor marked filed by then is late (Cabinet Decision
/// 215/2025 Art. 9(3)): the next return gets none of its credit unless the FTA accepted it. Sent to the integrator in time
/// (submitted), the claim stands: the return is not told it is blocked and the next one gets the credit. The short first
/// Tax Period is set in the database: January to June 2026, due 31 March 2027, when it is approved; January alone, due 2
/// November 2026, after.
#[tokio::test]
async fn an_approved_claim_not_submitted_by_its_due_date_carries_nothing() {
    let Some((mut ceo, db)) = owner("ctg-rd-approved").await else { return };
    let p = company(&mut ceo, "Falcon Labs LLC", "100123456700003").await;
    let first = |end: &'static str| {
        sqlx::query(
            "UPDATE companies SET ct_first_period_start = '2026-01-01', ct_first_period_end = $2::date WHERE id = $1::uuid",
        )
        .bind(p.clone())
        .bind(end)
    };
    first("2026-06-30").execute(&db).await.unwrap();
    let base = format!("/api/companies/{p}");
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-01-01" } });
    let pid = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    let ct = format!("{base}/filings/ct/2026-01-01");
    let claim = json!({ "adjustments": {}, "ct": { "audited": true, "rd": { "staff": "2", "projects": [{ "project_id": pid, "consumables": "600000" }] } } });
    assert_eq!(ceo.ok("PUT", &ct, Some(claim)).await["ct"]["rd"]["carried_forward"], "90000.00");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{ct}/approve"), None).await;
    first("2026-01-31").execute(&db).await.unwrap();
    let next = format!("{base}/filings/ct/2026-02-01");
    // A changed company setting alone never reopens days in an approved return.
    assert_eq!(ceo.ok("GET", &ct, None).await["period_end"], "2026-06-30");
    assert_eq!(ceo.call("GET", &next, None).await.0, StatusCode::NOT_FOUND);
    shorten_approved_rd_period(&db, &p).await;
    let brought = |f: &Value| f["ct"]["rd"]["brought_forward"].as_str().map(String::from);
    assert_eq!(brought(&ceo.ok("GET", &next, None).await).as_deref(), Some("0"));
    sqlx::query(
        "UPDATE filings SET status = 'submitted' WHERE company_id = $1::uuid AND kind = 'ct' AND period_start = '2026-01-01'",
    )
    .bind(&p)
    .execute(&db)
    .await
    .unwrap();
    let f = ceo.ok("GET", &ct, None).await;
    assert!(!has_check(&f, "ct_rd_claim_blocked"), "{}", f["checks"]);
    assert_eq!(brought(&ceo.ok("GET", &next, None).await).as_deref(), Some("90000.00"));
}

/// A claim in an earlier return still open after its due date is late, as that return shows it (Cabinet Decision
/// 215/2025 Art. 9(3)): the next return gets none of its credit unless the FTA accepted it. January 2026 is a short
/// first Tax Period set in the database, due 2 November 2026.
#[tokio::test]
async fn a_late_claim_in_an_earlier_open_return_carries_nothing() {
    let Some((mut ceo, db)) = owner("ctg-rd-open").await else { return };
    let p = company(&mut ceo, "Falcon Labs LLC", "100123456700003").await;
    sqlx::query(
        "UPDATE companies SET ct_first_period_start = '2026-01-01', ct_first_period_end = '2026-01-31' WHERE id = $1::uuid",
    )
    .bind(&p)
    .execute(&db)
    .await
    .unwrap();
    let base = format!("/api/companies/{p}");
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-01-01" } });
    let pid = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    let claim = |late: bool| {
        json!({ "adjustments": {}, "ct": { "audited": true, "rd": { "staff": "2", "accepted_late": late,
        "projects": [{ "project_id": pid, "consumables": "600000" }] } } })
    };
    let jan = format!("{base}/filings/ct/2026-01-01");
    let f = ceo.ok("PUT", &jan, Some(claim(false))).await;
    assert_eq!(f["ct"]["rd"]["blockers"], json!(["claimed_after_due_date"]), "{}", f["ct"]["rd"]);
    let rest = format!("{base}/filings/ct/2026-02-01");
    let brought = |f: &Value| f["ct"]["rd"]["brought_forward"].as_str().map(String::from);
    assert_eq!(brought(&ceo.ok("GET", &rest, None).await).as_deref(), Some("0"));
    ceo.ok("PUT", &jan, Some(claim(true))).await;
    assert_eq!(brought(&ceo.ok("GET", &rest, None).await).as_deref(), Some("90000.00"));
}

/// Art. 36(6) reaches a listed company's earlier return not approved yet, worked out again for the next one: its loss
/// of 50,000 is carried whole, not less the add-back entered in it.
#[tokio::test]
async fn an_earlier_open_return_of_a_listed_company_adds_no_connected_excess_back() {
    let Some((mut ceo, _)) = owner("ctg-36-open").await else { return };
    let a = company(&mut ceo, "Falcon Trading PJSC", "100123456700003").await;
    let base = format!("/api/companies/{a}");
    let mut profile = ceo.ok("GET", &format!("{base}/ct-profile"), None).await;
    profile["listed"] = json!(true);
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(profile)).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2025-06-30", "6300", "1010", "50000"))).await;
    let add_back = json!({ "adjustments": { "connected_excess": "10000" }, "ct": {} });
    ceo.ok("PUT", &format!("{base}/filings/ct/2025-01-01"), Some(add_back)).await;
    let f = ceo.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    assert_eq!(f["ct"]["losses"]["available"], "50000.00", "{}", f["ct"]["losses"]);
}

/// An error of a filed return whose foreign source exceeds total taxable income, with credit capped by its tax:
/// the 50,000 paid still covers the 9,000 more tax of 100,000 more income, so correcting it costs nothing (Executive
/// Regulation of the Tax Procedures Law, Art. 10(1)), not 9,000.
#[tokio::test]
async fn an_error_of_a_return_with_a_capped_foreign_credit_keeps_the_tax_paid() {
    let Some((mut ceo, _)) = owner("ctg-ftc").await else { return };
    let a = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let base = format!("/api/companies/{a}");
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2025-06-30", "1010", "4000", "475000"))).await;
    let ct25 = format!("{base}/filings/ct/2025-01-01");
    let source = json!({"country":"GB","income":"575000","tax_paid":"50000"});
    let f = ceo.ok("PUT", &ct25, Some(json!({ "ct": { "foreign_tax": [source] } }))).await;
    assert_eq!(
        (f["ct"]["tax_due"].as_str(), f["ct"]["foreign_tax_credit"].as_str()),
        (Some("9000.00"), Some("9000.00")),
        "{}",
        f["ct"]
    );
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{ct25}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{ct25}/approve"), None).await;
    ceo.ok("POST", &format!("{ct25}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-06-30" })))
        .await;
    let errors = json!({ "adjustments": {}, "ct": {}, "ct_errors": [{ "period": "2025-01-01", "increase": "100000",
                                                                      "description": "Sales left out" }] });
    let f = ceo.ok("PUT", &format!("{base}/filings/ct/2026-01-01"), Some(errors)).await;
    let periods = &f["ct"]["prior_period_errors"]["periods"];
    assert_eq!(periods[0]["tax_impact"], "0.00", "{periods}");
    // The foreign tax left over pays it, so 2026 is not taxed on it (Tax Procedures Law Art. 10(5)).
    assert_eq!(f["ct"]["prior_period_errors"]["total"], "0.00");
}

/// A Subsidiary taken out of the group after its returns were filed keeps its place in them: a disclosure of 2024
/// giving it back the 200,000 of pre-grouping losses it used leaves it 300,000 in the filed 2025 return, which used only
/// 100,000 of them though its 300,000 of income had room for all (CT Law Art. 37(2), 42(3); MD 301/2024 Art. 7): the
/// report says 2025 needs its own disclosure, and that disclosure starts from the 300,000.
#[tokio::test]
async fn a_removed_subsidiary_keeps_its_pre_grouping_losses_in_the_filed_returns() {
    let Some((mut ceo, _)) = owner("ctg-left").await else { return };
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let (p, s, gid, report) = filed_group(&mut ceo, &[&x]).await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let vd = json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-200000" }], "reason": "Duplicate sale", "tax_assessment":{"issued":false},
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-24" });
    ceo.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    let r26 = ceo.ok("GET", &report, None).await;
    assert_eq!(r26["losses_changed"], json!(["2025-01-01"]), "{}", r26["result"]);
    let preview = json!({ "start": "2025-01-01", "rows": [{ "company": s, "amount": "0" }],
                          "reason": "Pre-grouping losses restored", "aware_on": "2026-12-02" });
    let vd = ceo.ok("POST", &format!("{report}/disclosures?preview=true"), Some(preview)).await;
    let line = vd["lines"].as_array().unwrap().iter().find(|l| l["company"] == s.as_str()).cloned().unwrap();
    assert_eq!(
        (line["pre_grouping_available"].as_str(), line["pre_grouping_used"].as_str()),
        (Some("300000.00"), Some("300000.00")),
        "{}",
        vd["lines"]
    );
    // Taken out, it keeps the group's years up to the last return filed with it; 2026 is its own.
    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    assert!(has_check(&ceo.ok("GET", &own("2025"), None).await, "ct_tax_group_member"));
    assert!(!has_check(&ceo.ok("GET", &own("2026"), None).await, "ct_tax_group_member"));
}

/// A Subsidiary that joined a year after the group started (CT Law Art. 40(9), 41) and was then taken out of it was in
/// the group for the returns filed with it: its own 2024 return, from before it joined, stays its own, and the 500,000 of
/// pre-grouping losses it takes out (Art. 42(6)) arose before it joined, by 31 December 2024, not 2023.
#[tokio::test]
async fn a_later_subsidiary_taken_out_keeps_its_years_before_it_joined() {
    let Some((mut ceo, _)) = owner("ctg-late-out").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    for date in ["2024-03-31", "2025-03-31"] {
        ceo.ok("POST", &format!("/api/companies/{p}/ledger/journals"), Some(journal(date, "1010", "4000", "100000")))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "500000" }, "joined_on": { x.clone(): "2025-01-01" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, s] })).await;

    let own = |year: &str| format!("/api/companies/{x}/filings/ct/{year}-01-01");
    assert!(!has_check(&ceo.ok("GET", &own("2024"), None).await, "ct_tax_group_member"));
    assert!(has_check(&ceo.ok("GET", &own("2025"), None).await, "ct_tax_group_member"));
    let x26 = ceo.ok("GET", &own("2026"), None).await;
    let brought = &x26["ct"]["ct_result"]["losses_brought_in"];
    assert_eq!(brought, &json!([{ "amount": "500000", "origin_end": "2024-12-31" }]));
}

/// A Subsidiary in the Tax Group from its first day and taken out later keeps that first year as the group's though its
/// return was never marked filed: the group's years are those of its membership (CT Law Art. 40(4)-(5), 41), not only
/// the returns marked filed. Its own 2024 return is refused, its 400,000 loss of 2024 stays with the group's returns
/// (Art. 42(6)) and is not used again in its own, and the pre-grouping losses it takes out arose before the group
/// started, by 31 December 2023.
#[tokio::test]
async fn a_member_from_the_start_taken_out_keeps_its_unmarked_first_year() {
    let Some((mut ceo, _)) = owner("ctg-first-out").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    for (date, debit, credit, amount, cid) in [
        ("2024-03-31", "1010", "4000", "100000", &p),
        ("2024-03-31", "6300", "1010", "400000", &s),
        ("2025-03-31", "1010", "4000", "100000", &p),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "50000" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;

    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    let s24 = own("2024");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{s24}/confirm"), Some(json!({ "item": item }))).await;
    }
    assert!(has_check(&ceo.ok("GET", &s24, None).await, "ct_tax_group_member"));
    let (status, err) = ceo.call("POST", &format!("{s24}/approve"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_member")), "{err}");
    let s26 = ceo.ok("GET", &own("2026"), None).await;
    assert!(!has_check(&s26, "ct_tax_group_member"));
    let brought = &s26["ct"]["ct_result"]["losses_brought_in"];
    assert_eq!(brought, &json!([{ "amount": "50000", "origin_end": "2023-12-31" }]));
}

/// A Subsidiary taken out after 2024, admitted again from 2025 and taken out again keeps its first stint's year as the
/// group's (CT Law Art. 40(4)-(5)): its own 2024 return is refused, so its 400,000 loss of 2024, pooled in the group's
/// return, is not claimed again in its own return or brought into its 2026 one (Art. 42(6)).
#[tokio::test]
async fn a_member_taken_out_twice_keeps_its_first_stint() {
    let Some((mut ceo, _)) = owner("ctg-twice-out").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    for (date, debit, credit, amount, cid) in [
        ("2024-03-31", "1010", "4000", "500000", &p),
        ("2024-03-31", "6300", "1010", "400000", &s),
        ("2025-03-31", "1010", "4000", "100000", &p),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let tg =
        json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): "100" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "joined_on": { s.clone(): "2025-01-01" }, "pre_grouping_losses": { s.clone(): "0" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;

    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    let s24 = own("2024");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{s24}/confirm"), Some(json!({ "item": item }))).await;
    }
    assert!(has_check(&ceo.ok("GET", &s24, None).await, "ct_tax_group_member"));
    let (status, err) = ceo.call("POST", &format!("{s24}/approve"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_member")), "{err}");
    assert!(has_check(&ceo.ok("GET", &own("2025"), None).await, "ct_tax_group_member"));
    let s26 = ceo.ok("GET", &own("2026"), None).await;
    assert!(!has_check(&s26, "ct_tax_group_member"));
    assert_eq!(s26["ct"]["ct_result"]["losses_available"], "0.00", "{}", s26["ct"]["ct_result"]);
}

/// The Falcon group from 2024 with the Subsidiary's 300,000 of pre-grouping losses, its 2024 return filed (the Subsidiary
/// using 200,000 against its 200,000 and taking out the 100,000 left, CT Law Art. 42(6)); taken out after 2024, the
/// Subsidiary loses 150,000 on its own in 2025 and is admitted again from 2026 with the 250,000 it then has, and earns
/// 400,000 in 2026. Returns the Parent, the Subsidiary, the other member, the consolidation group and the group report's
/// path.
async fn admitted_again(ceo: &mut Browser) -> [String; 5] {
    let p = company(ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(ceo, "Falcon Retail LLC", "100456456400003").await;
    for (date, debit, credit, amount, cid) in [
        ("2024-03-31", "1010", "4000", "100000", &p),
        ("2024-03-31", "1010", "4000", "200000", &s),
        ("2025-06-30", "6300", "1010", "150000", &s),
        ("2026-03-31", "1010", "4000", "400000", &s),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    take_out(ceo, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "joined_on": { s.clone(): "2026-01-01" }, "pre_grouping_losses": { s.clone(): "250000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    [p, s, x, gid, report]
}

/// A company admitted again declares the pre-grouping losses it brings, 0 too (CT Law Art. 42(3)): left out, the Tax Group
/// is refused rather than starting it from nothing. The app offers its latest figure with where it is from: what the
/// Subsidiary's first stay left it in the group's 2024 return (100,000), then, once its own 2025 return is filed, the
/// 250,000 that return carried forward (those 100,000 and its 150,000 loss of 2025). Back in the group, an edit keeps
/// what it was saved with, none too, until its joining day moves. Only an owner of the group and of the company reads
/// it.
#[tokio::test]
async fn a_company_admitted_again_declares_its_pre_grouping_losses() {
    let Some((mut ceo, _)) = owner("ctg-again-declare").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    for (date, debit, credit, amount, cid) in [
        ("2024-03-31", "1010", "4000", "100000", &p),
        ("2024-03-31", "1010", "4000", "200000", &s),
        ("2025-06-30", "6300", "1010", "150000", &s),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;

    let hint = format!("{path}/pre-grouping?company={s}&joined_on=2026-01-01");
    let h = ceo.ok("GET", &hint, None).await;
    assert_eq!(
        h,
        json!({ "admitted_again": true, "amount": "100000.00", "source": "group_return", "period_start": "2024-01-01",
                "period_end": "2024-12-31" })
    );
    let again = |declared: Option<&str>| {
        let mut tg = json!({ "parent": p, "effective_from": "2024-01-01",
                             "ownership": { s.clone(): "100", x.clone(): "100" }, "joined_on": { s.clone(): "2026-01-01" } });
        if let Some(d) = declared {
            tg["pre_grouping_losses"] = json!({ s.clone(): d });
        }
        tg
    };
    let (status, err) = ceo.call("PUT", &path, Some(again(None))).await;
    assert_eq!(
        (status, err["fields"][format!("tax_group.pre_grouping_losses.{s}")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );

    let s25 = format!("/api/companies/{s}/filings/ct/2025-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{s25}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{s25}/approve"), None).await;
    ceo.ok("POST", &format!("{s25}/mark-filed"), Some(json!({ "reference": "CT-S-25", "filed_at": "2026-06-30" })))
        .await;
    let h = ceo.ok("GET", &hint, None).await;
    assert_eq!(
        (&h["amount"], &h["source"], &h["period_start"]),
        (&json!("250000.00"), &json!("own_return"), &json!("2025-01-01")),
        "{h}"
    );
    // A company joining for the first time with no return filed: nothing required, nothing offered.
    let y = company(&mut ceo, "Falcon Trading LLC", "100678678600003").await;
    let first = ceo.ok("GET", &format!("{path}/pre-grouping?company={y}"), None).await;
    assert_eq!((&first["admitted_again"], &first["amount"]), (&json!(false), &Value::Null), "{first}");

    let g = ceo.ok("PUT", &path, Some(again(Some("0")))).await;
    assert_eq!(g["tax_group"]["pre_grouping_losses"][&s], "0", "{g}");
    // Back, it is edited without a figure, as a group saved before one was asked: its joining day stays, so it keeps
    // none (0); moving that day asks again.
    let g = ceo.ok("PUT", &path, Some(again(None))).await;
    assert!(g["tax_group"]["pre_grouping_losses"].get(&s).is_none(), "{g}");
    ceo.ok("PUT", &path, Some(again(None))).await;
    let mut moved = again(None);
    moved["joined_on"][&s] = json!("2026-02-01");
    let (status, err) = ceo.call("PUT", &path, Some(moved)).await;
    assert_eq!(
        (status, err["fields"][format!("tax_group.pre_grouping_losses.{s}")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );

    let mut other = Browser::new(&ceo.app);
    other.register("Omar", &format!("ctg-other-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    assert_eq!(other.call("GET", &hint, None).await.0, StatusCode::NOT_FOUND);
    let theirs = company(&mut other, "Oasis LLC", "100567567500003").await;
    let (status, _) = ceo.call("GET", &format!("{path}/pre-grouping?company={theirs}"), None).await;
    assert!(matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND), "{status}");
}

/// Files the company's own Corporate Tax return at `ct` on `on`.
async fn file_own(b: &mut Browser, ct: &str, on: &str) {
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{ct}/approve"), None).await;
    b.ok("POST", &format!("{ct}/mark-filed"), Some(json!({ "reference": format!("CT-{on}"), "filed_at": on }))).await;
}

/// The pre-grouping figure offered is the company's unused Tax Losses as they stand (CT Law Art. 37, 42(3), 42(6)):
/// - its own 2024 return, filed with a loss of 300,000, is not offered once it was in the group in 2025 (that stay used
///   or kept them), while the group's 2025 return is not marked filed: nothing is offered, and a figure is required;
/// - a company whose own 2024 loss of 100,000 a disclosure raised to 200,000 after its 2025 return (100,000 of income,
///   75,000 of the loss used) was filed has 125,000 left, not the 25,000 that return carried forward.
#[tokio::test]
async fn the_pre_grouping_figure_offered_is_the_one_left_on_joining() {
    let Some((mut ceo, _)) = owner("ctg-again-offer").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let y = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let x = company(&mut ceo, "Falcon Logistics LLC", "100567567500003").await;
    for (date, debit, credit, amount, cid) in [
        ("2024-06-30", "6300", "1010", "300000", &s),
        ("2024-06-30", "6300", "1010", "100000", &y),
        ("2025-06-30", "1010", "4000", "100000", &y),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    file_own(&mut ceo, &format!("/api/companies/{s}/filings/ct/2024-01-01"), "2025-03-31").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let path = format!("/api/groups/{gid}/tax-group");
    let tg = json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let h = ceo.ok("GET", &format!("{path}/pre-grouping?company={s}&joined_on=2026-01-01"), None).await;
    assert_eq!((&h["admitted_again"], &h["amount"], &h["source"]), (&json!(true), &Value::Null, &Value::Null), "{h}");

    let (y24, y25) =
        (format!("/api/companies/{y}/filings/ct/2024-01-01"), format!("/api/companies/{y}/filings/ct/2025-01-01"));
    file_own(&mut ceo, &y24, "2025-03-31").await;
    file_own(&mut ceo, &y25, "2026-03-31").await;
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "-100000" }], "reason": "Costs left out",
                       "aware_on": "2026-04-01" });
    let vd = ceo.ok("POST", &format!("{y24}/disclosures"), Some(body)).await;
    let vid = vd["id"].as_str().unwrap();
    ceo.ok("POST", &format!("/api/companies/{y}/disclosures/{vid}/approve"), None).await;
    let submit = json!({ "reference": "VD-Y-24", "submitted_on": "2026-04-01" });
    ceo.ok("POST", &format!("/api/companies/{y}/disclosures/{vid}/submit"), Some(submit)).await;
    let h = ceo.ok("GET", &format!("{path}/pre-grouping?company={y}&joined_on=2026-01-01"), None).await;
    assert_eq!(
        (&h["admitted_again"], &h["amount"], &h["source"], &h["period_start"]),
        (&json!(false), &json!("125000.00"), &json!("own_return"), &json!("2025-01-01")),
        "{h}"
    );
}

/// Admitted again, the Subsidiary's pre-grouping losses are the 250,000 declared then, its own unused Tax Losses on its
/// new joining day (CT Law Art. 42(3)): the group's 2026 return uses all of them against its 400,000 (MD 301/2024 Art.
/// 7(1)), not the 100,000 its first stay left, and the filed 2024 return keeps its figures.
#[tokio::test]
async fn a_member_admitted_again_starts_from_the_pre_grouping_losses_declared_then() {
    let Some((mut ceo, _)) = owner("ctg-again").await else { return };
    let [_, s, _, _, report] = admitted_again(&mut ceo).await;
    let r26 = ceo.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(
        (line(&r26, &s, "pre_grouping_available"), line(&r26, &s, "pre_grouping_used")),
        (Some("250000.00".into()), Some("250000.00".into())),
        "{}",
        r26["members"]
    );
    let r24 = ceo.ok("GET", &format!("{report}?start=2024-01-01"), None).await;
    assert_eq!(
        (line(&r24, &s, "pre_grouping_available"), line(&r24, &s, "pre_grouping_used")),
        (Some("300000.00".into()), Some("200000.00".into())),
        "{}",
        r24["members"]
    );
}

/// Admitted again from 2026 and taken out again before any return of its second stay is filed, the Subsidiary's group
/// years are 2024 only, and what it takes out is its first stay's 100,000, which arose before that stay, by 31 December
/// 2023 (CT Law Art. 42(6)): its own 2025 return brings them in, and its own 2026 return has 250,000 against its
/// 400,000, the 100,000 and its 2025 loss, as declared when it was admitted again. Nothing is lost or used twice.
#[tokio::test]
async fn a_member_taken_out_again_before_its_second_stay_is_filed_keeps_its_pre_grouping_losses() {
    let Some((mut ceo, _)) = owner("ctg-again-out").await else { return };
    let [p, s, x, gid, _] = admitted_again(&mut ceo).await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    assert!(has_check(&ceo.ok("GET", &own("2024"), None).await, "ct_tax_group_member"));
    let s25 = ceo.ok("GET", &own("2025"), None).await;
    assert!(!has_check(&s25, "ct_tax_group_member"));
    let brought = &s25["ct"]["ct_result"]["losses_brought_in"];
    let amount = brought[0]["amount"].as_str().unwrap_or("-").parse::<rust_decimal::Decimal>().ok();
    assert_eq!(
        (brought.as_array().map(Vec::len), brought[0]["origin_end"].as_str(), amount),
        (Some(1), Some("2023-12-31"), Some(rust_decimal::Decimal::from(100_000))),
        "{brought}"
    );
    let r = &ceo.ok("GET", &own("2026"), None).await["ct"]["ct_result"];
    assert_eq!(
        (r["losses_available"].as_str(), r["losses_used"].as_str()),
        (Some("250000.00"), Some("250000.00")),
        "{r}"
    );
}

/// A first Tax Period of June to December 2023, January to June 2024, then July to June: what a company had left on
/// 31 December 2023 are Tax Losses of a Tax Period (CT Law Arts. 37(3), 69).
async fn june_from_2024(ceo: &mut Browser, cid: &str) {
    let mut calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                               "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" });
    let path = format!("/api/companies/{cid}/tax-settings");
    ceo.ok("PUT", &path, Some(calendar.clone())).await;
    calendar["ct_year_end_month"] = json!(6);
    calendar["ct_transition_period_start"] = json!("2024-01-01");
    calendar["ct_transition_period_end"] = json!("2024-06-30");
    ceo.ok("PUT", &path, Some(calendar)).await;
}

/// A pre-grouping loss declared for a Subsidiary whose first Tax Period starts with the group is from before Corporate
/// Tax (CT Law Arts. 37(3)(a)-(b), 42(5), 69): its own next return does not bring it in, and says so.
#[tokio::test]
async fn a_loss_from_before_corporate_tax_does_not_leave_the_group() {
    let Some((mut ceo, _)) = owner("ctg-pre-ct-loss").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let tg = json!({ "parent": p, "effective_from": "2023-07-01", "effective_to": "2024-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } });
    ceo.ok("PUT", &format!("/api/groups/{}/tax-group", g["id"].as_str().unwrap()), Some(tg)).await;
    let own = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2024-07-01"), None).await;
    assert_eq!(brought_in(&own), []);
    let check = own["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_opening_loss_invalid");
    assert_eq!(check.map(|c| &c["refs"]), Some(&json!(["2023-06-30"])), "{}", own["checks"]);
}

/// The losses a company's own return brings in: (origin year end, amount) of each block.
fn brought_in(ct: &Value) -> Vec<(String, rust_decimal::Decimal)> {
    let blocks = ct["ct"]["ct_result"]["losses_brought_in"].as_array().cloned().unwrap_or_default();
    let amount = |b: &Value| b["amount"].as_str().and_then(|a| a.parse().ok()).unwrap_or_default();
    blocks.iter().map(|b| (b["origin_end"].as_str().unwrap_or("-").to_string(), amount(b))).collect()
}

/// Admitted again from 2026 with the 250,000 it then had, the Subsidiary's group ends with 2026 before the group's 2026
/// return is marked filed: its own 2027 return brings in the 250,000 declared for that stay (CT Law Art. 42(3), 42(6)),
/// each loss with the Tax Period it arose in: the 100,000 of 2023 its own 2025 return brought in already, and the 150,000
/// that year lost. Declared 0, it brings in nothing: neither lost nor used twice.
#[tokio::test]
async fn a_group_ended_before_a_re_admitted_members_stay_is_filed_hands_on_that_stays_losses() {
    let Some((mut ceo, _)) = owner("ctg-again-ended").await else { return };
    let [p, s, x, gid, _] = admitted_again(&mut ceo).await;
    let path = format!("/api/groups/{gid}/tax-group");
    let ended = |declared: &str| {
        json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2026-12-31",
                "ownership": { s.clone(): "100", x.clone(): "100" }, "joined_on": { s.clone(): "2026-01-01" },
                "pre_grouping_losses": { s.clone(): declared } })
    };
    ceo.ok("PUT", &path, Some(ended("250000"))).await;
    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    let aed = rust_decimal::Decimal::from;
    assert_eq!(brought_in(&ceo.ok("GET", &own("2025"), None).await), [("2023-12-31".to_string(), aed(100_000))]);
    let s27 = ceo.ok("GET", &own("2027"), None).await;
    let each = [("2023-12-31".to_string(), aed(100_000)), ("2025-12-31".to_string(), aed(150_000))];
    assert_eq!(brought_in(&s27), each, "{}", s27["checks"]);
    ceo.ok("PUT", &path, Some(ended("0"))).await;
    assert_eq!(brought_in(&ceo.ok("GET", &own("2027"), None).await), []);
}

/// In the group from 2024, whose 2024 return is not marked filed here and whose 2025 return is, with it, the Subsidiary
/// is taken out for 2026 and admitted again from 2027: 2024 stays the group's (CT Law Art. 40(4)-(5)), so its own 2024
/// return is still refused, and its own 2026 return brings in the 300,000 of pre-grouping losses the group's 2025 return
/// left it, dated before that stay began in 2024 (Art. 42(6)).
#[tokio::test]
async fn a_member_admitted_again_keeps_the_unmarked_years_of_its_earlier_stay() {
    let Some((mut ceo, _)) = owner("ctg-again-unmarked").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s.clone(): "100", x.clone(): "100" });
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let again = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                        "joined_on": { s.clone(): "2027-01-01" }, "pre_grouping_losses": { s.clone(): "0" } });
    ceo.ok("PUT", &path, Some(again)).await;

    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    let s24 = ceo.ok("GET", &own("2024"), None).await;
    assert!(has_check(&s24, "ct_tax_group_member"), "{}", s24["checks"]);
    let s26 = ceo.ok("GET", &own("2026"), None).await;
    assert!(!has_check(&s26, "ct_tax_group_member"), "{}", s26["checks"]);
    assert_eq!(brought_in(&s26), [("2023-12-31".to_string(), rust_decimal::Decimal::from(300_000))]);
}

/// Admitted again from 2026 and still in the group, the Subsidiary's 2024, in the group's return marked filed with it,
/// is the group's (CT Law Art. 40(4)-(5)): its own 2024 return is not approved. Its 2025 between the two stays is its
/// own, and starts from the 100,000 of pre-grouping losses its first stay left it, dated before that stay (Art.
/// 42(6)), not from its 2024 worked out again on its own.
#[tokio::test]
async fn a_member_admitted_again_and_still_in_keeps_its_first_stay_the_groups() {
    let Some((mut ceo, _)) = owner("ctg-again-in").await else { return };
    let [_, s, _, _, _] = admitted_again(&mut ceo).await;
    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{}/confirm", own("2024")), Some(json!({ "item": item }))).await;
    }
    assert!(has_check(&ceo.ok("GET", &own("2024"), None).await, "ct_tax_group_member"));
    let (status, err) = ceo.call("POST", &format!("{}/approve", own("2024")), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_member")), "{err}");
    let s25 = ceo.ok("GET", &own("2025"), None).await;
    assert!(!has_check(&s25, "ct_tax_group_member"), "{}", s25["checks"]);
    assert_eq!(brought_in(&s25), [("2023-12-31".to_string(), rust_decimal::Decimal::from(100_000))]);
    assert!(has_check(&ceo.ok("GET", &own("2026"), None).await, "ct_tax_group_member"));
}

/// With a June year end from 2024: in the group's return of January to June 2024 (filed, using 200,000 of its 300,000
/// of pre-grouping losses), on its own the year from July 2024 (a loss of 150,000), admitted again for the year from
/// July 2025 (filed with it) and taken out again. The year between the stays is its own return's to approve, and it
/// brings in the 100,000 the first stay left (CT Law Art. 40(4)-(5), 42(6)); both stays stay the group's.
#[tokio::test]
async fn a_member_taken_out_again_after_its_second_stay_keeps_the_year_between_its_own() {
    let Some((mut ceo, _)) = owner("ctg-again-gap").await else { return };
    let mut ids = Vec::new();
    for (name, trn) in [
        ("Falcon Holding LLC", "100123456700003"),
        ("Falcon Services LLC", "100345345300003"),
        ("Falcon Retail LLC", "100456456400003"),
    ] {
        let cid = company(&mut ceo, name, trn).await;
        june_from_2024(&mut ceo, &cid).await;
        ids.push(cid);
    }
    let [p, s, x] = [ids[0].clone(), ids[1].clone(), ids[2].clone()];
    for (date, debit, credit, amount, cid) in [
        ("2024-03-31", "1010", "4000", "100000", &p),
        ("2024-03-31", "1010", "4000", "200000", &s),
        ("2025-03-31", "6300", "1010", "150000", &s),
        ("2026-03-31", "1010", "4000", "400000", &s),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s.clone(): "100", x.clone(): "100" });
    let filed = |start: &str, on: &str| json!({ "start": start, "filed_on": on });
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(filed("2024-01-01", "2024-12-31"))).await;
    let members = |list: Value| json!({ "name": "Falcon", "companies": list });
    take_out(&mut ceo, gid, members(json!([p, x]))).await;
    let again = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                        "joined_on": { s.clone(): "2025-07-01" }, "pre_grouping_losses": { s.clone(): "250000" } });
    ceo.ok("PUT", &path, Some(again)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(filed("2025-07-01", "2026-09-30"))).await;
    take_out(&mut ceo, gid, members(json!([p, x]))).await;

    let own = |start: &str| format!("/api/companies/{s}/filings/ct/{start}");
    assert!(has_check(&ceo.ok("GET", &own("2024-01-01"), None).await, "ct_tax_group_member"));
    assert!(has_check(&ceo.ok("GET", &own("2025-07-01"), None).await, "ct_tax_group_member"));
    let gap = ceo.ok("GET", &own("2024-07-01"), None).await;
    assert!(!has_check(&gap, "ct_tax_group_member"), "{}", gap["checks"]);
    assert_eq!(brought_in(&gap), [("2023-12-31".to_string(), rust_decimal::Decimal::from(100_000))]);
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{}/confirm", own("2024-07-01")), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{}/approve", own("2024-07-01")), None).await;
}

/// The Falcon group with a June year end from 1 July 2023: the Subsidiary's 300,000 of pre-grouping losses, 200,000 of
/// them used against its 200,000 in the group's first return, which is filed and then corrected by a disclosure for the
/// Parent. Taken out after it, the Subsidiary makes `own` on its own, is admitted again from `again` with `declared`,
/// and earns 400,000 on `income_on`; the group's returns up to its new joining period are marked filed. Returns the
/// Subsidiary's line in the return of that period as filed and in a disclosure of it for the Parent (`pre_grouping_available`,
/// `pre_grouping_used`).
async fn disclosed_after_admitted_again(
    prefix: &str,
    own: Option<(&str, &str, &str, &str)>,
    again: &str,
    income_on: &str,
    declared: &str,
) -> Option<[(rust_decimal::Decimal, rust_decimal::Decimal); 2]> {
    let (mut ceo, _) = owner(prefix).await?;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    let mut ids = Vec::new();
    for (name, trn) in [
        ("Falcon Holding LLC", "100123456700003"),
        ("Falcon Services LLC", "100345345300003"),
        ("Falcon Retail LLC", "100456456400003"),
    ] {
        let cid = company(&mut ceo, name, trn).await;
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
        ids.push(cid);
    }
    let [p, s, x] = [ids[0].clone(), ids[1].clone(), ids[2].clone()];
    let mut entries = vec![("2024-03-31", "1010", "4000", "100000", &p), ("2024-03-31", "1010", "4000", "200000", &s)];
    entries.extend(own.map(|(date, debit, credit, amount)| (date, debit, credit, amount, &s)));
    entries.push((income_on, "1010", "4000", "400000", &s));
    for (date, debit, credit, amount, cid) in entries {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let tg = json!({ "parent": p, "effective_from": "2023-07-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    let vd = |start: &str, reference: &str| {
        json!({ "start": start, "rows": [{ "company": p, "amount": "500000" }], "reason": "Sales left out",
                "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": reference })
    };
    ceo.ok("POST", &format!("{report}/disclosures"), Some(vd("2023-07-01", "VD-G-24"))).await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let tg = json!({ "parent": p, "effective_from": "2023-07-01", "ownership": { s.clone(): "100", x.clone(): "100" },
                     "joined_on": { s.clone(): again }, "pre_grouping_losses": { s.clone(): declared } });
    ceo.ok("PUT", &path, Some(tg)).await;
    for (start, on) in [("2024-07-01", "2025-12-31"), ("2025-07-01", "2026-09-30")] {
        if start <= again {
            ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": start, "filed_on": on }))).await;
        }
    }
    let filed = ceo.ok("GET", &format!("{report}?start={again}"), None).await;
    let seen = ceo.ok("POST", &format!("{report}/disclosures?preview=true"), Some(vd(again, "VD-G-AGAIN"))).await;
    let of = |lines: &Value| {
        let l = lines.as_array().unwrap().iter().find(|l| l["company"] == s.as_str()).cloned().unwrap_or_default();
        let get = |k: &str| l[k].as_str().unwrap_or("-1").parse::<rust_decimal::Decimal>().unwrap();
        (get("pre_grouping_available"), get("pre_grouping_used"))
    };
    Some([of(&filed["members"]), of(&seen["lines"])])
}

/// A disclosure of the first return of a re-admitted company's new stay starts it from the pre-grouping losses declared
/// for that stay, its own unused Tax Losses on its new joining day (CT Law Art. 42(3)), as the return as filed did: not
/// from the 100,000 its first stay left, which it took out (Art. 42(6)) and its own return since used or added to (Art.
/// 37; MD 301/2024 Art. 7). Losing 150,000 on its own, it comes back with 250,000, all used against its 400,000; earning
/// 200,000 on its own and using the 100,000 there, it comes back with 0, and uses none again. Admitted again straight
/// after its first stay, it starts from what was declared then too.
#[tokio::test]
async fn a_disclosure_of_a_re_admitted_members_first_return_keeps_the_losses_declared_for_its_new_stay() {
    let cases = [
        (
            "ctg-again-lost",
            Some(("2025-03-31", "6300", "1010", "150000")),
            "2025-07-01",
            "2026-03-31",
            "250000",
            250_000,
        ),
        ("ctg-again-twice", Some(("2025-03-31", "1010", "4000", "200000")), "2025-07-01", "2026-03-31", "0", 0),
        ("ctg-again-next", None, "2024-07-01", "2025-03-31", "60000", 60_000),
    ];
    for (prefix, own, again, income_on, declared, want) in cases {
        let Some([filed, disclosed]) = disclosed_after_admitted_again(prefix, own, again, income_on, declared).await
        else {
            return;
        };
        let want = rust_decimal::Decimal::from(want);
        assert_eq!(filed, (want, want), "{prefix}: as filed");
        assert_eq!(disclosed, filed, "{prefix}: the disclosure");
    }
}

/// A Tax Group and what it marked filed live with its companies, each copy sealed with that company's key (CT Law Art. 56:
/// tax records are kept 7 years): the other owner of both works with it, and a password reset by email, which gives the
/// creator a new key, loses neither the 2025 return as filed nor the 2024 disclosure once the memberships are given back.
/// A group defined before, still in its user's own copy, moves to its companies the next time that user opens it.
#[tokio::test]
async fn a_tax_group_outlives_its_creators_key() {
    let Some((mut ceo, db)) = owner("ctg-keep").await else { return };
    let (p, s, gid, report) = filed_group(&mut ceo, &[]).await;
    let vd = json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-200000" }], "reason": "Duplicate sale", "tax_assessment":{"issued":false},
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-24" });
    ceo.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    let r24 = ceo.ok("GET", &format!("{report}?start=2024-01-01"), None).await;
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r24["disclosures"][0]["reference"], "VD-G-24");
    let stored = |table: &'static str| {
        let sql = format!(
            "SELECT count(*) FROM {table} WHERE {} = $1::uuid",
            if table == "tax_group_records" { "group_id" } else { "id" }
        );
        let db = db.clone();
        let gid = gid.clone();
        async move { sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).bind(gid).fetch_one(&db).await.unwrap() }
    };
    assert_eq!((stored("tax_group_records").await, stored("consolidation_groups").await), (2, 0));

    // Another owner of both companies works with the group.
    let me = ceo.ok("GET", "/api/me", None).await["user"].clone();
    let (uid, email) = (me["id"].as_str().unwrap().to_string(), me["email"].as_str().unwrap().to_string());
    let mut coo = Browser::new(&ceo.app);
    let coo_email = format!("coo-{}@falcon.ae", uuid::Uuid::now_v7());
    coo.register("Omar", &coo_email, PW).await;
    for c in [&p, &s] {
        invite(&mut ceo, c, &mut coo, &coo_email, "admin").await;
        let members = ceo.ok("GET", &format!("/api/companies/{c}/members"), None).await;
        let omar = members["members"].as_array().unwrap().iter().find(|m| m["email"] == coo_email.as_str()).unwrap()
            ["user_id"]
            .as_str()
            .unwrap()
            .to_string();
        ceo.ok(
            "PUT",
            &format!("/api/companies/{c}/members/{omar}/role"),
            Some(json!({ "role": "owner", "password": PW })),
        )
        .await;
    }
    assert!(coo.ok("GET", "/api/groups", None).await.as_array().unwrap().iter().any(|g| g["id"] == gid.as_str()));
    assert_eq!(coo.ok("GET", &format!("{report}?start=2024-01-01"), None).await["disclosures"], r24["disclosures"]);

    // The creator resets the password by email: a new key, the memberships given back by the other owner.
    let token = fiscenvo::crypto::random_bytes::<32>();
    sqlx::query("INSERT INTO password_resets (token_hash, user_id, expires_at) VALUES ($1, $2::uuid, now() + interval '1 hour')")
        .bind(fiscenvo::crypto::sha256(&token).as_slice())
        .bind(&uid)
        .execute(&db)
        .await
        .unwrap();
    let mut fresh = Browser::new(&ceo.app);
    let mut body = fresh.device();
    body["token"] = json!(fiscenvo::crypto::b64u(&token));
    body["new_password"] = json!("a new long passphrase");
    let (status, res) = fresh.send(fresh.request("POST", "/api/auth/reset", &body.to_string(), false)).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    fresh.enrol_totp(&email, "a new long passphrase").await;
    for c in [&p, &s] {
        coo.ok("POST", &format!("/api/companies/{c}/members/{uid}/regrant"), None).await;
    }
    let again = fresh.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!((&again["filed"], &again["result"]), (&r25["filed"], &r25["result"]));
    assert_eq!(fresh.ok("GET", &format!("{report}?start=2024-01-01"), None).await["disclosures"], r24["disclosures"]);

    // The same group as it was kept before, in the creator's own copy sealed with the creator's key: moved on opening.
    let g = fresh
        .ok("GET", "/api/groups", None)
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["id"] == gid.as_str())
        .cloned();
    let g = g.unwrap();
    let legacy = json!({ "name": g["name"], "companies": g["companies"], "year_end_month": g["year_end_month"],
                         "tax_group": g["tax_group"] });
    kept_before(&db, &uid, "a new long passphrase", &gid, &legacy).await;
    assert!(fresh.ok("GET", "/api/groups", None).await.as_array().unwrap().iter().any(|g| g["id"] == gid.as_str()));
    assert_eq!((stored("tax_group_records").await, stored("consolidation_groups").await), (2, 0));
    assert_eq!(coo.ok("GET", &format!("{report}?start=2025-01-01"), None).await["result"], r25["result"]);
}

/// The Parent keeps the whole Tax Group and every other member only its own part (CT Law Art. 40(5), 56): the
/// Subsidiary's record, which its admins read in its backups, holds its own lines, pre-grouping balances and disclosure
/// rows, but nothing of the Parent's or the group's figures, which the group's returns keep as filed, nor what a
/// disclosure correcting only the Parent says of it (its reason, the tax audit, when and under which reference).
#[tokio::test]
async fn a_subsidiary_keeps_only_its_own_part_of_the_tax_group() {
    let Some((mut ceo, db)) = owner("ctg-own-part").await else { return };
    let (p, s, gid, report) = filed_group(&mut ceo, &[]).await;
    let vd = json!({ "start": "2024-01-01", "rows": [{ "company": p, "amount": "50000" }, { "company": s, "amount": "-20000" }],
                     "reason": "Sales booked twice", "aware_on": "2026-11-20", "submitted_on": "2026-12-01",
                     "tax_assessment":{"issued": false}, "reference": "VD-G-24" });
    ceo.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    let vd = json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "10000" }],
                     "reason": "Holding fee from Client X left out", "aware_on": "2026-11-25", "audit_notified": true,
                     "submitted_on": "2026-12-02", "reference": "VD-G-25", "tax_assessment":{"issued":false} });
    ceo.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    let recovery = ceo.ok("POST", &format!("/api/companies/{s}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&s)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut kept = Value::Null;
    let base = format!("/api/companies/{s}");
    let key = recovery["recovery_key"].as_str().unwrap();
    common::edit_sealed(&db, &base, key, "tax_group_records", &row.to_string(), |d| kept = d.clone()).await;
    let tg = &kept["tax_group"];
    assert_eq!(
        (&kept["companies"], &tg["parent"], &tg["ownership"]),
        (&json!([s]), &json!(p), &json!({ s.clone(): "100" }))
    );
    let filed = tg["filed"].as_array().unwrap();
    assert_eq!(filed.len(), 2, "{tg}");
    for f in filed.iter().map(|f| f.as_object().unwrap()) {
        let lines = f["lines"].as_array().unwrap();
        assert!(lines.len() == 1 && lines[0]["company"] == s.as_str(), "{lines:?}");
        assert!(f["balances"].as_object().unwrap().keys().all(|c| *c == s));
        assert!(!f.contains_key("schedule") && f["result"]["revenue"] == "0", "{}", f["result"]);
    }
    let d = &filed[0]["disclosures"][0];
    assert_eq!(
        (&d["rows"], &d["reference"]),
        (&json!([{ "company": s, "amount": "-20000.00", "note": "" }]), &json!("VD-G-24"))
    );
    assert!(d["lines"].as_array().unwrap().iter().all(|l| l["company"] == s.as_str()));
    assert_eq!(d["reason"], "Sales booked twice");
    assert!(d["tax_assessment"].is_null());
    let d = &filed[1]["disclosures"][0];
    assert!(d["tax_assessment"].is_null());
    assert_eq!(
        [&d["rows"], &d["reason"], &d["aware_on"], &d["audit_notified"], &d["submitted_on"], &d["reference"]],
        [&json!([]), &json!(""), &json!(""), &json!(false), &json!(""), &json!("")],
        "{d}"
    );
    assert!(d["lines"].as_array().unwrap().iter().all(|l| l["company"] == s.as_str()), "its own line as corrected");
    // The group's own screen reads the Parent's.
    let again = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(
        (&again["members"], &again["result"], &again["schedule"]),
        (&r25["members"], &r25["result"], &r25["schedule"])
    );
    assert!(has_check(&ceo.ok("GET", &format!("{base}/filings/ct/2025-01-01"), None).await, "ct_tax_group_member"));
}

/// A Tax Group comes back with a restored company only as its own closed copy: no second group to work with, nothing
/// written into the live members, and the copy's own returns are its own after the last group return filed with it,
/// its years in the group staying the group's (CT Law Art. 40(4)). The Parent's copy takes out the group's losses
/// (Art. 42(7)(a)) like a group that ended.
#[tokio::test]
async fn a_restored_member_keeps_a_closed_copy_of_its_tax_group() {
    let Some((mut ceo, db)) = owner("ctg-restored").await else { return };
    let (p, s, gid, _) = filed_group(&mut ceo, &[]).await;
    let n = company(&mut ceo, "Falcon Services Copy LLC", "100765432100003").await;
    let m = company(&mut ceo, "Falcon Holding Copy LLC", "100567567500003").await;
    for (from, to) in [(&s, &n), (&p, &m)] {
        common::backup_into(&mut ceo, &format!("/api/companies/{from}"), &format!("/api/companies/{to}"), PW).await;
    }
    let groups = ceo.ok("GET", "/api/groups", None).await;
    let tax_groups: Vec<&Value> = groups.as_array().unwrap().iter().filter(|g| !g["tax_group"].is_null()).collect();
    assert_eq!(tax_groups.len(), 1, "{:?}", tax_groups.iter().map(|g| &g["companies"]).collect::<Vec<_>>());
    assert_eq!(tax_groups[0]["id"], gid.as_str());
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tax_group_records WHERE company_id IN ($1::uuid, $2::uuid)")
            .bind(&p)
            .bind(&s)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(live, 2);
    let own = |c: &str, year: &str| format!("/api/companies/{c}/filings/ct/{year}-01-01");
    for c in [&n, &m] {
        assert!(has_check(&ceo.ok("GET", &own(c, "2025"), None).await, "ct_tax_group_member"));
        assert!(!has_check(&ceo.ok("GET", &own(c, "2026"), None).await, "ct_tax_group_member"));
    }
}

/// Group `gid` as it was kept before its companies kept a Tax Group: `group` in its user's own copy, sealed with the user's
/// key (from `password`).
async fn kept_before(db: &sqlx::PgPool, uid: &str, password: &str, gid: &str, group: &Value) {
    let (salt, params, enc): (Vec<u8>, String, Vec<u8>) =
        sqlx::query_as("SELECT kdf_salt, kdf_params, secret_key_enc FROM users WHERE id = $1::uuid")
            .bind(uid)
            .fetch_one(db)
            .await
            .unwrap();
    let keys =
        fiscenvo::crypto::derive_password_keys(password, &salt, fiscenvo::crypto::KdfParams::decode(&params).unwrap());
    let user = uid.parse::<uuid::Uuid>().unwrap();
    let secret = fiscenvo::crypto::decrypt(&keys.kek, &fiscenvo::auth::user_secret_aad(user), &enc).unwrap();
    let key = fiscenvo::crypto::hkdf32(&secret, b"einvoicing", format!("consolidation-groups:{uid}").as_bytes());
    let sealed =
        fiscenvo::crypto::encrypt(&key, format!("consolidation_groups:{gid}").as_bytes(), group.to_string().as_bytes());
    sqlx::query("DELETE FROM tax_group_records WHERE group_id = $1::uuid").bind(gid).execute(db).await.unwrap();
    sqlx::query("INSERT INTO consolidation_groups (id, user_id, sealed) VALUES ($1::uuid, $2::uuid, $3)")
        .bind(gid)
        .bind(uid)
        .bind(sealed)
        .execute(db)
        .await
        .unwrap();
}

/// A Subsidiary taken out of a Tax Group while the group was still its user's own copy gets its record when the group
/// moves to its companies: its own returns of the years filed with the group stay the group's (CT Law Art. 40(4)), and
/// its later ones are its own.
#[tokio::test]
async fn a_subsidiary_taken_out_before_the_move_keeps_its_group_years() {
    let Some((mut ceo, db)) = owner("ctg-moved-out").await else { return };
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let (p, s, gid, _) = filed_group(&mut ceo, &[&x]).await;
    let uid = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let groups = ceo.ok("GET", "/api/groups", None).await;
    let mut tg = groups.as_array().unwrap().iter().find(|g| g["id"] == gid.as_str()).unwrap()["tax_group"].clone();
    tg["ownership"].as_object_mut().unwrap().remove(&x);
    let legacy = json!({ "name": "Falcon", "companies": [p, s], "year_end_month": 12, "tax_group": tg });
    kept_before(&db, &uid, PW, &gid, &legacy).await;
    ceo.ok("GET", "/api/groups", None).await;
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid",
    )
    .bind(&gid)
    .bind(&x)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(rows, 1);
    let own = |year: &str| format!("/api/companies/{x}/filings/ct/{year}-01-01");
    assert!(has_check(&ceo.ok("GET", &own("2025"), None).await, "ct_tax_group_member"));
    assert!(!has_check(&ceo.ok("GET", &own("2026"), None).await, "ct_tax_group_member"));
}

/// A Subsidiary's loss of a Tax Group year stays with the group (CT Law Art. 42(6)): the Parent earns 1,000,000 and the
/// Subsidiary loses 2,000,000 in 2025, the group's only year (it ends on 31 December 2025; its return, marked filed,
/// carries a loss of 1,000,000). In 2026 the Subsidiary, on its own, earns 3,000,000 and pays 236,250, (3,000,000 -
/// 375,000) x 9%, not 56,250 with its 2025 loss used again; the Parent, still a Taxable Person, takes the group's
/// 1,000,000 (Art. 42(7)(a)) and uses 750,000 of it. A member's own return of a group year is not approved: the Parent
/// files the group's (Art. 40(4)-(5)). With the group return not marked filed, the members are told.
#[tokio::test]
async fn a_member_leaving_a_tax_group_takes_out_only_its_pre_grouping_losses() {
    let Some((mut ceo, _)) = owner("ctg-leave").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for (date, debit, credit, amount, cid) in [
        ("2025-03-31", "1010", "4000", "1000000", &p),
        ("2025-03-31", "6300", "1010", "2000000", &s),
        ("2026-03-31", "1010", "4000", "3000000", &s),
        ("2026-03-31", "1010", "4000", "1000000", &p),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, debit, credit, amount)))
            .await;
    }
    let own = |cid: &str, year: &str| format!("/api/companies/{cid}/filings/ct/{year}-01-01");
    let figures = |f: &Value| {
        ["/losses/available", "/losses/used", "/taxable_income", "/tax_due"]
            .map(|x| f["ct"].pointer(x).and_then(Value::as_str).unwrap_or("-").to_string())
    };
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2025-01-01", "effective_to": "2025-12-31",
                     "ownership": { s.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["result"]["loss_created"], "1000000.00", "{}", r25["result"]);
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;

    let s26 = ceo.ok("GET", &own(&s, "2026"), None).await;
    assert_eq!(figures(&s26)[2..], ["3000000.00", "236250.00"], "{}", s26["ct"]);
    assert!(["0", "0.00"].contains(&figures(&s26)[0].as_str()), "{}", s26["ct"]);
    assert!(!has_check(&s26, "ct_tax_group_member") && !has_check(&s26, "ct_tax_group_not_filed"));
    let p26 = ceo.ok("GET", &own(&p, "2026"), None).await;
    assert_eq!(figures(&p26), ["1000000.00", "750000.00", "250000.00", "0.00"], "{}", p26["ct"]);

    // The Subsidiary's own 2025 return is the group's year.
    let s25 = own(&s, "2025");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{s25}/confirm"), Some(json!({ "item": item }))).await;
    }
    assert!(has_check(&ceo.ok("GET", &s25, None).await, "ct_tax_group_member"));
    let (status, err) = ceo.call("POST", &format!("{s25}/approve"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_member")), "{err}");

    // The group return's filed mark taken back: the Parent has nothing of the group's to take out yet, and is told.
    ceo.ok("DELETE", &format!("{report}/filed?start=2025-01-01"), None).await;
    let p26 = ceo.ok("GET", &own(&p, "2026"), None).await;
    assert!(has_check(&p26, "ct_tax_group_not_filed"), "{}", p26["checks"]);
    assert_eq!(figures(&p26)[3], "56250.00", "{}", p26["ct"]);
}

/// A Tax Group's dates keep the returns it marked filed (they are what later periods replay from): a start after a filed
/// return or an end before one is refused.
#[tokio::test]
async fn automatic_group_ownership_uses_the_formation_date() {
    let Some((mut ceo, _)) = owner("ctg-register").await else { return };
    let p = company(&mut ceo, "Falcon Labs LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let holders = format!("/api/companies/{s}/registers/shareholders");
    for (date, name) in [("2025-01-01", "Another Holding"), ("2026-01-01", "Falcon Labs LLC")] {
        ceo.ok(
            "PUT",
            &holders,
            Some(json!({"effective_on":date,
            "people":[{"name":name,"kind":"legal","percent":"100"}]})),
        )
        .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Labs", "companies": [p, s] }))).await;
    let path = format!("/api/groups/{}/tax-group", g["id"].as_str().unwrap());
    let form = |date: &str| json!({"parent":p,"effective_from":date});
    let (status, err) = ceo.call("PUT", &path, Some(form("2025-01-01"))).await;
    assert_eq!(
        (status, err["fields"][format!("tax_group.ownership.{s}")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("ownership_below_95"))
    );
    let saved = ceo.ok("PUT", &path, Some(form("2026-01-01"))).await;
    assert_eq!(saved["tax_group"]["ownership"][&s], "100");
}

#[tokio::test]
async fn a_tax_groups_dates_keep_its_filed_returns() {
    let Some((mut ceo, _)) = owner("ctg-dates").await else { return };
    let (p, s, gid, _) = filed_group(&mut ceo, &[]).await;
    let tg = format!("/api/groups/{gid}/tax-group");
    let def = |from: &str, to: Option<&str>| {
        json!({ "parent": p, "effective_from": from, "effective_to": to, "ownership": { s.clone(): "100" },
                "pre_grouping_losses": { s.clone(): "300000" } })
    };
    for body in [def("2025-01-01", None), def("2024-01-01", Some("2024-12-31"))] {
        let (status, err) = ceo.call("PUT", &tg, Some(body)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_filed")), "{err}");
    }
    let g = ceo.ok("PUT", &tg, Some(def("2024-01-01", Some("2025-12-31")))).await;
    assert_eq!(g["tax_group"]["filed"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn a_group_keeps_filed_boundaries_after_a_gap_in_the_old_calendar() {
    let Some((mut ceo, db)) = owner("ctg-calendar").await else { return };
    let (parent, _, _, report) = filed_group(&mut ceo, &[]).await;
    ceo.ok("DELETE", &format!("{report}/filed?start=2024-01-01"), None).await;
    let path = format!("{report}?start=2025-01-01");
    let filed = ceo.ok("GET", &path, None).await;
    // A previous installation changed the parent's calendar with no transition.
    sqlx::query("UPDATE companies SET ct_year_end_month=6 WHERE id=$1")
        .bind(parent.parse::<uuid::Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let after = ceo.ok("GET", &path, None).await;
    assert_eq!(after["period"]["end"], "2025-12-31");
    assert_eq!(after["result"], filed["result"]);
    assert_eq!(ceo.call("GET", &format!("{report}?start=2025-07-01"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

/// An error of a group return found once the group has ended and its last return is filed has no later group return to
/// be corrected in: a voluntary disclosure is required whatever its amount (Executive Regulation of the Tax Procedures
/// Law, Art. 10(1)(b)(2)); while the group goes on, AED 900 goes in the next return. A preview showing the route before
/// the group ended is not recorded: its revision covers the whole preview, the route too (`409 group_changed`).
#[tokio::test]
async fn an_ended_tax_groups_error_needs_a_disclosure() {
    let Some((mut ceo, _)) = owner("ctg-ended").await else { return };
    let (p, s, gid, report) = filed_group(&mut ceo, &[]).await;
    let mut preview = json!({ "start": "2025-01-01", "rows": [{ "company": s, "amount": "10000" }],
                              "reason": "Sales left out", "aware_on": "2026-12-01", "submitted_on": "2026-12-02",
                              "reference": "VD-G-25" });
    let path = format!("{report}/disclosures?preview=true");
    let vd = ceo.ok("POST", &path, Some(preview.clone())).await;
    assert_eq!((vd["difference"].as_str(), vd["route"].as_str()), (Some("900.00"), Some("next_return")));
    let ended = json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                        "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(ended)).await;
    let mut record = preview.clone();
    record["revision"] = vd["revision"].clone();
    let (status, err) = ceo.call("POST", &format!("{report}/disclosures"), Some(record.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("group_changed")), "{err}");
    let vd = ceo.ok("POST", &path, Some(preview.clone())).await;
    assert_eq!((vd["difference"].as_str(), vd["route"].as_str()), (Some("900.00"), Some("required")));
    preview["revision"] = vd["revision"].clone();
    assert_eq!(ceo.ok("POST", &format!("{report}/disclosures"), Some(preview)).await["route"], "required");
}

/// The group's `revision`, as its list shows it.
async fn group_revision(ceo: &mut Browser, gid: &str) -> String {
    let groups = ceo.ok("GET", "/api/groups", None).await;
    let g = groups.as_array().unwrap().iter().find(|g| g["id"] == gid).unwrap();
    g["revision"].as_str().unwrap().to_string()
}

/// Every change of a Tax Group names the version its screen showed (`revision`) and is refused once the group moved on
/// (`409 group_changed`): its definition or members saved, a filed mark taken back, from a screen shown before another
/// change; a return marked filed from a report whose figures the books changed since. The screen showing the group as
/// it is now changes it.
#[tokio::test]
async fn a_tax_group_changes_only_from_the_version_shown() {
    let Some((mut ceo, _)) = owner("ctg-stale").await else { return };
    let (p, s, gid, report) = filed_group(&mut ceo, &[]).await;
    let tg = format!("/api/groups/{gid}/tax-group");
    let seen = group_revision(&mut ceo, &gid).await;
    let unfile = |start: &str, revision: &str| format!("{report}/filed?start={start}&revision={revision}");
    assert_eq!(ceo.call("DELETE", &unfile("2025-01-01", &seen), None).await.0, StatusCode::NO_CONTENT);
    let def = |revision: &str| {
        json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100" },
                "pre_grouping_losses": { s.clone(): "100000" }, "revision": revision })
    };
    let members = json!({ "name": "Falcon", "companies": [s, p], "revision": seen });
    for (method, path, body) in [
        ("PUT", tg.clone(), Some(def(&seen))),
        ("PUT", format!("/api/groups/{gid}"), Some(members)),
        ("DELETE", unfile("2024-01-01", &seen), None),
    ] {
        let (status, err) = ceo.call(method, &path, body).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("group_changed")), "{path}: {err}");
    }
    let now = group_revision(&mut ceo, &gid).await;
    assert_eq!(ceo.ok("PUT", &tg, Some(def(&now))).await["tax_group"]["pre_grouping_losses"][&s], "100000");
    // A's report of 2025; a sale of the Subsidiary booked in 2025 since: the figures A shows are not those marked filed.
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    let sale = journal("2025-06-30", "1010", "4000", "1000");
    ceo.ok("POST", &format!("/api/companies/{s}/ledger/journals"), Some(sale)).await;
    let mark = |revision: &Value| json!({ "start": "2025-01-01", "filed_on": "2026-06-30", "revision": revision });
    let (status, err) = ceo.call("POST", &format!("{report}/filed"), Some(mark(&r25["revision"]))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("group_changed")), "{err}");
    let shown = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_ne!(shown["result"], r25["result"]);
    let g = ceo.ok("POST", &format!("{report}/filed"), Some(mark(&shown["revision"]))).await;
    assert_eq!(g["tax_group"]["filed"].as_array().map(Vec::len), Some(2));
}

/// A return marked filed while the group's dates change (no revision: an API script, another tab) is written only over
/// the group it was worked out from: the date change, first under the group's lock, stands and the filing is refused,
/// so no filed return lies outside the group's dates, where replay would leave its losses out.
#[tokio::test]
async fn a_return_marked_filed_while_the_dates_change_is_refused() {
    let Some((mut ceo, db)) = owner("ctg-race").await else { return };
    let (p, s, gid, report) = filed_group(&mut ceo, &[]).await;
    for start in ["2025-01-01", "2024-01-01"] {
        assert_eq!(ceo.call("DELETE", &format!("{report}/filed?start={start}"), None).await.0, StatusCode::NO_CONTENT);
    }
    let later = json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100" },
                        "pre_grouping_losses": { s.clone(): "300000" } });
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM tax_group_records WHERE group_id = $1::uuid FOR UPDATE")
        .bind(&gid)
        .execute(&mut *hold)
        .await
        .unwrap();
    let (tg, filed) = (format!("/api/groups/{gid}/tax-group"), format!("{report}/filed"));
    let (mut x, mut y, db_ref) = (ceo.clone(), ceo.clone(), &db);
    let (dates, filing, _) = tokio::join!(
        x.call("PUT", &tg, Some(later)),
        async {
            common::wait_behind(db_ref, holder, 1).await;
            y.call("POST", &filed, Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await
        },
        async move {
            common::wait_behind(db_ref, holder, 2).await;
            hold.rollback().await.unwrap();
        }
    );
    assert_eq!(dates.0, StatusCode::OK, "{}", dates.1);
    assert_eq!((filing.0, filing.1["error"].as_str()), (StatusCode::CONFLICT, Some("group_changed")), "{}", filing.1);
    let groups = ceo.ok("GET", "/api/groups", None).await;
    let g = groups.as_array().unwrap().iter().find(|g| g["id"] == gid.as_str()).unwrap();
    assert_eq!(
        (g["tax_group"]["effective_from"].as_str(), g["tax_group"]["filed"].as_array().map(Vec::len)),
        (Some("2025-01-01"), None)
    );
}

/// A group disclosure is recorded as it was previewed: the preview's `revision` sent with the record refuses figures that
/// changed since (`409 group_changed`), here another correction; the same request records.
#[tokio::test]
async fn a_group_disclosure_is_recorded_as_previewed() {
    let Some((mut ceo, _)) = owner("ctg-rev").await else { return };
    let (_, s, _, report) = filed_group(&mut ceo, &[]).await;
    let body = |amount: &str| {
        json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": amount }], "reason": "Duplicate sale", "tax_assessment":{"issued":false},
                "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-24" })
    };
    let preview = ceo.ok("POST", &format!("{report}/disclosures?preview=true"), Some(body("-50000"))).await;
    let revision = preview["revision"].clone();
    assert!(revision.is_string(), "{preview}");
    let mut stale = body("-100000");
    stale["revision"] = revision.clone();
    let (status, err) = ceo.call("POST", &format!("{report}/disclosures"), Some(stale)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("group_changed")), "{err}");
    let mut same = body("-50000");
    same["revision"] = revision;
    let vd = ceo.ok("POST", &format!("{report}/disclosures"), Some(same)).await;
    assert_eq!(vd["difference"], preview["difference"]);
}

/// A disclosure that leaves the transferor less loss to give (Art. 38(2)(c)) is reported though no tax changes, and the
/// receiver corrects the losses it received in its own disclosure: A gives B the 600,000 it lost in 2024; B's 1,000,000
/// of 2025 income less it is taxed 2,250. A's 2025 corrected by +400,000 uses 300,000 of its loss itself (75%), owes
/// nothing and gives B 300,000; B's disclosure takes 300,000 off what it received: 700,000 taxed 29,250, 27,000 more.
#[tokio::test]
async fn a_shrunk_loss_transfer_is_disclosed_by_both_companies() {
    let Some((mut ceo, _)) = owner("ctg-lt-vd").await else { return };
    let a = company(&mut ceo, "Falcon Ventures LLC", "100234234200003").await;
    let b = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for (cid, entry) in
        [(&a, journal("2024-06-30", "6300", "1010", "600000")), (&b, journal("2025-03-31", "1010", "4000", "1000000"))]
    {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(entry)).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [a, b] }))).await;
    let transfer = json!({ "from": a, "to": b, "period_start": "2025-01-01", "amount": "600000", "ownership": "100",
                           "owner":"Holding","held_since":"2023-06-01","confirmed": true });
    ceo.ok("PUT", &format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap()), Some(transfer)).await;
    let (act, bct) =
        (format!("/api/companies/{a}/filings/ct/2025-01-01"), format!("/api/companies/{b}/filings/ct/2025-01-01"));
    assert_eq!(ceo.ok("GET", &bct, None).await["ct"]["tax_due"], "2250.00");
    for ct in [&act, &bct] {
        for item in fiscenvo::filings::CT_CHECKLIST {
            ceo.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
        }
        ceo.ok("POST", &format!("{ct}/approve"), None).await;
        ceo.ok("POST", &format!("{ct}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-06-30" })))
            .await;
    }
    let submit = |cid: &str, vd: &Value| {
        (
            format!("/api/companies/{cid}/disclosures/{}", vd["id"].as_str().unwrap()),
            json!({ "reference": "VD-25", "submitted_on": "2026-12-01" }),
        )
    };
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "400000" }], "reason": "Sales left out",
                       "aware_on": "2026-12-01" });
    let vd = ceo.ok("POST", &format!("{act}/disclosures"), Some(body)).await;
    assert_eq!(vd["difference"], "0.00", "{}", vd["after"]);
    assert_eq!(vd["transfers_reduced"][0]["corrected"], "300000.00", "{}", vd["transfers_reduced"]);
    let (path, sub) = submit(&a, &vd);
    ceo.ok("POST", &format!("{path}/approve"), None).await;
    assert_eq!(ceo.ok("POST", &format!("{path}/submit"), Some(sub)).await["status"], "submitted");
    let body = json!({ "rows": [{ "box": "losses_received", "amount": "-300000", "company": a }],
                       "reason": "The transferor's disclosure gave less", "aware_on": "2026-12-01" });
    let vd = ceo.ok("POST", &format!("{bct}/disclosures"), Some(body)).await;
    assert_eq!(
        (
            vd["after"]["tax_due"].as_str(),
            vd["difference"].as_str(),
            vd["after"]["loss_transfers"]["lines"][0]["amount"].as_str()
        ),
        (Some("29250.00"), Some("27000.00"), Some("300000.00")),
        "{}",
        vd["after"]
    );
    // Never more than it received, nor anything added.
    let more = json!({ "rows": [{ "box": "losses_received", "amount": "1", "company": a }], "reason": "More", "aware_on": "2026-12-01" });
    let (status, err) = ceo.call("POST", &format!("{bct}/disclosures"), Some(more)).await;
    assert_eq!(
        (status, err["fields"]["rows.0.amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
}

/// The correction of a giver's filed return reduces one of its two transfers: 600,000 of its 2025 loss to B, owned since
/// 2025, and the 300,000 of 2024 to C, owned throughout. +400,000 leaves a 2025 loss of 200,000: B gets 200,000, C its
/// 300,000. C's return is approved as it is, 700,000 taxed 29,250; B's, which still takes 600,000, is not.
#[tokio::test]
async fn a_receiver_is_held_to_its_own_transfer() {
    let Some((mut ceo, _)) = owner("ctg-lt-own").await else { return };
    let a = company(&mut ceo, "Falcon Ventures LLC", "100234234200003").await;
    let b = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let c = company(&mut ceo, "Falcon Trading LLC", "100456456400003").await;
    for (cid, entry) in [
        (&a, journal("2024-06-30", "6300", "1010", "300000")),
        (&a, journal("2025-06-30", "6300", "1010", "600000")),
        (&b, journal("2025-03-31", "1010", "4000", "1000000")),
        (&c, journal("2025-03-31", "1010", "4000", "1000000")),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(entry)).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [a, b, c] }))).await;
    let transfers = format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap());
    for (to, amount, since) in [(&b, "600000", "2025-01-01"), (&c, "300000", "2023-06-01")] {
        let transfer = json!({ "from": a, "to": to, "period_start": "2025-01-01", "amount": amount, "ownership": "100",
                               "owner": "Holding", "held_since": since, "confirmed": true });
        ceo.ok("PUT", &transfers, Some(transfer)).await;
    }
    let ct = |id: &str| format!("/api/companies/{id}/filings/ct/2025-01-01");
    for id in [&a, &b, &c] {
        for item in fiscenvo::filings::CT_CHECKLIST {
            ceo.ok("POST", &format!("{}/confirm", ct(id)), Some(json!({ "item": item }))).await;
        }
    }
    ceo.ok("POST", &format!("{}/approve", ct(&a)), None).await;
    let filed = json!({ "reference": "CT-25", "filed_at": "2026-06-30" });
    ceo.ok("POST", &format!("{}/mark-filed", ct(&a)), Some(filed)).await;
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "400000" }], "reason": "Sales left out",
                       "aware_on": "2026-12-01" });
    let vd = ceo.ok("POST", &format!("{}/disclosures", ct(&a)), Some(body)).await;
    let reduced = &vd["transfers_reduced"];
    assert_eq!((reduced.as_array().unwrap().len(), &reduced[0]["corrected"]), (1, &json!("200000.00")), "{reduced}");
    let path = format!("/api/companies/{a}/disclosures/{}", vd["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{path}/approve"), None).await;
    let sent = json!({ "reference": "VD-25", "submitted_on": "2026-12-01" });
    ceo.ok("POST", &format!("{path}/submit"), Some(sent)).await;

    let approved = ceo.ok("POST", &format!("{}/approve", ct(&c)), None).await;
    assert_eq!(approved["status"], "approved");
    assert_eq!(ceo.ok("GET", &ct(&c), None).await["ct"]["tax_due"], "29250.00");
    let (status, err) = ceo.call("POST", &format!("{}/approve", ct(&b)), None).await;
    assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("loss_transfer_changed")), "{err}");
}

/// A group disclosure lists the group's later filed returns that used R&D credit it no longer leaves them (CD 215/2025
/// Art. 6; MD 24/2026 Art. 13): January 2026 (a short first Tax Period set in the database, nil) claims 90,000; February
/// (a financial year ending in February, 1,375,000, tax 90,000) uses all of it; January corrected by +1,375,000 uses it
/// itself, so February used 90,000 it no longer has.
#[tokio::test]
async fn a_group_disclosure_lists_later_returns_that_used_its_rd_credit() {
    let Some((mut ceo, db)) = owner("ctg-rd-over").await else { return };
    let p = company(&mut ceo, "Falcon Labs LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for cid in [&p, &s] {
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 2 });
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(calendar)).await;
    }
    sqlx::query(
        "UPDATE companies SET ct_first_period_start = '2026-01-01', ct_first_period_end = '2026-01-31' WHERE id = $1::uuid",
    )
    .bind(&p)
    .execute(&db)
    .await
    .unwrap();
    let base = format!("/api/companies/{p}");
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-01-01" } });
    let pid = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    let claim = json!({ "adjustments": {}, "ct": { "audited": true, "rd": { "staff": "2", "projects": [{ "project_id": pid, "consumables": "600000" }] } } });
    ceo.ok("PUT", &format!("{base}/filings/ct/2026-01-01"), Some(claim)).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-02-15", "1010", "4000", "1375000"))).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Labs", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2026-01-01", "ownership": { s.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2026-01-01", "filed_on": "2026-11-02" }))).await;
    let r = ceo.ok("GET", &format!("{report}?start=2026-02-01"), None).await;
    assert_eq!(
        (r["period"]["end"].as_str(), r["result"]["rd"]["used"].as_str(), r["result"]["payable"].as_str()),
        (Some("2026-02-28"), Some("90000.00"), Some("0.00")),
        "{}",
        r["result"]
    );
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2026-02-01", "filed_on": "2026-11-30" }))).await;
    let preview = json!({ "start": "2026-01-01", "rows": [{ "company": p, "amount": "1375000" }], "reason": "Sales left out",
                          "aware_on": "2026-12-01" });
    let vd = ceo.ok("POST", &format!("{report}/disclosures?preview=true"), Some(preview)).await;
    assert_eq!(vd["rd_overused"], json!([{ "period_start": "2026-02-01", "amount": "90000.00" }]), "{}", vd["after"]);
}

/// The same through a Tax Period left unfiled between: January claims the credit, February is not filed, and the
/// transitional period from March to August (a changed financial year) is filed using it. A disclosure of January that
/// uses the credit itself lists that later return, worked out through February.
#[tokio::test]
async fn a_group_disclosure_finds_the_rd_credit_used_after_an_unfiled_period() {
    let Some((mut ceo, db)) = owner("ctg-rd-gap").await else { return };
    let p = company(&mut ceo, "Falcon Labs LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for cid in [&p, &s] {
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 2 });
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(calendar)).await;
        sqlx::query(
            "UPDATE companies SET ct_first_period_start = '2026-01-01', ct_first_period_end = '2026-01-31', \
             ct_year_end_month = 8, ct_transitions = '[{\"start\":\"2026-03-01\",\"end\":\"2026-08-31\"}]' \
             WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    let base = format!("/api/companies/{p}");
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-01-01" } });
    let pid = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    let claim = json!({ "adjustments": {}, "ct": { "audited": true, "rd": { "staff": "2", "projects": [{ "project_id": pid, "consumables": "600000" }] } } });
    ceo.ok("PUT", &format!("{base}/filings/ct/2026-01-01"), Some(claim)).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-03-15", "1010", "4000", "1375000"))).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Labs", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2026-01-01", "ownership": { s.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2026-01-01", "filed_on": "2026-11-02" }))).await;
    let r = ceo.ok("GET", &format!("{report}?start=2026-03-01"), None).await;
    assert_eq!(
        (r["period"]["end"].as_str(), r["result"]["rd"]["used"].as_str(), r["result"]["payable"].as_str()),
        (Some("2026-08-31"), Some("90000.00"), Some("0.00")),
        "{}",
        r["result"]
    );
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2026-03-01", "filed_on": "2026-11-30" }))).await;
    let feb = ceo.ok("GET", &format!("{report}?start=2026-02-01"), None).await;
    assert_eq!((feb["period"]["end"].as_str(), feb["filed"].is_null()), (Some("2026-02-28"), true), "{feb}");
    let preview = json!({ "start": "2026-01-01", "rows": [{ "company": p, "amount": "1375000" }], "reason": "Sales left out",
                          "aware_on": "2026-12-01" });
    let vd = ceo.ok("POST", &format!("{report}/disclosures?preview=true"), Some(preview)).await;
    assert_eq!(vd["rd_overused"], json!([{ "period_start": "2026-03-01", "amount": "90000.00" }]), "{}", vd["after"]);
}

/// A purchase of `net` (5% VAT) from `supplier` (`trn`), used for `use_` (`taxable`, `exempt`, `residual`), a bill
/// due on `due` when given: its id.
async fn bought(
    b: &mut Browser,
    cid: &str,
    (date, due): (&str, Option<&str>),
    (supplier, trn): (&str, &str),
    net: &str,
    use_: &str,
) -> String {
    let vat = (net.parse::<rust_decimal::Decimal>().unwrap() * rust_decimal::Decimal::new(5, 2)).round_dp(2);
    let body = json!({ "date": date, "supplier_name": supplier, "supplier_trn": trn, "supplier_country": "AE",
        "description": "Purchase", "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat.to_string(),
        "treatment": "standard", "recoverable_percent": "100", "attribution": use_, "document_number": format!("{trn}-{date}"),
        "due_date": due });
    b.ok("POST", &format!("/api/companies/{cid}/expenses"), Some(body)).await["id"].as_str().unwrap().to_string()
}

/// A VAT group ends with its representative on 30 September 2025: the group is deregistered (Executive Regulation Art.
/// 11(1)(d)), so its last tax year ends that day (Art. 55(4)(a)) and its final return washes it up with every member's
/// purchases: the subsidiary's 100 recovered in full in Q2 and 300 recovered at 0% in Q3, 50% for the year, 100 more.
/// The subsidiary keeps its share and its books post it that day; neither company's own next return reports it again.
#[tokio::test]
async fn a_group_that_ends_washes_its_last_year_up_in_its_final_return() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vge-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon Homes LLC", "100765432100003").await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let ends = registration(
        &a,
        &[(&a, "2025-04-01", Some("2025-09-30"), false), (&c, "2025-04-01", Some("2025-09-30"), false)],
    );
    b.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(ends)).await;
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let gulf = ("Gulf Supplies LLC", "100999888700003");
    bought(&mut b, &a, ("2025-04-10", None), gulf, "2000", "taxable").await;
    bought(&mut b, &c, ("2025-05-10", None), gulf, "2000", "residual").await;
    bought(&mut b, &a, ("2025-07-10", None), gulf, "2000", "exempt").await;
    bought(&mut b, &c, ("2025-08-10", None), gulf, "6000", "residual").await;
    let d = |v: &Value| {
        v.as_str().unwrap_or_default().parse::<rust_decimal::Decimal>().unwrap_or_default().normalize().to_string()
    };
    let q3 = format!("/api/companies/{a}/filings/vat/2025-07-01");
    let r = b.ok("GET", &q3, None).await;
    let annual = &r["vat"]["recovery"]["annual"];
    assert_eq!(
        (d(&annual["adjustment"]), annual["year_end"].as_str()),
        ("100".into(), Some("2025-09-30")),
        "{}",
        r["vat"]["recovery"]
    );
    assert_eq!(r["vat_accounts"]["ok"], true, "{}", r["vat_accounts"]);
    file(&mut b, &q3, "2025-10-20").await;
    let gl = format!("/api/companies/{c}/ledger/reports/general-ledger?account=7260&from=2025-09-30&to=2025-09-30");
    let posted = b.ok("GET", &gl, None).await;
    let washed = posted["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["memo"].as_str().unwrap().contains("annual adjustment (VAT group)"));
    assert_eq!(washed.map(|l| d(&l["credit"])).as_deref(), Some("100"), "{posted}");
    for cid in [&a, &c] {
        let own = b.ok("GET", &format!("/api/companies/{cid}/filings/vat/2025-10-01"), None).await;
        assert!(own["vat"]["recovery"]["annual"].is_null(), "{}", own["vat"]["recovery"]);
        assert_eq!(own["vat_accounts"]["ok"], true, "{}", own["vat_accounts"]);
    }
    // An error of the group's return, found once the group ended: no return of the group is left, so it is disclosed
    // (Tax Procedures Executive Regulation Art. 10(1)(b)(2)), whatever the representative files on its own; the
    // disclosure names the group's TRN.
    let rows = json!([{ "box": "1b", "amount": "10000", "vat": "500", "note": "A sale left out" }]);
    let body = json!({ "rows": rows, "reason": "A sale left out", "aware_on": "2026-11-02" });
    let vd = b.ok("POST", &format!("{q3}/disclosures"), Some(body)).await;
    assert_eq!((vd["difference"].as_str(), vd["route"].as_str()), (Some("500.00"), Some("required")), "{vd}");
    // Never in the representative's own return (the group was another taxable person), nor its own error in the group's.
    for (ret, corrected) in [("2025-10-01", "2025-07-01"), ("2025-04-01", "2025-01-01")] {
        let row = json!({ "corrections": [{ "period": corrected, "box": "1b", "amount": "10000", "vat": "500", "note": "Left out" }] });
        let f = refused(&mut b, &format!("/api/companies/{a}/filings/vat/{ret}"), row).await;
        assert_eq!(f["corrections.0.period"], "other_taxable_person", "{ret}");
    }
    let export = format!("/api/companies/{a}/disclosures/{}/export?format=json", vd["id"].as_str().unwrap());
    let sealed = b.ok("GET", &export, None).await;
    assert_eq!(sealed["taxpayer"]["trn"], "100444444400003", "{}", sealed["taxpayer"]);
}

/// One member's days in its VAT group, from joining to leaving, both on days the FTA set within a quarter (Executive
/// Regulation Art. 11(2)(b)), with its own returns of the other days filed before and after the group's, and its copy
/// restored from a backup:
/// - its own return of 1 to 15 July says it reports those days; filed first, it holds no input tax change of the
///   group's days, so the group's Q3 return takes back on 1 August the 25 its own Q1 recovered of a bill unpaid six
///   months (Art. 54(2));
/// - the group's Q3 return corrects Trading's Q2: the audit file of the days East was in has the correction, once;
/// - the group is one taxable person for supplier checks (FTA Decision 13/2026 Art. 6(2)): Trading's 101,000 from Echo
///   in May count for East's purchase in the group, East's own 120,000 from Delta in June (before it joined) do not;
///   once approved, East's own screen counts the group's 12 months before its days too, also restored;
/// - its own return of 16 November to 31 December says those days, in its calendar and the export, and recovers again
///   the 25 when the bill is paid (the group's 1 August is no day its own filed return reported).
#[tokio::test]
async fn a_members_group_days_from_joining_to_leaving() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgd-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let east = format!("/api/companies/{c}");
    let (gulf, echo, delta) = (
        ("Gulf Supplies LLC", "100999888700003"),
        ("Echo Trading", "100000000005003"),
        ("Delta Supplies", "100000000006003"),
    );
    // On its own, East makes exempt supplies too: Q1's 100 taxable and 100 exempt input tax recover 25 of its bill's 50.
    b.ok("PUT", &format!("{east}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    bought(&mut b, &c, ("2026-01-10", None), gulf, "2000", "taxable").await;
    bought(&mut b, &c, ("2026-01-11", None), gulf, "2000", "exempt").await;
    let bill = bought(&mut b, &c, ("2026-01-05", Some("2026-01-31")), gulf, "1000", "residual").await;
    bought(&mut b, &c, ("2026-06-01", None), delta, "120000", "taxable").await;
    bought(&mut b, &a, ("2026-05-01", None), echo, "101000", "taxable").await;
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(tax_settings(true))).await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let path = format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap());
    let joins =
        |left: Option<&str>| registration(&a, &[(&a, "2025-04-01", None, false), (&c, "2026-07-16", left, true)]);
    b.ok("PUT", &path, Some(joins(None))).await;

    let own_q3 = format!("{east}/filings/vat/2026-07-01");
    let r = b.ok("GET", &own_q3, None).await;
    assert_eq!((r["reporting_start"].as_str(), r["reporting_end"].as_str()), (Some("2026-07-01"), Some("2026-07-15")));
    file(&mut b, &own_q3, "2026-10-10").await;
    let q3 = format!("/api/companies/{a}/filings/vat/2026-07-01");
    let fix = json!([{ "period": "2026-04-01", "box": "1b", "amount": "1000", "vat": "50", "note": "Invoice left out of the return" }]);
    b.ok("PUT", &q3, Some(json!({ "adjustments": {}, "corrections": fix }))).await;
    let r = b.ok("GET", &q3, None).await;
    assert_eq!(r["vat"]["input_vat"]["box9"], "-25.00", "{}", r["vat"]["input_vat"]);
    file(&mut b, &q3, "2026-10-20").await;
    for (from, to, rows) in [("2026-07-01", "2026-07-15", 0), ("2026-07-16", "2026-09-30", 1)] {
        let faf = b.ok("GET", &format!("/api/companies/{a}/faf?from={from}&to={to}"), None).await;
        assert_eq!(faf["content"].as_str().unwrap().matches(",1000.00,50.00,OA,").count(), rows, "{from}");
    }

    b.ok("PUT", &path, Some(joins(Some("2026-11-15")))).await;
    let p1 = bought(&mut b, &c, ("2026-11-01", None), echo, "5000", "taxable").await;
    let p2 = bought(&mut b, &c, ("2026-11-02", None), delta, "9000", "taxable").await;
    // Trading buys from Foxtrot after East left: the group's supplies from it over the 12 months after East's purchase
    // of 3 November count both (Decision 13/2026 Art. 6(2)).
    let foxtrot = ("Foxtrot Supplies", "100000000007003");
    let p3 = bought(&mut b, &c, ("2026-11-03", None), foxtrot, "4000", "taxable").await;
    bought(&mut b, &a, ("2026-12-01", None), foxtrot, "5000", "taxable").await;
    let q4 = format!("/api/companies/{a}/filings/vat/2026-10-01");
    let r = b.ok("GET", &q4, None).await;
    let unverified =
        r["checks"].as_array().unwrap().iter().find(|x| x["code"] == "input_tax_supplier_unverified").cloned();
    let refs: Vec<&str> =
        unverified.iter().flat_map(|x| x["refs"].as_array().unwrap()).filter_map(Value::as_str).collect();
    assert_eq!(refs, [p1.as_str()], "{}", r["checks"]);
    assert_eq!(r["deferred_input_tax"], "250.00");
    file(&mut b, &q4, "2027-01-20").await;
    let need = |v: &Value| (v["need"].as_str().unwrap().to_string(), v["previous"].as_str().unwrap().to_string());
    let state = format!("{east}/expenses/{p1}/verification");
    assert_eq!(need(&b.ok("GET", &state, None).await), ("standard".into(), "101000.00".into()));
    assert_eq!(need(&b.ok("GET", &format!("{east}/expenses/{p2}/verification"), None).await).0, "none");
    let forward = b.ok("GET", &format!("{east}/expenses/{p3}/verification"), None).await;
    assert_eq!(forward["next"], "9000.00", "{forward}");

    // Paid on 1 December, after it left: its own return recovers again the 25 the group took back, its filed return of
    // 1 to 15 July (which never held 1 August) notwithstanding.
    let paid = json!({ "date": "2026-12-01", "amount": "1050", "method": "bank_transfer" });
    b.ok("POST", &format!("{east}/expenses/{bill}/payments"), Some(paid)).await;
    let own_q4 = format!("{east}/filings/vat/2026-10-01");
    let r = b.ok("GET", &own_q4, None).await;
    assert_eq!((r["reporting_start"].as_str(), r["reporting_end"].as_str()), (Some("2026-11-16"), Some("2026-12-31")));
    assert_eq!(r["vat"]["input_vat"]["box9"], "25.00", "{}", r["vat"]["input_vat"]);
    let calendar = b.ok("GET", &format!("{east}/filings"), None).await;
    let listed =
        calendar["vat"].as_array().unwrap().iter().find(|p| p["period_start"] == "2026-10-01").cloned().unwrap();
    assert_eq!(listed["reporting_start"], "2026-11-16", "{listed}");
    let export = b.ok("GET", &format!("{own_q4}/export?format=json"), None).await;
    assert_eq!(
        (export["period"]["start"].as_str(), export["period"]["end"].as_str()),
        (Some("2026-11-16"), Some("2026-12-31"))
    );

    // Its copy, restored without the registration, still counts the group's purchases for its days in it.
    let copy = company(&mut b, "Falcon East Copy LLC", "100765432100003").await;
    common::backup_into(&mut b, &east, &format!("/api/companies/{copy}"), PW).await;
    // Its filed return of 1 to 15 July still says those days, without the registration.
    let calendar = b.ok("GET", &format!("/api/companies/{copy}/filings"), None).await;
    let july = calendar["vat"].as_array().unwrap().iter().find(|p| p["period_start"] == "2026-07-01").cloned().unwrap();
    assert_eq!(july["reporting_end"], "2026-07-15", "{july}");
    let r = b.ok("GET", &format!("/api/companies/{copy}/filings/vat/2026-07-01"), None).await;
    assert_eq!((r["reporting_start"].as_str(), r["reporting_end"].as_str()), (Some("2026-07-01"), Some("2026-07-15")));
    let account = b.ok("GET", &format!("/api/companies/{copy}/tax-account"), None).await;
    let assessed =
        account["obligations"].as_array().unwrap().iter().find(|o| o["period_start"] == "2026-07-01").unwrap();
    assert_eq!(assessed["period_end"], "2026-07-15");
    let body = json!({"rows":[{"box":"1b","amount":"2000","vat":"100"}],
        "reason":"A local sale was left out", "aware_on":"2026-11-02", "book_to":"7900"});
    let vd = b.ok("POST", &format!("/api/companies/{copy}/filings/vat/2026-07-01/disclosures"), Some(body)).await;
    assert_eq!(vd["period_end"], "2026-07-15");
    // A restored purchase has an id of its own: found by its number.
    let listed = b.ok("GET", &format!("/api/companies/{copy}/expenses"), None).await;
    let rows = listed.as_array().or_else(|| listed["items"].as_array()).cloned().unwrap_or_default();
    let copied = |number: &str| -> String {
        let e = rows.iter().find(|e| e["document_number"] == number).unwrap_or_else(|| panic!("{number}: {listed}"));
        e["id"].as_str().unwrap().to_string()
    };
    let (p1_copy, bill_copy) = (copied("100000000005003-2026-11-01"), copied("100999888700003-2026-01-05"));
    let restored = b.ok("GET", &format!("/api/companies/{copy}/expenses/{p1_copy}/verification"), None).await;
    assert_eq!(need(&restored), ("standard".into(), "101000.00".into()));
    let p3_copy = copied("100000000007003-2026-11-03");
    let restored = b.ok("GET", &format!("/api/companies/{copy}/expenses/{p3_copy}/verification"), None).await;
    assert_eq!(restored["next"], "9000.00", "{restored}");
    // And the bill's 25 taken back on 1 August and recovered again on 1 December, as its own screen showed.
    for (cid, bill) in [(&c, &bill), (&copy, &bill_copy)] {
        let e = b.ok("GET", &format!("/api/companies/{cid}/expenses/{bill}"), None).await;
        let box9: Vec<&str> =
            e["input_vat_changes"].as_array().unwrap().iter().filter_map(|x| x["box9"].as_str()).collect();
        assert_eq!(box9, ["-25.00", "25.00"], "{cid}: {}", e["input_vat_changes"]);
    }
}

/// A member's capital assets scheme years in its VAT group are the group's (Executive Regulation Art. 12(1)(g), 58): its
/// own books hold none of them, yet once the group's return that adjusted one is filed, changing that year's use is
/// refused like any scheme entry in a filed period. Year 2 (April 2025 to March 2026) of Falcon Homes' works, used for
/// exempt supplies, is in the group's return from 1 April 2026 (-60,000).
#[tokio::test]
async fn a_members_scheme_year_in_a_filed_group_return_keeps_its_use() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgs-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon Homes LLC", "100765432100003").await;
    vat_group(&mut b, &a, &c, "2025-04-01").await;
    let scheme = |year_2: &str| json!({ "input_tax": "300000", "initial_percent": "100", "uses": [{ "year": 2, "attribution": year_2 }] });
    let works = |scheme: Value| {
        json!({ "name": "Works", "acquired": "2024-05-10", "cost": "6000000", "residual": "6000000",
        "useful_life_months": 120, "paid_from": "1010", "capital_scheme": scheme })
    };
    let id =
        b.ok("POST", &format!("/api/companies/{c}/ledger/fixed-assets"), Some(works(scheme("exempt")))).await["id"]
            .as_str()
            .unwrap()
            .to_string();
    let q2 = format!("/api/companies/{a}/filings/vat/2026-04-01");
    let r = b.ok("GET", &q2, None).await;
    let capital = &r["vat"]["recovery"]["capital_assets"];
    assert_eq!(capital[0]["adjustment"], "-60000.00", "{capital}");
    for (q, filed) in [("2025-04-01", "2025-07-20"), ("2025-07-01", "2025-10-20"), ("2025-10-01", "2026-01-20")] {
        file(&mut b, &format!("/api/companies/{a}/filings/vat/{q}"), filed).await;
    }
    file(&mut b, &format!("/api/companies/{a}/filings/vat/2026-01-01"), "2026-04-20").await;
    file(&mut b, &q2, "2026-07-20").await;
    let asset = format!("/api/companies/{c}/ledger/fixed-assets/{id}");
    // Nor used for both: the group's percentage (its owner's own, with no purchases, is the exempt use's 0%).
    for use_ in ["taxable", "residual"] {
        let (status, err) = b.call("PUT", &asset, Some(works(scheme(use_)))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{use_}: {err}");
    }
    // Restored without the registration, its days in the group filed (`vat_group_periods`) keep the year the group's.
    let copy = company(&mut b, "Falcon Homes Copy LLC", "100765432100003").await;
    common::backup_into(&mut b, &format!("/api/companies/{c}"), &format!("/api/companies/{copy}"), PW).await;
    let listed = b.ok("GET", &format!("/api/companies/{copy}/ledger/fixed-assets"), None).await;
    let rows = listed.as_array().or_else(|| listed["items"].as_array()).cloned().unwrap_or_default();
    let restored = rows.iter().find(|x| x["name"] == "Works").unwrap_or_else(|| panic!("{listed}"));
    let restored = format!("/api/companies/{copy}/ledger/fixed-assets/{}", restored["id"].as_str().unwrap());
    for use_ in ["taxable", "residual"] {
        let (status, err) = b.call("PUT", &restored, Some(works(scheme(use_)))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{use_}: {err}");
    }
    // Year 3 is not reported yet: its use may still change.
    let later = json!({ "input_tax": "300000", "initial_percent": "100",
        "uses": [{ "year": 2, "attribution": "exempt" }, { "year": 3, "attribution": "taxable" }] });
    b.ok("PUT", &asset, Some(works(later))).await;
}

/// A receiver corrects what it received from one transferor (Art. 38; return schedule 17.2): R's 1,000,000 of 2025 income
/// receives 300,000 from A and then 300,000 from B (taxed 2,250 on 400,000). Each row names the transfer it reduces, at
/// most what is left of it; the lines and the losses received follow the rows, not the order of the transfers. Once a
/// disclosure took 200,000 off A's, the next one can take at most the 100,000 left.
#[tokio::test]
async fn a_receivers_correction_reduces_the_transfer_it_names() {
    let Some((mut ceo, _)) = owner("ctg-lt-donor").await else { return };
    let a = company(&mut ceo, "Falcon Ventures LLC", "100234234200003").await;
    let b = company(&mut ceo, "Falcon Labs LLC", "100456456400003").await;
    let r = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for (cid, entry) in [
        (&a, journal("2024-06-30", "6300", "1010", "300000")),
        (&b, journal("2024-06-30", "6300", "1010", "300000")),
        (&r, journal("2025-03-31", "1010", "4000", "1000000")),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(entry)).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [a, b, r] }))).await;
    for from in [&a, &b] {
        let transfer = json!({ "from": from, "to": r, "period_start": "2025-01-01", "amount": "300000",
                               "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true });
        ceo.ok("PUT", &format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap()), Some(transfer)).await;
    }
    let rct = format!("/api/companies/{r}/filings/ct/2025-01-01");
    assert_eq!(ceo.ok("GET", &rct, None).await["ct"]["tax_due"], "2250.00");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{rct}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{rct}/approve"), None).await;
    ceo.ok("POST", &format!("{rct}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-06-30" }))).await;
    let row = |company: &str, amount: &str| json!({ "box": "losses_received", "amount": amount, "company": company });
    let body = |rows: Vec<Value>| json!({ "rows": rows, "reason": "The transferor's disclosure gave less", "aware_on": "2026-12-01" });
    let line = |vd: &Value, company: &str| {
        let lines = vd["after"]["loss_transfers"]["lines"].as_array().unwrap();
        lines.iter().find(|l| l["company"] == company).unwrap()["amount"].as_str().unwrap().to_string()
    };
    // Rows, then A's and B's lines and the tax: 400,000 received of 600,000 leaves 600,000 taxed 20,250.
    let cases = [
        (vec![row(&a, "-200000")], ("100000.00", "300000.00", "20250.00")),
        (vec![row(&b, "-100000")], ("300000.00", "200000.00", "11250.00")),
        (vec![row(&a, "-100000"), row(&a, "-100000")], ("100000.00", "300000.00", "20250.00")),
        (vec![row(&a, "-300000"), row(&b, "-300000")], ("0.00", "0.00", "56250.00")),
    ];
    let mut drafts = Vec::new();
    for (rows, (la, lb, tax)) in cases {
        let vd = ceo.ok("POST", &format!("{rct}/disclosures"), Some(body(rows.clone()))).await;
        assert_eq!((line(&vd, &a), line(&vd, &b)), (la.to_string(), lb.to_string()), "{rows:?}");
        assert_eq!(vd["after"]["tax_due"], tax, "{rows:?}: {}", vd["after"]);
        drafts.push(format!("/api/companies/{r}/disclosures/{}", vd["id"].as_str().unwrap()));
    }
    let refused = [
        (json!({ "box": "losses_received", "amount": "-1" }), "rows.0.company", "required"),
        (row(&r, "-1"), "rows.0.company", "invalid"),
        (row(&a, "-300000.01"), "rows.0.amount", "out_of_range"),
        (row(&a, "1"), "rows.0.amount", "out_of_range"),
        (json!({ "box": "taxable_income", "amount": "1", "company": a }), "rows.0.company", "invalid"),
    ];
    for (row, field, code) in refused {
        let (status, err) = ceo.call("POST", &format!("{rct}/disclosures"), Some(body(vec![row.clone()]))).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{row}");
    }
    let (status, err) =
        ceo.call("POST", &format!("{rct}/disclosures"), Some(body(vec![row(&a, "-200000"), row(&a, "-100001")]))).await;
    assert_eq!(
        (status, err["fields"]["rows.1.amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    // The first one submitted: what is left of A's transfer is 100,000, and the third one, prepared before, takes
    // 200,000 off it: its figures moved, so it is approved again, and then refused when submitted.
    let sub = json!({ "reference": "VD-25", "submitted_on": "2026-12-01" });
    for path in [&drafts[0], &drafts[2]] {
        ceo.ok("POST", &format!("{path}/approve"), None).await;
    }
    assert_eq!(ceo.ok("POST", &format!("{}/submit", drafts[0]), Some(sub.clone())).await["status"], "submitted");
    let (status, err) = ceo.call("POST", &format!("{}/submit", drafts[2]), Some(sub.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("disclosure_changed")), "{err}");
    ceo.ok("POST", &format!("{}/approve", drafts[2]), None).await;
    let (status, err) = ceo.call("POST", &format!("{}/submit", drafts[2]), Some(sub)).await;
    assert_eq!(
        (status, err["fields"]["rows.1.amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let (status, err) = ceo.call("POST", &format!("{rct}/disclosures"), Some(body(vec![row(&a, "-100000.01")]))).await;
    assert_eq!(
        (status, err["fields"]["rows.0.amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let vd = ceo.ok("POST", &format!("{rct}/disclosures"), Some(body(vec![row(&a, "-100000")]))).await;
    assert_eq!((line(&vd, &a), line(&vd, &b)), ("0.00".to_string(), "300000.00".to_string()));
    // A draft changed to name another company is refused as well.
    let path = format!("/api/companies/{r}/disclosures/{}", vd["id"].as_str().unwrap());
    let (status, err) = ceo.call("PUT", &path, Some(body(vec![row(&r, "-1")]))).await;
    assert_eq!((status, err["fields"]["rows.0.company"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    // A second receiver takes off at most the 50,000 it received from B, and what it received unused is never below
    // nothing. It cannot elect Small Business Relief with a transfer received (Art. 21(2)).
    let s = company(&mut ceo, "Falcon Kitchens LLC", "100567567500003").await;
    let books = |cid: &str| format!("/api/companies/{cid}/ledger/journals");
    ceo.ok("POST", &books(&b), Some(journal("2024-07-31", "6300", "1010", "50000"))).await;
    ceo.ok("POST", &books(&s), Some(journal("2025-03-31", "1010", "4000", "1000000"))).await;
    ceo.ok(
        "PUT",
        &format!("/api/groups/{}", g["id"].as_str().unwrap()),
        Some(json!({ "name": "Falcon", "companies": [a, b, r, s] })),
    )
    .await;
    let transfer = json!({ "from": b, "to": s, "period_start": "2025-01-01", "amount": "50000", "ownership": "100",
                           "owner":"Holding","held_since":"2023-06-01","confirmed": true });
    ceo.ok("PUT", &format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap()), Some(transfer)).await;
    let sct = format!("/api/companies/{s}/filings/ct/2025-01-01");
    let (status, err) = ceo.call("PUT", &sct, Some(json!({ "sbr_elected": true, "adjustments": {}, "ct": {} }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("loss_transfer_under_sbr")), "{err}");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{sct}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{sct}/approve"), None).await;
    ceo.ok("POST", &format!("{sct}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-06-30" }))).await;
    let (status, err) = ceo.call("POST", &format!("{sct}/disclosures"), Some(body(vec![row(&b, "-100000")]))).await;
    assert_eq!(
        (status, err["fields"]["rows.0.amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "{err}"
    );
    let vd = ceo.ok("POST", &format!("{sct}/disclosures"), Some(body(vec![row(&b, "-50000")]))).await;
    let t = &vd["after"]["loss_transfers"];
    assert_eq!((t["received_unused"].as_str(), t["lines"][0]["amount"].as_str()), (Some("0.00"), Some("0.00")), "{t}");
}

/// The trial balance of company `cid` on `as_of` (accrual).
async fn trial_balance(b: &mut Browser, cid: &str, as_of: &str) -> Value {
    b.ok("GET", &format!("/api/companies/{cid}/ledger/reports/trial-balance?as_of={as_of}&basis=accrual"), None).await
        ["rows"]
        .clone()
}

/// A member's days in its VAT group are the same live and restored from a backup, before and after its own returns
/// (the registration is left out of a backup: docs/BACKUP.md). Falcon East (exempt supplies too) was in the group from 1
/// July to 15 November 2026, a day the FTA set (Executive Regulation Art. 11(2)(b)); the group filed Q3 and Q4:
/// - its own Q4 return reports 16 November to 31 December, its calendar says so and skips Q3, whose return is the
///   representative's (`409 vat_representative`);
/// - its books move Q4's residual input tax at its own days' 0% (its 2,000 exempt purchase of 20 November against none
///   taxable), not at the whole quarter's 50% (the group's days held its 2,000 taxable purchase of 5 October): 100;
/// - its tax years end the day before it joined and on its last day (Art. 55(4)(b)-(c)): its own Q2 2027 return washes
///   up the year from 16 November only;
/// - its filed Q4 return archived again holds the audit file of its days.
#[tokio::test]
async fn a_members_days_are_the_same_live_and_restored() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // Q4 2026 is filed in January 2027: a later filing clock (returns are filed once their period ended).
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgm-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let east = registration(&a, &[(&a, "2026-07-01", None, false), (&c, "2026-07-01", Some("2026-11-15"), true)]);
    b.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(east)).await;
    let gulf = ("Gulf Supplies LLC", "100999888700003");
    for (date, net, use_) in [
        ("2026-04-10", "2000", "taxable"),
        ("2026-05-10", "2000", "residual"),
        ("2026-08-02", "2000", "residual"),
        ("2026-10-05", "2000", "taxable"),
        ("2026-11-20", "2000", "exempt"),
        ("2026-12-05", "2000", "residual"),
        ("2027-01-10", "2000", "taxable"),
        ("2027-02-10", "2000", "residual"),
    ] {
        bought(&mut b, &c, (date, None), gulf, net, use_).await;
    }
    for (q, filed) in [("2026-07-01", "2026-10-20"), ("2026-10-01", "2027-01-20")] {
        file(&mut b, &format!("/api/companies/{a}/filings/vat/{q}"), filed).await;
    }
    // Restored before its own Q4 return is filed.
    let early = company(&mut b, "Falcon East Copy LLC", "100765432100003").await;
    common::backup_into(&mut b, &format!("/api/companies/{c}"), &format!("/api/companies/{early}"), PW).await;
    let d = |v: &Value| {
        v.as_str().unwrap_or_default().parse::<rust_decimal::Decimal>().unwrap_or_default().normalize().to_string()
    };
    for cid in [&c, &early] {
        let own = b.ok("GET", &format!("/api/companies/{cid}/filings/vat/2026-10-01"), None).await;
        assert_eq!(
            (own["reporting_start"].as_str(), own["reporting_end"].as_str()),
            (Some("2026-11-16"), Some("2026-12-31")),
            "{cid}"
        );
        let (status, err) = b.call("GET", &format!("/api/companies/{cid}/filings/vat/2026-07-01"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_representative")), "{cid}");
        let calendar = b.ok("GET", &format!("/api/companies/{cid}/filings"), None).await;
        let listed =
            |start: &str| calendar["vat"].as_array().unwrap().iter().find(|p| p["period_start"] == start).cloned();
        assert!(listed("2026-07-01").is_none(), "{cid}: {calendar}");
        assert_eq!(listed("2026-10-01").unwrap()["reporting_start"], "2026-11-16", "{cid}");
        let gl =
            format!("/api/companies/{cid}/ledger/reports/general-ledger?account=7260&from=2026-12-31&to=2026-12-31");
        let moved = b.ok("GET", &gl, None).await;
        let lines: Vec<(String, String)> = moved["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| (l["memo"].as_str().unwrap().to_string(), d(&l["debit"])))
            .collect();
        assert_eq!(lines, [("Residual input VAT not recovered (0%)".to_string(), "100".to_string())], "{cid}");
        let wash = b.ok("GET", &format!("/api/companies/{cid}/filings/vat/2027-04-01"), None).await;
        assert_eq!(wash["vat"]["recovery"]["annual"]["year_start"], "2026-11-16", "{cid}: {}", wash["vat"]["recovery"]);
    }
    for day in ["2026-09-30", "2026-12-31", "2027-03-31"] {
        assert_eq!(trial_balance(&mut b, &c, day).await, trial_balance(&mut b, &early, day).await, "{day}");
    }
    // Restored after its own Q4 return was filed: archived again, the audit file of its days.
    file(&mut b, &format!("/api/companies/{c}/filings/vat/2026-10-01"), "2027-01-25").await;
    let late = company(&mut b, "Falcon East Second Copy LLC", "100765432100003").await;
    common::backup_into(&mut b, &format!("/api/companies/{c}"), &format!("/api/companies/{late}"), PW).await;
    for cid in [&c, &late] {
        let listing = b.ok("POST", &format!("/api/companies/{cid}/filings/vat/2026-10-01/archive"), None).await;
        let text = listing.to_string();
        assert!(text.contains("FAF_2026-11-16_2026-12-31") && !text.contains("FAF_2026-10-01"), "{cid}: {listing}");
        let wash = b.ok("GET", &format!("/api/companies/{cid}/filings/vat/2027-04-01"), None).await;
        assert_eq!(wash["vat"]["recovery"]["annual"]["year_start"], "2026-11-16", "{cid}");
    }
    assert_eq!(trial_balance(&mut b, &c, "2027-03-31").await, trial_balance(&mut b, &late, "2027-03-31").await);
}

/// A member restored from a backup and registered in a group again from the first period not filed (docs/BACKUP.md)
/// keeps what its group's filed returns gave it: the residual input tax the group recovered of its Q3 purchases and
/// the 600 the group's Q4 return deferred until its supplier is verified (FTA Decision 13/2026) stay in its books, also
/// in a backup of it made after, though no return of its new registration gave them.
#[tokio::test]
async fn a_member_registered_again_after_a_restore_keeps_its_groups_returns() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // Q4 2026 is filed in January 2027: a later filing clock (returns are filed once their period ended).
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vgr2-{}@falcon.ae", uuid::Uuid::now_v7()), PW).await;
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    b.ok("PUT", &format!("/api/companies/{a}/tax-settings"), Some(tax_settings(true))).await;
    b.ok("PUT", &format!("/api/companies/{c}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[a,c]}))).await;
    let reg = registration(&a, &[(&a, "2026-07-01", None, false), (&c, "2026-07-01", None, false)]);
    b.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(reg)).await;
    let gulf = ("Gulf Supplies LLC", "100999888700003");
    bought(&mut b, &a, ("2026-07-10", None), gulf, "2000", "taxable").await;
    bought(&mut b, &c, ("2026-07-11", None), gulf, "2000", "exempt").await;
    bought(&mut b, &c, ("2026-08-02", None), gulf, "4000", "residual").await;
    // Bought from a supplier not verified: the group's Q4 return defers its 600.
    bought(&mut b, &c, ("2026-10-05", None), ("Echo Trading", "100000000005003"), "12000", "taxable").await;
    for (q, filed) in [("2026-07-01", "2026-10-20"), ("2026-10-01", "2027-01-20")] {
        file(&mut b, &format!("/api/companies/{a}/filings/vat/{q}"), filed).await;
    }
    let again = company(&mut b, "Falcon East Restored LLC", "100765432100003").await;
    common::backup_into(&mut b, &format!("/api/companies/{c}"), &format!("/api/companies/{again}"), PW).await;
    let north = company(&mut b, "Falcon North LLC", "100777888900003").await;
    let g2 = b.ok("POST", "/api/groups", Some(json!({"name":"North","companies":[north, again]}))).await;
    let reg = registration(&north, &[(&north, "2027-01-01", None, false), (&again, "2027-01-01", None, false)]);
    b.ok("PUT", &format!("/api/groups/{}/vat-group", g2["id"].as_str().unwrap()), Some(reg)).await;
    let suspended = |rows: &Value| {
        let row = rows.as_array().unwrap().iter().find(|r| r["code"] == "1310").cloned().unwrap_or_default();
        let n = |v: &Value| v.as_str().unwrap_or("0").parse::<rust_decimal::Decimal>().unwrap();
        format!("{:.2}", n(&row["debit"]) - n(&row["credit"]))
    };
    for day in ["2026-09-30", "2026-12-31"] {
        let live = trial_balance(&mut b, &c, day).await;
        assert_eq!(live, trial_balance(&mut b, &again, day).await, "{day}");
    }
    assert_eq!(suspended(&trial_balance(&mut b, &again, "2026-12-31").await), "600.00");
    // Its group days stay the representative's (`vat_group_periods`).
    let (status, err) = b.call("GET", &format!("/api/companies/{again}/filings/vat/2026-10-01"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("vat_representative")));
    // A backup made after the registration again brings them too.
    let third = company(&mut b, "Falcon East Third LLC", "100765432100003").await;
    common::backup_into(&mut b, &format!("/api/companies/{again}"), &format!("/api/companies/{third}"), PW).await;
    assert_eq!(trial_balance(&mut b, &third, "2026-12-31").await, trial_balance(&mut b, &c, "2026-12-31").await);
}

#[tokio::test]
async fn small_business_relief_and_loss_transfers_are_mutually_exclusive() {
    let Some((mut b, _)) = owner("ct-sbr-transfers").await else { return };
    let donor = company(&mut b, "Falcon Ventures LLC", "100234234200003").await;
    let receiver = company(&mut b, "Falcon Services LLC", "100345345300003").await;
    spend(&mut b, &donor, "2025-03-01", "600000", "Supplier", None).await;
    let c = customer(&mut b, &receiver, "Oasis LLC", "100999888700003").await;
    sell(&mut b, &receiver, &c, "2026-03-01", &[("S", "1000000")]).await;
    let group = b.ok("POST", "/api/groups", Some(json!({"name":"Falcon","companies":[donor,receiver]}))).await;
    let url = format!("/api/groups/{}/loss-transfers", group["id"].as_str().unwrap());
    let transfer = |amount: &str| json!({"from":donor,"to":receiver,"period_start":"2026-01-01","amount":amount,"ownership":"100","owner":"Holding","held_since":"2023-06-01","confirmed":true});
    let ct = |id: &str| format!("/api/companies/{id}/filings/ct/2026-01-01");
    let relief = |elect| json!({"sbr_elected":elect});
    b.ok("PUT", &url, Some(transfer("600000"))).await;
    for id in [&donor, &receiver] {
        let (status, error) = b.call("PUT", &ct(id), Some(relief(true))).await;
        assert_eq!((status.as_u16(), error["error"].as_str()), (409, Some("loss_transfer_under_sbr")));
    }
    assert_eq!(b.ok("GET", &ct(&donor), None).await["ct"]["losses"]["carried_forward"], "0.00");
    assert_eq!(b.ok("GET", &ct(&receiver), None).await["ct"]["tax_due"], "2250.00");
    b.ok("PUT", &url, Some(transfer("0"))).await;
    for id in [&donor, &receiver] {
        b.ok("PUT", &ct(id), Some(relief(true))).await;
        let (status, error) = b.call("PUT", &url, Some(transfer("600000"))).await;
        assert_eq!((status.as_u16(), error["error"].as_str()), (409, Some("loss_transfer_under_sbr")));
        b.ok("PUT", &ct(id), Some(relief(false))).await;
    }
    b.ok("PUT", &url, Some(transfer("600000"))).await;
    let profile = format!("/api/companies/{donor}/ct-profile");
    b.ok("PUT", &profile, Some(json!({"resident":false}))).await;
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{}/confirm", ct(&receiver)), Some(json!({"item":item}))).await;
    }
    let approve = format!("{}/approve", ct(&receiver));
    let (status, error) = b.call("POST", &approve, None).await;
    assert_eq!((status.as_u16(), error["error"].as_str()), (409, Some("loss_transfer_changed")));
    b.ok("PUT", &profile, Some(json!({"resident":true}))).await;
    b.ok("POST", &approve, None).await;
}

async fn tax_group_pair(b: &mut Browser, start: &str, pre: &str) -> (String, String, String) {
    let p = company(b, "Falcon Holding LLC", "100123456700003").await;
    let s = company(b, "Falcon Services LLC", "100345345300003").await;
    let g = b.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": start, "ownership": { s.clone(): "100" },
        "pre_grouping_losses": { s.clone(): pre } });
    b.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    (p, s, format!("/api/groups/{gid}/corporate-tax"))
}

async fn transfer_asset(
    b: &mut Browser,
    parent: &str,
    sub: &str,
    cost: &str,
    (price, vat): (&str, &str),
    life: u32,
    private: &str,
) {
    let base = format!("/api/companies/{parent}");
    let van=b.ok("POST",&format!("{base}/ledger/fixed-assets"),Some(json!({"name":"Van","acquired":"2025-01-01","cost":cost,"residual":cost,"useful_life_months":60,"paid_from":"1010"}))).await;
    sell_asset(b, parent, sub, &van, (price, vat), life, private, None).await;
}

/// Sells the seller's asset to the other member on 31 December 2025. The buyer's capital bill has the invoice's number
/// unless `number` is given. Returns the invoice and the bill.
#[allow(clippy::too_many_arguments)]
async fn sell_asset(
    b: &mut Browser,
    parent: &str,
    sub: &str,
    van: &Value,
    (price, vat): (&str, &str),
    life: u32,
    private: &str,
    number: Option<&str>,
) -> (Value, Value) {
    let buyer = customer(b, parent, "Falcon Services LLC", "100345345300003").await;
    let base = format!("/api/companies/{parent}");
    let draft=b.ok("POST",&format!("{base}/invoices"),Some(json!({"kind":"invoice","customer_id":buyer,"issue_date":"2025-12-31","currency":"AED","payment_means":"30",
        "lines":[{"asset_id":van["id"],"description":"Van","item_type":"G","hs_code":"870421","unit_code":"H87","quantity":"1","unit_price":price,"tax_category":"S"}]}))).await;
    let sale = b.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let base = format!("/api/companies/{sub}");
    b.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({"code":"7401","name":"Van depreciation","type":"expense"})),
    )
    .await;
    let class=b.ok("POST",&format!("{base}/ledger/asset-classes"),Some(json!({"name":"Vans","cost_account":"1500","accumulated_account":"1590","expense_account":"7401","method":"straight_line","useful_life_months":life}))).await;
    let bill=b.ok("POST",&format!("{base}/expenses"),Some(json!({"date":"2025-12-31","supplier_name":"Falcon Holding LLC","class_id":class["id"],"private_percent":private,"supplier_trn":"100123456700003","supplier_country":"AE",
        "document_number":number.map_or(sale["number"].clone(), Value::from),"description":"Van","category":"office","currency":"AED","net_amount":price,"vat_amount":vat,"treatment":"standard","recoverable_percent":"100",
        "due_date":"2026-01-31","capitalize":true,"useful_life_months":life}))).await;
    b.ok(
        "PUT",
        &format!("{base}/ledger/fixed-assets/{}", bill["id"].as_str().unwrap()),
        Some(json!({"in_use_from":"2026-01-01"})),
    )
    .await;
    (sale, bill)
}

/// The books of `company` up to the day before `from` are closed under the earlier ledger rules.
async fn ledger_rules(db: &sqlx::PgPool, company: &str, from: Option<&str>) {
    sqlx::query("UPDATE companies SET ledger_rules_from = $2::text::date, ledger_rules2_from = $2::text::date WHERE id = $1::text::uuid")
        .bind(company)
        .bind(from)
        .execute(db)
        .await
        .unwrap();
}

#[tokio::test]
async fn asset_before_group_entry() {
    let Some((mut b, _)) = owner("pre-group-asset").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2026-01-01", "0").await;
    transfer_asset(&mut b, &parent, &sub, "600000", ("600000", "30000"), 60, "0").await;
    book_member(&mut b, &parent, "2026-01-01", "1010", "4000", "1000000").await;
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    // 600,000 / 60 x 12 = 120,000. Only the excess over 375,000 bears 9%.
    assert_eq!(line(&r, &sub, "eliminated_costs").as_deref(), Some("0.00"));
    assert_eq!(r["result"]["accounting_income"], "880000.00", "{r}");
    assert_eq!(r["result"]["tax"], "45450.00");
    assert_eq!(r["mismatches"], json!([]));
    let pnl = r["schedule"]["profit_or_loss"].as_array().unwrap();
    assert_eq!(pnl.iter().find(|x| x["key"] == "net_profit").unwrap()["amount"], "880000.00");
}

#[tokio::test]
async fn group_asset_transfer() {
    let Some((mut b, db)) = owner("group-asset").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    let group = report.strip_suffix("/corporate-tax").unwrap();
    book_member(&mut b, &parent, "2025-01-01", "1010", "4000", "500000").await;
    transfer_asset(&mut b, &parent, &sub, "80000", ("100000", "5000"), 40, "10").await;
    // Neither, one or both members closed the sale's day under the earlier rules: the group's figures are the same.
    let closed = Some("2026-01-01");
    for (seller, buyer) in [(None, None), (closed, None), (None, closed), (closed, closed)] {
        ledger_rules(&db, &parent, seller).await;
        ledger_rules(&db, &sub, buyer).await;
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        assert_eq!(r["result"]["accounting_income"], "500000.00", "{r}");
        assert_eq!(r["result"]["tax"], "11250.00");
        assert_eq!(r["mismatches"], json!([]));
        let pnl = r["schedule"]["profit_or_loss"].as_array().unwrap();
        assert_eq!(pnl.iter().find(|x| x["key"] == "net_profit").unwrap()["amount"], "500000.00");
        let fp = r["schedule"]["financial_position"].as_array().unwrap();
        assert_eq!(fp.iter().find(|x| x["key"] == "ppe").unwrap()["amount"], "80000.00");
        let tb = b.ok("GET", &format!("{group}/report?kind=tb&to=2025-12-31"), None).await;
        let rows = tb["sections"][0]["lines"].as_array().unwrap();
        let value = |k: &str| {
            rows.iter()
                .find(|x| x["code"] == k)
                .map(|x| x["total"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap())
                .unwrap_or_default()
        };
        assert_eq!(value("1500"), rust_decimal::Decimal::from(80000));
        assert_eq!(value("IC"), rust_decimal::Decimal::ZERO);
        let next = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
        // Private use is 10% of the group's 24,000 annual charge.
        assert_eq!(line(&next, &sub, "add_backs").as_deref(), Some("2400.00"));
        let pl = b.ok("GET", &format!("{group}/report?kind=pl&from=2026-01-01&to=2026-01-31"), None).await;
        assert_eq!(
            pl["totals"].as_array().unwrap().iter().find(|x| x["key"] == "net_profit").unwrap()["total"],
            "-2000.00"
        );
    }
}

/// An asset sold inside the group and taken back: the group has it at what it cost the group, and nothing of the sale,
/// the buyer's write-off or the depreciation it charged in between is left in profit.
#[tokio::test]
async fn group_asset_returned() {
    let amount = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    for (number, day) in [(None, "2025-12-31"), (Some("OTHER-7"), "2025-12-31"), (None, "2026-03-31")] {
        let Some((mut b, _)) = owner("group-asset-back").await else { return };
        let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
        book_member(&mut b, &parent, "2025-01-01", "1010", "4000", "500000").await;
        let (seller, buyer) = (format!("/api/companies/{parent}"), format!("/api/companies/{sub}"));
        let van = json!({"name":"Van","acquired":"2025-01-01","cost":"80000","residual":"80000","useful_life_months":60,
            "paid_from":"1010"});
        let van = b.ok("POST", &format!("{seller}/ledger/fixed-assets"), Some(van)).await;
        let (sale, bill) = sell_asset(&mut b, &parent, &sub, &van, ("100000", "5000"), 40, "10", number).await;
        let note = format!("{seller}/invoices/{}/credit-note", sale["id"].as_str().unwrap());
        let mut note = b.ok("POST", &note, None).await;
        note["issue_date"] = json!(day);
        note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
        let path = format!("{seller}/invoices/{}", note["id"].as_str().unwrap());
        b.ok("PUT", &path, Some(note)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
        let credit = json!({"date":day,"supplier_name":"Falcon Holding LLC","supplier_trn":"100123456700003",
            "supplier_country":"AE","document_number":"CN-7","original_document":number.map_or(sale["number"].clone(), Value::from),
            "credit_note":true,"description":"Van returned","category":"office","currency":"AED","net_amount":"100000",
            "vat_amount":"5000","treatment":"standard","recoverable_percent":"100","due_date":"2026-04-30"});
        b.ok("POST", &format!("{buyer}/expenses"), Some(credit)).await;
        let asset = format!("{buyer}/ledger/fixed-assets/{}", bill["id"].as_str().unwrap());
        b.ok("PUT", &asset, Some(json!({"in_use_from":"2026-01-01","disposed":day,"proceeds":"0"}))).await;

        // The return's year and the year of the sale: 500,000 of outside income in 2025, nothing in 2026.
        for (year, income) in [("2025", 500000), ("2026", 0)] {
            let r = b.ok("GET", &format!("{report}?start={year}-01-01"), None).await;
            assert_eq!(amount(&r["result"]["accounting_income"]), income.into(), "{number:?} {day} {year}: {r}");
            assert_eq!(line(&r, &sub, "add_backs").as_deref(), Some("0.00"), "{number:?} {day} {year}");
        }
        let group = report.strip_suffix("/corporate-tax").unwrap();
        let tb = b.ok("GET", &format!("{group}/report?kind=tb&to={day}"), None).await;
        let rows = tb["sections"][0]["lines"].as_array().unwrap();
        let value = |k: &str| rows.iter().find(|x| x["code"] == k).map(|x| amount(&x["total"])).unwrap_or_default();
        assert_eq!(["1500", "1590", "IC"].map(value), [80000, 0, 0].map(Into::into), "{number:?} {day}: {tb}");
    }
}

/// The seller's loss inside the group is eliminated with its private-use share: 10% of 200,000.
#[tokio::test]
async fn group_asset_sold_at_a_loss_with_private_use() {
    let Some((mut b, _)) = owner("group-asset-private").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    book_member(&mut b, &parent, "2025-01-01", "1010", "4000", "500000").await;
    let base = format!("/api/companies/{parent}");
    let car = json!({"date":"2025-12-01","supplier_name":"Car dealer","supplier_country":"AE","description":"Car",
        "category":"office","currency":"AED","net_amount":"1000000","vat_amount":"0","treatment":"zero",
        "recoverable_percent":"100","private_percent":"10","capitalize":true,"useful_life_months":60});
    let car = b.ok("POST", &format!("{base}/expenses"), Some(car)).await;
    let asset = format!("{base}/ledger/fixed-assets/{}", car["id"].as_str().unwrap());
    b.ok("PUT", &asset, Some(json!({"in_use_from":"2026-01-01"}))).await;
    sell_asset(&mut b, &parent, &sub, &car, ("800000", "40000"), 60, "0", None).await;
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["accounting_income"], "500000.00", "{r}");
    assert_eq!(line(&r, &parent, "add_backs").as_deref(), Some("0.00"));
    assert_eq!(r["result"]["tax"], "11250.00");
}

#[tokio::test]
async fn group_asset_ebitda() {
    let Some((mut b, _)) = owner("group-asset-interest").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    transfer_asset(&mut b, &parent, &sub, "100000000", ("120000000", "6000000"), 120, "0").await;
    book_member(&mut b, &sub, "2026-01-01", "1010", "4000", "120000000").await;
    book_member(&mut b, &sub, "2026-02-01", "7150", "1010", "40000000").await;
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    // 120m less 40m interest and 10m depreciation on group cost. 30% of EBITDA allows 36m.
    assert_eq!(r["result"]["accounting_income"], "70000000.00", "{r}");
    assert_eq!(r["result"]["interest"]["ebitda"], "120000000.00");
    assert_eq!(r["result"]["interest"]["limit"], "36000000.00");
    assert_eq!(r["result"]["interest"]["disallowed"], "4000000.00");
    assert_eq!(r["result"]["tax"], "6626250.00");
}

/// The Parent's rent of 2026, AED 1,000,000 billed by its owner on 20 December 2025, is worth 600,000: the group's income
/// of 2025 stays 2,000,000 and that of 2026 is 2,000,000 - 1,000,000 + 400,000, before and after 2025 is filed.
#[tokio::test]
async fn a_members_excess_over_market_value_reaches_the_group_with_its_cost() {
    let Some((mut b, _)) = owner("group-excess").await else { return };
    let (parent, _, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    for day in ["2025-02-01", "2026-02-01"] {
        book_member(&mut b, &parent, day, "1010", "4000", "2000000").await;
    }
    let base = format!("/api/companies/{parent}");
    let rent = json!({ "date": "2025-12-20", "supplier_name": "Omar", "supplier_country": "AE", "description": "Rent",
                       "category": "rent", "currency": "AED", "net_amount": "1000000", "vat_amount": "0", "treatment": "zero",
                       "recoverable_percent": "100", "service_start": "2026-01-01", "service_end": "2026-12-31" });
    b.ok("POST", &format!("{base}/expenses"), Some(rent)).await;
    let tags = json!({ "parties": [{ "name": "Omar", "country": "AE", "basis": "owner", "connected_person": true }] });
    let tags = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(tags)).await;
    let party = tags["related_parties"][0]["id"].as_str().unwrap();
    let values = json!({ "tp_values": { format!("{party}:connected"): { "market_expenditure": "600000" } } });
    b.ok("PUT", &format!("{base}/filings/ct/2025-01-01/classification"), Some(values)).await;
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["taxable_income"], "2000000.00");
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(r["result"]["taxable_income"], "1400000.00");
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(r["result"]["taxable_income"], "1400000.00");
}

async fn book_member(b: &mut Browser, id: &str, day: &str, debit: &str, credit: &str, amount: &str) {
    b.ok("POST", &format!("/api/companies/{id}/ledger/journals"), Some(journal(day, debit, credit, amount))).await;
}

async fn corrected_member(b: &mut Browser, report: &str, company: &str, amount: &str) -> Value {
    let body = json!({"start":"2025-01-01","rows":[{"company":company,"amount":amount}],
        "reason":"Income correction","aware_on":"2026-11-20"});
    b.ok("POST", &format!("{report}/disclosures?preview=true"), Some(body)).await
}

/// CTGTGR1 example 31. The subsidiary's share of the disallowance increases
/// the income against which it can use its own pre-grouping loss.
#[tokio::test]
async fn group_interest_is_allocated_before_member_losses() {
    let Some((mut b, _)) = owner("group-nie").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "30000000").await;
    for (id, sales, dep) in [(&parent, "280000000", "150000000"), (&sub, "220000000", "100000000")] {
        book_member(&mut b, id, "2025-01-01", "1010", "4000", sales).await;
        book_member(&mut b, id, "2025-02-01", "7150", "1010", "100000000").await;
        book_member(&mut b, id, "2025-03-01", "7200", "1590", dep).await;
    }
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["interest"]["disallowed"], "50000000.00");
    assert_eq!(r["result"]["pre_grouping_used"], "30000000.00");
    assert_eq!(line(&r, &sub, "attributable_income").as_deref(), Some("45000000.00"));
    assert_eq!(r["result"]["tax"], "6266250.00");
    b.ok("POST", &format!("{report}/filed"), Some(json!({"start":"2025-01-01","filed_on":"2026-06-30"}))).await;
    // The parent's correction expands the limit, reducing T's share of the disallowance to 10m.
    let v = corrected_member(&mut b, &report, &parent, "100000000").await;
    assert_eq!(v["lines"][1]["attributable_income"], "30000000.00");
    assert_eq!(v["after"]["ct_result"]["pre_grouping_used"], "30000000.00");
    assert_eq!(v["after"]["tax_due"], "12566250.00");
    assert_eq!(b.ok("GET", &format!("{report}?start=2025-01-01"), None).await["result"]["tax"], "6266250.00");
}

#[tokio::test]
async fn bank_profit_is_outside_group_interest_ebitda() {
    let Some((mut b, _)) = owner("group-bank").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    b.ok("PUT", &format!("/api/companies/{parent}/ct-profile"), Some(json!({"bank_or_insurer":true}))).await;
    book_member(&mut b, &parent, "2025-01-01", "1010", "4000", "50000000").await;
    book_member(&mut b, &sub, "2025-01-01", "1010", "4000", "30000000").await;
    book_member(&mut b, &sub, "2025-02-01", "7150", "1010", "20000000").await;
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["interest"]["ebitda"], "30000000.00");
    assert_eq!(r["result"]["interest"]["deductible"], "12000000.00");
    assert_eq!(r["result"]["tax"], "6086250.00");
    b.ok("POST", &format!("{report}/filed"), Some(json!({"start":"2025-01-01","filed_on":"2026-06-30"}))).await;
    let v = corrected_member(&mut b, &report, &parent, "20000000").await;
    assert_eq!(v["after"]["ct_result"]["interest"]["ebitda"], "30000000.00");
    assert_eq!(v["after"]["tax_due"], "7886250.00");
    let v = corrected_member(&mut b, &report, &sub, "20000000").await;
    assert_eq!(v["after"]["ct_result"]["interest"]["ebitda"], "50000000.00");
    assert_eq!(v["after"]["tax_due"], "7616250.00");
}

#[tokio::test]
async fn each_member_keeps_only_its_own_continuous_pre_grouping_losses() {
    let Some((mut b, _)) = owner("group-continuity").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "600000").await;
    for day in ["2025-06-30", "2026-06-30"] {
        book_member(&mut b, &sub, day, "1010", "4000", "1000000").await;
    }
    let member = |id: &str| format!("/api/companies/{id}/filings/ct/2025-01-01");
    let r25 = format!("{report}?start=2025-01-01");
    let answer = |kept: bool| Some(json!({"ct":{"loss_continuity":kept}}));
    b.ok("PUT", &member(&sub), answer(false)).await;
    let r = b.ok("GET", &r25, None).await;
    assert_eq!(r["result"]["tax"], "56250.00");
    assert_eq!(r["result"]["losses_forfeited"], "600000.00");
    assert_eq!(line(&r, &sub, "pre_grouping_used").as_deref(), Some("0.00"));

    b.ok("PUT", &member(&sub), answer(true)).await;
    b.ok("PUT", &member(&parent), answer(false)).await;
    let r = b.ok("GET", &r25, None).await;
    assert_eq!(r["result"]["tax"], "2250.00");
    assert_eq!(line(&r, &sub, "pre_grouping_used").as_deref(), Some("600000.00"));

    b.ok("PUT", &member(&parent), answer(true)).await;
    b.ok("PUT", &member(&sub), answer(false)).await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({"start":"2025-01-01","filed_on":"2026-06-30"}))).await;
    let v = corrected_member(&mut b, &report, &sub, "100000").await;
    assert_eq!(v["after"]["tax_due"], "65250.00");
    assert_eq!(v["after"]["ct_result"]["losses_forfeited"], "600000.00");
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(r["result"]["pre_grouping_used"], "0.00");
    assert_eq!(r["result"]["tax"], "56250.00");
}

#[tokio::test]
async fn tax_group_uses_one_realisation_election_for_all_members() {
    let Some((mut b, _)) = owner("group-realisation").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    let standalone = json!({"realisation":{"option":"fair_value","from":"2024-01-01","accounts":["7410"]}});
    b.ok("PUT", &format!("/api/companies/{sub}/ct-profile"), Some(standalone)).await;
    for id in [&parent, &sub] {
        b.ok(
            "POST",
            &format!("/api/companies/{id}/ledger/accounts"),
            Some(json!({"code":"7410","name":"Unrealised gains","type":"expense"})),
        )
        .await;
        book_member(&mut b, id, "2025-06-01", "1010", "7410", "100000").await;
    }
    book_member(&mut b, &parent, "2025-05-01", "1010", "4000", "800000").await;
    let year = format!("{report}?start=2025-01-01");
    let r = b.ok("GET", &year, None).await;
    assert_eq!(r["result"]["tax"], "56250.00");
    let tg = report.replace("/corporate-tax", "/tax-group");
    let election = |option: &str, day: &str| {
        json!({"parent":parent,"effective_from":"2025-01-01",
        "ownership":{sub.clone():"100"},"realisation":{"option":option,"from":day,"accounts":["7410"]}})
    };
    b.ok("PUT", &tg, Some(election("fair_value", "2025-01-01"))).await;
    let r = b.ok("GET", &year, None).await;
    assert_eq!(r["result"]["tax"], "38250.00");
    assert_eq!(r["result"]["unrealised_excluded"], "200000.00");
    b.ok("POST", &format!("{report}/filed"), Some(json!({"start":"2025-01-01","filed_on":"2026-06-30"}))).await;
    let mut next = election("capital_account", "2026-01-01");
    assert_eq!(b.call("PUT", &tg, Some(next.clone())).await.0.as_u16(), 409);
    next["realisation"]["approved_ref"] = json!("FTA-EX-1");
    b.ok("PUT", &tg, Some(next)).await;
    b.ok("PUT", &format!("/api/companies/{parent}/ct-profile"), Some(json!({"bank_or_insurer":true}))).await;
    assert_eq!(b.call("PUT", &tg, Some(election("fair_value", "2026-01-01"))).await.0.as_u16(), 422);
    assert_eq!(b.ok("GET", &year, None).await["result"]["tax"], "38250.00");
}

#[tokio::test]
async fn renaming_the_group_cannot_undo_a_concurrent_tax_election() {
    let Some((mut ceo, db)) = owner("ctg-decision").await else { return };
    let (parent, sub, id, _) = filed_group(&mut ceo, &[]).await;
    let group = format!("/api/groups/{id}");
    let tg = format!("{group}/tax-group");
    let choice = json!({"option":"capital_account","from":"2026-01-01","accounts":["7410"],"approved_ref":"FTA-EX-1"});
    let definition = json!({"parent":parent,"effective_from":"2024-01-01","ownership":{sub.clone():"99"},
        "pre_grouping_losses":{sub.clone():"300000"},"realisation":choice});
    let rename = json!({"name":"New group name","companies":[parent,sub]});
    let mut held = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM tax_group_records WHERE group_id=$1 FOR UPDATE")
        .bind(id.parse::<uuid::Uuid>().unwrap())
        .fetch_all(&mut *held)
        .await
        .unwrap()[0];
    let mut editor = ceo.clone();
    let update = tokio::spawn(async move { editor.ok("PUT", &tg, Some(definition)).await });
    common::wait_behind(&db, holder, 1).await;
    let mut tab = ceo.clone();
    let stale = tokio::spawn(async move { tab.call("PUT", &group, Some(rename)).await });
    common::wait_behind(&db, holder, 2).await;
    held.commit().await.unwrap();
    update.await.unwrap();
    let (status, error) = stale.await.unwrap();
    assert_eq!((status, error["error"].as_str()), (StatusCode::CONFLICT, Some("group_changed")));
    let groups = ceo.ok("GET", "/api/groups", None).await;
    let saved = groups.as_array().unwrap().iter().find(|g| g["id"] == id).unwrap();
    assert_eq!(saved["tax_group"]["realisation"]["approved_ref"], "FTA-EX-1");
    assert_eq!(saved["tax_group"]["filed"].as_array().unwrap().len(), 2);
}

/// CTGTGR1 §§9.2.1–2. The invoiced amount and a proposed arm's-length
/// adjustment both disappear with a service eliminated on aggregation.
#[tokio::test]
async fn eliminated_service_does_not_absorb_a_members_loss() {
    let Some((mut b, _)) = owner("group-service").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "500000").await;
    let client = customer(&mut b, &sub, "Falcon Holding LLC", "100123456700003").await;
    sell(&mut b, &sub, &client, "2025-09-10", &[("S", "100000")]).await;
    spend(&mut b, &parent, "2025-09-10", "100000", "Falcon Services LLC", Some("100345345300003")).await;
    book_member(&mut b, &parent, "2025-06-01", "1010", "4000", "1000000").await;
    let base = format!("/api/companies/{sub}");
    let tagged = b
        .ok(
            "PUT",
            &format!("{base}/ct-profile/related-parties"),
            Some(json!({"parties":[{
                "name":"Falcon Holding LLC","customer_id":client,"country":"AE","related_party":true,"basis":"ownership"
            }]})),
        )
        .await;
    let party = tagged["related_parties"][0]["id"].as_str().unwrap();
    let ct = format!("{base}/filings/ct/2025-01-01");
    b.ok(
        "PUT",
        &format!("{ct}/classification"),
        Some(json!({"tp_values":{
            format!("{party}:services"):{"method":"cup","market_income":"500000"}
        }})),
    )
    .await;
    assert_eq!(b.ok("GET", &ct, None).await["ct"]["income_before_losses"], "500000.00");
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["accounting_income"], "1000000.00");
    assert_eq!(line(&r, &sub, "pre_grouping_used").as_deref(), Some("0.00"));
    assert_eq!(r["result"]["tax"], "56250.00");
}

#[tokio::test]
async fn participation_thresholds_use_the_group_holdings_on_the_income_date() {
    let Some((mut b, _)) = owner("group-holdings").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    for id in [&parent, &sub] {
        let register = format!("/api/companies/{id}/ct-profile/participations");
        let holding = |name: &str, issuer: &str, date: &str| {
            json!({"name":name,"country":"GB","issuer_ref":issuer,
            "percent":"3","acquisition_cost":"2500000","acquired_on":date,"tax_rate":"20",
            "rights_5":false,"asset_test":true})
        };
        let p = b
            .ok(
                "PUT",
                &register,
                Some(json!({"participations":[
                    holding(if id == &parent {"North Ltd"} else {"North Limited"},"GB-100","2022-01-01"),
                    holding("Same name Ltd",if id == &parent {"GB-101"} else {"GB-201"},"2022-01-01"),
                    holding("Later Ltd","GB-102",if id == &parent {"2022-01-01"} else {"2025-12-01"})
                ]})),
            )
            .await;
        book_member(&mut b, id, "2025-06-01", "1010", "4100", "500000").await;
        let dividends: Vec<_> = p["participations"]
            .as_array()
            .unwrap()
            .iter()
            .take(if id == &parent { 3 } else { 2 })
            .map(|x| json!({"participation":x["id"],"kind":"dividend","date":"2025-06-01","amount":"50000"}))
            .collect();
        let ct = format!("/api/companies/{id}/filings/ct/2025-01-01");
        let alone = b.ok("PUT", &ct, Some(json!({"ct":{"participation_income":dividends}}))).await;
        assert_eq!(alone["ct"]["tax_due"], "11250.00");
    }
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["participation_exempt"], "100000.00");
    assert_eq!(r["result"]["tax"], "47250.00");
}

/// The Parent and a company that joins in 2026 hold 2% of one foreign issuer each since 2022, for 2,000,000 each: together
/// they reach 4,000,000 (CT Law Art. 23(11)), from 2026. The Parent's 2025 books an impairment of 100,000 on 7410, its 2026
/// a dividend of 150,000. The Parent, the company that joins, the group's report, the impairment's journal.
async fn impaired_before_joining(b: &mut Browser) -> (String, String, String, Value) {
    let (parent, _, report) = tax_group_pair(b, "2025-01-01", "0").await;
    let joining = company(b, "Falcon Retail LLC", "100456456400003").await;
    let account = json!({ "code": "7410", "name": "Impairment of investments", "type": "expense" });
    b.ok("POST", &format!("/api/companies/{parent}/ledger/accounts"), Some(account)).await;
    let mut held = Vec::new();
    for id in [&parent, &joining] {
        let holding = json!({ "name": "North Ltd", "country": "GB", "issuer_ref": "GB-100", "percent": "2",
                              "acquisition_cost": "2000000", "acquired_on": "2022-01-01", "tax_rate": "25",
                              "rights_5": true, "asset_test": true });
        let register = json!({ "participations": [holding] });
        let p = b.ok("PUT", &format!("/api/companies/{id}/ct-profile/participations"), Some(register)).await;
        held.push(p["participations"][0]["id"].clone());
    }
    for (day, debit, credit, amount) in [
        ("2025-03-01", "1010", "4000", "1000000"),
        ("2026-03-01", "1010", "4000", "850000"),
        ("2026-06-30", "1010", "4100", "150000"),
    ] {
        book_member(b, &parent, day, debit, credit, amount).await;
    }
    let journals = format!("/api/companies/{parent}/ledger/journals");
    let impairment = b.ok("POST", &journals, Some(journal("2025-12-31", "7410", "2610", "100000"))).await;
    for (year, kind, day, amount) in
        [("2025", "impairment", "2025-12-31", "-100000"), ("2026", "dividend", "2026-06-30", "150000")]
    {
        let row = json!({ "participation": held[0], "kind": kind, "date": day, "amount": amount });
        let ct = format!("/api/companies/{parent}/filings/ct/{year}-01-01");
        b.ok("PUT", &ct, Some(json!({ "ct": { "participation_income": [row] } }))).await;
    }
    (parent, joining, report, impairment["id"].clone())
}

/// The group's definition, `joining` in it from 2026, with the realisation basis on `accounts` (none: no election).
async fn define_impaired(b: &mut Browser, report: &str, parent: &str, joining: Option<&str>, accounts: &[&str]) {
    let groups = b.ok("GET", "/api/groups", None).await;
    let companies = groups[0]["companies"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_owned());
    let mut tg =
        json!({ "parent": parent, "effective_from": "2025-01-01", "ownership": {}, "pre_grouping_losses": {} });
    for id in companies.chain(joining.map(str::to_owned)).filter(|c| c != parent) {
        tg["ownership"][&id] = json!("100");
        tg["pre_grouping_losses"][&id] = json!("0");
    }
    if let Some(id) = joining {
        tg["joined_on"] = json!({ id: "2026-01-01" });
    }
    if !accounts.is_empty() {
        tg["realisation"] = json!({ "option": "capital_account", "from": "2025-01-01", "accounts": accounts });
    }
    b.ok("PUT", &report.replace("corporate-tax", "tax-group"), Some(tg)).await;
}

/// The group's filed 2025 return, without the company that joins, deducted the impairment. So 100,000 of the 150,000
/// dividend of 2026 stay taxed (Art. 23(6)(b)): 9% of 950,000 - 375,000.
#[tokio::test]
async fn an_impairment_a_filed_group_return_deducted_is_taken_back_after_a_member_joins() {
    let Some((mut b, _)) = owner("group-impair-join").await else { return };
    let (parent, joining, report, _) = impaired_before_joining(&mut b).await;
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["income_before_losses"], "900000.00", "{}", r["members"]);
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    define_impaired(&mut b, &report, &parent, Some(&joining), &[]).await;
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(
        (&r["result"]["income_before_losses"], &r["result"]["tax"]),
        (&json!("950000.00"), &json!("51750.00")),
        "{}",
        r["members"]
    );
}

/// The same with 7410 on the realisation basis: 2025 leaves the impairment out (income 1,000,000), so 2026 exempts the whole
/// dividend: 9% of 850,000 - 375,000 = 42,750. So it is when another investment gained the same 100,000 on that account
/// (no reversal of the impairment), and when the election names another account after 2025 was filed. An impairment that was
/// reversed left nothing out, but its row still stands: the user is asked, in 2025 and in the year that taxes for it.
#[tokio::test]
async fn an_impairment_the_election_left_out_of_a_group_return_is_not_taken_back() {
    for case in ["account changed", "equal gain", "reversed"] {
        let Some((mut b, _)) = owner("group-impair-elected").await else { return };
        let (parent, joining, report, impairment) = impaired_before_joining(&mut b).await;
        let base = format!("/api/companies/{parent}/ledger/journals");
        match case {
            "equal gain" => book_member(&mut b, &parent, "2025-06-30", "1010", "7410", "100000").await,
            "reversed" => {
                let undo = format!("{base}/{}/reverse", impairment.as_str().unwrap());
                b.ok("POST", &undo, Some(json!({ "date": "2025-12-31" }))).await;
            }
            _ => {}
        }
        define_impaired(&mut b, &report, &parent, None, &["7410"]).await;
        let asked = if case == "reversed" { json!([{ "company": parent, "holding": "North Ltd" }]) } else { json!([]) };
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        let shown = (&r["result"]["income_before_losses"], &r["participation_unrealised"]);
        assert_eq!(shown, (&json!("1000000.00"), &asked), "{case}: {}", r["members"]);
        let filed = json!({ "start": "2025-01-01", "filed_on": "2026-06-30" });
        b.ok("POST", &format!("{report}/filed"), Some(filed)).await;
        let accounts = if case == "account changed" { "7420" } else { "7410" };
        define_impaired(&mut b, &report, &parent, Some(&joining), &[accounts]).await;
        let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
        assert_eq!(r["participation_unrealised"], asked, "{case}");
        let tax = if case == "reversed" { "51750.00" } else { "42750.00" };
        assert_eq!(r["result"]["tax"], tax, "{case}: {}", r["members"]);
    }
}

#[tokio::test]
async fn shared_arrangement_workers_count_once_for_group_credit() {
    let Some((mut b, _)) = owner("group-research").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2026-01-01", "0").await;
    let group = format!("{report}?start=2026-01-01");
    let mut claims = Vec::new();
    for (id, reference) in [(&parent, "ERDC-2026-114"), (&sub, "ERDC-2026-117")] {
        let base = format!("/api/companies/{id}");
        let me = b.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
        let project = json!({"name":"Battery materials","billing":"non_billable","members":[{"user_id":me,"cost_rate":"500"}],
            "rd":{"council_ref":reference,"approved_on":"2026-01-01"}});
        let pid = b.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].clone();
        let ct = format!("{base}/filings/ct/2026-01-01");
        let claim = json!({"ct":{"rd":{"staff":"3","projects":[{"project_id":pid,
            "cost_contribution":"1000000","arrangement_ref":"CCA-9","arrangement_staff":"3"}]}}});
        b.ok("PUT", &ct, Some(claim.clone())).await;
        claims.push((ct, claim));
    }
    let r = b.ok("GET", &group, None).await;
    assert_eq!(r["result"]["rd"]["credit"], "300000.00");
    let (ct, mut claim) = claims.pop().unwrap();
    // Other workers are still added. Inconsistent shared counts need a correction.
    claim["ct"]["rd"]["staff"] = json!("6");
    b.ok("PUT", &ct, Some(claim.clone())).await;
    assert_eq!(b.ok("GET", &group, None).await["result"]["rd"]["credit"], "500000.00");
    claim["ct"]["rd"]["projects"][0]["arrangement_staff"] = json!("4");
    b.ok("PUT", &ct, Some(claim.clone())).await;
    assert_eq!(b.call("GET", &group, None).await.1["error"], "rd_arrangement_staff");
    claim["ct"]["rd"]["projects"][0]["arrangement_staff"] = json!("7");
    assert_eq!(b.call("PUT", &ct, Some(claim)).await.0.as_u16(), 422);
}

#[tokio::test]
async fn transfer_pricing_shares_document_discounts_and_charges() {
    let Some((mut b, _)) = owner("tp-net").await else { return };
    let cid = company(&mut b, "Falcon", "100123456700003").await;
    let base = format!("/api/companies/{cid}");
    let buyer = customer(&mut b, &cid, "Falcon Holding", "100555666700003").await;
    let parties = json!({"parties":[{"name":"Holding","customer_id":buyer,"related_party":true,"basis":"ownership","country":"AE"}]});
    let tags = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    let party = tags["related_parties"][0]["id"].as_str().unwrap();
    let ct = format!("{base}/filings/ct/2025-01-01");
    let mut doc = json!({"kind":"invoice","customer_id":buyer,"issue_date":"2025-03-10","currency":"AED",
        "payment_means":"30","transaction_flags":"00000000",
        "lines":[{"description":"Fee","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"1000000","tax_category":"S"}],
        "adjustments":[{"amount":"200000","reason":"Discount","tax_category":"S"}]});
    let issue = |id: &Value| format!("{base}/invoices/{}/issue", id["id"].as_str().unwrap());
    let sale = b.ok("POST", &format!("{base}/invoices"), Some(doc.clone())).await;
    b.ok("POST", &issue(&sale), None).await;
    let values = json!({"tp_values":{format!("{party}:services"):{"method":"cup","market_income":"1000000"}}});
    let c = b.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
    assert_eq!(c["related"][0]["amount"], "800000.00");
    let f = b.ok("GET", &ct, None).await;
    assert_eq!(f["ct"]["transfer_pricing"]["upward"], "200000.00");
    assert_eq!(f["ct"]["tax_due"], "56250.00");

    doc["lines"][0]["unit_price"] = json!("100");
    doc["lines"].as_array_mut().unwrap().push(json!({"description":"Goods","item_type":"G","hs_code":"847130",
        "quantity":"1","unit_code":"C62","unit_price":"200","tax_category":"S"}));
    doc["adjustments"] = json!([{"amount":"1","reason":"Delivery","charge":true,"tax_category":"S"}]);
    let sale = b.ok("POST", &format!("{base}/invoices"), Some(doc)).await;
    b.ok("POST", &issue(&sale), None).await;
    let f = b.ok("GET", &ct, None).await;
    let tp = &f["ct"]["transfer_pricing"];
    assert_eq!(tp["by_type"]["goods"], "200.67");
    assert_eq!(tp["by_type"]["services"], "800100.33");
    assert_eq!(tp["related_total"], "800301.00");

    // A full credit reverses both the supplies and the shared charge.
    let path = format!("{base}/invoices/{}/credit-note", sale["id"].as_str().unwrap());
    let mut credit = b.ok("POST", &path, None).await;
    credit["issue_date"] = json!("2025-03-15");
    credit["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    let path = format!("{base}/invoices/{}", credit["id"].as_str().unwrap());
    b.ok("PUT", &path, Some(credit)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let f = b.ok("GET", &ct, None).await;
    let tp = &f["ct"]["transfer_pricing"];
    assert_eq!(tp["by_type"]["goods"], "0.00");
    assert_eq!(tp["related_total"], "800000.00");
    assert_eq!(tp["upward"], "200000.00");
}

#[tokio::test]
async fn the_same_payment_is_disallowed_once_across_both_schedules() {
    let Some((mut b, _)) = owner("tp-owner").await else { return };
    let cid = company(&mut b, "Falcon", "100123456700003").await;
    let base = format!("/api/companies/{cid}");
    book_member(&mut b, &cid, "2025-02-01", "1010", "4000", "1600000").await;
    spend(&mut b, &cid, "2025-04-01", "600000", "Owner", None).await;
    let tags = json!({"parties":[{"name":"Owner","country":"AE","basis":"owner","related_party":true,"connected_person":true}]});
    let tags = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(tags)).await;
    let party = tags["related_parties"][0]["id"].as_str().unwrap();
    let ct = format!("{base}/filings/ct/2025-01-01");
    let values = json!({"tp_values":{
        format!("{party}:services"):{"method":"cup","market_expenditure":"450000"},
        format!("{party}:connected"):{"market_expenditure":"450000"}
    }});
    b.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
    let f = b.ok("GET", &ct, None).await;
    let tp = &f["ct"]["transfer_pricing"];
    assert_eq!(tp["upward"], "150000.00");
    assert_eq!(tp["rows"][0]["upward"], "150000.00");
    assert_eq!(tp["connected"][0]["disclose"], true);
    assert_eq!(f["ct"]["tax_due"], "69750.00");
    // Its income shortfall is independent of the excess expenditure.
    let values = json!({"tp_manual":[{"party":party,"type":"services","income":true,"amount":"50000"}],"tp_values":{
        format!("{party}:services"):{"method":"cup","market_income":"100000","market_expenditure":"500000"}
    }});
    b.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
    let f = b.ok("GET", &ct, None).await;
    assert_eq!(f["ct"]["transfer_pricing"]["upward"], "200000.00");
    b.ok("PUT", &format!("{base}/ct-profile"), Some(json!({"listed":true}))).await;
    let f = b.ok("GET", &ct, None).await;
    assert_eq!(f["ct"]["transfer_pricing"]["upward"], "150000.00");
}

#[tokio::test]
async fn connected_payments_are_matched_by_recipient_and_type() {
    let Some((mut b, _)) = owner("tp-typed").await else { return };
    let cid = company(&mut b, "Falcon", "100123456700003").await;
    let base = format!("/api/companies/{cid}");
    let people = format!("{base}/ct-profile/related-parties");
    let tags = json!({"parties":[
        {"name":"Owner","country":"AE","basis":"owner","related_party":true,"connected_person":true},
        {"name":"Agent","country":"AE","basis":"related_to_owner_or_director","connected_person":true}
    ]});
    let tags = b.ok("PUT", &people, Some(tags)).await;
    let mut parties = tags["related_parties"].clone();
    let owner = tags["related_parties"][0]["id"].as_str().unwrap();
    let agent = tags["related_parties"][1]["id"].as_str().unwrap();
    parties[0]["related_parties"] = json!([agent]);
    b.ok("PUT", &people, Some(json!({"parties":parties}))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    let classify = format!("{ct}/classification");
    let payment = |party: &str, kind: &str, amount: &str| {
        json!({
            "party":party, "type":kind, "income":false, "amount":amount
        })
    };
    let manual = json!([
        payment(owner, "services", "300000"),
        payment(owner, "goods", "100000"),
        payment(agent, "services", "200000")
    ]);
    b.ok(
        "PUT",
        &classify,
        Some(json!({"tp_manual":manual,"tp_values":{
            format!("{owner}:services"):{"method":"cup","market_expenditure":"250000"},
            format!("{agent}:connected"):{"market_expenditure":"190000"},
        }})),
    )
    .await;
    let f = b.ok("GET", &ct, None).await;
    let rows = f["ct"]["transfer_pricing"]["connected"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows.iter().filter(|r| r["party"] == owner) {
        assert_eq!(row["value"], "600000.00");
        assert_eq!(row["disclose"], true);
        assert_eq!(row["own_payment"], if row["type"] == "goods" { "100000.00" } else { "300000.00" });
    }
    let prices = json!({"tp_values":{
        format!("{owner}:services:connected"):{"market_expenditure":"250000"},
        format!("{owner}:goods:connected"):{"market_expenditure":"70000"}
    }});
    b.ok("PUT", &classify, Some(prices)).await;
    // The 50k on services appears twice, the independent 30k and 10k once each.
    let f = b.ok("GET", &ct, None).await;
    assert_eq!(f["ct"]["transfer_pricing"]["upward"], "90000.00");
}

/// VAT registration alone never consolidates the members' Corporate Tax returns.
#[tokio::test]
async fn separate_ct_returns_include_sales_within_a_vat_group() {
    let Some((mut b, _)) = owner("tp-vat").await else { return };
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    let base = format!("/api/companies/{a}");
    let buyer = customer(&mut b, &a, "Falcon East LLC", "100765432100003").await;
    vat_group(&mut b, &a, &c, "2026-04-01").await;
    let id = sell(&mut b, &a, &buyer, "2026-04-10", &[("S", "41000000")]).await;
    let invoice = b.ok("GET", &format!("{base}/invoices/{id}"), None).await;
    assert_eq!(invoice["intra_group"], true);
    let vat = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat["vat"]["documents"]["invoices"], 0);
    let parties =
        json!({"parties":[{"name":"East","customer_id":buyer,"related_party":true,"basis":"control","country":"AE"}]});
    b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    let ct = format!("{base}/filings/ct/2026-01-01");
    let f = b.ok("GET", &ct, None).await;
    let tp = &f["ct"]["transfer_pricing"];
    assert_eq!(tp["related_total"], "41000000.00");
    assert_eq!(tp["related_required"], true);
    let classified = b.ok("GET", &format!("{ct}/classification"), None).await;
    assert_eq!(classified["related"][0]["id"], id);
}

#[tokio::test]
async fn a_customer_link_beats_a_shared_trn_without_guessing() {
    let Some((mut b, _)) = owner("tp-link").await else { return };
    let cid = company(&mut b, "Falcon", "100123456700003").await;
    let base = format!("/api/companies/{cid}");
    let trn = "100444444400003";
    let buyer = customer(&mut b, &cid, "East", trn).await;
    sell(&mut b, &cid, &buyer, "2025-03-10", &[("S", "41000000")]).await;
    spend(&mut b, &cid, "2025-04-01", "25", "East", Some(trn)).await;
    let tags = json!({"parties":[
        {"name":"North","trn":trn,"country":"AE","basis":"director","connected_person":true},
        {"name":"East","trn":trn,"country":"AE","basis":"control","related_party":true,"customer_id":buyer}
    ]});
    let path = format!("{base}/ct-profile/related-parties");
    let tags = b.ok("PUT", &path, Some(tags)).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    let f = b.ok("GET", &ct, None).await;
    let tp = &f["ct"]["transfer_pricing"];
    assert_eq!(tp["related_total"], "41000025.00");
    assert_eq!(tp["related_required"], true);
    assert!(!has_check(&f, "ct_tp_ambiguous_party"));
    let mut parties = tags["related_parties"].clone();
    parties[1]["customer_id"] = Value::Null;
    parties.as_array_mut().unwrap().reverse();
    b.ok("PUT", &path, Some(json!({"parties":parties}))).await;
    let f = b.ok("GET", &ct, None).await;
    assert_eq!(f["ct"]["transfer_pricing"]["related_total"], "25.00");
    assert!(has_check(&f, "ct_tp_ambiguous_party"));
}

#[tokio::test]
async fn stale_classifications_cannot_replace_manual_transactions() {
    let Some((mut b, _)) = owner("tp-save").await else { return };
    let cid = company(&mut b, "Falcon", "100123456700003").await;
    let base = format!("/api/companies/{cid}");
    let tags = json!({"parties":[{"name":"East","country":"AE","related_party":true,"basis":"control"}]});
    let tags = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(tags)).await;
    let party = &tags["related_parties"][0]["id"];
    let path = format!("{base}/filings/ct/2025-01-01/classification");
    let empty = b.ok("GET", &path, None).await;
    let save = json!({"tp_manual":[{"party":party,"type":"services","amount":"2000000"}]});
    let saved = b.ok("PUT", &path, Some(save)).await;
    let remove =
        |start: &str, v: &Value| json!({"expected":{"period_start":start,"updated_at":v["updated_at"]},"tp_manual":[]});
    for stale in [remove("2024-01-01", &saved), remove("2025-01-01", &empty)] {
        let (status, error) = b.call("PUT", &path, Some(stale)).await;
        assert_eq!((status, error["error"].as_str()), (StatusCode::CONFLICT, Some("filing_changed")));
        assert_eq!(b.ok("GET", &path, None).await["tp_manual"][0]["amount"], "2000000.00");
    }
    let fresh = b.ok("PUT", &path, Some(remove("2025-01-01", &saved))).await;
    assert_eq!(fresh["tp_manual"], json!([]));
}

/// A subsidiary joins at an approved period boundary without reopening the earlier group returns.
#[tokio::test]
async fn a_new_subsidiary_joins_a_filed_group_with_its_ownership() {
    let Some((mut ceo, _)) = owner("ctg-join").await else { return };
    let (parent, s, gid, report) = filed_group(&mut ceo, &[]).await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let old = format!("{report}?start=2025-01-01");
    let before = ceo.ok("GET", &old, None).await;
    let path = format!("/api/groups/{gid}/tax-group");
    let definition = |join: &str, pct: &str| {
        json!({
            "parent": parent, "effective_from": "2024-01-01", "ownership": { s.clone(): "100", x.clone(): pct },
            "pre_grouping_losses": { s.clone(): "300000", x.clone(): "30000" }, "joined_on": { x.clone(): join }
        })
    };
    let mut undated = definition("2026-01-01", "100");
    undated.as_object_mut().unwrap().remove("joined_on");
    let (status, err) = ceo.call("PUT", &path, Some(undated)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"][format!("tax_group.joined_on.{x}")], "required");
    let group = ceo.ok("PUT", &path, Some(definition("2026-01-01", "100"))).await;
    assert!(group["companies"].as_array().unwrap().contains(&json!(x)));
    assert_eq!(group["tax_group"]["joined_on"][&x], "2026-01-01");
    for (date, pct, status) in [
        ("2026-01-02", "100", StatusCode::UNPROCESSABLE_ENTITY),
        ("2026-01-01", "94.99", StatusCode::UNPROCESSABLE_ENTITY),
        ("2025-01-01", "100", StatusCode::CONFLICT),
    ] {
        assert_eq!(ceo.call("PUT", &path, Some(definition(date, pct))).await.0, status);
    }
    let after = ceo.ok("GET", &old, None).await;
    for field in ["members", "result", "schedule"] {
        assert_eq!(after[field], before[field], "{field}");
    }
    ceo.ok(
        "POST",
        &format!("/api/companies/{x}/ledger/journals"),
        Some(journal("2026-02-01", "1010", "4000", "100000")),
    )
    .await;
    let r = ceo.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(line(&r, &x, "pre_grouping_used").as_deref(), Some("30000.00"));
}

/// CT Law Art. 42(4) and CTGTGR1 section 10.3: new subsidiaries' net income is excluded
/// from the base for older group losses, after taking pre-grouping losses.
#[tokio::test]
async fn a_new_subsidiary_cannot_absorb_the_groups_old_losses() {
    let Some((mut ceo, _)) = owner("ctg-restrict").await else { return };
    let q = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let r = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let s = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let t = company(&mut ceo, "Falcon Transport LLC", "100567567500003").await;
    for (company, entry) in [
        (&q, journal("2024-06-30", "6300", "1010", "2000000")),
        (&s, journal("2024-06-30", "6300", "1010", "600000")),
        (&q, journal("2025-06-30", "1010", "4000", "1100000")),
        (&s, journal("2025-06-30", "1010", "4000", "1000000")),
        (&t, journal("2025-06-30", "6300", "1010", "500000")),
    ] {
        ceo.ok("POST", &format!("/api/companies/{company}/ledger/journals"), Some(entry)).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({"name":"Falcon","companies":[q,r,s,t]}))).await;
    let base = format!("/api/groups/{}", g["id"].as_str().unwrap());
    ceo.ok(
        "PUT",
        &format!("{base}/tax-group"),
        Some(json!({
            "parent":q, "effective_from":"2024-01-01", "ownership":{r.clone():"100",s.clone():"100",t.clone():"100"},
            "pre_grouping_losses":{s.clone():"600000"}, "joined_on":{s.clone():"2025-01-01",t.clone():"2025-01-01"}
        })),
    )
    .await;
    let report = format!("{base}/corporate-tax");
    let first = ceo.ok("GET", &format!("{report}?start=2024-01-01"), None).await;
    assert_eq!(first["members"].as_array().unwrap().len(), 2);
    assert_eq!(first["result"]["losses_after"][0]["amount"], "2000000.00");
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({"start":"2024-01-01","filed_on":"2025-06-30"}))).await;
    let next = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    let result = &next["result"];
    assert_eq!(result["income_before_losses"], "1600000.00");
    assert_eq!(result["pre_grouping_used"], "600000.00");
    assert_eq!(result["losses_used"], "975000.00");
    assert_eq!(result["losses_after"][0]["amount"], "1625000.00");
}

/// A definition describes membership. Only the filing workflow records the return and balances.
#[tokio::test]
async fn a_tax_group_definition_cannot_supply_filed_returns() {
    let Some((mut ceo, _)) = owner("ctg-new-history").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let path = format!("/api/groups/{}/tax-group", g["id"].as_str().unwrap());
    let definition = json!({
        "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100" },
        "filed": [{ "start": "2025-01-01", "end": "2025-12-31", "filed_on": "2026-03-01" }]
    });
    let group = ceo.ok("PUT", &path, Some(definition)).await;
    assert!(group["tax_group"]["filed"].is_null());
}

/// Member `cid`'s loan of 20,000 drawn on `on[0]`, with instalments on `on[1]` (200 of interest) and `on[2]` (100) matched
/// at the schedule's split, and settled on `on[3]` with 30 of interest for 4,880: the 150 of principal it leaves is
/// booked against interest.
async fn trued_loan(ceo: &mut Browser, cid: &str, on: [&str; 4]) {
    let base = format!("/api/companies/{cid}");
    let acc = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE070331234567890123456" })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let schedule = json!([{ "date": on[1], "principal": "10000", "interest": "200" },
                          { "date": on[2], "principal": "5000", "interest": "100" },
                          { "date": on[3], "principal": "5000", "interest": "50" }]);
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Term loan", "bank": "ADCB", "account_id": acc, "amount": "20000",
                         "start": on[0], "expiry": on[3],
                         "loan": { "rate": "6", "method": "custom", "schedule": schedule } })),
        )
        .await;
    let dmy = |d: &str| format!("{}/{}/{}", &d[8..10], &d[5..7], &d[0..4]);
    let content = format!(
        "Date;Description;Reference;Debit;Credit\n{};LOAN DRAWDOWN;D;;20,000.00\n{};LOAN INSTALMENT;I1;10,200.00;\n\
         {};LOAN INSTALMENT;I2;5,100.00;\n{};LOAN SETTLEMENT;F;4,880.00;\n",
        dmy(on[0]),
        dmy(on[1]),
        dmy(on[2]),
        dmy(on[3])
    );
    ceo.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(json!({ "content": content }))).await;
    let list = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={acc}&limit=50"), None).await;
    let line = |r: &str| {
        list["items"].as_array().unwrap().iter().find(|t| t["reference"] == r).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    for (r, part, interest, payoff) in [
        ("D", "drawdown", Value::Null, false),
        ("I1", "instalment", Value::Null, false),
        ("I2", "instalment", Value::Null, false),
        ("F", "instalment", json!("30"), true),
    ] {
        let link =
            json!({ "kind": "facility", "id": loan["id"], "part": part, "interest": interest, "payoff": payoff });
        ceo.ok("POST", &format!("{base}/bank/transactions/{}/match", line(r)), Some(json!({ "links": [link] }))).await;
    }
}

/// A member's loan settled in a group year that trued up interest its instalments of an earlier year overstated is
/// named on the group's return (Decree-Law 47/2022 Art. 30, 40(5)): the Subsidiary's loan of 20,000, 200 of interest
/// in its 2024 instalment and 100 in its 2025 one, both at the schedule's split, settled on 1 February 2025 leaving 150,
/// of which 100 is 2024's. The returns' statuses are the group's, as the Parent marks them filed: the 2025 return
/// marked filed no longer reads the member's own adjustments, and the warning says so.
#[tokio::test]
async fn a_members_loan_true_up_is_named_on_the_group_return() {
    let Some((mut ceo, _)) = owner("ctg-trued").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    trued_loan(&mut ceo, &s, ["2024-11-01", "2024-12-01", "2025-01-01", "2025-02-01"]).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let share = |status: &str| json!([{ "start": "2024-01-01", "amount": "100.00", "status": status, "group": true }]);
    let r = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    let t = &r["interest_trued_up"];
    assert_eq!(
        (&t[0]["company"], &t[0]["amount"], &t[0]["status"], &t[0]["periods"]),
        (&json!(s), &json!("150.00"), &json!("open"), &share("open")),
        "{t}"
    );
    let r = ceo.ok("GET", &format!("{report}?start=2024-01-01"), None).await;
    assert_eq!(r["interest_trued_up"], json!([]), "{}", r["interest_trued_up"]);
    for (start, filed_on) in [("2024-01-01", "2025-03-01"), ("2025-01-01", "2026-03-01")] {
        ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": start, "filed_on": filed_on }))).await;
    }
    let r = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    let t = &r["interest_trued_up"][0];
    assert_eq!((&t["status"], &t["periods"]), (&json!("filed"), &share("filed")), "{t}");
}

/// A Subsidiary in the group's 2024 return, on its own in 2025 and admitted again from 2026 settles a loan in 2026
/// whose instalments of 2024 and 2025 overstated their interest: each share names the return that covers its period,
/// the group's 2024 return marked filed with it and its own 2025 return marked filed, not the group of its stay now.
#[tokio::test]
async fn a_true_up_names_the_return_that_covered_each_period() {
    let Some((mut ceo, _)) = owner("ctg-trued-again").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    trued_loan(&mut ceo, &s, ["2024-11-01", "2024-12-01", "2025-06-01", "2026-02-01"]).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s.clone(): "100", x.clone(): "100" });
    ceo.ok("PUT", &path, Some(json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership }))).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let s25 = format!("/api/companies/{s}/filings/ct/2025-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{s25}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{s25}/approve"), None).await;
    ceo.ok("POST", &format!("{s25}/mark-filed"), Some(json!({ "reference": "CT-S-25", "filed_at": "2026-06-30" })))
        .await;
    let again = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                        "joined_on": { s.clone(): "2026-01-01" }, "pre_grouping_losses": { s.clone(): "0" } });
    ceo.ok("PUT", &path, Some(again)).await;

    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-01-01"), None).await;
    let checks = s26["checks"].as_array().unwrap();
    let check = checks.iter().find(|c| c["code"] == "ct_loan_interest_trued_up").unwrap_or_else(|| panic!("{s26}"));
    let t = &check["detail"][0];
    assert_eq!(
        (&t["status"], &t["group"], &t["periods"]),
        (
            &json!("open"),
            &json!(true),
            &json!([{ "start": "2024-01-01", "amount": "100.00", "status": "filed", "group": true },
                    { "start": "2025-01-01", "amount": "50.00", "status": "filed" }])
        ),
        "{t}"
    );
}

/// The first loan's true-up listed by the Corporate Tax return at `path` (`ct_loan_interest_trued_up`).
async fn trued_detail(b: &mut Browser, path: &str) -> Value {
    let r = b.ok("GET", path, None).await;
    let check = r["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_loan_interest_trued_up").cloned();
    check.unwrap_or_else(|| panic!("{r}"))["detail"][0].clone()
}

/// A Subsidiary in the group's return of the year from July 2023, on its own the year from July 2024, admitted again for
/// the year from July 2025 and taken out again after the group's return of it was marked filed with it: the year between
/// its two stays is its own return's, not approved here, and gets no Tax Group label, nor does the settlement's year
/// after it left. A Subsidiary whose own 2025 return was approved before the group was recorded from 2025 reads that
/// period from the group's return (Decree-Law 47/2022 Art. 40(4)-(5)).
#[tokio::test]
async fn each_membership_pattern_names_its_return() {
    let Some((mut ceo, _)) = owner("ctg-trued-stays").await else { return };
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    let mut ids = Vec::new();
    for (name, trn) in [
        ("Falcon Holding LLC", "100123456700003"),
        ("Falcon Services LLC", "100345345300003"),
        ("Falcon Retail LLC", "100456456400003"),
    ] {
        let cid = company(&mut ceo, name, trn).await;
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
        ids.push(cid);
    }
    let [p, s, x] = [ids[0].clone(), ids[1].clone(), ids[2].clone()];
    trued_loan(&mut ceo, &s, ["2023-11-01", "2023-12-01", "2025-01-01", "2026-08-01"]).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s.clone(): "100", x.clone(): "100" });
    let filed = |start: &str, on: &str| json!({ "start": start, "filed_on": on });
    ceo.ok("PUT", &path, Some(json!({ "parent": p, "effective_from": "2023-07-01", "ownership": ownership }))).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(filed("2023-07-01", "2024-12-31"))).await;
    let members = |list: Value| json!({ "name": "Falcon", "companies": list });
    take_out(&mut ceo, gid, members(json!([p, x]))).await;
    let again = json!({ "parent": p, "effective_from": "2023-07-01", "ownership": ownership,
                        "joined_on": { s.clone(): "2025-07-01" }, "pre_grouping_losses": { s.clone(): "0" } });
    ceo.ok("PUT", &path, Some(again)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(filed("2025-07-01", "2026-09-30"))).await;
    take_out(&mut ceo, gid, members(json!([p, x]))).await;
    let t = trued_detail(&mut ceo, &format!("/api/companies/{s}/filings/ct/2026-07-01")).await;
    assert_eq!(
        (&t["status"], &t["group"], &t["periods"]),
        (
            &json!("open"),
            &Value::Null,
            &json!([{ "start": "2023-07-01", "amount": "100.00", "status": "filed", "group": true },
                    { "start": "2024-07-01", "amount": "50.00", "status": "open" }])
        ),
        "{t}"
    );

    let q = company(&mut ceo, "Oryx Holding LLC", "100567567500003").await;
    let r = company(&mut ceo, "Oryx Services LLC", "100678678600003").await;
    trued_loan(&mut ceo, &r, ["2024-11-01", "2024-12-01", "2025-06-01", "2026-02-01"]).await;
    let r25 = format!("/api/companies/{r}/filings/ct/2025-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{r25}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{r25}/approve"), None).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Oryx", "companies": [q, r] }))).await;
    let tg = json!({ "parent": q, "effective_from": "2025-01-01", "ownership": { r.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{}/tax-group", g["id"].as_str().unwrap()), Some(tg)).await;
    let t = trued_detail(&mut ceo, &format!("/api/companies/{r}/filings/ct/2026-01-01")).await;
    assert_eq!(
        (&t["status"], &t["group"], &t["periods"]),
        (
            &json!("open"),
            &json!(true),
            &json!([{ "start": "2024-01-01", "amount": "100.00", "status": "open" },
                    { "start": "2025-01-01", "amount": "50.00", "status": "open", "group": true }])
        ),
        "{t}"
    );
}

/// The group's return does not read a member's errors of earlier Tax Periods: the Parent corrects the group's periods
/// (Decree-Law 47/2022 Art. 40(5)). The Subsidiary's 50,000 of 2025, saved on its 2026 return before the group was
/// recorded, leaves the group's 2026 Taxable Income at 300,000; the row stays editable.
#[tokio::test]
async fn a_members_errors_of_earlier_periods_leave_the_group_return_alone() {
    let Some((mut ceo, _)) = owner("ctg-errors").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for (date, amount, cid) in [("2025-03-31", "500000", &p), ("2026-03-31", "300000", &s)] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let s26 = format!("/api/companies/{s}/filings/ct/2026-01-01");
    let row = |description: &str| json!({ "period": "2025-01-01", "increase": "50000", "description": description });
    let errors = |rows: Value| json!({ "adjustments": {}, "ct": {}, "ct_errors": rows });
    ceo.ok("PUT", &s26, Some(errors(json!([row("Interest overstated")])))).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let r = ceo.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    let income = r["result"]["income_before_losses"].as_str().and_then(|x| x.parse::<rust_decimal::Decimal>().ok());
    assert_eq!(income, Some(rust_decimal::Decimal::from(300_000)), "{}", r["result"]);
    assert_eq!(line(&r, &s, "add_backs").as_deref(), Some("0.00"), "{}", r["members"]);
    let edited = ceo.ok("PUT", &s26, Some(errors(json!([row("Interest overstated in the 2025 instalment")])))).await;
    assert_eq!(edited["ct_errors"][0]["description"], "Interest overstated in the 2025 instalment", "{edited}");
    // The row is flagged on the member's group-period return, which the group's return does not read; it may not grow.
    let flagged =
        |f: &Value| f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_errors_tax_group_period").cloned();
    let check = flagged(&edited).unwrap_or_else(|| panic!("{}", edited["checks"]));
    assert_eq!((&check["severity"], &check["refs"]), (&json!("warning"), &json!(["2025-01-01"])), "{check}");
    let raised = json!([{ "period": "2025-01-01", "increase": "50000.01", "description": "Interest overstated" }]);
    let (code, body) = ceo.call("PUT", &s26, Some(errors(raised))).await;
    assert_eq!((code.as_u16(), body["error"].as_str()), (422, Some("tax_group_member")), "{body}");
    assert!(
        body["message"].as_str().is_some_and(|m| m.contains("Voluntary Disclosure") && m.contains("10(1)(b)(2)")),
        "{body}"
    );
    let removed = ceo.ok("PUT", &s26, Some(errors(json!([])))).await;
    assert!(flagged(&removed).is_none(), "{}", removed["checks"]);
}

/// A row saved before a Tax Group was recorded for its period stays on the company's own return, may be reduced or
/// removed, but grows neither in amount nor in rows: the group's return covers that period, which the Parent corrects
/// (Decree-Law 47/2022 Art. 40(4)-(5)). While the return holds it, the error check `ct_errors_tax_group_period` names it
/// and approval is refused, as the return would tax it; once removed, the return is approved.
#[tokio::test]
async fn a_row_saved_before_a_group_covered_its_period_may_only_shrink() {
    let Some((mut ceo, _)) = owner("ctg-errors-saved").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let s26 = format!("/api/companies/{s}/filings/ct/2026-01-01");
    let rows = |rows: &[(&str, &str)]| {
        let rows: Vec<Value> = rows
            .iter()
            .map(
                |(period, increase)| json!({ "period": period, "increase": increase, "description": "Sales left out" }),
            )
            .collect();
        json!({ "adjustments": {}, "ct": {}, "ct_errors": rows })
    };
    ceo.ok("PUT", &s26, Some(rows(&[("2025-01-01", "1000")]))).await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg =
        json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100", x.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let filed = json!({ "start": "2025-01-01", "filed_on": "2026-06-30" });
    ceo.ok("POST", &format!("/api/groups/{gid}/corporate-tax/filed"), Some(filed)).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;

    let f = ceo.ok("GET", &s26, None).await;
    assert!(!has_check(&f, "ct_tax_group_member"), "{}", f["checks"]);
    let check = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_errors_tax_group_period").cloned();
    assert_eq!(
        check.map(|c| (c["severity"].clone(), c["refs"].clone())),
        Some((json!("error"), json!(["2025-01-01"])))
    );
    for grown in [rows(&[("2025-01-01", "1000.01")]), rows(&[("2025-01-01", "1000"), ("2025-01-01", "1")])] {
        let (code, body) = ceo.call("PUT", &s26, Some(grown)).await;
        assert_eq!((code.as_u16(), body["error"].as_str()), (422, Some("tax_group_period")), "{body}");
    }
    let reduced = ceo.ok("PUT", &s26, Some(rows(&[("2025-01-01", "600")]))).await;
    let kept = reduced["ct_errors"][0]["increase"].as_str().and_then(|x| x.parse::<rust_decimal::Decimal>().ok());
    assert_eq!(kept, Some(rust_decimal::Decimal::from(600)), "{reduced}");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{s26}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (code, body) = ceo.call("POST", &format!("{s26}/approve"), None).await;
    assert_eq!((code.as_u16(), body["error"].as_str()), (409, Some("tax_group_period")), "{body}");
    assert!(body["message"].as_str().is_some_and(|m| m.contains("2025-01-01") && m.contains("remove them")), "{body}");
    ceo.ok("PUT", &s26, Some(rows(&[]))).await;
    ceo.ok("POST", &format!("{s26}/approve"), None).await;
}

/// A company's own return takes no error of a Tax Period of a Tax Group it was in, nor any while its own period is one:
/// the group's return, which the Parent files, is corrected (Decree-Law 47/2022 Art. 40(4)-(5)). The Parent's own 2026
/// return, a group period, is refused any; once taken out, the Subsidiary's own 2026 return is refused the group's 2025
/// and takes its own 2024.
#[tokio::test]
async fn a_company_return_takes_no_errors_of_a_group_period() {
    let Some((mut ceo, _)) = owner("ctg-errors-guard").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg =
        json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100", x.clone(): "100" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let filed = json!({ "start": "2025-01-01", "filed_on": "2026-06-30" });
    ceo.ok("POST", &format!("/api/groups/{gid}/corporate-tax/filed"), Some(filed)).await;
    let errors = |period: &str| json!({ "adjustments": {}, "ct": {}, "ct_errors": [{ "period": period, "increase": "5000", "description": "Sales left out" }] });
    for period in ["2025-01-01", "2024-01-01"] {
        let (code, body) =
            ceo.call("PUT", &format!("/api/companies/{p}/filings/ct/2026-01-01"), Some(errors(period))).await;
        assert_eq!((code.as_u16(), body["error"].as_str()), (422, Some("tax_group_member")), "{body}");
    }
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let s26 = format!("/api/companies/{s}/filings/ct/2026-01-01");
    let (code, body) = ceo.call("PUT", &s26, Some(errors("2025-01-01"))).await;
    assert_eq!((code.as_u16(), body["error"].as_str()), (422, Some("tax_group_period")), "{body}");
    let message = body["message"].as_str().unwrap_or_default();
    assert!(message.contains("The Tax Period from 2025-01-01") && message.contains("Art. 40(5)"), "{body}");
    let saved = ceo.ok("PUT", &s26, Some(errors("2024-01-01"))).await;
    assert_eq!(saved["ct_errors"][0]["period"], "2024-01-01", "{saved}");
}

/// A Tax Group recorded later for the year from July 2024, after the Subsidiary's own returns of the year from July 2023
/// (a loss of 100,000) and of that year (nothing) were filed, covers that year whatever its own return says (CT Law Art.
/// 40(4)): a disclosure raising the 2023 loss to 150,000 reaches the year from July 2025 through what the Subsidiary
/// takes out of the group, the 100,000 declared, and a disclosure of that year carries in the same as its return.
#[tokio::test]
async fn a_disclosure_before_a_group_recorded_later_skips_the_groups_period() {
    let Some((mut ceo, _)) = owner("ctg-retro-vd").await else { return };
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2023-09-30", "6300", "1010", "100000")),
    )
    .await;
    let base = format!("/api/companies/{s}");
    let own = |start: &str| format!("{base}/filings/ct/{start}");
    file_own(&mut ceo, &own("2023-07-01"), "2024-12-31").await;
    file_own(&mut ceo, &own("2024-07-01"), "2025-12-31").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let tg = json!({ "parent": p, "effective_from": "2024-07-01", "effective_to": "2025-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } });
    ceo.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    file_own(&mut ceo, &own("2025-07-01"), "2026-09-30").await;
    let disclose = async |b: &mut Browser, start: &str, amount: &str| {
        let body = json!({ "rows": [{ "box": "taxable_income", "amount": amount }], "reason": "Costs left out",
                           "aware_on": "2026-10-01" });
        b.ok("POST", &format!("{}/disclosures", own(start)), Some(body)).await
    };
    let vd = disclose(&mut ceo, "2023-07-01", "-50000").await;
    let id = vd["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/disclosures/{id}/approve"), None).await;
    let submit = json!({ "reference": "VD-S-23", "submitted_on": "2026-10-02" });
    ceo.ok("POST", &format!("{base}/disclosures/{id}/submit"), Some(submit)).await;

    let carried = |r: &Value| r["losses"]["available"].as_str().unwrap_or("-").to_string();
    let vd = disclose(&mut ceo, "2025-07-01", "10000").await;
    assert_eq!(carried(&vd["after"]), "100000.00", "{}", vd["after"]);
}

/// When a Tax Group ends and the Parent continues as a Taxable Person while a Subsidiary has unused pre-grouping Tax
/// Losses, the app leaves the Subsidiaries' unused pre-grouping losses with them (FTA guide CTGTGR1 §10.2.3, §10.7)
/// and raises the warning `ct_tax_group_ceased_pre_grouping` on the affected Subsidiary's and the Parent's returns for
/// the period right after cessation so the user confirms the Corporate Tax Law Art. 42(7)(a) reading with an adviser.
/// A Subsidiary without unused pre-grouping losses, a later period, and a Subsidiary leaving a continuing group (Art.
/// 42(6)) do not get the warning.
#[tokio::test]
async fn a_ceased_group_with_subsidiary_pre_grouping_losses_warns_the_affected_returns() {
    let Some((mut ceo, _)) = owner("ctg-ceased-42-7-a").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s1 = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let s2 = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s1, s2] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s1.clone(): "100", s2.clone(): "100" });
    let active = json!({
        "parent": p, "effective_from": "2025-01-01", "ownership": ownership,
        "pre_grouping_losses": { s1.clone(): "100000" }
    });
    ceo.ok("PUT", &path, Some(active)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;

    // Group ends with 2025 while S1 still has 100,000 unused pre-grouping losses and S2 has 0.
    let ended = json!({
        "parent": p, "effective_from": "2025-01-01", "effective_to": "2025-12-31", "ownership": ownership,
        "pre_grouping_losses": { s1.clone(): "100000" }
    });
    ceo.ok("PUT", &path, Some(ended)).await;
    let own = |cid: &str, year: &str| format!("/api/companies/{cid}/filings/ct/{year}-01-01");
    let check_of = |f: &Value| {
        f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_tax_group_ceased_pre_grouping").cloned()
    };

    let s1_26 = ceo.ok("GET", &own(&s1, "2026"), None).await;
    assert_eq!(brought_in(&s1_26), [("2024-12-31".to_string(), rust_decimal::Decimal::from(100_000))]);
    let w = check_of(&s1_26).unwrap_or_else(|| panic!("{}", s1_26["checks"]));
    assert_eq!((w["severity"].as_str(), w["refs"].clone()), (Some("warning"), json!(["2025-12-31"])), "{w}");
    // A warning does not block approval.
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{}/confirm", own(&s1, "2026")), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{}/approve", own(&s1, "2026")), None).await;

    let p_26 = ceo.ok("GET", &own(&p, "2026"), None).await;
    let pw = check_of(&p_26).unwrap_or_else(|| panic!("{}", p_26["checks"]));
    assert_eq!((pw["severity"].as_str(), pw["refs"].clone()), (Some("warning"), json!(["2025-12-31"])), "{pw}");

    // S2 had no unused pre-grouping losses, and 2027 is not the period right after cessation.
    assert!(check_of(&ceo.ok("GET", &own(&s2, "2026"), None).await).is_none());
    assert!(check_of(&ceo.ok("GET", &own(&s1, "2027"), None).await).is_none());
    assert!(check_of(&ceo.ok("GET", &own(&p, "2027"), None).await).is_none());

    // Continuing group where S1 leaves instead (Art. 42(6)): no ambiguity, no warning.
    let continuing = json!({
        "parent": p, "effective_from": "2025-01-01", "ownership": ownership,
        "pre_grouping_losses": { s1.clone(): "100000" }
    });
    ceo.ok("PUT", &path, Some(continuing)).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, s2] })).await;
    assert!(check_of(&ceo.ok("GET", &own(&s1, "2026"), None).await).is_none());
    assert!(check_of(&ceo.ok("GET", &own(&p, "2026"), None).await).is_none());
}

/// A persisted record whose removed Subsidiary has `left` set and no `stays` entry preserves that completed stay when
/// the Subsidiary is admitted again: the unmarked earlier year of that stay remains covered by the Tax Group (CT Law
/// Art. 40(4)-(5)) and its carry-out keeps the original pre-stay origin date (Art. 42(6)).
#[tokio::test]
async fn a_member_removed_with_only_left_keeps_its_earlier_stay_when_re_admitted() {
    let Some((mut ceo, db)) = owner("ctg-legacy-left-readmit").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s.clone(): "100", x.clone(): "100" });
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;

    // Rewrite the stored record as a pre-stays record: `left` has S -> 2024-01-01, `stays` is absent.
    let uid = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let cur =
        ceo.ok("GET", "/api/groups", None).await.as_array().unwrap().iter().find(|g| g["id"] == gid).unwrap().clone();
    let mut legacy_tg = cur["tax_group"].clone();
    legacy_tg.as_object_mut().unwrap().remove("stays");
    legacy_tg.as_object_mut().unwrap().remove("stay_pre_grouping");
    legacy_tg["left"] = json!({ s.clone(): "2024-01-01" });
    let legacy = json!({ "name": cur["name"], "companies": cur["companies"], "year_end_month": cur["year_end_month"],
                         "tax_group": legacy_tg });
    kept_before(&db, &uid, PW, gid, &legacy).await;
    ceo.ok("GET", "/api/groups", None).await;

    // Re-admit S from 2027: the earlier 2024-2025 stay must survive even though `stays` was empty.
    let again = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                        "joined_on": { s.clone(): "2027-01-01" }, "pre_grouping_losses": { s.clone(): "0" } });
    ceo.ok("PUT", &path, Some(again)).await;

    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    let s24 = ceo.ok("GET", &own("2024"), None).await;
    assert!(has_check(&s24, "ct_tax_group_member"), "2024 must remain grouped: {}", s24["checks"]);
    let s26 = ceo.ok("GET", &own("2026"), None).await;
    assert!(!has_check(&s26, "ct_tax_group_member"), "{}", s26["checks"]);
    assert_eq!(brought_in(&s26), [("2023-12-31".to_string(), rust_decimal::Decimal::from(300_000))]);
}

/// Moving `effective_from` forward after a 2024-2025 stay with only 2025 filed trims `stays` and `left` to the group's
/// dates so 2024 is no longer blocked on the Subsidiary's own return and its carry-out is dated before 2025.
#[tokio::test]
async fn moving_effective_from_trims_recorded_stays_and_left_to_the_groups_dates() {
    let Some((mut ceo, _)) = owner("ctg-trim-stays").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s.clone(): "100", x.clone(): "100" });
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                     "pre_grouping_losses": { s.clone(): "300000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // S leaves with stay (2024-01-01, 2025-12-31) and left = 2024-01-01; only 2025 is filed.
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;

    // Move effective_from forward to 2025-01-01 while S is out: 2024 must become standalone for S.
    let moved_out = json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { x.clone(): "100" } });
    ceo.ok("PUT", &path, Some(moved_out)).await;
    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    let s24 = ceo.ok("GET", &own("2024"), None).await;
    assert!(!has_check(&s24, "ct_tax_group_member"), "2024 must be standalone while out: {}", s24["checks"]);
    let s26 = ceo.ok("GET", &own("2026"), None).await;
    assert_eq!(brought_in(&s26), [("2024-12-31".to_string(), rust_decimal::Decimal::from(300_000))]);

    // Also test the order where S rejoins first (2027) and then effective_from moves from 2024 to 2025.
    let p2 = company(&mut ceo, "Falcon Holding 2 LLC", "100123456800003").await;
    let s2 = company(&mut ceo, "Falcon Services 2 LLC", "100345345400003").await;
    let x2 = company(&mut ceo, "Falcon Retail 2 LLC", "100456456500003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p2}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "100000")),
    )
    .await;
    let ownership2 = json!({ s2.clone(): "100", x2.clone(): "100" });
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon 2", "companies": [p2, s2, x2] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let (path2, report2) = (format!("/api/groups/{gid2}/tax-group"), format!("/api/groups/{gid2}/corporate-tax"));
    let tg2 = json!({ "parent": p2, "effective_from": "2024-01-01", "ownership": ownership2,
                      "pre_grouping_losses": { s2.clone(): "200000" } });
    ceo.ok("PUT", &path2, Some(tg2)).await;
    ceo.ok("POST", &format!("{report2}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid2, json!({ "name": "Falcon 2", "companies": [p2, x2] })).await;
    let rejoin2 = json!({ "parent": p2, "effective_from": "2024-01-01", "ownership": ownership2,
                          "joined_on": { s2.clone(): "2027-01-01" }, "pre_grouping_losses": { s2.clone(): "0" } });
    ceo.ok("PUT", &path2, Some(rejoin2)).await;
    let moved2 = json!({ "parent": p2, "effective_from": "2025-01-01", "ownership": ownership2,
                         "joined_on": { s2.clone(): "2027-01-01" }, "pre_grouping_losses": { s2.clone(): "0" } });
    ceo.ok("PUT", &path2, Some(moved2)).await;
    let s24_after = ceo.ok("GET", &format!("/api/companies/{s2}/filings/ct/2024-01-01"), None).await;
    assert!(
        !has_check(&s24_after, "ct_tax_group_member"),
        "2024 must be standalone after rejoin+move: {}",
        s24_after["checks"]
    );
}

/// An unfiled historical Tax Period of a Tax Group includes every member whose earlier stay covers that period (CT Law
/// Art. 42(1)), uses that stay's intercompany eliminations and original pre-grouping loss declaration, includes it in
/// the accounting schedule and persists it when marked filed; a pre-existing record whose earlier stay lacks its
/// original pre-grouping declaration refuses to compute or file that unfiled historical period.
#[tokio::test]
async fn historical_group_returns_include_members_from_earlier_stays() {
    let Some((mut ceo, db)) = owner("ctg-hist-stay").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;

    // 2024 books: P earns 100k outside + 50k invoice to S; S earns 500k outside + 50k bill from P.
    // Group 2024 income before losses = 100k + 500k = 600k; S's 2024 pre-grouping = 100k -> taxable 500k -> tax 11,250.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "500000")),
    )
    .await;
    let cust_s = customer(&mut ceo, &p, "Falcon Services LLC", "100345345300003").await;
    sell(&mut ceo, &p, &cust_s, "2024-06-15", &[("S", "50000")]).await;
    spend(&mut ceo, &s, "2024-06-15", "50000", "Falcon Holding LLC", Some("100123456700003")).await;

    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, report) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let ownership = json!({ s.clone(): "100", x.clone(): "100" });
    let tg = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                     "pre_grouping_losses": { s.clone(): "100000" } });
    ceo.ok("PUT", &path, Some(tg)).await;
    // Mark only 2025 filed, leaving 2024 unfiled; S leaves for 2026.
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon", "companies": [p, x] })).await;

    let sched_line = |r: &Value, key: &str| {
        r["schedule"]["profit_or_loss"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["key"] == key)
            .and_then(|l| l["amount"].as_str())
            .unwrap_or("-")
            .to_string()
    };
    let assert_2024 = |r: &Value, label: &str| {
        let lines = r["members"].as_array().unwrap();
        let p_line = lines.iter().find(|l| l["company"] == p.as_str()).expect(label);
        let s_line = lines
            .iter()
            .find(|l| l["company"] == s.as_str())
            .unwrap_or_else(|| panic!("{label}: S omitted: {lines:?}"));
        assert_eq!(p_line["eliminated_income"], "50000.00", "{label}: {p_line}");
        assert_eq!(s_line["eliminated_costs"], "50000.00", "{label}: {s_line}");
        assert_eq!(s_line["pre_grouping_used"], "100000.00", "{label}: {s_line}");
        assert_eq!(r["result"]["income_before_losses"], "600000.00", "{label}: {}", r["result"]);
        assert_eq!(r["result"]["taxable_income"], "500000.00", "{label}: {}", r["result"]);
        assert_eq!(r["result"]["tax"], "11250.00", "{label}: {}", r["result"]);
        assert_eq!(sched_line(r, "operating_revenue"), "600000.00", "{label}: {}", r["schedule"]);
        assert_eq!(sched_line(r, "net_profit"), "600000.00", "{label}: {}", r["schedule"]);
    };

    // While S is out (user still owns S), 2024 includes S with its 2024 eliminations and 100k declaration.
    let r24_out = ceo.ok("GET", &format!("{report}?start=2024-01-01"), None).await;
    assert_2024(&r24_out, "while out");

    // Re-admit S from 2027 with 0 pre-grouping losses: 2024 must still include S and use its 2024 100k declaration.
    let again = json!({ "parent": p, "effective_from": "2024-01-01", "ownership": ownership,
                        "joined_on": { s.clone(): "2027-01-01" }, "pre_grouping_losses": { s.clone(): "0" } });
    ceo.ok("PUT", &path, Some(again.clone())).await;
    let r24_back = ceo.ok("GET", &format!("{report}?start=2024-01-01"), None).await;
    assert_2024(&r24_back, "after rejoin");

    // Mark 2024 filed and verify S's line and tax are persisted.
    ceo.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    let r24_filed = ceo.ok("GET", &format!("{report}?start=2024-01-01"), None).await;
    assert_2024(&r24_filed, "filed 2024");

    // Pre-existing record with a completed stay but no `stay_pre_grouping`: unfiled 2024 is refused (409), while 2026 works.
    let p2 = company(&mut ceo, "Falcon Holding Legacy LLC", "100123456800003").await;
    let s2 = company(&mut ceo, "Falcon Services Legacy LLC", "100345345400003").await;
    let x2 = company(&mut ceo, "Falcon Retail Legacy LLC", "100456456500003").await;
    let ownership2 = json!({ s2.clone(): "100", x2.clone(): "100" });
    let again2 = json!({ "parent": p2, "effective_from": "2024-01-01", "ownership": ownership2,
                         "joined_on": { s2.clone(): "2027-01-01" }, "pre_grouping_losses": { s2.clone(): "0" } });
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Legacy", "companies": [p2, s2, x2] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let (path2, report2) = (format!("/api/groups/{gid2}/tax-group"), format!("/api/groups/{gid2}/corporate-tax"));
    let tg2 = json!({ "parent": p2, "effective_from": "2024-01-01", "ownership": ownership2,
                      "pre_grouping_losses": { s2.clone(): "100000" } });
    ceo.ok("PUT", &path2, Some(tg2)).await;
    ceo.ok("POST", &format!("{report2}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid2, json!({ "name": "Falcon Legacy", "companies": [p2, x2] })).await;
    ceo.ok("PUT", &path2, Some(again2)).await;
    let uid = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let cur2 =
        ceo.ok("GET", "/api/groups", None).await.as_array().unwrap().iter().find(|g| g["id"] == gid2).unwrap().clone();
    let mut legacy_tg2 = cur2["tax_group"].clone();
    legacy_tg2.as_object_mut().unwrap().remove("stay_pre_grouping");
    let legacy2 = json!({ "name": cur2["name"], "companies": cur2["companies"], "year_end_month": cur2["year_end_month"],
                          "tax_group": legacy_tg2 });
    kept_before(&db, &uid, PW, gid2, &legacy2).await;
    ceo.ok("GET", "/api/groups", None).await;

    let (st24, body24) = ceo.call("GET", &format!("{report2}?start=2024-01-01"), None).await;
    assert_eq!(st24, StatusCode::CONFLICT, "{body24}");
    assert_eq!(body24["error"], "tax_group_incomplete", "{body24}");
    let (st_file, body_file) = ceo
        .call("POST", &format!("{report2}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" })))
        .await;
    assert_eq!(st_file, StatusCode::CONFLICT, "{body_file}");
    assert_eq!(body_file["error"], "tax_group_incomplete", "{body_file}");
    ceo.ok("GET", &format!("{report2}?start=2026-01-01"), None).await;
}

/// A voluntary disclosure on an earlier filed group return propagates through subsequent filed returns of the same stay
/// for `carry_out`, `ceased_pre_grouping`, `pre-grouping` suggestions, and standalone disclosure replay (`ct_carried_with`),
/// both when the disclosure consumes losses and when it restores them (CT Law Arts. 37, 42; MD 301/2024 Arts. 7-8).
#[tokio::test]
async fn a_group_disclosure_propagates_through_subsequent_filed_periods_on_exit() {
    let Some((mut ceo, _)) = owner("ctg-vd-carryout").await else { return };
    let check_of = |f: &Value| {
        f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_tax_group_ceased_pre_grouping").cloned()
    };
    let aed = rust_decimal::Decimal::from;

    // Direction A: 2024 disclosure consumes S's 100,000 pre-grouping losses while stored 2025 filing still holds 100,000.
    let p1 = company(&mut ceo, "Falcon Holding A LLC", "100123456700003").await;
    let s1 = company(&mut ceo, "Falcon Services A LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p1, &s1] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    // S1 incurs a 100,000 loss in its own 2023-07-01..2024-06-30 period (filed standalone).
    ceo.ok(
        "POST",
        &format!("/api/companies/{s1}/ledger/journals"),
        Some(journal("2023-09-30", "6300", "1010", "100000")),
    )
    .await;
    let s1_base = format!("/api/companies/{s1}");
    let s1_own = |start: &str| format!("{s1_base}/filings/ct/{start}");
    file_own(&mut ceo, &s1_own("2023-07-01"), "2024-12-31").await;
    // P1 earns 100k in 2024-07-01 and 2025-07-01; S1 earns 0 in both.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p1}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p1}/ledger/journals"),
        Some(journal("2025-09-30", "1010", "4000", "100000")),
    )
    .await;
    let g1 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon A", "companies": [p1, s1] }))).await;
    let gid1 = g1["id"].as_str().unwrap();
    let (path1, rep1) = (format!("/api/groups/{gid1}/tax-group"), format!("/api/groups/{gid1}/corporate-tax"));
    let tg1 = json!({ "parent": p1, "effective_from": "2024-07-01", "effective_to": "2026-06-30",
                      "ownership": { s1.clone(): "100" }, "pre_grouping_losses": { s1.clone(): "100000" } });
    ceo.ok("PUT", &path1, Some(tg1)).await;
    ceo.ok("POST", &format!("{rep1}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-09-30" }))).await;
    ceo.ok("POST", &format!("{rep1}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-09-30" }))).await;
    // Disclose 2024-07-01: +200,000 to S1 consumes all 100,000 of S1's pre-grouping losses in 2024-07-01.
    let vd1 = json!({ "start": "2024-07-01", "rows": [{ "company": s1, "amount": "200000", "note": "Omitted sales" }],
                      "reason": "Omitted sales", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-A-24" });
    ceo.ok("POST", &format!("{rep1}/disclosures"), Some(vd1)).await;

    let s1_26 = ceo.ok("GET", &s1_own("2026-07-01"), None).await;
    assert_eq!(brought_in(&s1_26), [], "consumed pre-grouping losses must not carry out: {s1_26}");
    assert!(check_of(&s1_26).is_none(), "no cessation warning once losses are consumed: {}", s1_26["checks"]);
    let p1_26 = ceo.ok("GET", &format!("/api/companies/{p1}/filings/ct/2026-07-01"), None).await;
    assert!(
        check_of(&p1_26).is_none(),
        "no cessation warning for parent once losses are consumed: {}",
        p1_26["checks"]
    );
    let hint1 = ceo.ok("GET", &format!("{path1}/pre-grouping?company={s1}&joined_on=2026-07-01"), None).await;
    assert_eq!(hint1["amount"], "0.00", "pre-grouping suggestion must reflect 2024 disclosure: {hint1}");

    // Also verify `ct_carried_with` fallback (standalone disclosure on 2023-07-01 + check 2026-07-01).
    let vd_s23 = ceo
        .ok(
            "POST",
            &format!("{}/disclosures", s1_own("2023-07-01")),
            Some(json!({ "rows": [{ "box": "taxable_income", "amount": "-10000" }], "reason": "Cost", "aware_on": "2026-10-03" })),
        )
        .await;
    let vd_id = vd_s23["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{s1_base}/disclosures/{vd_id}/approve"), None).await;
    ceo.ok(
        "POST",
        &format!("{s1_base}/disclosures/{vd_id}/submit"),
        Some(json!({ "reference": "VD-S1-23", "submitted_on": "2026-10-04" })),
    )
    .await;
    let s1_26_after = ceo.ok("GET", &s1_own("2026-07-01"), None).await;
    assert_eq!(brought_in(&s1_26_after), [], "ct_replay after standalone disclosure still sees 0: {s1_26_after}");

    // Direction B: 2024 disclosure restores S2's 100,000 pre-grouping losses while stored 2025 filing still holds 0.
    let p2 = company(&mut ceo, "Falcon Holding B LLC", "100223456700003").await;
    let s2 = company(&mut ceo, "Falcon Services B LLC", "100445345300003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s2}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "200000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p2}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon B", "companies": [p2, s2] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let (path2, rep2) = (format!("/api/groups/{gid2}/tax-group"), format!("/api/groups/{gid2}/corporate-tax"));
    let tg2 = json!({ "parent": p2, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                      "ownership": { s2.clone(): "100" }, "pre_grouping_losses": { s2.clone(): "100000" } });
    ceo.ok("PUT", &path2, Some(tg2)).await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // Disclose 2024: -200,000 to S2 restores all 100,000 of S2's pre-grouping losses in 2024.
    let vd2 = json!({ "start": "2024-01-01", "rows": [{ "company": s2, "amount": "-200000", "note": "Reversed duplicate" }],
                      "reason": "Reversed duplicate", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-B-24" });
    ceo.ok("POST", &format!("{rep2}/disclosures"), Some(vd2)).await;

    let s2_26 = ceo.ok("GET", &format!("/api/companies/{s2}/filings/ct/2026-01-01"), None).await;
    assert_eq!(
        brought_in(&s2_26),
        [("2023-12-31".to_string(), aed(100_000))],
        "restored pre-grouping losses must carry out: {s2_26}"
    );
    assert!(
        check_of(&s2_26).is_some(),
        "cessation warning must fire for S2 when disclosure restores losses: {}",
        s2_26["checks"]
    );
    let p2_26 = ceo.ok("GET", &format!("/api/companies/{p2}/filings/ct/2026-01-01"), None).await;
    assert!(
        check_of(&p2_26).is_some(),
        "cessation warning must fire for P2 when disclosure restores losses: {}",
        p2_26["checks"]
    );
    let hint2 = ceo.ok("GET", &format!("{path2}/pre-grouping?company={s2}&joined_on=2026-01-01"), None).await;
    assert_eq!(hint2["amount"], "100000.00", "pre-grouping suggestion must reflect restored losses: {hint2}");
}

/// `ct_tax_group_ceased_pre_grouping` remains visible when the Subsidiary joins another Tax Group immediately after
/// cessation (and is surfaced on that group's pre-grouping suggestion), and when the Subsidiary is removed from the
/// ended consolidation group after cessation; Subsidiaries that left before cessation (Art. 42(6)) stay excluded.
#[tokio::test]
async fn ceased_pre_grouping_warns_when_joining_another_group_or_removed_after_cessation() {
    let Some((mut ceo, _)) = owner("ctg-ceased-vis").await else { return };
    let own = |cid: &str, year: &str| format!("/api/companies/{cid}/filings/ct/{year}-01-01");
    let check_of = |f: &Value| {
        f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_tax_group_ceased_pre_grouping").cloned()
    };

    // Scenario A: G1 ends 2025-12-31 with S1 holding 100k unused pre-grouping losses; S1 immediately joins G2 on 2026-01-01.
    let p1 = company(&mut ceo, "Falcon Holding 1 LLC", "100123456700003").await;
    let s1 = company(&mut ceo, "Falcon Services 1 LLC", "100345345300003").await;
    let p2 = company(&mut ceo, "Orchid Holding 2 LLC", "100556456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p1}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g1 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon 1", "companies": [p1, s1] }))).await;
    let gid1 = g1["id"].as_str().unwrap();
    ceo.ok(
        "PUT",
        &format!("/api/groups/{gid1}/tax-group"),
        Some(json!({ "parent": p1, "effective_from": "2025-01-01", "effective_to": "2025-12-31",
                     "ownership": { s1.clone(): "100" }, "pre_grouping_losses": { s1.clone(): "100000" } })),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/groups/{gid1}/corporate-tax/filed"),
        Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" })),
    )
    .await;

    // G2 forms from 2026-01-01 with P2 and S1.
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Orchid 2", "companies": [p2, s1] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let hint_g2 = ceo
        .ok("GET", &format!("/api/groups/{gid2}/tax-group/pre-grouping?company={s1}&joined_on=2026-01-01"), None)
        .await;
    assert_eq!(hint_g2["ceased_pre_grouping"], "2025-12-31", "{hint_g2}");
    ceo.ok(
        "PUT",
        &format!("/api/groups/{gid2}/tax-group"),
        Some(json!({ "parent": p2, "effective_from": "2026-01-01",
                     "ownership": { s1.clone(): "100" }, "pre_grouping_losses": { s1.clone(): "100000" } })),
    )
    .await;
    let s1_26 = ceo.ok("GET", &own(&s1, "2026"), None).await;
    assert!(has_check(&s1_26, "ct_tax_group_member"), "{}", s1_26["checks"]);
    let w_s1 =
        check_of(&s1_26).unwrap_or_else(|| panic!("warning must remain visible on G2 return: {}", s1_26["checks"]));
    assert_eq!(w_s1["refs"], json!(["2025-12-31"]));

    // Scenario B: G3 ends 2025-12-31; S0 left after 2024 (before cessation); S3 stayed until cessation and is later
    // removed from G3's consolidation group. Both S3 and P3 must still be warned; S0 and S4 (0 losses) must not.
    let p3 = company(&mut ceo, "Cedar Holding 3 LLC", "100656456400003").await;
    let s0 = company(&mut ceo, "Cedar Early 3 LLC", "100756456400003").await;
    let s3 = company(&mut ceo, "Cedar Core 3 LLC", "100856456400003").await;
    let s4 = company(&mut ceo, "Cedar Zero 3 LLC", "100956456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p3}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p3}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g3 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Cedar 3", "companies": [p3, s0, s3, s4] }))).await;
    let gid3 = g3["id"].as_str().unwrap();
    let (path3, rep3) = (format!("/api/groups/{gid3}/tax-group"), format!("/api/groups/{gid3}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path3,
        Some(json!({ "parent": p3, "effective_from": "2024-01-01",
                     "ownership": { s0.clone(): "100", s3.clone(): "100", s4.clone(): "100" },
                     "pre_grouping_losses": { s0.clone(): "50000", s3.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep3}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    // S0 leaves before cessation (for 2025).
    take_out(&mut ceo, gid3, json!({ "name": "Cedar 3", "companies": [p3, s3, s4] })).await;
    ceo.ok("POST", &format!("{rep3}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    ceo.ok(
        "PUT",
        &path3,
        Some(json!({ "parent": p3, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s3.clone(): "100", s4.clone(): "100" },
                     "pre_grouping_losses": { s3.clone(): "100000" } })),
    )
    .await;
    // Remove S3 from the consolidation group after cessation.
    take_out(&mut ceo, gid3, json!({ "name": "Cedar 3", "companies": [p3, s4] })).await;

    let s3_26 = ceo.ok("GET", &own(&s3, "2026"), None).await;
    let w_s3 = check_of(&s3_26).unwrap_or_else(|| panic!("S3 must still be warned after removal: {}", s3_26["checks"]));
    assert_eq!(w_s3["refs"], json!(["2025-12-31"]));
    let p3_26 = ceo.ok("GET", &own(&p3, "2026"), None).await;
    let w_p3 =
        check_of(&p3_26).unwrap_or_else(|| panic!("P3 must still be warned after S3 removal: {}", p3_26["checks"]));
    assert_eq!(w_p3["refs"], json!(["2025-12-31"]));
    assert!(check_of(&ceo.ok("GET", &own(&s0, "2026"), None).await).is_none(), "S0 left before cessation");
    assert!(check_of(&ceo.ok("GET", &own(&s4, "2026"), None).await).is_none(), "S4 had no pre-grouping losses");
}

/// Inventory sold to a company that has no stay in that Tax Period (either before joining or between two stays) is
/// third-party trade (CT Law Art. 42(1); MD 301/2024 Art. 6(2)): no internal margin is deferred or released on resale,
/// and the tax computation agrees with the aggregated accounting schedule.
#[tokio::test]
async fn stock_sold_to_non_participating_member_is_not_eliminated() {
    let Some((mut ceo, _)) = owner("ctg-stock-stay").await else { return };
    let sched_profit = |r: &Value| {
        r["schedule"]["profit_or_loss"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["key"] == "net_profit")
            .and_then(|l| l["amount"].as_str())
            .unwrap_or("-")
            .to_string()
    };
    let sell_and_resell_stock =
        async |ceo: &mut Browser, seller: &str, seller_trn: &str, buyer: &str, buyer_trn: &str, year: &str| {
            let item_body = json!({
                "name": format!("Scanner {year}"), "sku": format!("SCAN-{year}"), "item_type": "G",
                "unit_code": "H87", "hs_code": "847130", "price": "100000", "track_stock": true
            });
            let s_item = ceo.ok("POST", &format!("/api/companies/{seller}/items"), Some(item_body.clone())).await["id"]
                .as_str()
                .unwrap()
                .to_string();
            let b_item = ceo.ok("POST", &format!("/api/companies/{buyer}/items"), Some(item_body)).await["id"]
                .as_str()
                .unwrap()
                .to_string();
            ceo.ok(
            "POST",
            &format!("/api/companies/{seller}/items/{s_item}/movements"),
            Some(json!({ "date": format!("{year}-02-01"), "kind": "opening", "quantity": "1", "unit_cost": "80000" })),
        )
        .await;
            let cust_b = customer(ceo, seller, "Buyer Sub LLC", buyer_trn).await;
            let outside = customer(ceo, buyer, "Outside Client LLC", "100999888700003").await;
            let inv = ceo
                .ok(
                    "POST",
                    &format!("/api/companies/{seller}/invoices"),
                    Some(json!({
                        "kind": "invoice", "customer_id": cust_b, "issue_date": format!("{year}-03-01"),
                        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "item_id": s_item, "description": "Scanner", "item_type": "G",
                                    "hs_code": "847130", "quantity": "1", "unit_code": "H87",
                                    "unit_price": "100000", "tax_category": "S" }]
                    })),
                )
                .await["id"]
                .as_str()
                .unwrap()
                .to_string();
            let issued = ceo.ok("POST", &format!("/api/companies/{seller}/invoices/{inv}/issue"), None).await;
            let bill = ceo
                .ok(
                    "POST",
                    &format!("/api/companies/{buyer}/expenses"),
                    Some(json!({
                        "date": format!("{year}-03-01"), "supplier_name": "Seller Parent LLC",
                        "supplier_trn": seller_trn, "supplier_country": "AE",
                        "document_number": issued["number"], "description": "Scanner",
                        "category": "cost_of_sales", "currency": "AED", "net_amount": "100000",
                        "vat_amount": "5000", "treatment": "standard", "recoverable_percent": "100",
                        "due_date": format!("{year}-04-30")
                    })),
                )
                .await["id"]
                .as_str()
                .unwrap()
                .to_string();
            ceo.ok(
                "POST",
                &format!("/api/companies/{buyer}/items/{b_item}/movements"),
                Some(json!({
                    "date": format!("{year}-03-01"), "kind": "receipt", "quantity": "1",
                    "unit_cost": "100000", "expense_id": bill
                })),
            )
            .await;
            let resale = ceo
                .ok(
                    "POST",
                    &format!("/api/companies/{buyer}/invoices"),
                    Some(json!({
                        "kind": "invoice", "customer_id": outside, "issue_date": format!("{year}-06-01"),
                        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "item_id": b_item, "description": "Scanner", "item_type": "G",
                                    "hs_code": "847130", "quantity": "1", "unit_code": "H87",
                                    "unit_price": "120000", "tax_category": "S" }]
                    })),
                )
                .await["id"]
                .as_str()
                .unwrap()
                .to_string();
            ceo.ok("POST", &format!("/api/companies/{buyer}/invoices/{resale}/issue"), None).await;
        };

    // Case 1: Stock sold and externally resold in 2025 before S joins in 2026.
    let (p_trn, s_trn, x_trn) = ("100123456700003", "100345345300003", "100456456400003");
    let p = company(&mut ceo, "Falcon Holding LLC", p_trn).await;
    let x = company(&mut ceo, "Falcon Retail LLC", x_trn).await;
    let s = company(&mut ceo, "Falcon Services LLC", s_trn).await;
    sell_and_resell_stock(&mut ceo, &p, p_trn, &s, s_trn, "2025").await;

    let g1 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Before", "companies": [p, x, s] }))).await;
    let gid1 = g1["id"].as_str().unwrap();
    ceo.ok(
        "PUT",
        &format!("/api/groups/{gid1}/tax-group"),
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { x.clone(): "100", s.clone(): "100" },
                     "joined_on": { s.clone(): "2026-01-01" } })),
    )
    .await;
    let r25 = ceo.ok("GET", &format!("/api/groups/{gid1}/corporate-tax?start=2025-01-01"), None).await;
    assert_eq!(line(&r25, &p, "eliminated_costs").as_deref(), Some("0.00"), "before joining: {}", r25["members"]);
    assert_eq!(r25["result"]["accounting_income"], "20000.00", "before joining: {}", r25["result"]);
    assert_eq!(sched_profit(&r25), "20000.00", "schedule agrees: {}", r25["schedule"]);

    // Case 2: Stock sold and externally resold in 2025 between S2's 2024 and 2026 stays.
    let (p2_trn, s2_trn, x2_trn) = ("100223456700003", "100545345300003", "100656456400003");
    let p2 = company(&mut ceo, "Orchid Holding LLC", p2_trn).await;
    let x2 = company(&mut ceo, "Orchid Retail LLC", x2_trn).await;
    let s2 = company(&mut ceo, "Orchid Services LLC", s2_trn).await;
    sell_and_resell_stock(&mut ceo, &p2, p2_trn, &s2, s2_trn, "2025").await;

    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Orchid Gap", "companies": [p2, x2, s2] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let (path2, rep2) = (format!("/api/groups/{gid2}/tax-group"), format!("/api/groups/{gid2}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path2,
        Some(json!({ "parent": p2, "effective_from": "2024-01-01",
                     "ownership": { x2.clone(): "100", s2.clone(): "100" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    // S2 leaves after 2024, then rejoins for 2026.
    take_out(&mut ceo, gid2, json!({ "name": "Orchid Gap", "companies": [p2, x2] })).await;
    ceo.ok(
        "PUT",
        &path2,
        Some(json!({ "parent": p2, "effective_from": "2024-01-01",
                     "ownership": { x2.clone(): "100", s2.clone(): "100" },
                     "joined_on": { s2.clone(): "2026-01-01" },
                     "pre_grouping_losses": { s2.clone(): "0" } })),
    )
    .await;
    let r25_gap = ceo.ok("GET", &format!("{rep2}?start=2025-01-01"), None).await;
    assert_eq!(
        line(&r25_gap, &p2, "eliminated_costs").as_deref(),
        Some("0.00"),
        "between stays: {}",
        r25_gap["members"]
    );
    assert_eq!(r25_gap["result"]["accounting_income"], "20000.00", "between stays: {}", r25_gap["result"]);
    assert_eq!(sched_profit(&r25_gap), "20000.00", "schedule agrees between stays: {}", r25_gap["schedule"]);
    let r26 = ceo.ok("GET", &format!("{rep2}?start=2026-01-01"), None).await;
    assert_eq!(line(&r26, &p2, "eliminated_costs").as_deref(), Some("0.00"), "2026 after gap: {}", r26["members"]);
    assert_eq!(r26["result"]["accounting_income"], "0.00", "2026 after gap: {}", r26["result"]);
}

/// A pre-`stay_pre_grouping` record that still holds a former member's declaration in `pre_grouping_losses` with a
/// `left` entry remains computable and fileable directly, survives saving the Tax Group while the member is out, and
/// preserves the earlier stay's declaration when the member is re-admitted with a new figure (CT Law Arts. 37, 42(3)).
#[tokio::test]
async fn legacy_left_stay_preserves_declaration_across_read_save_and_rejoin() {
    let Some((mut ceo, db)) = owner("ctg-legacy-left").await else { return };
    let uid = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();

    let make_legacy_group =
        async |ceo: &mut Browser, name: &str, suffix: &str| -> (String, String, String, String, String, String) {
            let p = company(ceo, &format!("Falcon Holding {suffix} LLC"), &format!("100123456{suffix}00003")).await;
            let s = company(ceo, &format!("Falcon Services {suffix} LLC"), &format!("100345345{suffix}00003")).await;
            let x = company(ceo, &format!("Falcon Retail {suffix} LLC"), &format!("100456456{suffix}00003")).await;
            ceo.ok(
                "POST",
                &format!("/api/companies/{p}/ledger/journals"),
                Some(journal("2024-03-31", "1010", "4000", "100000")),
            )
            .await;
            ceo.ok(
                "POST",
                &format!("/api/companies/{s}/ledger/journals"),
                Some(journal("2024-03-31", "1010", "4000", "500000")),
            )
            .await;
            let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": name, "companies": [p, s, x] }))).await;
            let gid = g["id"].as_str().unwrap().to_string();
            let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
            ceo.ok(
                "PUT",
                &path,
                Some(json!({ "parent": p, "effective_from": "2024-01-01",
                         "ownership": { s.clone(): "100", x.clone(): "100" },
                         "pre_grouping_losses": { s.clone(): "100000" } })),
            )
            .await;
            ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" })))
                .await;
            take_out(ceo, &gid, json!({ "name": name, "companies": [p, x] })).await;
            let cur = ceo
                .ok("GET", "/api/groups", None)
                .await
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == gid.as_str())
                .unwrap()
                .clone();
            let mut legacy_tg = cur["tax_group"].clone();
            legacy_tg.as_object_mut().unwrap().remove("stays");
            legacy_tg.as_object_mut().unwrap().remove("stay_pre_grouping");
            legacy_tg["pre_grouping_losses"] = json!({ s.clone(): "100000" });
            let legacy = json!({
                "name": cur["name"], "companies": cur["companies"],
                "year_end_month": cur["year_end_month"], "tax_group": legacy_tg
            });
            kept_before(&db, &uid, PW, &gid, &legacy).await;
            ceo.ok("GET", "/api/groups", None).await;
            (p, s, x, gid, path, rep)
        };

    // Case A: Direct read + save while S is still out preserves 100k for unfiled 2024.
    let (p1, s1, x1, _, path1, rep1) = make_legacy_group(&mut ceo, "Falcon Legacy A", "7").await;
    let r24 = ceo.ok("GET", &format!("{rep1}?start=2024-01-01"), None).await;
    assert_eq!(line(&r24, &s1, "pre_grouping_used").as_deref(), Some("100000.00"), "direct read: {}", r24["members"]);
    // Save Tax Group while S is still out (form only sends current companies).
    ceo.ok(
        "PUT",
        &path1,
        Some(json!({ "parent": p1, "effective_from": "2024-01-01", "ownership": { x1.clone(): "100" },
                     "pre_grouping_losses": {} })),
    )
    .await;
    let r24_after_save = ceo.ok("GET", &format!("{rep1}?start=2024-01-01"), None).await;
    assert_eq!(
        line(&r24_after_save, &s1, "pre_grouping_used").as_deref(),
        Some("100000.00"),
        "after save while out: {}",
        r24_after_save["members"]
    );

    // Case B: Re-admitting S from 2027 with 0 preserves the legacy 2024 declaration of 100k.
    let (p2, s2, x2, _, path2, rep2) = make_legacy_group(&mut ceo, "Falcon Legacy B", "8").await;
    ceo.ok(
        "PUT",
        &path2,
        Some(json!({ "parent": p2, "effective_from": "2024-01-01",
                     "ownership": { s2.clone(): "100", x2.clone(): "100" },
                     "joined_on": { s2.clone(): "2027-01-01" },
                     "pre_grouping_losses": { s2.clone(): "0" } })),
    )
    .await;
    let r24_rejoin = ceo.ok("GET", &format!("{rep2}?start=2024-01-01"), None).await;
    assert_eq!(
        line(&r24_rejoin, &s2, "pre_grouping_used").as_deref(),
        Some("100000.00"),
        "after rejoin: {}",
        r24_rejoin["members"]
    );
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
}

/// Removing or re-admitting a Subsidiary must not change the historical pre-grouping loss allocation order among
/// members of an earlier Tax Period (MD 301/2024 Art. 7(3)).
#[tokio::test]
async fn historical_member_departure_preserves_pre_grouping_allocation_order() {
    let Some((mut ceo, _)) = owner("ctg-alloc-order").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon First Sub LLC", "100345345300003").await;
    let t = company(&mut ceo, "Falcon Second Sub LLC", "100456456400003").await;
    for cid in [&s, &t] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2024-03-31", "1010", "4000", "100000")),
        )
        .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Order", "companies": [p, s, t] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { s.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    // Before departure: 75% of 200,000 = 150,000 -> S uses 100,000, T uses 50,000.
    let before = ceo.ok("GET", &format!("{rep}?start=2024-01-01"), None).await;
    assert_eq!(
        (line(&before, &s, "pre_grouping_used").as_deref(), line(&before, &t, "pre_grouping_used").as_deref()),
        (Some("100000.00"), Some("50000.00")),
        "before departure: {}",
        before["members"]
    );
    // Mark 2025 filed (leaving 2024 unfiled), then remove S.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Order", "companies": [p, t] })).await;
    let after = ceo.ok("GET", &format!("{rep}?start=2024-01-01"), None).await;
    assert_eq!(
        (line(&after, &s, "pre_grouping_used").as_deref(), line(&after, &t, "pre_grouping_used").as_deref()),
        (Some("100000.00"), Some("50000.00")),
        "after S leaves: {}",
        after["members"]
    );
    // Re-admit S for 2027 (companies is now [p, t, s]): 2024 must still preserve [p, s, t] allocation.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { s.clone(): "100", t.clone(): "100" },
                     "joined_on": { s.clone(): "2027-01-01" },
                     "pre_grouping_losses": { s.clone(): "0", t.clone(): "100000" } })),
    )
    .await;
    let rejoined = ceo.ok("GET", &format!("{rep}?start=2024-01-01"), None).await;
    assert_eq!(
        (line(&rejoined, &s, "pre_grouping_used").as_deref(), line(&rejoined, &t, "pre_grouping_used").as_deref()),
        (Some("100000.00"), Some("50000.00")),
        "after S rejoins: {}",
        rejoined["members"]
    );
}

/// Deleting an unfiled final `left` entry via `effective_to` trimming must not collapse earlier disjoint completed stays
/// across an intervening standalone year (CT Law Art. 40(4), 42(6)).
#[tokio::test]
async fn trimming_unfiled_final_stay_does_not_merge_earlier_disjoint_stays() {
    let Some((mut ceo, _)) = owner("ctg-trim-merge").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s, &x] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Trim", "companies": [p, x, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    // Stay 1: 2023-07-01..2024-06-30 filed with S (100k pre-grouping).
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { x.clone(): "100", s.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    // S leaves for standalone 2024-07-01..2025-06-30; group files 2024-07-01 without S.
    take_out(&mut ceo, gid, json!({ "name": "Falcon Trim", "companies": [p, x] })).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-12-31" }))).await;
    // Stay 2: S rejoins for 2025-07-01..2026-06-30 (40k pre-grouping), filed with S, then leaves again.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { x.clone(): "100", s.clone(): "100" },
                     "joined_on": { s.clone(): "2025-07-01" },
                     "pre_grouping_losses": { s.clone(): "40000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Trim", "companies": [p, x] })).await;
    // Stay 3 (unfiled): S is admitted for 2027-07-01 and removed before any filing of that stay.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { x.clone(): "100", s.clone(): "100" },
                     "joined_on": { s.clone(): "2027-07-01" },
                     "pre_grouping_losses": { s.clone(): "0" } })),
    )
    .await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Trim", "companies": [p, x] })).await;
    // Parent ends the group at 2026-06-30 (`trim_history` deletes the unfiled 2027-07-01 `left` entry).
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { x.clone(): "100" }, "pre_grouping_losses": {} })),
    )
    .await;
    // S's standalone 2024-07-01 return between Stay 1 and Stay 2 must NOT be blocked as a group period.
    let s24 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2024-07-01"), None).await;
    assert!(!has_check(&s24, "ct_tax_group_member"), "2024-07-01 must remain standalone: {}", s24["checks"]);
    // S's 2026-07-01 return must carry out Stay 2's 40,000 dated 2025-06-30 (Stay 2 began 2025-07-01, NOT 2023-07-01).
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(
        brought_in(&s26),
        [("2025-06-30".to_string(), rust_decimal::Decimal::from(40_000))],
        "Stay 2 origin must stay 2025-06-30: {s26}"
    );
}

/// An open Tax Period must refuse to compute or file (`409 tax_group_incomplete`) when an earlier filed period in the
/// same stay omitted an active member and therefore left that member with no known opening balance provenance.
#[tokio::test]
async fn incomplete_historical_filing_refuses_open_period_without_member_balance() {
    let Some((mut ceo, db)) = owner("ctg-incomplete-prov").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s, &x] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Prov", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // File 2023-07-01 and 2025-07-01 (leaving 2024-07-01 open), then remove S.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Prov", "companies": [p, x] })).await;

    // Simulate a pre-upgrade record where 2023-07-01 was filed WITHOUT S and `stay_pre_grouping` is absent.
    let uid = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let cur = ceo
        .ok("GET", "/api/groups", None)
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == gid)
        .unwrap()
        .clone();
    let mut tg = cur["tax_group"].clone();
    tg.as_object_mut().unwrap().remove("stay_pre_grouping");
    tg["filed"][0]["lines"] = json!(
        tg["filed"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| l["company"] != s.as_str())
            .cloned()
            .collect::<Vec<_>>()
    );
    tg["filed"][0]["balances"].as_object_mut().unwrap().remove(&s);
    let legacy = json!({
        "name": cur["name"], "companies": cur["companies"],
        "year_end_month": cur["year_end_month"], "tax_group": tg
    });
    kept_before(&db, &uid, PW, gid, &legacy).await;
    ceo.ok("GET", "/api/groups", None).await;

    let (st, body) = ceo.call("GET", &format!("{rep}?start=2024-07-01"), None).await;
    assert_eq!((st, body["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_incomplete")), "{body}");
    let (st_f, body_f) = ceo
        .call("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-12-31" })))
        .await;
    assert_eq!((st_f, body_f["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_incomplete")), "{body_f}");
}

/// Disclosing a filed group return when no earlier return has a disclosure uses the filed snapshot directly without
/// failing on an unrelated unfiled historical period whose declaration is unavailable.
#[tokio::test]
async fn disclosing_filed_return_skips_unneeded_historical_replay() {
    let Some((mut ceo, db)) = owner("ctg-vd-skip").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "500000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon VD Skip", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // Mark 2025 filed (leaving 2024 unfiled), remove S, re-admit S for 2027 with 0, strip `stay_pre_grouping`.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon VD Skip", "companies": [p, x] })).await;
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "joined_on": { s.clone(): "2027-01-01" },
                     "pre_grouping_losses": { s.clone(): "0" } })),
    )
    .await;
    let uid = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let cur = ceo
        .ok("GET", "/api/groups", None)
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == gid)
        .unwrap()
        .clone();
    let mut tg = cur["tax_group"].clone();
    tg.as_object_mut().unwrap().remove("stay_pre_grouping");
    let legacy = json!({
        "name": cur["name"], "companies": cur["companies"],
        "year_end_month": cur["year_end_month"], "tax_group": tg
    });
    kept_before(&db, &uid, PW, gid, &legacy).await;
    ceo.ok("GET", "/api/groups", None).await;

    // 2024 cannot be computed, but disclosing filed 2025 (with no earlier disclosure) must succeed.
    assert_eq!(ceo.call("GET", &format!("{rep}?start=2024-01-01"), None).await.0, StatusCode::CONFLICT);
    let vd = json!({
        "start": "2025-01-01", "rows": [{ "company": p, "amount": "100000", "note": "Omitted fee" }],
        "reason": "Omitted fee", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-25"
    });
    let prev = ceo.ok("POST", &format!("{rep}/disclosures?preview=true"), Some(vd.clone())).await;
    assert_eq!(prev["after"]["taxable_income"], "600000.00", "{prev}");
    let rec = ceo.ok("POST", &format!("{rep}/disclosures"), Some(vd)).await;
    assert_eq!(rec["after"]["taxable_income"], "600000.00", "{rec}");
}

/// Disclosing a former member's second stay when all intervening periods are filed must apply the second stay's
/// declaration and never reuse the first stay's balance (CT Law Arts. 42(3), 42(6)).
#[tokio::test]
async fn disclosing_former_members_second_stay_does_not_reuse_first_stay_balance() {
    let Some((mut ceo, _)) = owner("ctg-2nd-stay-vd").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s, &x] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    for (date, cid, amount) in [
        ("2023-09-30", &p, "400000"),
        ("2024-09-30", &p, "100000"),
        ("2025-09-30", &p, "100000"),
        ("2025-09-30", &s, "100000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Stay2", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    // Stay 1 (2023-07-01): S brings 100k, retains all 100k.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    // S leaves for 2024-07-01; group files 2024-07-01 without S.
    take_out(&mut ceo, gid, json!({ "name": "Falcon Stay2", "companies": [p, x] })).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-12-31" }))).await;
    // Stay 2 (2025-07-01): S rejoins with 0 pre-grouping losses, 2025-07-01 filed, then S leaves again.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "joined_on": { s.clone(): "2025-07-01" },
                     "pre_grouping_losses": { s.clone(): "0" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Stay2", "companies": [p, x] })).await;
    // Disclose Stay 1 (2023-07-01) so `earlier_disclosed` is true when disclosing Stay 2.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-07-01", "rows": [{ "company": p, "amount": "50000" }],
                     "reason": "Parent fee", "aware_on": "2026-10-02", "submitted_on": "2026-10-03", "reference": "VD-1" })),
    )
    .await;
    // Preview disclosure on Stay 2 (2025-07-01): S must have 0 pre-grouping losses, NOT 100k from Stay 1.
    let prev = ceo
        .ok(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-07-01", "rows": [{ "company": s, "amount": "50000" }],
                         "reason": "Sub fee", "aware_on": "2026-10-04", "submitted_on": "2026-10-05", "reference": "VD-2" })),
        )
        .await;
    let s_line = prev["lines"].as_array().unwrap().iter().find(|l| l["company"] == s.as_str()).unwrap();
    assert_eq!(s_line["pre_grouping_available"], "0.00", "must not reuse Stay 1 balance: {s_line}");
    assert_eq!(s_line["pre_grouping_used"], "0.00", "must not use Stay 1 balance: {s_line}");
    assert_eq!(prev["after"]["taxable_income"], "250000.00", "{prev}");
}

/// A voluntary disclosure on a Tax Group return triggers carry recalculation when a former member later discloses its
/// own standalone return, even when the company has no earlier standalone disclosures (CT Law Arts. 37, 42).
#[tokio::test]
async fn group_disclosure_triggers_carry_recalculation_on_later_standalone_disclosure() {
    let Some((mut ceo, _)) = owner("ctg-grp-to-own-vd").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "200000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Exit", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2024-12-31",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    // S files standalone 2025 using the 100k carried out from G (taxable income 100k); no standalone disclosures exist.
    let s25 = format!("/api/companies/{s}/filings/ct/2025-01-01");
    let f25 = ceo.ok("GET", &s25, None).await;
    assert_eq!(f25["ct"]["losses"]["used"], "100000.00", "{f25}");
    file_own(&mut ceo, &s25, "2026-06-30").await;
    // Now G discloses 2024: +200k to S consumes all 100k in 2024, leaving S with 0 carry-out.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "200000" }],
                     "reason": "Omitted sales", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-G24" })),
    )
    .await;
    // S creates a voluntary disclosure on standalone 2025 (+10k): must recalculate with 0 carried-in losses.
    let d = ceo
        .ok(
            "POST",
            &format!("{s25}/disclosures"),
            Some(json!({ "rows": [{ "box": "taxable_income", "amount": "10000" }],
                         "reason": "Adjust", "aware_on": "2026-10-03" })),
        )
        .await;
    assert_eq!(d["after"]["losses"]["used"], "0.00", "must drop consumed group carry: {d}");
    assert_eq!(d["after"]["taxable_income"], "210000.00", "taxable income without 100k loss: {d}");
}

/// The pre-grouping suggestion for joining a second Tax Group considers all memberships so losses already consumed by
/// an earlier Tax Group are not offered again from an older standalone return (CT Law Arts. 37, 42(3), 42(6)).
#[tokio::test]
async fn pre_grouping_suggestion_excludes_losses_consumed_by_another_group() {
    let Some((mut ceo, _)) = owner("ctg-pre-multi-grp").await else { return };
    let p1 = company(&mut ceo, "Falcon Holding 1 LLC", "100123456700003").await;
    let p2 = company(&mut ceo, "Orchid Holding 2 LLC", "100223456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    // S incurs 100k standalone loss in 2024 and files standalone 2024.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-03-31", "6300", "1010", "100000")),
    )
    .await;
    file_own(&mut ceo, &format!("/api/companies/{s}/filings/ct/2024-01-01"), "2025-06-30").await;
    // In 2025, S is in G1 (P1 + S) and earns 200k, consuming all 100k of its pre-grouping losses.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "200000")),
    )
    .await;
    let g1 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon G1", "companies": [p1, s] }))).await;
    let gid1 = g1["id"].as_str().unwrap();
    ceo.ok(
        "PUT",
        &format!("/api/groups/{gid1}/tax-group"),
        Some(json!({ "parent": p1, "effective_from": "2025-01-01", "effective_to": "2025-12-31",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/groups/{gid1}/corporate-tax/filed"),
        Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" })),
    )
    .await;
    // G2 (P2 + S) requests pre-grouping suggestion for S joining on 2026-01-01.
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Orchid G2", "companies": [p2, s] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let hint = ceo
        .ok("GET", &format!("/api/groups/{gid2}/tax-group/pre-grouping?company={s}&joined_on=2026-01-01"), None)
        .await;
    assert_eq!(hint["amount"], "0.00", "losses consumed by G1 must not be suggested for G2: {hint}");
    assert_eq!(hint["source"], "group_return", "source must be G1's return, not superseded 2024 own_return: {hint}");
}

/// Filing a group period whose opening pre-grouping balance is zero still records a substantive ownership continuity
/// determination so a later disclosure restoring losses cannot bypass a failed continuity test (CT Law Arts. 39, 42(5)).
#[tokio::test]
async fn zero_balance_period_records_continuity_failure_against_later_disclosure() {
    let Some((mut ceo, _)) = owner("ctg-zero-cont").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    // Register shows 100% ownership change in S during 2025 (fails >50% continuity in 2025).
    let holders = format!("/api/companies/{s}/registers/shareholders");
    ceo.ok(
        "PUT",
        &holders,
        Some(json!({ "effective_on": "2023-01-01", "people": [{ "name": "Founder A", "kind": "natural", "percent": "100" }] })),
    )
    .await;
    ceo.ok(
        "PUT",
        &holders,
        Some(json!({ "effective_on": "2025-06-01", "people": [{ "name": "Buyer B", "kind": "natural", "percent": "100" }] })),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "200000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Cont", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // 2024 uses all 100k; 2025 opens with 0 and is filed without overriding continuity.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // Disclose 2024: -200k restores all 100k in 2024.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-200000" }],
                     "reason": "Reversed duplicate", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-C24" })),
    )
    .await;
    // Restored losses must be forfeited by 2025's ownership change and must not carry into 2026.
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-01-01"), None).await;
    assert_eq!(brought_in(&s26), [], "restored losses must fail 2025 continuity: {s26}");
    assert!(
        !has_check(&s26, "ct_tax_group_ceased_pre_grouping"),
        "no cessation warning after continuity failure: {}",
        s26["checks"]
    );
}

/// Exit carry-out across an unfiled intervening period must not resurrect pre-grouping or group losses that the
/// unfiled period already consumed before the later filed period (CT Law Arts. 37, 42).
#[tokio::test]
async fn exit_carry_does_not_resurrect_losses_consumed_in_unfiled_intervening_period() {
    let Some((mut ceo, _)) = owner("ctg-unfiled-gap").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    // 2023-07-01: P loses 100k (creates 100k group pool), S earns 0 (retains 100k pre-grouping).
    // 2024-07-01 (UNFILED): S earns 200k and P earns 200k -> consumes S's 100k pre-grouping AND 100k group pool!
    // 2025-07-01 (FILED): P earns 100k, S earns 0 -> stored opening balances are 0 for both.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2023-09-30", "6300", "1010", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "200000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "200000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-09-30", "1010", "4000", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Gap", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    // Skip filing 2024-07-01; file 2025-07-01 directly (replays through open 2024-07-01, consuming both pools).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Disclose 2023-07-01: P +10k (changes P's loss from 100k to 90k, does NOT change S's 100k pre-grouping balance).
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-07-01", "rows": [{ "company": p, "amount": "10000" }],
                     "reason": "Parent adj", "aware_on": "2026-10-02", "submitted_on": "2026-10-03", "reference": "VD-G23" })),
    )
    .await;
    // On exit into 2026-07-01, neither S's 100k pre-grouping nor P's 90k group loss (consumed in unfiled 2024-07-01)
    // may be resurrected.
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(brought_in(&s26), [], "S's consumed pre-grouping losses must not resurrect: {s26}");
    assert!(!has_check(&s26, "ct_tax_group_ceased_pre_grouping"), "{}", s26["checks"]);
    let p26 = ceo.ok("GET", &format!("/api/companies/{p}/filings/ct/2026-07-01"), None).await;
    assert_eq!(brought_in(&p26), [], "P's consumed group losses must not resurrect: {p26}");
}

/// When an earlier group disclosure restores pre-grouping losses that a later filed period had sufficient attributable
/// income and 75% room to absorb, exit carry-out deducts the required absorption and warns that the later filed return
/// must be revisited rather than carrying the restored losses out (CT Law Arts. 37(2), 42(3); MD 301/2024 Art. 7).
#[tokio::test]
async fn exit_carry_respects_required_absorption_and_warns_when_disclosure_restores_losses() {
    let Some((mut ceo, _)) = owner("ctg-req-absorb").await else { return };
    // Case A: Full absorption in 2025 (S earns 200k, 75% room = 150k >= 100k restored).
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for date in ["2024-03-31", "2025-03-31"] {
        ceo.ok("POST", &format!("/api/companies/{s}/ledger/journals"), Some(journal(date, "1010", "4000", "200000")))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Absorb", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // Disclose 2024: -200k to S restores all 100k in 2024.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-200000" }],
                     "reason": "Reversed duplicate", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-A24" })),
    )
    .await;
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-01-01"), None).await;
    assert_eq!(brought_in(&s26), [], "2025 had room to absorb all 100k: {s26}");
    let ch = s26["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_filed_return_losses_changed");
    assert_eq!(
        ch.map(|c| c["refs"].clone()),
        Some(json!(["2025-01-01"])),
        "must warn to revisit 2025: {}",
        s26["checks"]
    );

    // Case B: Partial absorption in 2025 (S2 earns 200k, P2 loses 120k -> group income 80k, 75% room = 60k -> 40k carries out).
    let p2 = company(&mut ceo, "Orchid Holding LLC", "100223456700003").await;
    let s2 = company(&mut ceo, "Orchid Services LLC", "100445345300003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s2}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "200000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s2}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "200000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p2}/ledger/journals"),
        Some(journal("2025-03-31", "6300", "1010", "120000")),
    )
    .await;
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Orchid Partial", "companies": [p2, s2] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let (path2, rep2) = (format!("/api/groups/{gid2}/tax-group"), format!("/api/groups/{gid2}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path2,
        Some(json!({ "parent": p2, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s2.clone(): "100" }, "pre_grouping_losses": { s2.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep2}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": s2, "amount": "-200000" }],
                     "reason": "Reversed duplicate", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-B24" })),
    )
    .await;
    let s2_26 = ceo.ok("GET", &format!("/api/companies/{s2}/filings/ct/2026-01-01"), None).await;
    assert_eq!(
        brought_in(&s2_26),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(40_000))],
        "2025 absorbs 60k leaving 40k: {s2_26}"
    );
    assert!(has_check(&s2_26, "ct_filed_return_losses_changed"), "{}", s2_26["checks"]);
}

/// Removing a Subsidiary after cessation when the final Tax Period is still unfiled keeps the cessation warning for
/// both that Subsidiary and the Parent while excluding Subsidiaries that left earlier (CT Law Art. 42(6)-(7)).
#[tokio::test]
async fn unfiled_final_period_keeps_cessation_warning_after_member_removal() {
    let Some((mut ceo, _)) = owner("ctg-unfiled-cease").await else { return };
    let own = |cid: &str| format!("/api/companies/{cid}/filings/ct/2026-01-01");
    let check_of = |f: &Value| {
        f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_tax_group_ceased_pre_grouping").cloned()
    };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s0 = company(&mut ceo, "Falcon Early LLC", "100245345300003").await;
    let s1 = company(&mut ceo, "Falcon Stayed LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Zero LLC", "100456456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Cease", "companies": [p, s0, s1, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { s0.clone(): "100", s1.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s0.clone(): "50000", s1.clone(): "100000" } })),
    )
    .await;
    // File 2024; S0 leaves before cessation; set effective_to = 2025-12-31 (leaving 2025 UNFILED); remove S1 after cessation.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Cease", "companies": [p, s1, x] })).await;
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s1.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s1.clone(): "100000" } })),
    )
    .await;
    take_out(
        &mut ceo,
        gid,
        json!({ "name": "Falcon Cease", "companies": [p, x], "left_on": { s1.clone(): "2026-01-01" } }),
    )
    .await;

    let s1_26 = ceo.ok("GET", &own(&s1), None).await;
    assert_eq!(check_of(&s1_26).map(|c| c["refs"].clone()), Some(json!(["2025-12-31"])), "S1: {}", s1_26["checks"]);
    let p_26 = ceo.ok("GET", &own(&p), None).await;
    assert_eq!(check_of(&p_26).map(|c| c["refs"].clone()), Some(json!(["2025-12-31"])), "P: {}", p_26["checks"]);
    assert!(check_of(&ceo.ok("GET", &own(&s0), None).await).is_none(), "S0 left before cessation");
}

/// Historical group periods check former members for `pre_grouping_changed`, eligibility and stay-specific ownership,
/// audit only the period's participating companies on computation and filing, and permit zero-amount removal of an
/// obsolete Art. 38 loss transfer even when a Tax Group retroactively covers that period.
#[tokio::test]
async fn historical_checks_audit_and_zero_transfer_removal() {
    let Some((mut ceo, db)) = owner("ctg-p3-hist").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let l = company(&mut ceo, "Falcon Later LLC", "100456456400003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s, &l] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    // S incurs a 100k standalone loss in 2023-07-01 and files it; later discloses it down to 30k.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2023-09-30", "6300", "1010", "100000")),
    )
    .await;
    let s23 = format!("/api/companies/{s}/filings/ct/2023-07-01");
    file_own(&mut ceo, &s23, "2024-12-31").await;

    // Create an open standalone loss transfer between S and P for 2024-07-01 before recording the Tax Group.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-09-30", "6300", "1010", "50000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "200000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon P3", "companies": [p, s, l] }))).await;
    let gid = g["id"].as_str().unwrap();
    ceo.ok(
        "PUT",
        &format!("/api/groups/{gid}/loss-transfers"),
        Some(json!({ "from": s, "to": p, "period_start": "2024-07-01", "amount": "50000", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true })),
    )
    .await;

    // Retroactively record the Tax Group from 2024-07-01 (L joins 2026-07-01).
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-07-01",
                     "ownership": { s.clone(): "100", l.clone(): "100" },
                     "joined_on": { l.clone(): "2026-07-01" },
                     "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;

    // Positive transfer is refused (409 tax_group_members), but zero-amount removal of the obsolete transfer succeeds.
    let (st_pos, err_pos) = ceo
        .call(
            "PUT",
            &format!("/api/groups/{gid}/loss-transfers"),
            Some(json!({ "from": s, "to": p, "period_start": "2024-07-01", "amount": "20000", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true })),
        )
        .await;
    assert_eq!((st_pos, err_pos["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_members")));
    let cleared = ceo
        .ok(
            "PUT",
            &format!("/api/groups/{gid}/loss-transfers"),
            Some(json!({ "from": s, "to": p, "period_start": "2024-07-01", "amount": "0", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true })),
        )
        .await;
    assert_eq!(cleared["transfers"], json!([]), "zero-amount removal must clear obsolete transfer: {cleared}");

    // Mark 2025-07-01 filed (leaving 2024-07-01 unfiled), then remove S; S discloses 2023-07-01 down to 30k.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon P3", "companies": [p, l] })).await;
    let d = ceo
        .ok(
            "POST",
            &format!("{s23}/disclosures"),
            Some(json!({ "rows": [{ "box": "taxable_income", "amount": "70000" }], "reason": "Adj", "aware_on": "2026-10-02" })),
        )
        .await;
    let did = d["id"].as_str().unwrap();
    ceo.ok("POST", &format!("/api/companies/{s}/disclosures/{did}/approve"), None).await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/disclosures/{did}/submit"),
        Some(json!({ "reference": "VD-S23", "submitted_on": "2026-10-03" })),
    )
    .await;

    // Clear prior audit log rows to test period-specific auditing cleanly.
    sqlx::query("DELETE FROM audit_log WHERE action IN ('tax_group.computed', 'tax_group.filed')")
        .execute(&db)
        .await
        .unwrap();

    // Open unfiled 2024-07-01 (S is former member, L has not joined yet):
    // - pre_grouping_changed must include S (declared 100k vs corrected 30k)
    // - S's historical ownership (100) must be preserved
    // - audit must record tax_group.computed for P and S, NOT L
    let r24 = ceo.ok("GET", &format!("{rep}?start=2024-07-01"), None).await;
    assert_eq!(
        r24["pre_grouping_changed"],
        json!([{ "company": s, "declared": "100000.00", "corrected": "30000.00" }]),
        "former member disclosure must warn: {}",
        r24["pre_grouping_changed"]
    );
    assert_eq!(line(&r24, &s, "ownership").as_deref(), Some("100"), "stay ownership kept: {}", r24["members"]);

    // File 2024-07-01: audit must record tax_group.filed for P and S, NOT L.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-12-31" }))).await;
    let actions = async |cid: &str| -> Vec<String> {
        sqlx::query_scalar("SELECT action FROM audit_log WHERE company_id = $1::uuid AND action IN ('tax_group.computed', 'tax_group.filed')")
            .bind(cid)
            .fetch_all(&db)
            .await
            .unwrap()
    };
    let s_aud = actions(&s).await;
    assert!(
        s_aud.contains(&"tax_group.computed".to_string()) && s_aud.contains(&"tax_group.filed".to_string()),
        "S audited: {s_aud:?}"
    );
    let l_aud = actions(&l).await;
    assert!(l_aud.is_empty(), "L was not a member in 2024-07-01 and must not be audited: {l_aud:?}");
}

/// Removing a Subsidiary while a future `effective_to` is already set must keep the departing company's stay on the
/// filed-return rule rather than extending it through the scheduled cessation date (CT Law Art. 40(4), 42(6)).
#[tokio::test]
async fn removing_member_with_future_effective_to_does_not_extend_stay() {
    let Some((mut ceo, _)) = owner("ctg-future-cease").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut ceo, "Falcon Retail LLC", "100456456400003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2026-03-31", "1010", "4000", "200000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Future", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    // Schedule cessation for 2027-12-31 in advance, file 2024 and 2025, then remove S in 2026.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2027-12-31",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "50000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Future", "companies": [p, x] })).await;

    // S's 2026 standalone return must NOT be blocked by the group, and G's 2026 computation must NOT include S.
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-01-01"), None).await;
    assert!(!has_check(&s26, "ct_tax_group_member"), "S 2026 must be standalone: {}", s26["checks"]);
    let g26 = ceo.ok("GET", &format!("{rep}?start=2026-01-01"), None).await;
    let g26_ids: Vec<&str> = g26["members"].as_array().unwrap().iter().filter_map(|m| m["company"].as_str()).collect();
    assert!(!g26_ids.contains(&s.as_str()), "G 2026 must not include departed S: {g26_ids:?}");

    // S was in the group for 2025, whether its return is marked filed or not.
    ceo.ok("DELETE", &format!("{rep}/filed?start=2025-01-01"), None).await;
    let s25 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2025-01-01"), None).await;
    assert!(has_check(&s25, "ct_tax_group_member"), "S 2025 stays the group's: {}", s25["checks"]);
}

/// Saving a Tax Group whose record predates `member_order` seeds historical allocation order from filed return lines
/// before current companies so a previously departed member does not lose priority (MD 301/2024 Art. 7(3)).
#[tokio::test]
async fn upgrade_save_seeds_member_order_from_filed_history() {
    let Some((mut ceo, db)) = owner("ctg-seed-order").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon First LLC", "100234567800003").await;
    let t = company(&mut ceo, "Falcon Second LLC", "100345678900003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s, &t] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    // 2023-07-01 (unfiled): S and T each earn 100k with 100k pre-grouping; 75% ceiling = 150k -> S uses 100k, T 50k.
    for cid in [&s, &t] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2023-09-30", "1010", "4000", "100000")),
        )
        .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Order", "companies": [p, s, t] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { s.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    // File 2024-07-01 (leaving 2023-07-01 open), then remove S.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-10-01" }))).await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Order", "companies": [p, t] })).await;

    // Simulate a pre-upgrade sealed record where `member_order` (and `stay_orders`) were not yet stored.
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            let tg = d["tax_group"].as_object_mut().unwrap();
            tg.remove("member_order");
            tg.remove("stay_orders");
        },
    )
    .await;

    // Routine save after upgrade must seed `member_order` from filed history [P, S, T], not current [P, T].
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { t.clone(): "100" },
                     "pre_grouping_losses": { t.clone(): "100000" } })),
    )
    .await;
    let r23 = ceo.ok("GET", &format!("{rep}?start=2023-07-01"), None).await;
    assert_eq!(
        (line(&r23, &s, "pre_grouping_used").as_deref(), line(&r23, &t, "pre_grouping_used").as_deref()),
        (Some("100000.00"), Some("50000.00")),
        "S must keep original allocation priority over T after upgrade save: {}",
        r23["members"]
    );
}

/// A member leaving a second time after re-admission preserves the second stay's allocation order ([P, T, S]) without
/// reverting it to the first stay's order ([P, S, T]) (MD 301/2024 Art. 7(3)).
#[tokio::test]
async fn second_departure_after_readmission_preserves_second_stay_allocation_order() {
    let Some((mut ceo, db)) = owner("ctg-2nd-dep-order").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Rejoin LLC", "100234567800003").await;
    let t = company(&mut ceo, "Falcon Steady LLC", "100345678900003").await;
    // Four completed periods before today (2026-12-18):
    // P1: 2023-06-01..2023-12-31 (Stay 1, [P, S, T], filed)
    // P2: 2024-01-01..2024-12-31 (S standalone)
    // P3: 2025-01-01..2025-06-30 (Stay 2, [P, T, S], open — T and S each earn 100k with 100k pre-grouping)
    // P4: 2025-07-01..2026-06-30 (Stay 2, [P, T, S], filed)
    for cid in [&p, &s, &t] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    for cid in [&s, &t] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2025-03-31", "1010", "4000", "100000")),
        )
        .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Stays", "companies": [p, s, t] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    // Stay 1 filed with [P, S, T], then S leaves.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Stays", "companies": [p, t] })).await;
    // S rejoins from 2025-01-01 -> current order is [P, T, S].
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "joined_on": { s.clone(): "2025-01-01" },
                     "ownership": { t.clone(): "100", s.clone(): "100" },
                     "pre_grouping_losses": { t.clone(): "100000", s.clone(): "100000" } })),
    )
    .await;
    let before_dep = ceo.ok("GET", &format!("{rep}?start=2025-01-01"), None).await;
    assert_eq!(
        (line(&before_dep, &t, "pre_grouping_used").as_deref(), line(&before_dep, &s, "pre_grouping_used").as_deref()),
        (Some("100000.00"), Some("50000.00")),
        "before 2nd departure T leads S: {}",
        before_dep["members"]
    );
    // File P4 (2025-07-01..2026-06-30) preserving Stay 2, then S leaves a second time.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon Stays", "companies": [p, t] })).await;
    let after_dep = ceo.ok("GET", &format!("{rep}?start=2025-01-01"), None).await;
    assert_eq!(
        (line(&after_dep, &t, "pre_grouping_used").as_deref(), line(&after_dep, &s, "pre_grouping_used").as_deref()),
        (Some("100000.00"), Some("50000.00")),
        "second departure must keep Stay 2 order [P, T, S]: {}",
        after_dep["members"]
    );
}

/// Filing a later group return after an earlier disclosure across an unfiled gap must not deduct that disclosure's
/// reduction a second time when exiting the group (CT Law Arts. 37, 42(6)).
#[tokio::test]
async fn disclosure_before_unfiled_gap_is_not_deducted_twice() {
    let Some((mut ceo, _)) = owner("ctg-no-dbl-deduct").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for cid in [&p, &s] {
        june_from_2024(&mut ceo, cid).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Provenance", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // File 2024-01-01 (S retains 100k). Disclose 2024-01-01: S +40k, P +20k -> group 60k (75%=45k) -> S uses 40k, leaves 60k.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01",
                     "rows": [{ "company": s, "amount": "40000" }, { "company": p, "amount": "20000" }],
                     "reason": "Unbooked revenue", "aware_on": "2025-06-01", "submitted_on": "2025-06-02", "reference": "VD-D23" })),
    )
    .await;
    // Leave 2024-07-01 unfiled (0 income); file 2025-07-01 (opens and closes with 60k).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(
        brought_in(&s26),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(60_000))],
        "exit carry must be 60,000 (never 20,000 from double deduction): {s26}"
    );
}

/// Restored pre-grouping losses across multiple Subsidiaries and group-level losses share one 75% ceiling in member
/// allocation order on exit (CT Law Arts. 37(2), 42(3), 42(7); MD 301/2024 Art. 7).
#[tokio::test]
async fn exit_required_absorption_shares_single_75_percent_ceiling() {
    let Some((mut ceo, _)) = owner("ctg-shared-cap").await else { return };
    // Part A: Two Subsidiaries S & T both restored 100k in 2024; 2025 shared 75% ceiling is 150k -> S absorbs 100k, T absorbs 50k.
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    let t = company(&mut ceo, "Falcon Beta LLC", "100345678900003").await;
    for cid in [&s, &t] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2024-03-31", "1010", "4000", "200000")),
        )
        .await;
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2025-03-31", "1010", "4000", "100000")),
        )
        .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Shared", "companies": [p, s, t] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01",
                     "rows": [{ "company": s, "amount": "-200000" }, { "company": t, "amount": "-200000" }],
                     "reason": "Reversed sales", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-SH24" })),
    )
    .await;
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-01-01"), None).await;
    let t26 = ceo.ok("GET", &format!("/api/companies/{t}/filings/ct/2026-01-01"), None).await;
    assert_eq!(brought_in(&s26), [], "S absorbs 100k of 150k shared ceiling: {s26}");
    assert_eq!(
        brought_in(&t26),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(50_000))],
        "T absorbs remaining 50k of 150k ceiling and carries out 50k: {t26}"
    );
    assert!(has_check(&s26, "ct_filed_return_losses_changed"), "S warned: {}", s26["checks"]);
    assert!(has_check(&t26, "ct_filed_return_losses_changed"), "T warned: {}", t26["checks"]);

    // Part B: Restored pre-grouping losses take the 75% ceiling before group losses so displaced group losses remain with Parent.
    let p2 = company(&mut ceo, "Orchid Holding LLC", "100456789000003").await;
    let s2 = company(&mut ceo, "Orchid Sub LLC", "100567890100003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p2, &s2] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    // 2023-07-01: P2 loses 150k -> 150k group pool; S2 retains 100k pre-grouping.
    // 2024-07-01: S2 earns 100k, P2 earns 100k -> group 200k (75%=150k) -> S2 uses 100k pre, group uses 50k -> 100k pool left.
    // 2025-07-01: S2 earns 200k -> group 200k (75%=150k) -> uses 0 pre, 100k group pool -> 0 left.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p2}/ledger/journals"),
        Some(journal("2023-09-30", "6300", "1010", "150000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s2}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p2}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s2}/ledger/journals"),
        Some(journal("2025-09-30", "1010", "4000", "200000")),
    )
    .await;
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Orchid Shared", "companies": [p2, s2] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let (path2, rep2) = (format!("/api/groups/{gid2}/tax-group"), format!("/api/groups/{gid2}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path2,
        Some(json!({ "parent": p2, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { s2.clone(): "100" }, "pre_grouping_losses": { s2.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-12-31" }))).await;
    ceo.ok("POST", &format!("{rep2}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Disclose 2024-07-01: -100k S2, -100k P2 -> restores S2's 100k pre-grouping AND group's 150k pool!
    // In 2025-07-01 (ceiling 150k): S2 pre-grouping takes 100k first, leaving ONLY 50k for group pool -> Parent carries out 100k!
    ceo.ok(
        "POST",
        &format!("{rep2}/disclosures"),
        Some(json!({ "start": "2024-07-01",
                     "rows": [{ "company": s2, "amount": "-100000" }, { "company": p2, "amount": "-100000" }],
                     "reason": "Reversed sales", "aware_on": "2026-10-02", "submitted_on": "2026-10-03", "reference": "VD-OR24" })),
    )
    .await;
    let s2_26 = ceo.ok("GET", &format!("/api/companies/{s2}/filings/ct/2026-07-01"), None).await;
    let p2_26 = ceo.ok("GET", &format!("/api/companies/{p2}/filings/ct/2026-07-01"), None).await;
    assert_eq!(brought_in(&s2_26), [], "S2 pre-grouping absorbs 100k in 2025-07-01: {s2_26}");
    assert_eq!(
        brought_in(&p2_26),
        [("2024-06-30".to_string(), rust_decimal::Decimal::from(100_000))],
        "group losses use only remaining 50k of 150k ceiling, leaving 100k for Parent: {p2_26}"
    );
    assert!(has_check(&p2_26, "ct_filed_return_losses_changed"), "P2 warned: {}", p2_26["checks"]);
}

/// A Subsidiary's sealed `tax_group_records` copy must not persist any group-derived loss ceiling (`pre_grouping_cap`)
/// that would expose group taxable income or another member's loss (docs/CONSOLIDATION.md, docs/CORPORATE-TAX.md).
#[tokio::test]
async fn subsidiary_sealed_record_omits_group_loss_cap() {
    let Some((mut ceo, db)) = owner("ctg-no-cap-leak").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    // S earns 1,000,000; P loses 600,000 -> group income 400,000 (75% = 300,000).
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "1000000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "6300", "1010", "600000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Privacy", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { s.clone(): "100" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    let recovery = ceo.ok("POST", &format!("/api/companies/{s}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&s)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut kept = Value::Null;
    common::edit_sealed(
        &db,
        &format!("/api/companies/{s}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| kept = d.clone(),
    )
    .await;
    let raw = kept.to_string();
    assert!(!raw.contains("pre_grouping_cap"), "Subsidiary sealed copy must not contain pre_grouping_cap: {raw}");
    assert!(!raw.contains("300000"), "Subsidiary sealed copy must not expose 75% group cap (300,000): {raw}");
}

/// When an earlier disclosure restores pre-grouping losses before an unfiled intervening period that has enough income
/// to absorb them, exit carry accounts for that intervening period's absorption rather than leaking restored losses out
/// (CT Law Arts. 37(2), 42(3)).
#[tokio::test]
async fn unfiled_intervening_period_absorbs_restored_losses_on_exit() {
    let Some((mut ceo, _)) = owner("ctg-gap-absorb").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    // 2023-07-01 (filed): S earns 80k, P earns 40k (group 120k, 75%=90k) -> S uses 80k of 100k, leaves 20k.
    // 2024-07-01 (UNFILED): S earns 200k (75%=150k) -> consumes remaining 20k, and has room for all 100k if restored!
    // 2025-07-01 (filed): S earns 0, opens 0, closes 0.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2023-09-30", "1010", "4000", "80000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2023-09-30", "1010", "4000", "40000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "200000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Intervening", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Disclose 2023-07-01: reverse S's 80k income -> restores S's 2023 closing balance to 100k.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-07-01", "rows": [{ "company": s, "amount": "-80000" }],
                     "reason": "Reversed invoice", "aware_on": "2026-10-02", "submitted_on": "2026-10-03", "reference": "VD-I23" })),
    )
    .await;
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(brought_in(&s26), [], "unfiled 2024-07-01 earned 200k and must absorb all 100k restored losses: {s26}");
}

/// A calendar transition period overlapping an already-filed Tax Group return is rejected on settings save and remains
/// covered by the group (`ct_tax_group_member` / refused for standalone approval) (CT Law Art. 40(4)-(5)).
#[tokio::test]
async fn calendar_change_overlapping_filed_group_return_blocks_standalone_approval() {
    let Some((mut ceo, db)) = owner("ctg-cal-overlap").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Cal", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2024-12-31",
                     "ownership": { s.clone(): "100" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;

    // Attempting to change S's calendar with an 18-month transition overlapping filed 2024 must be rejected.
    let (st_cal, err_cal) = ceo
        .call(
            "PUT",
            &format!("/api/companies/{s}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6,
                         "ct_transition_period_start": "2024-01-01", "ct_transition_period_end": "2025-06-30" })),
        )
        .await;
    assert_eq!(
        st_cal,
        StatusCode::UNPROCESSABLE_ENTITY,
        "calendar change over filed group return must fail: {err_cal}"
    );

    // Even if a pre-existing/legacy calendar already has the 18-month transition period, standalone approval is blocked.
    sqlx::query(
        "UPDATE companies SET ct_year_end_month = 6, \
         ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
    )
    .bind(&s)
    .execute(&db)
    .await
    .unwrap();
    let s24 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2024-01-01"), None).await;
    assert!(
        has_check(&s24, "ct_tax_group_member"),
        "overlapping period must show ct_tax_group_member: {}",
        s24["checks"]
    );
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("/api/companies/{s}/filings/ct/2024-01-01/confirm"), Some(json!({ "item": item })))
            .await;
    }
    let (st_app, err_app) =
        ceo.call("POST", &format!("/api/companies/{s}/filings/ct/2024-01-01/approve"), Some(json!({}))).await;
    assert_eq!(
        (st_app, err_app["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_member")),
        "standalone approval over filed group period must fail: {err_app}"
    );
}

/// Pre-grouping suggestions propagate earlier disclosures across a stay even when the stay's final period is unfiled,
/// and never offer a standalone filing whose period is covered by a Tax Group (CT Law Art. 42(3), (6)).
#[tokio::test]
async fn pre_grouping_suggestion_propagates_with_unfiled_final_period_and_excludes_grouped_standalone() {
    let Some((mut ceo, _)) = owner("ctg-pre-unfiled").await else { return };
    // Part A: G1 stay 2023-07-01..2026-06-30; 2023 and 2024 filed (100k); 2023 disclosed consuming all 100k; 2025 unfiled.
    let p1 = company(&mut ceo, "Falcon One LLC", "100123456700003").await;
    let p2 = company(&mut ceo, "Falcon Two LLC", "100234567800003").await;
    let s = company(&mut ceo, "Falcon Sub LLC", "100345678900003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p1, &p2, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g1 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "G1", "companies": [p1, s] }))).await;
    let gid1 = g1["id"].as_str().unwrap();
    let (path1, rep1) = (format!("/api/groups/{gid1}/tax-group"), format!("/api/groups/{gid1}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path1,
        Some(json!({ "parent": p1, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep1}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok("POST", &format!("{rep1}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-12-31" }))).await;
    // Leave 2025-07-01 unfiled; disclose 2023-07-01 consuming all 100k.
    ceo.ok(
        "POST",
        &format!("{rep1}/disclosures"),
        Some(json!({ "start": "2023-07-01", "rows": [{ "company": s, "amount": "200000" }],
                     "reason": "Unbooked sales", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-P23" })),
    )
    .await;
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "G2", "companies": [p2, s] }))).await;
    let gid2 = g2["id"].as_str().unwrap();
    let h1 = ceo
        .ok("GET", &format!("/api/groups/{gid2}/tax-group/pre-grouping?company={s}&joined_on=2026-07-01"), None)
        .await;
    assert_eq!(h1["amount"], json!("0.00"), "must propagate 2023 disclosure through 2024 despite unfiled 2025: {h1}");

    // Part B: Standalone 2025 filing saved before G3 retroactively covers 2024..2025 must not be offered when joining G4.
    let p3 = company(&mut ceo, "Orchid Three LLC", "100456789000003").await;
    let p4 = company(&mut ceo, "Orchid Four LLC", "100567890100003").await;
    let s2 = company(&mut ceo, "Orchid Sub LLC", "100678901200003").await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s2}/ledger/journals"),
        Some(journal("2025-03-31", "6300", "1010", "100000")),
    )
    .await;
    file_own(&mut ceo, &format!("/api/companies/{s2}/filings/ct/2025-01-01"), "2026-06-30").await;
    let g3 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "G3", "companies": [p3, s2] }))).await;
    let gid3 = g3["id"].as_str().unwrap();
    ceo.ok(
        "PUT",
        &format!("/api/groups/{gid3}/tax-group"),
        Some(json!({ "parent": p3, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s2.clone(): "100" } })),
    )
    .await;
    let g4 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "G4", "companies": [p4, s2] }))).await;
    let gid4 = g4["id"].as_str().unwrap();
    let h2 = ceo
        .ok("GET", &format!("/api/groups/{gid4}/tax-group/pre-grouping?company={s2}&joined_on=2026-01-01"), None)
        .await;
    assert_eq!(h2["amount"], Value::Null, "covered standalone 2025 snapshot must be excluded: {h2}");
}

/// When a disclosure restores an earlier-ordered member's pre-grouping losses so it absorbs part of a later filed
/// period's shared 75% ceiling, a later-ordered member's originally filed usage must be capped to the remaining room
/// rather than over-consuming the ceiling (CT Law Arts. 37(2), 42(6); MD 301/2024 Art. 7(2)-(3)).
#[tokio::test]
async fn exit_walk_caps_later_member_pre_grouping_used_at_remaining_shared_ceiling() {
    let Some((mut ceo, _)) = owner("ctg-cap-later-used").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    let t = company(&mut ceo, "Falcon Beta LLC", "100345678900003").await;
    // 2024: P earns 100k, S earns 100k, T earns 0 -> S uses 100k (leaves 0), T uses 0 (leaves 100k).
    // 2025: S earns 100k, T earns 100k (group 200k, 75%=150k) -> S opens 0 (uses 0), T opens 100k (uses 100k, leaves 0).
    for (cid, date, amount) in [
        (&p, "2024-03-31", "100000"),
        (&s, "2024-03-31", "100000"),
        (&s, "2025-03-31", "100000"),
        (&t, "2025-03-31", "100000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Cap Order", "companies": [p, s, t] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                     "ownership": { s.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // Disclose 2024: reverse S's 100k income -> restores S's 100k opening balance for 2025.
    // In 2025 (ceiling 150k): S (first) absorbs 100k, leaving 50k room for T -> T carries out 50k and is warned.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-C24" })),
    )
    .await;
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-01-01"), None).await;
    let t26 = ceo.ok("GET", &format!("/api/companies/{t}/filings/ct/2026-01-01"), None).await;
    assert_eq!(brought_in(&s26), [], "S absorbs 100k in 2025: {s26}");
    assert_eq!(
        brought_in(&t26),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(50_000))],
        "T must carry out 50,000 capped by remaining 75% ceiling: {t26}"
    );
    assert!(has_check(&s26, "ct_filed_return_losses_changed"), "S warned: {}", s26["checks"]);
    assert!(has_check(&t26, "ct_filed_return_losses_changed"), "T warned: {}", t26["checks"]);
}

/// Filing an intervening period after a later period was already filed invalidates the later filing's provenance so
/// losses consumed by the newly filed intervening period are never resurrected on exit (CT Law Arts. 37, 42(6)).
#[tokio::test]
async fn filing_intervening_period_later_updates_exit_carry() {
    let Some((mut ceo, _)) = owner("ctg-intervene-later").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Intervene", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // 2023-07-01 filed (100k), then disclosed consuming 40k -> leaves 60k.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-07-01",
                     "rows": [{ "company": s, "amount": "40000" }, { "company": p, "amount": "20000" }],
                     "reason": "Unbooked revenue", "aware_on": "2025-06-01", "submitted_on": "2025-06-02", "reference": "VD-IN23" })),
    )
    .await;
    // While 2024-07-01 is still open with 0 income, mark 2025-07-01 filed (carries 60k).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Now 2024-07-01 books are updated to earn 100k (75% = 75k >= 60k) and 2024-07-01 is marked filed (0 left).
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2026-10-02" }))).await;
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(brought_in(&s26), [], "2024-07-01 consumed all 60,000 so exit carry must be 0: {s26}");
}

/// A partial `stay_orders` entry recorded when a later member departs must not override a more complete historical order
/// (`filed` return or `member_order`) and demote an omitted earlier-departed participant (MD 301/2024 Art. 7(3)).
#[tokio::test]
async fn partial_stay_order_does_not_demote_omitted_historical_member() {
    let Some((mut ceo, db)) = owner("ctg-partial-order").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    let t = company(&mut ceo, "Falcon Beta LLC", "100345678900003").await;
    let u = company(&mut ceo, "Falcon Gamma LLC", "100456789000003").await;
    // 2024 open: S earns 100k, T earns 100k (group 200k, 75%=150k -> order [P, S, T, U] gives S 100k, T 50k).
    for cid in [&s, &t] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2024-03-31", "1010", "4000", "100000")),
        )
        .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Partial", "companies": [p, s, t, u] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { s.clone(): "100", t.clone(): "100", u.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    // 2024 remains open; 2025 is filed with [P, S, T, U].
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // S leaves, then simulate a pre-`stay_orders` departure by clearing S's `stay_orders` entry on Parent's record.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Partial", "companies": [p, t, u] })).await;
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(tg) = d.get_mut("tax_group").and_then(Value::as_object_mut) {
                tg.remove("stay_orders");
            }
        },
    )
    .await;
    // T now leaves, recording a partial `stay_orders` entry `[P, T, U]` that omits S.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Partial", "companies": [p, u] })).await;
    // Recomputing 2024 must preserve `[P, S, T, U]` so S remains ahead of T.
    let r24 = ceo.ok("GET", &format!("{rep}?start=2024-01-01"), None).await;
    assert_eq!(
        (line(&r24, &s, "pre_grouping_used").as_deref(), line(&r24, &t, "pre_grouping_used").as_deref()),
        (Some("100000.00"), Some("50000.00")),
        "S must stay ahead of T when T's stay_orders omits S: {}",
        r24["members"]
    );
}

/// A Subsidiary's sealed projection must not contain `prior_disclosures` (or `prior_filings`) referencing periods from
/// before the Subsidiary joined (docs/CONSOLIDATION.md).
#[tokio::test]
async fn subsidiary_projection_omits_prior_disclosure_provenance() {
    let Some((mut ceo, db)) = owner("ctg-no-prior-disc").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let t = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    let s = company(&mut ceo, "Falcon Beta LLC", "100345678900003").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Scope", "companies": [p, t] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "ownership": { t.clone(): "100" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    for (ref_no, on, amt) in [("VD-1", "2025-07-01", "400000"), ("VD-2", "2025-07-02", "50000")] {
        ceo.ok(
            "POST",
            &format!("{rep}/disclosures"),
            Some(json!({ "start": "2024-01-01", "rows": [{ "company": p, "amount": amt }],
                         "reason": "Adjustment", "aware_on": "2025-07-01", "submitted_on": on, "reference": ref_no })),
        )
        .await;
    }
    // S joins in 2025 and 2025 is marked filed.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { t.clone(): "100", s.clone(): "100" },
                     "joined_on": { s.clone(): "2025-01-01" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let recovery = ceo.ok("POST", &format!("/api/companies/{s}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&s)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut kept = Value::Null;
    common::edit_sealed(
        &db,
        &format!("/api/companies/{s}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| kept = d.clone(),
    )
    .await;
    let raw = kept.to_string();
    let filed_raw = kept["tax_group"]["filed"].to_string();
    let snaps_raw = kept["tax_group"]["exit_snapshots"].to_string();
    assert!(
        !filed_raw.contains("2024-01-01"),
        "Subsidiary filed returns must not mention pre-join 2024 period: {filed_raw}"
    );
    assert!(
        !snaps_raw.contains("2024-01-01"),
        "Subsidiary exit_snapshots must not mention pre-join 2024 period: {snaps_raw}"
    );
    assert!(!raw.contains("prior_disclosures"), "Subsidiary copy must not contain prior_disclosures: {raw}");
    assert!(!raw.contains("prior_filings"), "Subsidiary copy must not contain prior_filings: {raw}");
}

/// Unrelated tax-settings updates (such as toggling VAT reminders) must succeed when a member has a standalone draft
/// and a filed short-first-period group return, while changing CT calendar boundaries to overlap remains rejected.
#[tokio::test]
async fn unrelated_tax_settings_update_succeeds_with_short_first_group_period() {
    let Some((mut ceo, _)) = owner("ctg-settings-unrel").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    // Parent has an approved short first period Jul–Dec 2024; S has regular Jan–Dec 2024 with a saved CT draft.
    ceo.ok(
        "PUT",
        &format!("/api/companies/{p}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                     "ct_first_period_start": "2024-07-01", "ct_first_period_end": "2024-12-31" })),
    )
    .await;
    ceo.ok("PUT", &format!("/api/companies/{s}/filings/ct/2024-01-01"), Some(json!({ "adjustments": {}, "ct": {} })))
        .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Short", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-07-01", "ownership": { s.clone(): "100" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-06-30" }))).await;

    // Updating only reminders on S (leaving CT calendar unchanged) must succeed.
    let (st_rem, body_rem) = ceo
        .call(
            "PUT",
            &format!("/api/companies/{s}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01",
                         "ct_year_end_month": 12, "reminders": false })),
        )
        .await;
    assert_eq!(st_rem, StatusCode::OK, "unrelated reminder update must succeed: {body_rem}");
    assert_eq!(body_rem["reminders"], json!(false));

    // Changing S's CT calendar to overlap the filed group period must still be rejected.
    let (st_cal, err_cal) = ceo
        .call(
            "PUT",
            &format!("/api/companies/{s}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6,
                         "ct_transition_period_start": "2024-01-01", "ct_transition_period_end": "2025-06-30" })),
        )
        .await;
    assert_eq!(st_cal, StatusCode::UNPROCESSABLE_ENTITY, "overlapping CT calendar change must fail: {err_cal}");
}

/// A legacy standalone transition period partially overlapping an ended Tax Group must stay blocked for standalone
/// approval while still resolving the group's actual stay end for carry-in to the next standalone period (Art. 42(6)).
#[tokio::test]
async fn partial_overlap_transition_preserves_group_exit_carry_while_blocking_approval() {
    let Some((mut ceo, db)) = owner("ctg-overlap-carry").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Overlap Carry", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2024-12-31",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;

    // Legacy 18-month transition Jan 2024 – Jun 2025 partially overlapping the ended 2024 group.
    sqlx::query(
        "UPDATE companies SET ct_year_end_month = 6, \
         ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
    )
    .bind(&s)
    .execute(&db)
    .await
    .unwrap();
    // Standalone approval of Jan 2024 – Jun 2025 remains blocked.
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("/api/companies/{s}/filings/ct/2024-01-01/confirm"), Some(json!({ "item": item })))
            .await;
    }
    let (st_app, err_app) =
        ceo.call("POST", &format!("/api/companies/{s}/filings/ct/2024-01-01/approve"), Some(json!({}))).await;
    assert_eq!(
        (st_app, err_app["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_member")),
        "overlapping transition approval must remain blocked: {err_app}"
    );
    // Standalone Jul 2025 period must still carry in S's 100,000 from the group stay ending 2024-12-31.
    let s25 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2025-07-01"), None).await;
    assert_eq!(
        brought_in(&s25),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(100_000))],
        "Jul 2025 standalone return must carry in 100,000 from ended 2024 group stay: {s25}"
    );
}

/// Taking back the filed mark on a later period must preserve unaffected earlier exit snapshots rather than reopening
/// books of a former Subsidiary whose Owner access the Parent no longer holds.
#[tokio::test]
async fn unfiling_later_period_preserves_earlier_snapshots_without_sold_subsidiary_access() {
    let Some((mut ceo, db)) = owner("ctg-unfile-sold").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Beta LLC", "100345678900003").await;
    // Four completed periods before 2026-12-18:
    // A: 2023-06-01..2023-12-31 (filed with S), B: 2024-01-01..2024-12-31 (unfiled with S),
    // C: 2025-01-01..2025-06-30 (filed with S), D: 2025-07-01..2026-06-30 (filed without S, then unfiled).
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // Period A (2023-06-01): S earns 80k, P earns 40k -> S uses 80k of 100k, leaves 20k.
    // Period B (2024-01-01, unfiled): S earns 50k, P earns 50k (group 100k, 75%=75k) -> absorbs 50k of restored 100k, leaves 50k.
    for (cid, date, amount) in [
        (&s, "2023-09-30", "80000"),
        (&p, "2023-09-30", "40000"),
        (&s, "2024-06-30", "50000"),
        (&p, "2024-06-30", "50000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Sold", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // File A (2023-06-01), leave B (2024-01-01) unfiled, file C (2025-01-01), then disclose A while owning S.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-10-01" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": s, "amount": "-80000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-02", "submitted_on": "2025-10-03", "reference": "VD-S23" })),
    )
    .await;
    // S leaves, D (2025-07-01) is filed without S, and Parent loses Owner access to sold Subsidiary S.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Sold", "companies": [p, x] })).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();

    // Unfiling D must succeed without requiring access to sold Subsidiary S, and must retain A–C snapshots.
    let (st_unfile, err_unfile) = ceo.call("DELETE", &format!("{rep}/filed?start=2025-07-01"), None).await;
    assert_eq!(st_unfile, StatusCode::NO_CONTENT, "unfiling D must not reopen sold S's books: {err_unfile}");
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut parent_doc = Value::Null;
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| parent_doc = d.clone(),
    )
    .await;
    let snaps = &parent_doc["tax_group"]["exit_snapshots"];
    assert!(snaps.get("2023-06-01").is_some(), "A snapshot must be retained: {snaps}");
    assert_eq!(
        snaps["2025-01-01"]["pre_grouping"][&s],
        json!("50000.00"),
        "C snapshot must be retained with S's 50,000 carry: {snaps}"
    );
    assert!(snaps.get("2025-07-01").is_none(), "unfiled D snapshot must be removed: {snaps}");
    // Re-filing D without access to sold S must also succeed via the preserved snapshot prefix.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-02" }))).await;
}

/// Replay and exit-snapshot refresh must honor stale `prior_filings` provenance across subsequent periods:
/// after an earlier period is filed late and consumes a member's pre-grouping losses, a subsequent period must
/// neither reuse those exhausted losses nor reseed exit snapshots from stale intermediate balances (CT Law Arts. 37, 42).
#[tokio::test]
async fn replay_and_exit_snapshots_reject_stale_prior_filings_across_subsequent_periods() {
    let Some((mut ceo, _)) = owner("ctg-stale-replay").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Stale Replay", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // 2023-07-01 remains open (0 income); 2024-07-01 (0 income) is filed first carrying 100k.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-10-01" }))).await;
    // Now 2023-07-01 earns 100k each for P and S (75% = 150k -> S consumes all 100k) and is marked filed.
    for cid in [&p, &s] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2023-09-30", "1010", "4000", "100000")),
        )
        .await;
    }
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2025-10-02" }))).await;
    // 2025-07-01: S earns 100k; replay must see 0 pre-grouping losses available (not 100k from stale 2024-07-01).
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2025-09-30", "1010", "4000", "100000")),
    )
    .await;
    let r25 = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(
        (line(&r25, &s, "pre_grouping_available").as_deref(), line(&r25, &s, "pre_grouping_used").as_deref()),
        (Some("0.00"), Some("0.00")),
        "2025-07-01 must not reuse losses exhausted by late-filed 2023-07-01: {}",
        r25["members"]
    );
    // File 2025-07-01 and verify exit carry after 2026-06-30 is 0.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    let s_after = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(brought_in(&s_after), [], "S must exit with 0 losses: {s_after}");
}

/// Voluntary disclosure replay must walk from the earliest stale provenance point across the entire preceding filing
/// chain rather than seeding from an intermediate filing whose own provenance is stale.
#[tokio::test]
async fn disclosure_replay_invalidates_stale_intermediate_filing() {
    let Some((mut ceo, _)) = owner("ctg-stale-disc").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Stale Disc", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // Period A (2023-07-01) earns 100k each for P and S (consuming all 100k); C (2025-07-01) is filed first opening at 0.
    for cid in [&p, &s] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2023-09-30", "1010", "4000", "100000")),
        )
        .await;
    }
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Temporarily reverse A's S income and file B (2024-07-01) with stale 100k remaining.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2023-09-30", "4000", "1010", "100000")),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2026-10-02" }))).await;
    // Reinstate A's S income and file A (2023-07-01) with 0 remaining.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2023-09-30", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2026-10-03" }))).await;
    // Disclose +1,000,000 of S income in C: must open at 0 (not B's stale 100k), giving taxable income 1,000,000.
    let preview = ceo
        .ok(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-07-01", "rows": [{ "company": s, "amount": "1000000" }],
                         "reason": "Omitted sales", "aware_on": "2026-10-04" })),
        )
        .await;
    assert_eq!(
        preview["after"]["taxable_income"],
        json!("1000000.00"),
        "C disclosure must not seed from stale B balance: {preview}"
    );
}

/// Legacy filed returns serialized without `prior_filings` must still be invalidated when an intervening earlier period
/// is subsequently filed or unfiled, while clean legacy records with an unfiled gap involving a sold Subsidiary keep working.
#[tokio::test]
async fn legacy_filing_without_prior_filings_invalidated_when_intervening_period_filed_or_unfiled() {
    let Some((mut ceo, db)) = owner("ctg-legacy-prov").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    for cid in [&p, &s] {
        june_from_2024(&mut ceo, cid).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Legacy Prov", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // File and disclose 2024-01-01 (uses 40k -> leaves 60k), then file 2025-07-01 while 2024-07-01 is open (carries 60k).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01",
                     "rows": [{ "company": s, "amount": "40000" }, { "company": p, "amount": "20000" }],
                     "reason": "Unbooked revenue", "aware_on": "2025-06-01", "submitted_on": "2025-06-02", "reference": "VD-LP23" })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Simulate pre-upgrade record by stripping `prior_filings` from all stored filings and disclosures on Parent.
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    let strip_prior_filings = |d: &mut Value| {
        if let Some(filed) = d.pointer_mut("/tax_group/filed").and_then(Value::as_array_mut) {
            for f in filed {
                if let Some(obj) = f.as_object_mut() {
                    obj.remove("prior_filings");
                }
                if let Some(discs) = f.get_mut("disclosures").and_then(Value::as_array_mut) {
                    for disc in discs {
                        if let Some(obj) = disc.as_object_mut() {
                            obj.remove("prior_filings");
                        }
                    }
                }
            }
        }
    };
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        strip_prior_filings,
    )
    .await;
    // Now book 100k income in 2024-07-01 (consuming all 60k) and mark 2024-07-01 filed.
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-09-30", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2026-10-02" }))).await;
    let s26 = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(brought_in(&s26), [], "legacy 2025-07-01 must not revive 60,000 after 2024-07-01 is filed: {s26}");

    // Also verify unfiling 2024-07-01 invalidates a legacy 2025-07-01 without `prior_filings`.
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        strip_prior_filings,
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{s}/ledger/journals"),
        Some(journal("2024-09-30", "4000", "1010", "100000")),
    )
    .await;
    ceo.ok("DELETE", &format!("{rep}/filed?start=2024-07-01"), None).await;
    let s26_after = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(
        brought_in(&s26_after),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(60_000))],
        "unfiling 2024-07-01 with reversed income must restore 60,000 through legacy 2025-07-01: {s26_after}"
    );
}

/// Clean legacy records without `prior_filings` and without disclosures must continue computing and filing later
/// periods even when an earlier unfiled gap involved a former Subsidiary whose Owner access was lost.
#[tokio::test]
async fn clean_legacy_record_without_prior_filings_does_not_reopen_sold_subsidiary_gap() {
    let Some((mut ceo, db)) = owner("ctg-clean-legacy-sold").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Clean Legacy", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" } })),
    )
    .await;
    // File A (2023-06-01), leave B (2024-01-01) open, file C (2025-01-01) with NO disclosures.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // S leaves, strip `prior_filings` to simulate a pre-upgrade record, and revoke S membership.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Clean Legacy", "companies": [p, x] })).await;
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(filed) = d.pointer_mut("/tax_group/filed").and_then(Value::as_array_mut) {
                for f in filed {
                    if let Some(obj) = f.as_object_mut() {
                        obj.remove("prior_filings");
                    }
                }
            }
        },
    )
    .await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    // Computing and filing D (2025-07-01) must succeed without reopening open B or sold Subsidiary S.
    ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
}

/// Upgraded records with a clean filed period before the first disclosed period (so `exit_snapshots` starts at the
/// first disclosed period) must still preserve their snapshot prefix on later unfiling without reopening sold
/// Subsidiary books.
#[tokio::test]
async fn unfiling_later_period_preserves_upgraded_snapshots_with_leading_clean_period() {
    let Some((mut ceo, db)) = owner("ctg-pre17-prefix").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Beta LLC", "100345678900003").await;
    // 5 completed periods before 2026-12-18:
    // P0: 2023-06-01..2023-12-31 (clean, filed), P1: 2024-01-01..2024-06-30 (disclosed),
    // P2: 2024-07-01..2024-12-31 (open with S), P3: 2025-01-01..2025-06-30 (filed with S),
    // P4: 2025-07-01..2026-06-30 (filed without S, then unfiled).
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    for (cid, date, amount) in [
        (&s, "2024-03-31", "80000"),
        (&p, "2024-03-31", "40000"),
        (&s, "2024-09-30", "50000"),
        (&p, "2024-09-30", "50000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Pre17", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2024-09-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-80000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-P17" })),
    )
    .await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Pre17", "companies": [p, x] })).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Simulate an upgraded legacy record where `exit_snapshots` has no entry for clean 2023-06-01 and `prior_filings` is absent.
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(snaps) = d.pointer_mut("/tax_group/exit_snapshots").and_then(Value::as_object_mut) {
                snaps.remove("2023-06-01");
            }
            if let Some(filed) = d.pointer_mut("/tax_group/filed").and_then(Value::as_array_mut) {
                for f in filed {
                    if let Some(obj) = f.as_object_mut() {
                        obj.remove("prior_filings");
                    }
                    if let Some(discs) = f.get_mut("disclosures").and_then(Value::as_array_mut) {
                        for disc in discs {
                            if let Some(obj) = disc.as_object_mut() {
                                obj.remove("prior_filings");
                            }
                        }
                    }
                }
            }
        },
    )
    .await;
    // Parent loses Owner access to sold Subsidiary S.
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    let (st, err) = ceo.call("DELETE", &format!("{rep}/filed?start=2025-07-01"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT, "unfiling 2025-07-01 must keep upgraded snapshot prefix: {err}");
}

/// Saving a Parent Tax Group whose persisted `exit_snapshots` were written by an older version (version < 2) must
/// recompute and upgrade those snapshots (propagating the fixed carry to Subsidiary copies).
#[tokio::test]
async fn legacy_defective_exit_snapshot_refreshed_on_save() {
    let Some((mut ceo, db)) = owner("ctg-snap-ver").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    let t = company(&mut ceo, "Falcon Beta LLC", "100345678900003").await;
    for (cid, date, amount) in [
        (&p, "2024-03-31", "100000"),
        (&s, "2024-03-31", "100000"),
        (&s, "2025-03-31", "100000"),
        (&t, "2025-03-31", "100000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Ver", "companies": [p, s, t] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    let tg_def = json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": "2025-12-31",
                         "ownership": { s.clone(): "100", t.clone(): "100" },
                         "pre_grouping_losses": { s.clone(): "100000", t.clone(): "100000" } });
    ceo.ok("PUT", &path, Some(tg_def.clone())).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": s, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-V24" })),
    )
    .await;
    // Corrupt stored snapshot on Parent and Subsidiary T to a legacy defective unversioned state (T = 0).
    for cid in [&p, &t] {
        let recovery =
            ceo.ok("POST", &format!("/api/companies/{cid}/recovery-key"), Some(json!({ "password": PW }))).await;
        let row: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
                .bind(&gid)
                .bind(cid)
                .fetch_one(&db)
                .await
                .unwrap();
        common::edit_sealed(
            &db,
            &format!("/api/companies/{cid}"),
            recovery["recovery_key"].as_str().unwrap(),
            "tax_group_records",
            &row.to_string(),
            |d| {
                if let Some(snap) = d.pointer_mut("/tax_group/exit_snapshots/2025-01-01").and_then(Value::as_object_mut)
                {
                    snap.remove("version");
                    if let Some(pg) = snap.get_mut("pre_grouping").and_then(Value::as_object_mut) {
                        pg.insert(t.clone(), json!("0.00"));
                    }
                }
            },
        )
        .await;
    }
    // Re-saving the Tax Group definition must detect version < 2 and recompute/re-project T's 50,000 carry.
    ceo.ok("PUT", &path, Some(tg_def)).await;
    let t26 = ceo.ok("GET", &format!("/api/companies/{t}/filings/ct/2026-01-01"), None).await;
    assert_eq!(
        brought_in(&t26),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(50_000))],
        "re-saving Parent must refresh legacy unversioned snapshot and restore T's 50,000 carry: {t26}"
    );
}

/// When an intervening unfiled period's books are accessible and subsequently edited, filing a later period must
/// recompute that open gap rather than blindly reusing an outdated earlier snapshot prefix.
#[tokio::test]
async fn filing_later_period_recomputes_accessible_unfiled_gap_when_books_change() {
    let Some((mut ceo, db)) = owner("ctg-gap-edited").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Alpha LLC", "100234567800003").await;
    for cid in [&p, &s] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // A (2023-06-01): S earns 100k, P earns 40k -> S uses 100k.
    // B (2024-01-01): open with 0 income initially.
    // C (2025-01-01): S earns 40k, P earns 20k (75%=45k) -> filed using 0 of S's losses.
    for (cid, date, amount) in [
        (&s, "2023-09-30", "100000"),
        (&p, "2023-09-30", "40000"),
        (&s, "2025-03-31", "40000"),
        (&p, "2025-03-31", "20000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Gap Edit", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "effective_to": "2026-06-30",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Disclose A restoring 100k of S's losses -> C snapshot absorbs 40k, leaving 60k + revisit warning.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": s, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-GE23" })),
    )
    .await;
    // Now B's books are corrected so S earns 100k and P earns 40k (75%=105k -> B consumes all 100k!).
    for (cid, amount) in [(&s, "100000"), (&p, "40000")] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2024-06-30", "1010", "4000", amount)),
        )
        .await;
    }
    // Parent files D (2025-07-01, 0 income); exit snapshot must reflect B's updated books (0 remaining, not 60k).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    let s_after = ceo.ok("GET", &format!("/api/companies/{s}/filings/ct/2026-07-01"), None).await;
    assert_eq!(
        brought_in(&s_after),
        [],
        "filing D must recompute accessible gap B so S exits with 0, not stale 60,000: {s_after}"
    );
}

/// Losing access to a former Subsidiary from an earlier unfiled gap must not change the continuing group's ordinary
/// replay taxable income: fallback must restore the ordinary-replay checkpoint (recorded usage), not the exit snapshot
/// (mandatory absorption), and Subsidiary projections must omit `replay`.
#[tokio::test]
async fn replay_fallback_uses_ordinary_replay_checkpoint_not_exit_snapshot() {
    let Some((mut ceo, db)) = owner("ctg-replay-ckpt").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // A (2023-06-01): X earns 100k, P earns 40k -> X uses all 100k.
    // B (2024-01-01): open with S and X (0 income).
    // C (2025-01-01): X earns 200k (filed using 0 of X's losses).
    // D (2025-07-01): X earns 1,000,000.
    for (cid, date, amount) in [
        (&x, "2023-09-30", "100000"),
        (&p, "2023-09-30", "40000"),
        (&x, "2025-03-31", "200000"),
        (&x, "2025-09-30", "1000000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Replay", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Disclose A restoring X's 100k: exit snapshot at C consumes 100k (0 left), ordinary replay keeps C's 0 used (100k left).
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": x, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-RC23" })),
    )
    .await;
    // S leaves after C.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Replay", "companies": [p, x] })).await;
    // With access to S: D opens with X having 100k -> taxable_income = 900,000, losses_changed = ["2025-01-01"].
    let d_with = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(d_with["result"]["taxable_income"], json!("900000.00"), "{d_with}");
    assert_eq!(d_with["losses_changed"], json!(["2025-01-01"]), "{d_with}");

    // Verify Subsidiary X's sealed copy never contains Parent-only `replay` checkpoint data.
    let recovery = ceo.ok("POST", &format!("/api/companies/{x}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&x)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut sub_doc = Value::Null;
    common::edit_sealed(
        &db,
        &format!("/api/companies/{x}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| sub_doc = d.clone(),
    )
    .await;
    assert!(!sub_doc.to_string().contains("\"replay\""), "Subsidiary projection must omit replay: {sub_doc}");

    // Revoke Owner access to sold Subsidiary S: D's taxable income must remain identical (900,000, not 1,000,000).
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    let d_without = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(
        d_without["result"]["taxable_income"],
        json!("900000.00"),
        "losing access to sold S must not change D's taxable income: {d_without}"
    );
    assert_eq!(d_without["losses_changed"], json!(["2025-01-01"]), "{d_without}");
}

/// Replay checkpoint fallback must preserve prior-period revenue from computed unfiled gaps so losing access to a
/// former Subsidiary never falsely advertises Small Business Relief (`sbr_available`).
#[tokio::test]
async fn replay_fallback_preserves_unfiled_gap_sbr_revenue_blocker() {
    let Some((mut ceo, db)) = owner("ctg-sbr-ckpt").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // A (2023-06-01): 100k revenue.
    // B (2024-01-01, open): S books 4,000,000 revenue (> 3M SBR threshold) and 4,000,000 expense.
    // C (2025-01-01, filed): 500k revenue (< 3M).
    // D (2025-07-01, open): 1,000,000 revenue and 1,000,000 profit (positive tax).
    for (cid, date, dr, cr, amount) in [
        (&p, "2023-09-30", "1010", "4000", "100000"),
        (&s, "2024-06-30", "1010", "4000", "4000000"),
        (&s, "2024-06-30", "6300", "1010", "4000000"),
        (&p, "2025-03-31", "1010", "4000", "500000"),
        (&p, "2025-09-30", "1010", "4000", "1000000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, dr, cr, amount))).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon SBR", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": p, "amount": "500000" }],
                     "reason": "Omitted revenue", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-SBR" })),
    )
    .await;
    take_out(&mut ceo, gid, json!({ "name": "Falcon SBR", "companies": [p, x] })).await;

    let d_with = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(d_with["result"]["sbr_eligible"], json!(false), "{d_with}");
    assert!(
        d_with["result"]["sbr_blockers"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "earlier_period_above_limit")),
        "{d_with}"
    );

    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    let d_without = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(
        d_without["result"]["sbr_eligible"],
        json!(false),
        "losing access to sold S must not falsely mark D sbr_eligible: {d_without}"
    );
    assert!(
        d_without["result"]["sbr_blockers"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "earlier_period_above_limit")),
        "earlier_period_above_limit blocker must be preserved in checkpoint: {d_without}"
    );
    assert!(
        !d_without["result"]["warnings"].as_array().is_some_and(|a| a.iter().any(|v| v == "sbr_available")),
        "sbr_available warning must not be emitted: {d_without}"
    );
}

/// Restoring a legacy Corporate Tax year-end must succeed when only group returns exist and the proposed calendar
/// restores the exact boundaries of a misaligned filed group interval, while non-restoring shifts stay blocked.
#[tokio::test]
async fn legacy_calendar_restoration_succeeds_with_only_group_returns() {
    let Some((mut ceo, db)) = owner("ctg-legacy-cal").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Legacy Cal", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100" } })),
    )
    .await;
    // File Jan–Dec 2025 group return; Parent has no standalone CT filings.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // Simulate older installation changing Parent's year-end to June without a transition.
    sqlx::query("UPDATE companies SET ct_year_end_month = 6 WHERE id = $1::uuid").bind(&p).execute(&db).await.unwrap();
    // Shifting to March (does not restore Jan–Dec 2025) must still require a transition period.
    let (st_bad, err_bad) = ceo
        .call(
            "PUT",
            &format!("/api/companies/{p}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 3 })),
        )
        .await;
    assert_eq!(
        (st_bad, err_bad["fields"]["ct_transition_period_start"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "non-restoring calendar change must still require transition: {err_bad}"
    );
    // Restoring December (matches exact filed group interval 2025-01-01..2025-12-31) must succeed.
    let (st_ok, body_ok) = ceo
        .call(
            "PUT",
            &format!("/api/companies/{p}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 })),
        )
        .await;
    assert_eq!(st_ok, StatusCode::OK, "restoring legacy calendar matching filed group return must succeed: {body_ok}");
    assert_eq!(body_ok["ct_year_end_month"], json!(12));
}

/// Voluntary disclosure on a filing whose own `prior_filings` match all earlier returns must still replay when an
/// intermediate predecessor's provenance is stale (e.g. legacy C filed over stale B after late-filed A).
#[tokio::test]
async fn disclosure_triggers_replay_when_intermediate_filing_is_stale_even_if_target_fingerprints_match() {
    let Some((mut ceo, db)) = owner("ctg-disc-trans").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Services LLC", "100345345300003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6 });
    for cid in [&p, &s] {
        ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Trans Disc", "companies": [p, s] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-07-01",
                     "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): "100000" } })),
    )
    .await;
    // B (2024-07-01) filed first with 100k remaining; then A (2023-07-01) earns 100k each and is filed consuming all 100k.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-10-01" }))).await;
    for cid in [&p, &s] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2023-09-30", "1010", "4000", "100000")),
        )
        .await;
    }
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-07-01", "filed_on": "2025-10-02" }))).await;
    // C (2025-07-01) is filed now (records valid fingerprints for BOTH A and B).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Simulate a legacy C filed using B's stale 100k balance while recording valid fingerprints for A and B.
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(filed) = d.pointer_mut("/tax_group/filed").and_then(Value::as_array_mut) {
                for f in filed {
                    if f["start"] == "2025-07-01" {
                        if let Some(bal) = f.get_mut("balances").and_then(Value::as_object_mut) {
                            bal.insert(s.clone(), json!("100000.00"));
                        }
                        if let Some(lines) = f.get_mut("lines").and_then(Value::as_array_mut) {
                            for ln in lines {
                                if ln["company"] == s {
                                    ln["pre_grouping_available"] = json!("100000.00");
                                }
                            }
                        }
                    }
                }
            }
        },
    )
    .await;
    // Disclosing +1,000,000 of S income in C must detect stale intermediate B and supply 0 opening losses -> 1,000,000.
    let preview = ceo
        .ok(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-07-01", "rows": [{ "company": s, "amount": "1000000" }],
                         "reason": "Omitted sales", "aware_on": "2026-10-04" })),
        )
        .await;
    assert_eq!(
        preview["after"]["taxable_income"],
        json!("1000000.00"),
        "C disclosure must replay past stale intermediate B even when C's own fingerprints match: {preview}"
    );
}

/// Disclosing a non-final filed return must reuse untouched replay checkpoints strictly before the disclosed period
/// during `rd_overused` so a sold Subsidiary from an earlier unfiled gap never blocks the disclosure.
#[tokio::test]
async fn disclosing_later_period_uses_checkpoint_before_disclosure_for_rd_overused_when_gap_subsidiary_sold() {
    let Some((mut ceo, db)) = owner("ctg-rd-ckpt").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    // 5 periods: A (2023-06-01), B (2024-01-01 open with S), C (2024-07-01 filed with S),
    // D (2025-01-01 filed without S), E (2025-07-01 filed without S).
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon RD Ckpt", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" } })),
    )
    .await;
    // File C first, then file A while S is accessible so B's gap is captured into C's version-2 replay checkpoint.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-03-31" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2025-04-01" }))).await;
    // S leaves after C and is sold.
    take_out(&mut ceo, gid, json!({ "name": "Falcon RD Ckpt", "companies": [p, x] })).await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    // File D (2025-01-01) and E (2025-07-01) without S.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-10-01" }))).await;
    // Preview and submit a disclosure on D (not the last filed period): rd_overused checks E via C's checkpoint.
    let (st_prev, prev) = ceo
        .call(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-01-01", "rows": [{ "company": x, "amount": "500000" }],
                         "reason": "Omitted revenue", "aware_on": "2026-10-02" })),
        )
        .await;
    assert_eq!(st_prev, StatusCode::OK, "disclosure preview on D must reuse C's checkpoint in rd_overused: {prev}");
    let (st_sub, sub) = ceo
        .call(
            "POST",
            &format!("{rep}/disclosures"),
            Some(json!({ "start": "2025-01-01", "rows": [{ "company": x, "amount": "500000" }],
                         "reason": "Omitted revenue", "aware_on": "2026-10-02", "submitted_on": "2026-10-03",
                         "reference": "VD-RD25" })),
        )
        .await;
    assert_eq!(st_sub, StatusCode::OK, "submitting disclosure on D must succeed without opening sold S: {sub}");
}

/// Unfiling a later return on a clean legacy record (without `prior_filings` or disclosures) must not stamp downstream
/// legacy filings in a way that reopens an earlier unfiled gap involving a sold Subsidiary.
#[tokio::test]
async fn unfiling_later_legacy_return_does_not_reopen_sold_subsidiary_gap() {
    let Some((mut ceo, db)) = owner("ctg-legacy-unfile").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Leg Unfile", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" } })),
    )
    .await;
    // File A (2023-06-01) with S, leave B (2024-01-01) open with S (stay ending 2024-06-30, strictly before C),
    // and file C (2024-07-01) and D (2025-01-01) with [P, X] only (no disclosures).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Leg Unfile", "companies": [p, x] })).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-03-31" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Strip `prior_filings` and `exit_snapshots` and record S's historical stay covering A..=B (strictly before C)
    // to simulate a clean pre-upgrade record with an unaffected sold-Subsidiary gap before C, then revoke S access.
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(tg) = d.get_mut("tax_group").and_then(Value::as_object_mut) {
                tg.remove("exit_snapshots");
                tg.insert("stays".into(), json!({ s.clone(): [["2023-06-01", "2024-06-30"]] }));
            }
            if let Some(filed) = d.pointer_mut("/tax_group/filed").and_then(Value::as_array_mut) {
                for f in filed {
                    if let Some(obj) = f.as_object_mut() {
                        obj.remove("prior_filings");
                    }
                }
            }
        },
    )
    .await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    // Unfiling C must succeed without reopening sold Subsidiary S in unaffected prefix gap B (< C).
    let (st, err) = ceo.call("DELETE", &format!("{rep}/filed?start=2024-07-01"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT, "unfiling C on clean legacy record must not reopen sold S in B: {err}");
}

/// When replay must resume across an inaccessible unfiled gap and the persisted snapshot lacks an ordinary-replay
/// checkpoint (`replay: None`), replay must fail closed with `409 historical_member_unavailable` instead of copying
/// mandatory exit-walk pools or rebuilding filed-only SBR revenue history.
#[tokio::test]
async fn replay_fails_closed_when_resume_snapshot_lacks_replay_checkpoint() {
    let Some((mut ceo, db)) = owner("ctg-no-replay-ckpt").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    for (cid, date, dr, cr, amount) in [
        (&x, "2023-09-30", "1010", "4000", "100000"),
        (&p, "2023-09-30", "1010", "4000", "40000"),
        (&s, "2024-06-30", "1010", "4000", "4000000"),
        (&s, "2024-06-30", "6300", "1010", "4000000"),
        (&x, "2025-03-31", "1010", "4000", "200000"),
        (&x, "2025-09-30", "1010", "4000", "1000000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, dr, cr, amount))).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon No Ckpt", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": x, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-NC23" })),
    )
    .await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon No Ckpt", "companies": [p, x] })).await;
    // Strip `replay` (and `version`) from stored exit_snapshots to simulate a legacy snapshot, then lose access to S.
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(snaps) = d.pointer_mut("/tax_group/exit_snapshots").and_then(Value::as_object_mut) {
                for snap in snaps.values_mut() {
                    if let Some(obj) = snap.as_object_mut() {
                        obj.remove("replay");
                        obj.remove("version");
                    }
                }
            }
        },
    )
    .await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    let (st, body) = ceo.call("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(
        (st, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("historical_member_unavailable")),
        "missing replay checkpoint across sold-Subsidiary gap must fail closed: {body}"
    );
}

/// Removing a member while its books are still accessible must refresh existing version-2 gap-dependent checkpoints so
/// edits to an intervening unfiled gap are persisted before access to the departing member is lost.
#[tokio::test]
async fn removing_member_refreshes_accessible_version2_gap_checkpoints_before_access_loss() {
    let Some((mut ceo, db)) = owner("ctg-rm-refresh").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // A (2023-06-01): X earns 100k, P earns 40k -> X uses all 100k.
    // B (2024-01-01): open with 0 income initially.
    // C (2025-01-01): 0 income.
    // D (2025-07-01): X earns 1,000,000.
    for (cid, date, amount) in
        [(&x, "2023-09-30", "100000"), (&p, "2023-09-30", "40000"), (&x, "2025-09-30", "1000000")]
    {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Rm Refresh", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Disclose A restoring X's 100k -> writes version-2 checkpoint at C retaining X = 100,000.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": x, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-RM23" })),
    )
    .await;
    // Now B's books are corrected so X earns 100k and P earns 40k (B consumes all 100k of X's losses!).
    for (cid, amount) in [(&x, "100000"), (&p, "40000")] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2024-06-30", "1010", "4000", amount)),
        )
        .await;
    }
    // Parent removes S while S is still accessible, then loses access to S.
    take_out(&mut ceo, gid, json!({ "name": "Falcon Rm Refresh", "companies": [p, x] })).await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    // D must see X's refreshed 0 balance (taxable income 1,000,000), not the stale 100k version-2 checkpoint (900,000).
    let d_after = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(
        d_after["result"]["taxable_income"],
        json!("1000000.00"),
        "removing S must refresh accessible version-2 gap checkpoint so D sees 0 losses for X: {d_after}"
    );
}

/// Unfiling an earlier legacy return when an inaccessible sold-Subsidiary gap lies AFTER the changed period must
/// preserve downstream invalidation and fail closed (`409 historical_member_unavailable`) instead of silently clearing
/// invalidation and reviving obsolete losses.
#[tokio::test]
async fn unfiling_earlier_legacy_return_fails_closed_when_later_gap_has_sold_subsidiary() {
    let Some((mut ceo, db)) = owner("ctg-leg-unfile-after").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // A (2023-06-01): P loses 100k -> 100k group loss.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2023-09-30", "6300", "1010", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Leg After", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    // S joins in open B (2024-01-01).
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "joined_on": { s.clone(): "2024-01-01" } })),
    )
    .await;
    // File A (carrying 100k loss), leave B open with S, file C (2024-07-01) carrying A's 100k loss.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-03-31" }))).await;
    // S leaves after C and is sold; strip `prior_filings` and `exit_snapshots` to simulate a legacy record.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Leg After", "companies": [p, x] })).await;
    let recovery = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        recovery["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(tg) = d.get_mut("tax_group").and_then(Value::as_object_mut) {
                tg.remove("exit_snapshots");
            }
            if let Some(filed) = d.pointer_mut("/tax_group/filed").and_then(Value::as_array_mut) {
                for f in filed {
                    if let Some(obj) = f.as_object_mut() {
                        obj.remove("prior_filings");
                    }
                }
            }
        },
    )
    .await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    // Correct A's books to 0 loss, then try to unfile A: B (after A) has sold S, so unfiling A must fail closed!
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2023-09-30", "1010", "4000", "100000")),
    )
    .await;
    let (st, err) = ceo.call("DELETE", &format!("{rep}/filed?start=2023-06-01"), None).await;
    assert_eq!(
        (st, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("historical_member_unavailable")),
        "unfiling A when later gap B has sold S must not silently clear C's invalidation: {err}"
    );
}

/// Saving a Tax Group definition must refresh `exit_snapshots` against the PROPOSED definition (updated declarations
/// and cessation dates), not the previous definition before the save.
#[tokio::test]
async fn put_tax_group_refreshes_snapshots_against_proposed_declaration_and_cessation() {
    let Some((mut ceo, db)) = owner("ctg-put-proposed").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let x = company(&mut ceo, "Falcon Joiner LLC", "100345678900003").await;
    for cid in [&p, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2023-09-30", "1010", "4000", "500000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Proposed", "companies": [p, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    // X joins in open B (2024-01-01) with 100k declared pre-grouping losses; B and C have zero income.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { x.clone(): "100" },
                     "joined_on": { x.clone(): "2024-01-01" },
                     "pre_grouping_losses": { x.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": p, "amount": "10000" }],
                     "reason": "Parent adj", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-PR23" })),
    )
    .await;
    // Correct X's pre-grouping declaration to 0 and set cessation at C (2025-06-30) in the SAME save.
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "effective_to": "2025-06-30",
                     "ownership": { x.clone(): "100" },
                     "joined_on": { x.clone(): "2024-01-01" },
                     "pre_grouping_losses": { x.clone(): "0" } })),
    )
    .await;
    // X's standalone 2025-07-01 return must see 0 brought-in losses, NOT stale 100k from the old declaration.
    let x_after = ceo.ok("GET", &format!("/api/companies/{x}/filings/ct/2025-07-01"), None).await;
    assert_eq!(
        brought_in(&x_after),
        [],
        "definition save must refresh exit_snapshots against the proposed 0 declaration: {x_after}"
    );
}

/// Pre-removal snapshot refresh must propagate substantive historical computation errors (such as `bank_capital_only`)
/// instead of swallowing them and leaving stale version-2 checkpoints intact.
#[tokio::test]
async fn removing_member_propagates_substantive_refresh_error_instead_of_preserving_stale_checkpoint() {
    let Some((mut ceo, db)) = owner("ctg-rm-err").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Bank LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    for (cid, date, amount) in [(&x, "2023-09-30", "100000"), (&p, "2023-09-30", "40000")] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Bank Err", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000" },
                     "realisation": { "option": "fair_value", "from": "2023-06-01", "accounts": ["7410"] } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Disclose A restoring X's 100k -> writes checkpoint at C retaining X = 100k.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": x, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-BE23" })),
    )
    .await;
    // Correct open B's books to consume X's 100k, and classify departing S as a bank while fair-value election applies.
    for (cid, amount) in [(&x, "100000"), (&p, "40000")] {
        ceo.ok(
            "POST",
            &format!("/api/companies/{cid}/ledger/journals"),
            Some(journal("2024-06-30", "1010", "4000", amount)),
        )
        .await;
    }
    ceo.ok("PUT", &format!("/api/companies/{s}/ct-profile"), Some(json!({ "bank_or_insurer": true }))).await;
    let (st, err) = ceo
        .call(
            "PUT",
            &format!("/api/groups/{gid}"),
            Some(json!({ "name": "Falcon Bank Err", "companies": [p, x], "left_on": { s: "2025-07-01" } })),
        )
        .await;
    assert_eq!(
        (st, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("bank_capital_only")),
        "removing S must propagate bank_capital_only from historical B instead of freezing stale checkpoint: {err}"
    );
}

/// When a legacy calendar overlap skips an unfiled leading predecessor period, book-based refresh and replay must
/// preserve the existing book-derived snapshot instead of seeding from the later filing's stale closing pool.
#[tokio::test]
async fn legacy_calendar_overlap_preserves_leading_unfiled_book_derived_snapshot() {
    let Some((mut ceo, db)) = owner("ctg-cal-overlap").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    for cid in [&p, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
    }
    // A (2023-06-01..2023-12-31): P loses 100k -> 100k group loss. B (2024-01-01..2024-12-31): 0 income, carries 100k.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2023-09-30", "6300", "1010", "100000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Overlap", "companies": [p, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "ownership": { x.clone(): "100" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    // Correct A's books to 0 loss and unfile A -> writes correct zero book-derived snapshot at B.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2023-09-30", "1010", "4000", "100000")),
    )
    .await;
    ceo.ok("DELETE", &format!("{rep}/filed?start=2023-06-01"), None).await;
    // Simulate a legacy calendar treating 2023-06-01..2024-05-31 as one period (overlaps frozen B, skipping A).
    for cid in [&p, &x] {
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 12, ct_first_period_start = '2023-06-01', \
             ct_first_period_end = '2024-05-31', ct_transitions = '[]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // Save a group update while the overlapping calendar is active: must NOT overwrite B's zero snapshot with B's stale 100k!
    take_out(&mut ceo, gid, json!({ "name": "Falcon Overlap Renamed", "companies": [p, x] })).await;
    // Also verify replay of an open period after B (2025-01-01) sees 0 losses (from B's preserved zero checkpoint), not 100k.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "500000")),
    )
    .await;
    let c25 = ceo.ok("GET", &format!("{rep}?start=2025-01-01"), None).await;
    assert_eq!(
        c25["result"]["losses_available"],
        json!("0.00"),
        "replay under legacy overlapping calendar must preserve B's zero checkpoint, not seed stale 100k: {c25}"
    );
    // Restore original calendar on P and X, set cessation at B (2024-12-31), and verify P's exit return sees 0 losses.
    for cid in [&p, &x] {
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 12, ct_first_period_start = '2023-06-01', \
             ct_first_period_end = '2023-12-31', ct_transitions = '[]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "effective_to": "2024-12-31",
                     "ownership": { x.clone(): "100" } })),
    )
    .await;
    let p25 = ceo.ok("GET", &format!("/api/companies/{p}/filings/ct/2025-01-01"), None).await;
    assert_eq!(
        brought_in(&p25),
        [],
        "legacy calendar overlap must not overwrite B's zero book-derived snapshot with stale 100k: {p25}"
    );
}

/// Pre-grouping suggestions must prefer the full Parent calculation over an obsolete stripped Subsidiary copy for the
/// same return end date and surface unresolved/revisit warnings (`losses_changed`).
#[tokio::test]
async fn pre_grouping_suggestion_prefers_full_parent_calculation_over_obsolete_subsidiary_copy() {
    let Some((mut ceo, db)) = owner("ctg-pregrp-pref").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let x = company(&mut ceo, "Falcon First LLC", "100234567800003").await;
    let t = company(&mut ceo, "Falcon Second LLC", "100345678900003").await;
    // 2024: X earns 100k (uses 100k pre-grouping), P earns 40k, T earns 0 (retains 100k).
    // 2025: X earns 100k (opens 0), T earns 100k (uses 100k -> closes 0); group 200k, 75% = 150k.
    for (cid, date, amount) in [
        (&x, "2024-03-31", "100000"),
        (&p, "2024-03-31", "40000"),
        (&x, "2025-03-31", "100000"),
        (&t, "2025-03-31", "100000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Pref", "companies": [p, x, t] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { x.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    // Disclose 2024 restoring X's 100k -> corrected shared ceiling leaves T with 50,000 after 2025.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": x, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2026-07-01", "submitted_on": "2026-07-02", "reference": "VD-PF24" })),
    )
    .await;
    // T leaves after 2025.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Pref", "companies": [p, x] })).await;
    // Simulate a pre-upgrade defective version-0 snapshot storing T=0 in BOTH Parent and T's stripped copy.
    for cid in [&p, &t] {
        let rec = ceo.ok("POST", &format!("/api/companies/{cid}/recovery-key"), Some(json!({ "password": PW }))).await;
        let row: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
                .bind(&gid)
                .bind(cid)
                .fetch_one(&db)
                .await
                .unwrap();
        common::edit_sealed(
            &db,
            &format!("/api/companies/{cid}"),
            rec["recovery_key"].as_str().unwrap(),
            "tax_group_records",
            &row.to_string(),
            |d| {
                if let Some(snaps) = d.pointer_mut("/tax_group/exit_snapshots").and_then(Value::as_object_mut) {
                    if let Some(s25) = snaps.get_mut("2025-01-01").and_then(Value::as_object_mut) {
                        s25.insert("version".into(), json!(0));
                        if let Some(pg) = s25.get_mut("pre_grouping").and_then(Value::as_object_mut) {
                            pg.insert(t.clone(), json!("0.00"));
                        }
                        s25.remove("member_losses_changed");
                    }
                }
            },
        )
        .await;
    }
    // Parent requests pre-grouping suggestion for T's re-admission on 2026-01-01:
    // must use Parent's full record (50,000 + losses_changed ["2025-01-01"]), NOT T's obsolete stripped 0!
    let hint = ceo.ok("GET", &format!("{path}/pre-grouping?company={t}&joined_on=2026-01-01"), None).await;
    assert_eq!(
        hint["amount"],
        json!("50000.00"),
        "pre-grouping suggestion must prefer Parent's corrected 50,000 over obsolete Subsidiary copy: {hint}"
    );
    assert_eq!(
        hint["losses_changed"],
        json!(["2025-01-01"]),
        "pre-grouping suggestion must retain revisit/unresolved losses_changed warning: {hint}"
    );
}

/// An upgraded pre-fix20 replay checkpoint (`replay.version == 0`, empty `replay.changed` written under the old
/// aggregate check) across an inaccessible sold-Subsidiary gap must still flag the affected multi-member shared-ceiling
/// filing in `losses_changed`.
#[tokio::test]
async fn legacy_version2_checkpoint_migrates_per_member_mandatory_reallocation_warning_across_sold_subsidiary_gap() {
    let Some((mut ceo, db)) = owner("ctg-ckpt-alloc").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon First LLC", "100345678900003").await;
    let t = company(&mut ceo, "Falcon Second LLC", "100456789000003").await;
    for cid in [&p, &s, &x, &t] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // A (2023-06-01): X earns 100k (uses 100k), P earns 40k.
    // B (2024-01-01): open with S (0 income).
    // C (2025-01-01): P loses 50k, X earns 100k (opens 0, uses 0), T earns 150k (uses 150k); group 200k, 75% = 150k.
    for (cid, date, dr, cr, amount) in [
        (&x, "2023-09-30", "1010", "4000", "100000"),
        (&p, "2023-09-30", "1010", "4000", "40000"),
        (&p, "2025-03-31", "6300", "1010", "50000"),
        (&x, "2025-03-31", "1010", "4000", "100000"),
        (&t, "2025-03-31", "1010", "4000", "150000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, dr, cr, amount))).await;
    }
    let g =
        ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Alloc Ckpt", "companies": [p, s, x, t] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000", t.clone(): "150000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": x, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-AC23" })),
    )
    .await;
    // S leaves after C.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Alloc Ckpt", "companies": [p, x, t] })).await;
    // Simulate a pre-fix20 (`9c6a888a`) version-2 snapshot whose `replay` had no `version` and empty `changed`.
    let rec = ceo.ok("POST", &format!("/api/companies/{p}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
            .bind(&gid)
            .bind(&p)
            .fetch_one(&db)
            .await
            .unwrap();
    common::edit_sealed(
        &db,
        &format!("/api/companies/{p}"),
        rec["recovery_key"].as_str().unwrap(),
        "tax_group_records",
        &row.to_string(),
        |d| {
            if let Some(rc) =
                d.pointer_mut("/tax_group/exit_snapshots/2025-01-01/replay").and_then(Value::as_object_mut)
            {
                rc.remove("version");
                rc.remove("changed");
            }
        },
    )
    .await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    // D (2025-07-01) must still list C ("2025-01-01") in `losses_changed`!
    let d_rep = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(
        d_rep["losses_changed"],
        json!(["2025-01-01"]),
        "legacy version-2 checkpoint must detect C's mandatory per-member reallocation across sold S: {d_rep}"
    );
}

/// Seeding replay and checkpoints at a filed return A that already recorded `earlier_period_above_limit` (from an
/// earlier unfiled period K above AED 3M) must preserve that SBR blocker in later periods even after an intervening
/// gap Subsidiary S becomes unavailable.
#[tokio::test]
async fn checkpoint_preserves_earlier_unfiled_sbr_revenue_blocker_from_seed_return() {
    let Some((mut ceo, db)) = owner("ctg-sbr-seed").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    // Periods:
    // K: 2023-06-01..2023-12-31 (OPEN, AED 4,000,000 revenue)
    // A: 2024-01-01..2024-06-30 (FILED, AED 500,000 revenue -> records `earlier_period_above_limit`)
    // B: 2024-07-01..2024-12-31 (OPEN with S, AED 100,000 revenue)
    // C: 2025-01-01..2025-06-30 (FILED with S, AED 100,000 revenue)
    // D: 2025-07-01..2026-06-30 (OPEN without S, AED 500,000 revenue)
    for cid in [&p, &s, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    for (cid, date, dr, cr, amount) in [
        (&p, "2023-09-30", "1010", "4000", "4000000"),
        (&p, "2023-09-30", "6300", "1010", "4000000"),
        (&p, "2024-03-31", "1010", "4000", "500000"),
        (&p, "2024-09-30", "1010", "4000", "100000"),
        (&p, "2025-03-31", "1010", "4000", "100000"),
        (&p, "2025-09-30", "1010", "4000", "500000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, dr, cr, amount))).await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon SBR Seed", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01",
                     "ownership": { s.clone(): "100", x.clone(): "100" } })),
    )
    .await;
    // File A (records `earlier_period_above_limit` from open K), skip B, file C.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2024-09-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Disclose A -> refresh starts at A and writes checkpoint at C.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": p, "amount": "50000" }],
                     "reason": "Omitted sales", "aware_on": "2025-10-01", "submitted_on": "2025-10-02", "reference": "VD-SS24" })),
    )
    .await;
    // Remove S and lose access to S.
    take_out(&mut ceo, gid, json!({ "name": "Falcon SBR Seed", "companies": [p, x] })).await;
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    // D must remain ineligible for SBR (`earlier_period_above_limit`) and not show `sbr_available`.
    let d_rep = ceo.ok("GET", &format!("{rep}?start=2025-07-01"), None).await;
    assert_eq!(d_rep["result"]["sbr_eligible"], json!(false), "D must remain SBR-ineligible due to K: {d_rep}");
    assert!(
        d_rep["result"]["sbr_blockers"].as_array().is_some_and(|a| a.iter().any(|v| v == "earlier_period_above_limit")),
        "D must retain earlier_period_above_limit from seed A: {d_rep}"
    );
    assert!(
        !d_rep["result"]["warnings"].as_array().is_some_and(|a| a.iter().any(|v| v == "sbr_available")),
        "D must not suggest sbr_available: {d_rep}"
    );
}

/// Transitive disclosure replay must propagate `prior_high` (`earlier_period_above_limit`) from newly replayed
/// intervening period books into the revised disclosure's SBR eligibility and warnings.
#[tokio::test]
async fn transitive_disclosure_replay_propagates_corrected_sbr_revenue_blocker() {
    let Some((mut ceo, db)) = owner("ctg-disc-sbr").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    // Periods:
    // A: 2023-06-01..2023-12-31 (filed AFTER C -> C has stale provenance)
    // B: 2024-01-01..2024-06-30 (OPEN, initially below 3M, later corrected to 4M revenue)
    // C: 2024-07-01..2024-12-31 (filed BEFORE A)
    // D: 2025-01-01..2025-06-30 (filed AFTER both A and C, profitable 500k -> sbr_eligible = true, sbr_available)
    for cid in [&p, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "500000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Disc SBR", "companies": [p, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "ownership": { x.clone(): "100" } })),
    )
    .await;
    // File C before A, then file A, then file D (matching fingerprints for both A and C while B is below 3M).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-03-31" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2025-04-01" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Now correct open B's books to AED 4,000,000 revenue.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "4000000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "6300", "1010", "4000000")),
    )
    .await;
    // Preview a disclosure on D: transitive replay recomputes B and must block SBR via `earlier_period_above_limit`!
    let preview = ceo
        .ok(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "50000" }],
                         "reason": "Omitted sales", "aware_on": "2026-10-01" })),
        )
        .await;
    assert_eq!(
        preview["after"]["sbr_eligible"],
        json!(false),
        "D disclosure must reflect earlier_period_above_limit from replayed B: {preview}"
    );
    assert!(
        preview["after"]["sbr_blockers"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "earlier_period_above_limit")),
        "D disclosure must include earlier_period_above_limit blocker: {preview}"
    );
    assert!(
        !preview["after"]["warnings"].as_array().is_some_and(|a| a.iter().any(|v| v == "sbr_available")),
        "D disclosure must drop obsolete sbr_available warning: {preview}"
    );
}

/// A later inaccessible sold-Subsidiary gap must not prevent `try_backfill_exit_snapshots` and `kept_by` from
/// repairing defective `version < 2` shared-ceiling snapshots in an earlier recoverable contiguous filing segment.
#[tokio::test]
async fn later_sold_subsidiary_gap_does_not_prevent_repairing_earlier_contiguous_subsidiary_exit() {
    let Some((mut ceo, db)) = owner("ctg-early-seg").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut ceo, "Falcon Sold LLC", "100234567800003").await;
    let x = company(&mut ceo, "Falcon First LLC", "100345678900003").await;
    let t = company(&mut ceo, "Falcon EarlyExit LLC", "100456789000003").await;
    // Periods:
    // A: 2024-01-01..2024-06-30 (P, S, X, T; X uses 100k, T retains 100k)
    // B: 2024-07-01..2024-12-31 (P, S, X, T; X earns 100k opens 0, T earns 100k uses 100k -> closes 0; 75% = 150k)
    //    T leaves after B!
    // C: 2025-01-01..2025-06-30 (OPEN with P, S, X)
    // D: 2025-07-01..2026-06-30 (FILED with P, S, X)
    //    S leaves after D and is sold!
    for cid in [&p, &s, &x, &t] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    for (cid, date, amount) in [
        (&x, "2024-03-31", "100000"),
        (&p, "2024-03-31", "40000"),
        (&x, "2024-09-30", "100000"),
        (&t, "2024-09-30", "100000"),
    ] {
        ceo.ok("POST", &format!("/api/companies/{cid}/ledger/journals"), Some(journal(date, "1010", "4000", amount)))
            .await;
    }
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Early Seg", "companies": [p, s, x, t] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { s.clone(): "100", x.clone(): "100", t.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000", t.clone(): "100000" } })),
    )
    .await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2024-12-31" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-09-30" }))).await;
    // T leaves after B; skip C (open with S); file D with P, S, X.
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Early Seg", "companies": [p, s, x] })).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-07-01", "filed_on": "2026-09-30" }))).await;
    // Disclose A restoring X's 100k, then S leaves after D.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2024-01-01", "rows": [{ "company": x, "amount": "-100000" }],
                     "reason": "Reversed invoice", "aware_on": "2026-10-01", "submitted_on": "2026-10-02", "reference": "VD-ES24" })),
    )
    .await;
    take_out(&mut ceo, &gid, json!({ "name": "Falcon Early Seg", "companies": [p, x] })).await;
    // Simulate pre-upgrade version-0 defective shared-ceiling snapshots (B wrongly stores T=0, replay stripped) on P and T.
    for cid in [&p, &t] {
        let rec = ceo.ok("POST", &format!("/api/companies/{cid}/recovery-key"), Some(json!({ "password": PW }))).await;
        let row: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM tax_group_records WHERE group_id = $1::uuid AND company_id = $2::uuid")
                .bind(&gid)
                .bind(cid)
                .fetch_one(&db)
                .await
                .unwrap();
        common::edit_sealed(
            &db,
            &format!("/api/companies/{cid}"),
            rec["recovery_key"].as_str().unwrap(),
            "tax_group_records",
            &row.to_string(),
            |d| {
                if let Some(snaps) = d.pointer_mut("/tax_group/exit_snapshots").and_then(Value::as_object_mut) {
                    for (k, snap) in snaps.iter_mut() {
                        if let Some(obj) = snap.as_object_mut() {
                            obj.insert("version".into(), json!(0));
                            obj.remove("replay");
                            if k == "2024-07-01" {
                                if let Some(pg) = obj.get_mut("pre_grouping").and_then(Value::as_object_mut) {
                                    pg.insert(t.clone(), json!("0.00"));
                                }
                                obj.remove("member_losses_changed");
                            }
                        }
                    }
                }
            },
        )
        .await;
    }
    // S is now sold (inaccessible), and Parent performs a routine group save (`PUT /tax-group`).
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2024-01-01",
                     "ownership": { x.clone(): "100" },
                     "pre_grouping_losses": { x.clone(): "100000" } })),
    )
    .await;
    // T's standalone 2025-01-01 return must bring in the repaired AED 50,000 from B (NOT defective 0)!
    let t_after = ceo.ok("GET", &format!("/api/companies/{t}/filings/ct/2025-01-01"), None).await;
    assert_eq!(
        brought_in(&t_after),
        [("2023-12-31".to_string(), rust_decimal::Decimal::from(50_000))],
        "earlier contiguous A-B segment must be repaired to 50,000 for T despite later sold-S gap C: {t_after}"
    );
}

/// Dropping legacy calendar transitions so `periods()` silently skips an intervening unfiled period `B` between filed
/// `A` and filed `C` must still be recognized as an uncovered chronological discontinuity: routine saves preserve `C`'s
/// book-derived checkpoint (loss consumption and SBR blocker from `B`), computing `D` restores `C`'s checkpoint, and
/// disclosing `C` fails closed with `409 tax_group_incomplete`.
#[tokio::test]
async fn legacy_calendar_overlap_preserves_intervening_unfiled_gap_checkpoint_and_fails_closed_on_disclose() {
    let Some((mut ceo, db)) = owner("ctg-cal-mid-gap").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    // Periods:
    // A: 2023-06-01..2023-12-31 (filed, 0 profit, later disclosed to -100k loss)
    // B: 2024-01-01..2024-06-30 (OPEN transition: 4M revenue, 3.9M expense -> 100k profit, absorbs 75k of A's loss,
    //    leaving 25k, and sets an SBR revenue blocker)
    // C: 2024-07-01..2024-12-31 (filed transition, 0 profit; prior_filings has only A because B was never filed)
    // D: 2025-01-01..2025-12-31 (OPEN, 500k profit)
    for cid in [&p, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 12, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    // B: 4,000,000 revenue, 3,900,000 expense -> 100,000 taxable profit + >3M SBR blocker.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "4000000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "6300", "1010", "3900000")),
    )
    .await;
    // D: 500,000 revenue/profit.
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-06-30", "1010", "4000", "500000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Cal Mid Gap", "companies": [p, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "ownership": { x.clone(): "100" } })),
    )
    .await;
    // File A (0 profit), leave B open, file C (0 profit, prior_filings has only A).
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2024-06-30" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-06-30" }))).await;
    // Disclose A creating AED 100,000 group loss -> refresh walks A -> B (absorbs 75k, leaves 25k, 4M rev) -> C.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2023-06-01", "rows": [{ "company": p, "amount": "-100000" }],
                     "reason": "Omitted expense", "aware_on": "2025-07-01", "submitted_on": "2025-07-02", "reference": "VD-MG23" })),
    )
    .await;
    // Legacy calendar shift drops the 2024 transitions so `periods()` yields [A, C, D], skipping unfiled B.
    for cid in [&p, &x] {
        sqlx::query("UPDATE companies SET ct_year_end_month = 12, ct_transitions = '[]' WHERE id = $1::uuid")
            .bind(cid)
            .execute(&db)
            .await
            .unwrap();
    }
    // Routine save triggers `refresh_exit_snapshots_inner`: must preserve C's checkpoint (25k loss, 4M SBR blocker).
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "ownership": { x.clone(): "100" } })),
    )
    .await;
    // D must restore C's checkpoint: 25,000 loss available (taxable_income = 475,000, tax = 9,000) and SBR blocked.
    let d_rep = ceo.ok("GET", &format!("{rep}?start=2025-01-01"), None).await;
    assert_eq!(
        d_rep["result"]["losses_available"],
        json!("25000.00"),
        "D must restore C's 25k checkpoint after B absorbed 75k: {d_rep}"
    );
    assert_eq!(d_rep["result"]["tax"], json!("9000.00"), "D tax must be (500k - 25k - 375k) * 9% = 9,000: {d_rep}");
    assert_eq!(
        d_rep["result"]["sbr_eligible"],
        json!(false),
        "D must retain B's 4M SBR blocker from C's checkpoint: {d_rep}"
    );
    assert!(
        d_rep["result"]["sbr_blockers"].as_array().is_some_and(|a| a.iter().any(|v| v == "earlier_period_above_limit")),
        "D must include earlier_period_above_limit from B: {d_rep}"
    );
    // Disclosing C must fail closed with 409 tax_group_incomplete rather than skipping B.
    let (status, body) = ceo
        .call(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2024-07-01", "rows": [{ "company": p, "amount": "10000" }],
                         "reason": "Omitted sales", "aware_on": "2025-08-01" })),
        )
        .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_incomplete")),
        "disclosing C across calendar-skipped unfiled B must fail closed: {body}"
    );
}

/// Replayed group disclosures must reconcile SBR bidirectionally from replayed history even with zero revenue delta:
/// once an earlier open period drops back under AED 3 million, a disclosure of D clears the stale
/// `earlier_period_above_limit` blocker, restores `sbr_eligible = true` and `sbr_available`, and is accepted even when
/// no tax figure changes.
#[tokio::test]
async fn transitive_disclosure_replay_clears_stale_sbr_blocker_when_earlier_period_drops_below_limit() {
    let Some((mut ceo, db)) = owner("ctg-disc-sbr-clear").await else { return };
    let p = company(&mut ceo, "Falcon Holding LLC", "100123456700003").await;
    let x = company(&mut ceo, "Falcon Keep LLC", "100345678900003").await;
    // Periods:
    // A: 2023-06-01..2023-12-31 (filed AFTER C -> C has stale provenance)
    // B: 2024-01-01..2024-06-30 (OPEN: starts 0 -> raised to 4M -> lowered back to 100k)
    // C: 2024-07-01..2024-12-31 (filed BEFORE A)
    // D: 2025-01-01..2025-06-30 (filed AFTER both A and C, profitable 500k -> sbr_eligible = true, sbr_available)
    for cid in [&p, &x] {
        ceo.ok(
            "PUT",
            &format!("/api/companies/{cid}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2023-06-01", "ct_first_period_end": "2023-12-31" })),
        )
        .await;
        sqlx::query(
            "UPDATE companies SET ct_year_end_month = 6, \
             ct_transitions = '[{\"start\":\"2024-01-01\",\"end\":\"2024-06-30\"},\
                                {\"start\":\"2024-07-01\",\"end\":\"2024-12-31\"},\
                                {\"start\":\"2025-01-01\",\"end\":\"2025-06-30\"}]' WHERE id = $1::uuid",
        )
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    }
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2025-03-31", "1010", "4000", "500000")),
    )
    .await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Falcon Disc SBR Clear", "companies": [p, x] }))).await;
    let gid = g["id"].as_str().unwrap();
    let (path, rep) = (format!("/api/groups/{gid}/tax-group"), format!("/api/groups/{gid}/corporate-tax"));
    ceo.ok(
        "PUT",
        &path,
        Some(json!({ "parent": p, "effective_from": "2023-06-01", "ownership": { x.clone(): "100" } })),
    )
    .await;
    // File C before A, then file A, then file D while B is below 3M.
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2024-07-01", "filed_on": "2025-03-31" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2023-06-01", "filed_on": "2025-04-01" }))).await;
    ceo.ok("POST", &format!("{rep}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2025-09-30" }))).await;
    // Raise open B's books to AED 4,000,000 revenue (net 0 profit) and submit Disclosure 1 of D (adds blocker).
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "4000", "4000000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "6300", "1010", "4000000")),
    )
    .await;
    let p1 = ceo
        .ok(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "0" }],
                         "reason": "Prior period above SBR limit", "aware_on": "2026-10-01",
                         "submitted_on": "2026-10-02" })),
        )
        .await;
    assert_eq!(p1["after"]["sbr_eligible"], json!(false), "D disclosure 1 must block SBR: {p1}");
    assert!(
        p1["after"]["sbr_blockers"].as_array().is_some_and(|a| a.iter().any(|v| v == "earlier_period_above_limit")),
        "D disclosure 1 must record earlier_period_above_limit: {p1}"
    );
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "0" }],
                     "reason": "Prior period above SBR limit", "aware_on": "2026-10-01",
                     "submitted_on": "2026-10-02", "reference": "VD-SBR-1", "revision": p1["revision"] })),
    )
    .await;
    // Lower open B's books back to AED 100,000 revenue (reverse AED 3,900,000 revenue & expense).
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "4000", "1010", "3900000")),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("/api/companies/{p}/ledger/journals"),
        Some(journal("2024-03-31", "1010", "6300", "3900000")),
    )
    .await;
    // Preview Disclosure 2 of D with zero income/revenue delta: must clear earlier_period_above_limit & restore SBR!
    let p2 = ceo
        .ok(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "0" }],
                         "reason": "Prior period corrected under SBR limit", "aware_on": "2026-10-03",
                         "submitted_on": "2026-10-04" })),
        )
        .await;
    assert_eq!(p2["after"]["sbr_eligible"], json!(true), "D disclosure 2 must restore sbr_eligible = true: {p2}");
    assert_eq!(p2["after"]["sbr_blockers"], json!([]), "D disclosure 2 must clear earlier_period_above_limit: {p2}");
    assert!(
        p2["after"]["warnings"].as_array().is_some_and(|a| a.iter().any(|v| v == "sbr_available")),
        "D disclosure 2 must restore sbr_available warning: {p2}"
    );
    // Submitting Disclosure 2 must succeed (not fail with 409 no_difference) because SBR eligibility/blockers changed.
    ceo.ok(
        "POST",
        &format!("{rep}/disclosures"),
        Some(json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "0" }],
                     "reason": "Prior period corrected under SBR limit", "aware_on": "2026-10-03",
                     "submitted_on": "2026-10-04", "reference": "VD-SBR-2", "revision": p2["revision"] })),
    )
    .await;
    // A subsequent 0-delta disclosure with no further SBR/tax change must still fail with 409 no_difference.
    let p3 = ceo
        .ok(
            "POST",
            &format!("{rep}/disclosures?preview=true"),
            Some(json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "0" }],
                         "reason": "No-op check", "aware_on": "2026-10-05",
                         "submitted_on": "2026-10-06" })),
        )
        .await;
    let (status, body) = ceo
        .call(
            "POST",
            &format!("{rep}/disclosures"),
            Some(json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "0" }],
                         "reason": "No-op check", "aware_on": "2026-10-05",
                         "submitted_on": "2026-10-06", "reference": "VD-SBR-3", "revision": p3["revision"] })),
        )
        .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("no_difference")),
        "a truly unchanged 0-delta disclosure must still return no_difference: {body}"
    );
}

#[tokio::test]
async fn loss_transfer_rejected_when_either_party_in_any_tax_group() {
    let Some((mut ceo, _)) = owner("ct-loss-transfer-cross-tg").await else { return };
    let parent = company(&mut ceo, "Falcon Holding LLC", "100111222300003").await;
    let member = company(&mut ceo, "Falcon Member LLC", "100222333400003").await;
    let external = company(&mut ceo, "External Profit LLC", "100333444500003").await;
    let ext_loss = company(&mut ceo, "External Loss LLC", "100444555600003").await;

    // 2025 books: member has a 200k loss, external has 500k profit, ext_loss has 100k loss.
    // 2026 books: member has 150k loss, external has 500k profit.
    spend(&mut ceo, &member, "2025-03-01", "200000", "Supplier", None).await;
    let cust_ext = customer(&mut ceo, &external, "Buyer A LLC", "100999111200003").await;
    sell(&mut ceo, &external, &cust_ext, "2025-03-01", &[("S", "500000")]).await;
    spend(&mut ceo, &ext_loss, "2025-03-01", "100000", "Supplier", None).await;
    spend(&mut ceo, &member, "2026-03-01", "150000", "Supplier", None).await;
    sell(&mut ceo, &external, &cust_ext, "2026-03-01", &[("S", "500000")]).await;

    // Group 1 is a Tax Group [parent, member] covering 2025 only (effective_to = 2025-12-31).
    let g1 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "TG1", "companies": [parent, member] }))).await;
    let g1_id = g1["id"].as_str().unwrap().to_string();
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g1_id}/tax-group"),
        Some(json!({
            "parent": parent,
            "effective_from": "2025-01-01",
            "effective_to": "2025-12-31",
            "ownership": { member.clone(): "100" },
            "pre_grouping_losses": {}
        })),
    )
    .await;

    // Group 2 is a second ordinary consolidation group pairing Tax Group member with external companies.
    let g2 = ceo
        .ok("POST", "/api/groups", Some(json!({ "name": "G2 Ordinary", "companies": [member, external, ext_loss] })))
        .await;
    let g2_transfers = format!("/api/groups/{}/loss-transfers", g2["id"].as_str().unwrap());

    // 1. Tax Group member as transferor (member -> external) for covered period 2025: rejected!
    let (st_out, err_out) = ceo
        .call(
            "PUT",
            &g2_transfers,
            Some(json!({
                "from": member, "to": external, "period_start": "2025-01-01",
                "amount": "100000", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true
            })),
        )
        .await;
    assert_eq!(
        (st_out, err_out["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_members")),
        "transferor in another Tax Group must be rejected: {err_out}"
    );

    // 2. Tax Group member as transferee (ext_loss -> member) for covered period 2025: rejected!
    let (st_in, err_in) = ceo
        .call(
            "PUT",
            &g2_transfers,
            Some(json!({
                "from": ext_loss, "to": member, "period_start": "2025-01-01",
                "amount": "50000", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true
            })),
        )
        .await;
    assert_eq!(
        (st_in, err_in["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_members")),
        "transferee in another Tax Group must be rejected: {err_in}"
    );

    // 3. Uncovered period (2026, after TG1 ended 2025-12-31): transfer between member and external succeeds.
    ceo.ok(
        "PUT",
        &g2_transfers,
        Some(json!({
            "from": member, "to": external, "period_start": "2026-01-01",
            "amount": "100000", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true
        })),
    )
    .await;

    // 4. Retroactive Tax Group covering 2026 after transfer already written on draft returns:
    //    External transferee cannot approve its 2026 return (prevents double counting the loss).
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g1_id}/tax-group"),
        Some(json!({
            "parent": parent,
            "effective_from": "2025-01-01",
            "effective_to": null,
            "ownership": { member.clone(): "100" },
            "pre_grouping_losses": {}
        })),
    )
    .await;
    let ext_ct_26 = format!("/api/companies/{external}/filings/ct/2026-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{ext_ct_26}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (st_app, err_app) = ceo.call("POST", &format!("{ext_ct_26}/approve"), None).await;
    assert_eq!(
        (st_app, err_app["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_members")),
        "approving external transferee return must fail once transferor is in a Tax Group: {err_app}"
    );

    // Taking back the obsolete transfer (amount 0) succeeds, after which external can approve its 2026 return.
    let cleared = ceo
        .ok(
            "PUT",
            &g2_transfers,
            Some(json!({
                "from": member, "to": external, "period_start": "2026-01-01",
                "amount": "0", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true
            })),
        )
        .await;
    assert_eq!(cleared["transfers"], json!([]));
    ceo.ok("POST", &format!("{ext_ct_26}/approve"), None).await;

    // 5. Same check in reverse: transferor (ext_loss) cannot approve its 2026 return if transferee (member)
    //    joins a Tax Group retroactively (prevents dropping the loss).
    spend(&mut ceo, &ext_loss, "2026-03-01", "80000", "Supplier", None).await;
    // End TG1 at 2025-12-31 so 2026 is standalone, record transfer ext_loss -> member, then extend TG1 again.
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g1_id}/tax-group"),
        Some(json!({
            "parent": parent,
            "effective_from": "2025-01-01",
            "effective_to": "2025-12-31",
            "ownership": { member.clone(): "100" },
            "pre_grouping_losses": {}
        })),
    )
    .await;
    ceo.ok(
        "PUT",
        &g2_transfers,
        Some(json!({
            "from": ext_loss, "to": member, "period_start": "2026-01-01",
            "amount": "80000", "ownership": "100", "owner":"Holding","held_since":"2023-06-01","confirmed": true
        })),
    )
    .await;
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g1_id}/tax-group"),
        Some(json!({
            "parent": parent,
            "effective_from": "2025-01-01",
            "effective_to": null,
            "ownership": { member.clone(): "100" },
            "pre_grouping_losses": {}
        })),
    )
    .await;
    let ext_loss_ct_26 = format!("/api/companies/{ext_loss}/filings/ct/2026-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{ext_loss_ct_26}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (st_app2, err_app2) = ceo.call("POST", &format!("{ext_loss_ct_26}/approve"), None).await;
    assert_eq!(
        (st_app2, err_app2["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_members")),
        "approving external transferor return must fail once transferee is in a Tax Group: {err_app2}"
    );
}

#[tokio::test]
async fn company_cannot_belong_to_two_tax_groups_for_overlapping_periods() {
    let Some((mut ceo, _)) = owner("ct-tg-cross-overlap").await else { return };
    let p1 = company(&mut ceo, "Alpha Parent LLC", "100511111100003").await;
    let p2 = company(&mut ceo, "Beta Parent LLC", "100522222200003").await;
    let p3 = company(&mut ceo, "Gamma Parent LLC", "100533333300003").await;
    let s = company(&mut ceo, "Shared Sub LLC", "100544444400003").await;
    let s3 = company(&mut ceo, "Gamma Sub LLC", "100555555500003").await;

    let g1 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "TG1", "companies": [p1, s] }))).await;
    let g2 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "TG2", "companies": [p2, s] }))).await;
    let g3 = ceo.ok("POST", "/api/groups", Some(json!({ "name": "TG3", "companies": [p3, s3] }))).await;
    let (g1_id, g2_id, g3_id) = (
        g1["id"].as_str().unwrap().to_string(),
        g2["id"].as_str().unwrap().to_string(),
        g3["id"].as_str().unwrap().to_string(),
    );

    // 1. Enroll [p1, s] in TG1 open-ended from 2025-01-01.
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g1_id}/tax-group"),
        Some(json!({
            "parent": p1, "effective_from": "2025-01-01", "effective_to": null,
            "ownership": { s.clone(): "100" }, "pre_grouping_losses": {}
        })),
    )
    .await;

    // 2. Enrolling s in TG2 open-ended from 2026-01-01 overlaps open-ended TG1 -> 409 tax_group_overlap.
    let (st1, err1) = ceo
        .call(
            "PUT",
            &format!("/api/groups/{g2_id}/tax-group"),
            Some(json!({
                "parent": p2, "effective_from": "2026-01-01", "effective_to": null,
                "ownership": { s.clone(): "100" }, "pre_grouping_losses": {}
            })),
        )
        .await;
    assert_eq!(
        (st1, err1["error"].as_str()),
        (StatusCode::CONFLICT, Some("tax_group_overlap")),
        "open-ended TG1 must block enrolling s in TG2 from 2026: {err1}"
    );

    // 3. End TG1 on 2025-12-31. Now enrolling s in TG2 for 2025 overlaps, but adjacent 2026..None succeeds!
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g1_id}/tax-group"),
        Some(json!({
            "parent": p1, "effective_from": "2025-01-01", "effective_to": "2025-12-31",
            "ownership": { s.clone(): "100" }, "pre_grouping_losses": {}
        })),
    )
    .await;
    let (st2, err2) = ceo
        .call(
            "PUT",
            &format!("/api/groups/{g2_id}/tax-group"),
            Some(json!({
                "parent": p2, "effective_from": "2025-01-01", "effective_to": "2025-12-31",
                "ownership": { s.clone(): "100" }, "pre_grouping_losses": {}
            })),
        )
        .await;
    assert_eq!((st2, err2["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_overlap")));

    ceo.ok(
        "PUT",
        &format!("/api/groups/{g2_id}/tax-group"),
        Some(json!({
            "parent": p2, "effective_from": "2026-01-01", "effective_to": null,
            "ownership": { s.clone(): "100" }, "pre_grouping_losses": {}
        })),
    )
    .await;

    // 4. Extending TG1's effective_to back to open-ended (or 2026-12-31) now overlaps TG2 -> 409 tax_group_overlap.
    let (st3, err3) = ceo
        .call(
            "PUT",
            &format!("/api/groups/{g1_id}/tax-group"),
            Some(json!({
                "parent": p1, "effective_from": "2025-01-01", "effective_to": null,
                "ownership": { s.clone(): "100" }, "pre_grouping_losses": {}
            })),
        )
        .await;
    assert_eq!((st3, err3["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_overlap")));

    // 5. Adding s via joined_on to TG3 ([p3, s3] from 2025-01-01):
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g3_id}/tax-group"),
        Some(json!({
            "parent": p3, "effective_from": "2025-01-01", "effective_to": null,
            "ownership": { s3.clone(): "100" }, "pre_grouping_losses": {}
        })),
    )
    .await;
    // Joining TG3 on 2026-01-01 overlaps open-ended TG2 -> rejected!
    let (st4, err4) = ceo
        .call(
            "PUT",
            &format!("/api/groups/{g3_id}/tax-group"),
            Some(json!({
                "parent": p3, "effective_from": "2025-01-01", "effective_to": null,
                "ownership": { s3.clone(): "100", s.clone(): "100" },
                "joined_on": { s.clone(): "2026-01-01" },
                "pre_grouping_losses": {}
            })),
        )
        .await;
    assert_eq!((st4, err4["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_overlap")));

    // End TG2 on 2026-12-31, then joining TG3 on 2027-01-01 succeeds!
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g2_id}/tax-group"),
        Some(json!({
            "parent": p2, "effective_from": "2026-01-01", "effective_to": "2026-12-31",
            "ownership": { s.clone(): "100" }, "pre_grouping_losses": {}
        })),
    )
    .await;
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g3_id}/tax-group"),
        Some(json!({
            "parent": p3, "effective_from": "2025-01-01", "effective_to": null,
            "ownership": { s3.clone(): "100", s.clone(): "100" },
            "joined_on": { s.clone(): "2027-01-01" },
            "pre_grouping_losses": {}
        })),
    )
    .await;

    // Moving s's joined_on in TG3 backwards to 2026-01-01 overlaps TG2 -> rejected!
    let (st5, err5) = ceo
        .call(
            "PUT",
            &format!("/api/groups/{g3_id}/tax-group"),
            Some(json!({
                "parent": p3, "effective_from": "2025-01-01", "effective_to": null,
                "ownership": { s3.clone(): "100", s.clone(): "100" },
                "joined_on": { s.clone(): "2026-01-01" },
                "pre_grouping_losses": {}
            })),
        )
        .await;
    assert_eq!((st5, err5["error"].as_str()), (StatusCode::CONFLICT, Some("tax_group_overlap")));

    // 6. Dissolving TG2 frees 2026 so moving s's joined_on in TG3 to 2026-01-01 now succeeds!
    ceo.ok("DELETE", &format!("/api/groups/{g2_id}/tax-group"), None).await;
    ceo.ok(
        "PUT",
        &format!("/api/groups/{g3_id}/tax-group"),
        Some(json!({
            "parent": p3, "effective_from": "2025-01-01", "effective_to": null,
            "ownership": { s3.clone(): "100", s.clone(): "100" },
            "joined_on": { s.clone(): "2026-01-01" },
            "pre_grouping_losses": {}
        })),
    )
    .await;
}

/// CTGTGR1 example 35. The buyer's expense disappears from its attributable income.
#[tokio::test]
async fn joining_income_after_elimination() {
    let Some((mut b, _)) = owner("ctg-join-sale").await else { return };
    let e = company(&mut b, "Falcon Holding LLC", "100123456700003").await;
    let f = company(&mut b, "Falcon Services LLC", "100345345300003").await;
    let g = company(&mut b, "Falcon Retail LLC", "100456456400003").await;
    book_member(&mut b, &e, "2024-06-30", "6300", "1010", "50000000").await;
    for (cid, sales) in [(&e, "30000000"), (&f, "10000000"), (&g, "60000000")] {
        book_member(&mut b, cid, "2025-03-01", "1010", "4000", sales).await;
    }
    let buyer = customer(&mut b, &f, "Falcon Retail LLC", "100456456400003").await;
    sell(&mut b, &f, &buyer, "2025-04-01", &[("G", "10000000")]).await;
    spend(&mut b, &g, "2025-04-01", "10000000", "Falcon Services LLC", Some("100345345300003")).await;
    let group = b.ok("POST", "/api/groups", Some(json!({"name":"Falcon","companies":[e,f,g]}))).await;
    let base = format!("/api/groups/{}", group["id"].as_str().unwrap());
    b.ok(
        "PUT",
        &format!("{base}/tax-group"),
        Some(json!({"parent":e,"effective_from":"2024-01-01",
        "ownership":{f.clone():"100",g.clone():"100"},"joined_on":{g.clone():"2025-01-01"}})),
    )
    .await;
    let rep = format!("{base}/corporate-tax");
    b.ok("POST", &format!("{rep}/filed"), Some(json!({"start":"2024-01-01","filed_on":"2025-06-30"}))).await;
    let r = b.ok("GET", &format!("{rep}?start=2025-01-01"), None).await;
    assert_eq!(line(&r, &g, "attributable_income").as_deref(), Some("60000000.00"));
    assert_eq!(r["result"]["losses_used"], "30000000.00");
    assert_eq!(r["result"]["losses_after"][0]["amount"], "20000000.00");
    assert_eq!(r["result"]["tax"], "6266250.00");
    b.ok("POST", &format!("{rep}/filed"), Some(json!({"start":"2025-01-01","filed_on":"2026-06-30"}))).await;
    let vd = corrected_member(&mut b, &rep, &g, "1000000").await;
    assert_eq!(vd["after"]["losses"]["used"], "30000000.00");
    assert_eq!(vd["after"]["tax_due"], "6356250.00");
    let next = b.ok("GET", &format!("{rep}?start=2026-01-01"), None).await;
    assert_eq!(next["result"]["losses_available"], "20000000.00");
}

#[tokio::test]
async fn multinational_relief_uses_preceding_year() {
    let Some((mut b, _)) = owner("ct-mne-relief").await else { return };
    let (parent, _, rep) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    let base = format!("/api/companies/{parent}");
    b.ok(
        "PUT",
        &format!("{base}/ct-profile"),
        Some(json!({"resident":true,"mne_member":true,"mne_group_revenue":"50000000"})),
    )
    .await;
    book_member(&mut b, &parent, "2025-06-30", "1010", "4000", "3000000").await;
    book_member(&mut b, &parent, "2025-06-30", "6300", "1010", "2400000").await;
    for (prior, allowed) in
        [(Value::Null, false), (json!("50000000"), true), (json!("3149999999.99"), true), (json!("3150000000"), false)]
    {
        let own = b
            .ok(
                "PUT",
                &format!("{base}/filings/ct/2025-01-01"),
                Some(json!({"ct":{"mne_prior_revenue":prior},"sbr_elected":true})),
            )
            .await;
        assert_eq!(own["ct"]["tax_due"], if allowed { "0.00" } else { "20250.00" });
        let group = b.ok("GET", &format!("{rep}?start=2025-01-01"), None).await;
        assert_eq!(group["result"]["sbr_eligible"], allowed);
    }
}

#[tokio::test]
async fn filed_tp_preserves_counterparties() {
    let Some((mut b, _)) = owner("tp-frozen").await else { return };
    let cid = company(&mut b, "Falcon", "100123456700003").await;
    let base = format!("/api/companies/{cid}");
    let tags = format!("{base}/ct-profile/related-parties");
    let ct = format!("{base}/filings/ct/2025-01-01");
    let buyer = customer(&mut b, &cid, "Falcon India", "100555666700003").await;
    sell(&mut b, &cid, &buyer, "2025-07-01", &[("S", "5000000")]).await;
    b.ok("PUT",&tags,Some(json!({"parties":[{"name":"Falcon India","customer_id":buyer,"country":"IN","tin":"IN1234","basis":"ownership","related_party":true}]}))).await;
    file_own(&mut b, &ct, "2026-03-01").await;
    b.ok("PUT", &tags, Some(json!({"parties":[]}))).await;
    for kind in ["transfer-pricing", "local-file"] {
        let (status, csv) = b.call("GET", &format!("{ct}/{kind}?format=csv"), None).await;
        assert!(status.is_success(), "{csv}");
        let csv = csv.as_str().unwrap();
        assert!(csv.contains("Falcon India") && csv.contains("IN1234") && csv.contains("5000000"), "{csv}");
    }
}

#[tokio::test]
async fn market_revenue_from_2026() {
    let Some((mut b, _)) = owner("tp-revenue").await else { return };
    let cid = company(&mut b, "Falcon", "100123456700003").await;
    let base = format!("/api/companies/{cid}");
    let buyer = customer(&mut b, &cid, "Holding", "100555666700003").await;
    let tags = b
        .ok(
            "PUT",
            &format!("{base}/ct-profile/related-parties"),
            Some(json!({"parties":[
                {"name":"Holding","customer_id":buyer,"country":"AE","basis":"ownership","related_party":true}
            ]})),
        )
        .await;
    let party = tags["related_parties"][0]["id"].as_str().unwrap();
    for year in [2025, 2026] {
        sell(&mut b, &cid, &buyer, &format!("{year}-07-01"), &[("S", "2900000")]).await;
        let ct = format!("{base}/filings/ct/{year}-01-01");
        let values = json!({"tp_values":{format!("{party}:services"):{"method":"cup","market_income":"3100000"}}});
        b.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
        let f = b.ok("PUT", &ct, Some(json!({"sbr_elected":true}))).await;
        assert_eq!(f["ct"]["accounting_profit"], "2900000.00");
        assert_eq!(f["ct"]["sbr_elected"], year == 2025);
        assert_eq!(f["ct"]["tax_due"], if year == 2025 { "0.00" } else { "245250.00" });
    }
    let next = b.ok("PUT", &format!("{base}/filings/ct/2027-01-01"), Some(json!({"sbr_elected":true}))).await;
    assert_eq!(next["ct"]["sbr_blockers"], json!(["earlier_period_above_limit"]));
}

/// CTP014 examples 1 and 2. B was formed on 1 March, C existed throughout the year.
#[tokio::test]
async fn ownership_from_loss_period_start() {
    let Some((mut b, _)) = owner("ctp014").await else { return };
    let parent = company(&mut b, "Holding", "100123456700003").await;
    let new = company(&mut b, "New", "100345345300003").await;
    let acquired = company(&mut b, "Acquired", "100555666700003").await;
    b.ok(
        "PUT",
        &format!("/api/companies/{new}/tax-settings"),
        Some(json!({"vat_period_months":3,
        "vat_first_period_start":"2025-01-01","ct_year_end_month":12,
        "ct_first_period_start":"2024-03-01","ct_first_period_end":"2024-12-31"})),
    )
    .await;
    for id in [&parent, &new, &acquired] {
        spend(&mut b, id, "2024-10-01", "50000", "Supplier", None).await;
    }
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Group","companies":[parent,new,acquired]}))).await;
    let url = format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap());
    for (from, to, start, since) in [
        (&parent, &new, "2024-03-01", "2024-03-01"),
        (&parent, &acquired, "2024-01-01", "2024-07-01"),
        (&acquired, &parent, "2024-01-01", "2024-07-01"),
    ] {
        let (status, err) = b
            .call(
                "PUT",
                &url,
                Some(json!({"from":from,"to":to,"period_start":start,
            "amount":"10000","ownership":"100","owner":"Holding","confirmed":true,"held_since":since})),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        assert_eq!(err["fields"]["amount"], "exceeds_available", "the loss is older than the holding");
    }
    let listed = b
        .ok(
            "PUT",
            &url,
            Some(json!({"from":new,"to":parent,"period_start":"2024-01-01",
        "amount":"10000","ownership":"100","owner":"Holding","confirmed":true,"held_since":"2024-03-01"})),
        )
        .await;
    assert_eq!(listed["transfers"][0]["amount"], "10000.00");
}

/// Giver lost AED 500,000 in 2024 and 700,000 in 2025; a holding has owned 75% of it and of Taker since 1 January 2025
/// (Art. 38(1)(d)). The 700,000 of 2025 can move and the 500,000 of 2024 stay; one fils more is refused on the amount.
/// Taker's 3,000,000 of 2025 become 2,300,000: 173,250 of tax.
#[tokio::test]
async fn a_loss_since_the_ownership_moves_past_an_older_one() {
    let Some((mut b, _)) = owner("second-loss").await else { return };
    let giver = company(&mut b, "Giver", "100123456700003").await;
    let taker = company(&mut b, "Taker", "100345345300003").await;
    spend(&mut b, &giver, "2024-05-01", "500000", "Supplier", None).await;
    spend(&mut b, &giver, "2025-05-01", "700000", "Supplier", None).await;
    book_member(&mut b, &taker, "2025-05-01", "1010", "4000", "3000000").await;
    let g = b.ok("POST", "/api/groups", Some(json!({ "name": "Group", "companies": [giver, taker] }))).await;
    let url = format!("/api/groups/{}/loss-transfers", g["id"].as_str().unwrap());
    let transfer = |amount: &str| {
        Some(json!({ "from": giver, "to": taker, "period_start": "2025-01-01", "amount": amount, "ownership": "75",
                     "owner": "Holding", "confirmed": true, "held_since": "2025-01-01" }))
    };
    let (status, err) = b.call("PUT", &url, transfer("700000.01")).await;
    assert_eq!(
        (status, &err["fields"]["amount"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("exceeds_available")),
        "{err}"
    );
    b.ok("PUT", &url, transfer("700000")).await;
    let ct = |id: &str, year: u32| format!("/api/companies/{id}/filings/ct/{year}-01-01");
    let f = b.ok("GET", &ct(&taker, 2025), None).await;
    assert_eq!(
        (f["ct"]["taxable_income"].as_str(), f["ct"]["tax_due"].as_str()),
        (Some("2300000.00"), Some("173250.00"))
    );
    let left = b.ok("GET", &ct(&giver, 2025), None).await["ct"]["ct_result"]["losses_after"].clone();
    assert_eq!(left, json!([{ "origin_end": "2024-12-31", "amount": "500000.00" }]));
    let f = b.ok("GET", &ct(&giver, 2026), None).await;
    assert_eq!(f["ct"]["losses"]["available"], "500000.00");
}

/// The Subsidiary bought plant of ten years from the Parent on 1 January 2024 for AED 1,000,000, worth 600,000; both are in
/// a Tax Group from 2025, which keeps the depreciation (MD 134/2023 Art. 3(1)(a)): 99,999.96 a year is no deduction until
/// the 400,000 are used up. 2025 earns 2,000,000 and is taxed on it. Scrapped at the end of 2026, the plant costs the
/// 800,000.08 still in the books, of which 200,000.08 were above market value: 1,000,000 - 600,000. A fee between the two
/// in 2025 is eliminated, so its market value adds nothing.
#[tokio::test]
async fn an_asset_bought_before_the_group_keeps_its_market_value() {
    let Some((mut b, _)) = owner("group-old-asset").await else { return };
    let (parent, sub, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    for (id, day) in [(&parent, "2025-02-01"), (&sub, "2025-02-01"), (&sub, "2026-02-01")] {
        book_member(&mut b, id, day, "1010", "4000", "1000000").await;
    }
    let base = format!("/api/companies/{sub}");
    let plant = json!({ "date": "2024-01-01", "supplier_name": "Falcon Holding LLC", "supplier_trn": "100123456700003",
                        "supplier_country": "AE", "description": "Plant", "category": "office", "currency": "AED",
                        "net_amount": "1000000", "vat_amount": "0", "treatment": "zero", "recoverable_percent": "100",
                        "capitalize": true, "useful_life_months": 120 });
    let plant = b.ok("POST", &format!("{base}/expenses"), Some(plant)).await["id"].as_str().unwrap().to_string();
    spend(&mut b, &sub, "2025-03-01", "50000", "Falcon Holding LLC", Some("100123456700003")).await;
    let tags = json!({ "parties": [{ "name": "Falcon Holding LLC", "trn": "100123456700003", "country": "AE",
                                     "basis": "ownership", "related_party": true }] });
    let tags = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(tags)).await;
    let party = tags["related_parties"][0]["id"].as_str().unwrap();
    for (year, kind, worth) in [("2024", "assets", "600000"), ("2025", "services", "20000")] {
        let value = json!({ "method": "cup", "market_expenditure": worth });
        let values = json!({ "tp_values": { format!("{party}:{kind}"): value } });
        b.ok("PUT", &format!("{base}/filings/ct/{year}-01-01/classification"), Some(values)).await;
    }
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(
        (r["result"]["add_backs"].as_str(), r["result"]["taxable_income"].as_str()),
        (Some("99999.96"), Some("2000000.00")),
        "{}",
        r["result"]
    );
    let scrapped = json!({ "name": "Plant", "residual": "0", "useful_life_months": 120, "disposed": "2026-12-31",
                           "proceeds": "0" });
    b.ok("PUT", &format!("{base}/ledger/fixed-assets/{plant}"), Some(scrapped)).await;
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(
        (r["result"]["add_backs"].as_str(), r["result"]["taxable_income"].as_str()),
        (Some("200000.08"), Some("400000.00")),
        "{}",
        r["result"]
    );
}

/// The Parent's fee of AED 600,000 for October to December 2025, invoiced to an outside related party on 10 January 2026
/// and worth 1,000,000: the group's income of 2025 is 1,000,000 and that of 2026 nothing, before and after 2025 is filed
/// (CT Law Art. 34(1)).
#[tokio::test]
async fn a_members_income_billed_later_is_raised_once() {
    let Some((mut b, _)) = owner("group-late-fee").await else { return };
    let (parent, _, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    let base = format!("/api/companies/{parent}");
    let buyer = customer(&mut b, &parent, "Oasis LLC", "100765432100003").await;
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-01-10", "currency": "AED",
        "period_start": "2025-10-01", "period_end": "2025-12-31", "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Fee", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "600000",
                    "tax_category": "S" }] });
    let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let tags = json!({ "parties": [{ "name": "Oasis LLC", "customer_id": buyer, "country": "AE", "basis": "control",
                                     "related_party": true }] });
    let tags = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(tags)).await;
    let party = tags["related_parties"][0]["id"].as_str().unwrap();
    let values =
        json!({ "tp_values": { format!("{party}:services"): { "method": "cup", "market_income": "1000000" } } });
    b.ok("PUT", &format!("{base}/filings/ct/2025-01-01/classification"), Some(values)).await;
    let income = async |b: &mut Browser, year: &str| {
        b.ok("GET", &format!("{report}?start={year}-01-01"), None).await["result"]["income_before_losses"].clone()
    };
    assert_eq!((income(&mut b, "2025").await, income(&mut b, "2026").await), (json!("1000000.00"), json!("0.00")));
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    assert_eq!((income(&mut b, "2025").await, income(&mut b, "2026").await), (json!("1000000.00"), json!("0.00")));
}

/// `seller` sells `buyer`, another member, one unit it keeps in stock at `cost` for `price` with `vat` on `day` (in stock since
/// `before`); the buyer receives it the same day against its bill, or (`capital`) keeps it as a fixed asset. `trn`: the
/// seller's; `cust`: its customer that is the buyer.
async fn sell_goods(
    b: &mut Browser,
    (seller, buyer): (&str, &str),
    trn: &str,
    cust: &str,
    (before, day): (&str, &str),
    (cost, price, vat): (&str, &str, &str),
    capital: bool,
) {
    let item = json!({ "name": format!("Pump {day}"), "sku": format!("PUMP-{day}"), "item_type": "G", "unit_code": "H87",
                       "hs_code": "847130", "price": price, "track_stock": true });
    let mut items = Vec::new();
    for cid in [seller, buyer] {
        let created = b.ok("POST", &format!("/api/companies/{cid}/items"), Some(item.clone())).await;
        items.push(created["id"].as_str().unwrap().to_string());
    }
    let (sold, bought) = (format!("/api/companies/{seller}"), format!("/api/companies/{buyer}"));
    let opening = json!({ "date": before, "kind": "opening", "quantity": "1", "unit_cost": cost });
    b.ok("POST", &format!("{sold}/items/{}/movements", items[0]), Some(opening)).await;
    let draft = json!({ "kind": "invoice", "customer_id": cust, "issue_date": day, "currency": "AED", "payment_means": "30",
                        "transaction_flags": "00000000",
                        "lines": [{ "item_id": items[0], "description": "Pump", "item_type": "G", "hs_code": "847130",
                                    "quantity": "1", "unit_code": "H87", "unit_price": price, "tax_category": "S" }] });
    let id = b.ok("POST", &format!("{sold}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let issued = b.ok("POST", &format!("{sold}/invoices/{id}/issue"), None).await;
    let mut bill = json!({ "date": day, "supplier_name": "Falcon Holding LLC", "supplier_trn": trn, "supplier_country": "AE",
                       "document_number": issued["number"], "description": "Pump", "category": "cost_of_sales",
                       "currency": "AED", "net_amount": price, "vat_amount": vat, "treatment": "standard",
                       "recoverable_percent": "100", "due_date": "2026-12-31" });
    if capital {
        (bill["category"], bill["capitalize"], bill["useful_life_months"]) = (json!("office"), json!(true), json!(40));
    }
    let bill = b.ok("POST", &format!("{bought}/expenses"), Some(bill)).await;
    if capital {
        return;
    }
    let receipt =
        json!({ "date": day, "kind": "receipt", "quantity": "1", "unit_cost": price, "expense_id": bill["id"] });
    b.ok("POST", &format!("{bought}/items/{}/movements", items[1]), Some(receipt)).await;
}

/// Falcon Holding (Parent), Falcon Services and Falcon Retail in a Tax Group from `start`; returns their ids and the group's.
async fn three_members(b: &mut Browser, start: &str) -> ([String; 3], String) {
    let p = company(b, "Falcon Holding LLC", "100123456700003").await;
    let s = company(b, "Falcon Services LLC", "100345345300003").await;
    let x = company(b, "Falcon Retail LLC", "100456456400003").await;
    let g = b.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let tg = json!({ "parent": p, "effective_from": start, "ownership": { s.clone(): "100", x.clone(): "100" } });
    b.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    ([p, s, x], gid)
}

/// The Parent sells goods of AED 600,000 to a Subsidiary for 1,000,000 in July 2025, unsold when the Subsidiary leaves on 1
/// January 2026. 2025 leaves the 400,000 out; 2026, with a profit of 1,000,000, takes it in (CT Law Art. 42(9)-(10)): 9% of
/// 1,400,000 - 375,000 is 92,250.
#[tokio::test]
async fn a_member_that_leaves_brings_its_deferred_margin_back() {
    let Some((mut b, _)) = owner("ctg-leave-stock").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2025-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let cust = customer(&mut b, &p, "Falcon Services LLC", "100345345300003").await;
    let (days, amounts) = (("2025-06-30", "2025-07-15"), ("600000", "1000000", "50000"));
    sell_goods(&mut b, (&p, &s), "100123456700003", &cust, days, amounts, false).await;
    let r25 = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["result"]["income_before_losses"], "0.00", "{}", r25["members"]);
    let group = b
        .ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" })))
        .await;
    let held = &group["tax_group"]["filed"][0]["held_back"];
    assert_eq!((held.as_array().map(Vec::len), &held[0]["amount"]), (Some(1), &json!("400000.00")), "{held}");
    book_member(&mut b, &p, "2026-02-01", "1010", "4000", "1000000").await;
    // While it stays, nothing comes back.
    let r26 = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(r26["result"]["tax"], "56250.00", "{}", r26["members"]);
    take_out(&mut b, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let r26 = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    let r = &r26["result"];
    assert_eq!(
        (&r["accounting_income"], &r["group_transfers"], &r["income_before_losses"], &r["tax"]),
        (&json!("1000000.00"), &json!("400000.00"), &json!("1400000.00"), &json!("92250.00")),
        "{}",
        r26["members"]
    );
    let parent = r26["members"].as_array().unwrap().iter().find(|m| m["company"] == p.as_str()).unwrap();
    let t = &parent["transfers"][0];
    assert_eq!(
        (t["kind"].as_str(), t["date"].as_str(), t["buyer_name"].as_str(), t["kept_out"].as_str()),
        (Some("goods"), Some("2025-07-15"), Some("Falcon Services LLC"), None),
        "{t}"
    );
    assert_eq!(parent["contribution"], "1400000.00");
    let line = r26["tax_summary"].as_array().unwrap().iter().find(|l| l["key"] == "group_transfers").unwrap();
    assert_eq!(line["amount"], "400000.00");
}

/// Goods of AED 60,000 of the Parent's trade sold to a Subsidiary for 100,000, which keeps them as a fixed asset: it depreciates
/// the price, so all of the 40,000 left out comes in when it leaves, also while it stays in one Qualifying Group.
#[tokio::test]
async fn trading_goods_kept_as_an_asset_bring_their_margin_back() {
    let Some((mut b, _)) = owner("ctg-leave-capital").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2025-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let cust = customer(&mut b, &p, "Falcon Services LLC", "100345345300003").await;
    let (days, amounts) = (("2025-06-30", "2025-07-15"), ("60000", "100000", "5000"));
    sell_goods(&mut b, (&p, &s), "100123456700003", &cust, days, amounts, true).await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut b, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let tg =
        json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { x.clone(): "100" }, "relief_kept": [s] });
    b.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(r["result"]["income_before_losses"], "40000.00", "{}", r["members"]);
}

/// Two years from the transfer (Art. 42(9)): goods sold on 1 January 2024 (margin 40,000) stay out when the buyer leaves on
/// 1 January 2026, their second anniversary; those sold a day later (30,000) come back.
#[tokio::test]
async fn a_margin_stays_out_from_the_second_anniversary_of_the_transfer() {
    let Some((mut b, _)) = owner("ctg-leave-years").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2024-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let cust = customer(&mut b, &p, "Falcon Services LLC", "100345345300003").await;
    for (days, amounts) in [
        (("2023-12-31", "2024-01-01"), ("60000", "100000", "5000")),
        (("2023-12-31", "2024-01-02"), ("50000", "80000", "4000")),
    ] {
        sell_goods(&mut b, (&p, &s), "100123456700003", &cust, days, amounts, false).await;
    }
    for (start, on) in [("2024-01-01", "2025-06-30"), ("2025-01-01", "2026-06-30")] {
        b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": start, "filed_on": on }))).await;
    }
    take_out(&mut b, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    let parent = r["members"].as_array().unwrap().iter().find(|m| m["company"] == p.as_str()).unwrap();
    let mut rows: Vec<_> = parent["transfers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["date"].as_str().unwrap(), t["amount"].as_str().unwrap(), t["kept_out"].as_str()))
        .collect();
    rows.sort();
    assert_eq!(rows, [("2024-01-01", "40000.00", Some("two_years")), ("2024-01-02", "30000.00", None)]);
    assert_eq!(r["result"]["income_before_losses"], "30000.00");
}

/// A van of AED 80,000 sold to the Subsidiary for 100,000 on 31 December 2025. Ended with 2025, already filed, the group's
/// 20,000 is due in that return (CTGTGR1 §8.3), which keeps its figures. Ended with 2026, whose 24,000 of depreciation on the
/// group's cost gave back 6,000 of the 30,000 the buyer books, 14,000 comes in: 500,000 - 24,000 + 14,000 = 490,000; not
/// while the Subsidiary stays in one Qualifying Group (MD 301/2024 Art. 11(1)).
#[tokio::test]
async fn a_group_that_ends_takes_in_the_gain_left_in_a_fixed_asset() {
    let Some((mut b, _)) = owner("ctg-end-asset").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    let path = format!("{}/tax-group", report.strip_suffix("/corporate-tax").unwrap());
    book_member(&mut b, &p, "2025-01-01", "1010", "4000", "500000").await;
    book_member(&mut b, &p, "2026-01-01", "1010", "4000", "500000").await;
    transfer_asset(&mut b, &p, &s, "80000", ("100000", "5000"), 40, "0").await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let ended = |on: &str, relief: Value| {
        json!({ "parent": p, "effective_from": "2025-01-01", "effective_to": on, "ownership": { s.clone(): "100" },
                "relief_kept": relief })
    };
    b.ok("PUT", &path, Some(ended("2025-12-31", json!([])))).await;
    let r25 = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["transfers_due"][0]["amount"], "20000.00", "{}", r25["transfers_due"]);
    assert_eq!(r25["result"]["income_before_losses"], "500000.00");
    for (relief, income, kept_out) in [
        (json!([]), "490000.00", None),
        (json!([s]), "476000.00", Some("relief")),
        (json!(null), "476000.00", Some("relief")),
    ] {
        b.ok("PUT", &path, Some(ended("2026-12-31", relief))).await;
        let r26 = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
        let parent = r26["members"].as_array().unwrap().iter().find(|m| m["company"] == p.as_str()).unwrap();
        let t = &parent["transfers"][0];
        assert_eq!((t["amount"].as_str(), t["kept_out"].as_str()), (Some("14000.00"), kept_out), "{t}");
        assert_eq!(r26["result"]["income_before_losses"], income, "{}", r26["members"]);
        assert_eq!(r26["transfers_due"], json!([]));
    }
}

/// Falcon Holding, Services and Retail in a Tax Group of 2024 and 2025, both marked filed, with 5,000,000, 3,500,000 and
/// 2,000,000 of revenue in 2024. In 2026 each earns 1,000,000 on its own and asks for Small Business Relief. A Tax Period
/// above AED 3m ends it (CT Law Art. 21(1)(a)): the group's 10,500,000 for the Parent, whose period it was, its own
/// 3,500,000 for Services; Retail keeps it. Without the relief 9% of 1,000,000 - 375,000 is 56,250. The same for a member
/// taken out while the group goes on.
#[tokio::test]
async fn revenue_of_the_groups_years_ends_small_business_relief() {
    let Some((mut b, _)) = owner("ctg-relief-after").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2024-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    for (cid, revenue, costs) in [(&p, "5000000", "4900000"), (&s, "3500000", "3400000"), (&x, "2000000", "1900000")] {
        book_member(&mut b, cid, "2024-02-01", "1010", "4000", revenue).await;
        book_member(&mut b, cid, "2024-02-01", "6100", "1010", costs).await;
        book_member(&mut b, cid, "2026-02-01", "1010", "4000", "1000000").await;
    }
    for (start, on) in [("2024-01-01", "2025-06-30"), ("2025-01-01", "2026-06-30")] {
        b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": start, "filed_on": on }))).await;
    }
    let relief = async |b: &mut Browser, cid: &str| {
        let ct = format!("/api/companies/{cid}/filings/ct/2026-01-01");
        let f = b.ok("PUT", &ct, Some(json!({ "sbr_elected": true }))).await;
        (f["ct"]["sbr_blockers"].clone(), f["ct"]["tax_due"].clone())
    };
    let refused = (json!(["earlier_period_above_limit"]), json!("56250.00"));
    let tg = |to: Value| {
        json!({ "parent": p, "effective_from": "2024-01-01", "effective_to": to,
                "ownership": { s.clone(): "100", x.clone(): "100" } })
    };
    b.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg(json!("2025-12-31")))).await;
    assert_eq!(relief(&mut b, &p).await, refused);
    assert_eq!(relief(&mut b, &s).await, refused);
    assert_eq!(relief(&mut b, &x).await, (json!([]), json!("0.00")));
    b.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg(json!(null)))).await;
    take_out(&mut b, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    assert_eq!(relief(&mut b, &s).await, refused);
}

/// The Parent earns 1,000,000 a year, Services loses 400,000, Retail earns 300,000. Services leaves on 1 January 2026,
/// while the 2025 return is open: 2025 keeps it, 9% of 900,000 - 375,000 = 47,250, before and after that return is marked
/// filed and with the mark taken back (CT Law Art. 42(6)). Its first day outside is asked for, a Tax Period's start.
#[tokio::test]
async fn a_member_taken_out_stays_in_the_year_not_filed_yet() {
    let Some((mut b, _)) = owner("ctg-left-open-year").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2024-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    for year in ["2024", "2025", "2026"] {
        let day = format!("{year}-02-01");
        book_member(&mut b, &p, &day, "1010", "4000", "1000000").await;
        book_member(&mut b, &s, &day, "6300", "1010", "400000").await;
        book_member(&mut b, &x, &day, "1010", "4000", "300000").await;
    }
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2024-01-01", "filed_on": "2025-06-30" }))).await;
    let y25 = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        (r["result"]["taxable_income"].clone(), r["result"]["tax"].clone())
    };
    let with_it = (json!("900000.00"), json!("47250.00"));
    assert_eq!(y25(&mut b).await, with_it);
    let field = format!("left_on.{s}");
    for (day, code) in [
        (json!(null), "required"),
        (json!("2025-06-01"), "not_period_start"),
        (json!("2024-01-01"), "out_of_range"),
        (json!("soon"), "invalid_date"),
    ] {
        let mut body = json!({ "name": "Falcon", "companies": [p, x] });
        if !day.is_null() {
            body["left_on"] = json!({ s.clone(): day });
        }
        let (status, err) = b.call("PUT", &format!("/api/groups/{gid}"), Some(body)).await;
        assert_eq!((status.as_u16(), err["fields"][&field].as_str()), (422, Some(code)), "{err}");
    }
    let body = json!({ "name": "Falcon", "companies": [p, x], "left_on": { s.clone(): "2026-01-01" } });
    b.ok("PUT", &format!("/api/groups/{gid}"), Some(body)).await;
    assert_eq!(y25(&mut b).await, with_it);
    let own = |year: &str| format!("/api/companies/{s}/filings/ct/{year}-01-01");
    assert!(has_check(&b.ok("GET", &own("2025"), None).await, "ct_tax_group_member"));
    let s26 = b.ok("GET", &own("2026"), None).await;
    assert!(!has_check(&s26, "ct_tax_group_member") && has_check(&s26, "ct_tax_group_not_filed"), "{}", s26["checks"]);
    let r26 = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!((line(&r26, &s, "contribution"), &r26["result"]["taxable_income"]), (None, &json!("1300000.00")));
    let filed = json!({ "start": "2025-01-01", "filed_on": "2026-06-30" });
    b.ok("POST", &format!("{report}/filed"), Some(filed)).await;
    assert_eq!(y25(&mut b).await, with_it);
    assert!(!has_check(&b.ok("GET", &own("2026"), None).await, "ct_tax_group_not_filed"));
    b.ok("DELETE", &format!("{report}/filed?start=2025-01-01"), None).await;
    assert_eq!(y25(&mut b).await, with_it);
}

/// Changes the Parent's record of its only group in the database.
async fn edit_group(b: &mut Browser, db: &sqlx::PgPool, parent: &str, edit: impl FnOnce(&mut Value)) {
    let base = format!("/api/companies/{parent}");
    let recovery = b.ok("POST", &format!("{base}/recovery-key"), Some(json!({ "password": PW }))).await;
    let row: uuid::Uuid = sqlx::query_scalar("SELECT id FROM tax_group_records WHERE company_id = $1::uuid")
        .bind(parent)
        .fetch_one(db)
        .await
        .unwrap();
    let key = recovery["recovery_key"].as_str().unwrap();
    common::edit_sealed(db, &base, key, "tax_group_records", &row.to_string(), edit).await;
}

/// Goods of AED 600,000 sold by the Parent to Services for 1,000,000 are unsold when the group ends with 2025, already
/// filed: 400,000 is due in that return (CTGTGR1 §8.3), also when it did not keep what it left out (its books say it, or,
/// out of reach, the report says it is not known) and after a disclosure of 500,000 forgotten elsewhere.
#[tokio::test]
async fn a_filed_group_that_ends_says_what_its_transfers_left_out() {
    let Some((mut b, db)) = owner("ctg-end-filed").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2025-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let cust = customer(&mut b, &p, "Falcon Services LLC", "100345345300003").await;
    let (days, amounts) = (("2025-06-30", "2025-07-15"), ("600000", "1000000", "50000"));
    sell_goods(&mut b, (&p, &s), "100123456700003", &cust, days, amounts, false).await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    take_out(&mut b, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let ended = json!({ "parent": p, "effective_from": "2025-01-01", "effective_to": "2025-12-31",
                        "ownership": { x.clone(): "100" } });
    b.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(ended)).await;
    let r25 = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        let due: Vec<Value> = r["transfers_due"].as_array().unwrap().iter().map(|t| t["amount"].clone()).collect();
        let unknown = r["members"].as_array().unwrap().iter().any(|m| m["transfers_unknown"] == true);
        (due, unknown, r["books_changed"].clone())
    };
    let due = vec![json!("400000.00")];
    assert_eq!(r25(&mut b).await, (due.clone(), false, json!([])));
    edit_group(&mut b, &db, &p, |d| {
        d["tax_group"]["filed"][0].as_object_mut().unwrap().remove("held_back").expect("kept");
    })
    .await;
    assert_eq!(r25(&mut b).await, (due.clone(), false, json!([])));
    let vd = json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "500000" }], "reason": "Forgotten fee",
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-END" });
    b.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    // The books never got the 500,000.
    assert_eq!(r25(&mut b).await, (due, false, json!([{ "company": p, "amount": "-500000.00" }])));
    sqlx::query("DELETE FROM memberships WHERE company_id = $1::uuid").bind(&s).execute(&db).await.unwrap();
    assert_eq!(r25(&mut b).await, (vec![], true, json!([])));
}

/// A Subsidiary without VAT returns or closed books: 100 pumps bought at 100 are sold, 100 more bought at 300 and the sale
/// credited. Its stock at the year end is worth 40,000, and 60,000 by the rules before (`ledger::Rules::credited`), which
/// a year its group's return was marked filed under keeps.
#[tokio::test]
async fn a_year_the_group_filed_keeps_the_rules_it_was_filed_under() {
    let Some((mut b, db)) = owner("ctg-rules").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    let base = format!("/api/companies/{s}");
    let cust = customer(&mut b, &s, "Falcon Buyer LLC", "100555666700003").await;
    let item = json!({ "name": "Pump", "sku": "PUMP", "item_type": "G", "unit_code": "H87", "hs_code": "841370",
                       "price": "500", "track_stock": true });
    let item = b.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone();
    let stock = format!("{base}/items/{}/movements", item.as_str().unwrap());
    let receipt =
        |day: &str, cost: &str| json!({ "kind": "receipt", "date": day, "quantity": "100", "unit_cost": cost });
    b.ok("POST", &stock, Some(receipt("2025-10-01", "100"))).await;
    let sale = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2025-10-10", "currency": "AED",
                       "payment_means": "30", "transaction_flags": "00000000",
                       "lines": [{ "item_id": item, "description": "Pump", "item_type": "G", "hs_code": "841370",
                                   "quantity": "100", "unit_code": "H87", "unit_price": "500", "tax_category": "S" }] });
    let sale = b.ok("POST", &format!("{base}/invoices"), Some(sale)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    b.ok("POST", &stock, Some(receipt("2025-11-01", "300"))).await;
    let mut note = b.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await;
    (note["issue_date"], note["credit_note"]["reason_code"]) = (json!("2025-11-20"), json!("DL8.61.1.D"));
    let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
    b.ok("PUT", &path, Some(note)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    book_member(&mut b, &p, "2025-06-01", "1010", "4000", "900000").await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;

    let read = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2025-12-31"), None).await;
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        (tb["rows"].clone(), r["books_changed"].clone())
    };
    let stock = |rows: &Value| {
        let row = rows.as_array().unwrap().iter().find(|x| x["code"] == "1200").unwrap_or_else(|| panic!("{rows:#}"));
        row["debit"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap()
    };
    let (now, changed) = read(&mut b).await;
    assert_eq!((stock(&now), changed), (40000.into(), json!([])));
    // As a group keeps a return marked filed before: each company in its own record.
    for company in [&p, &s] {
        edit_group(&mut b, &db, company, |d| {
            d["tax_group"]["filed"][0].as_object_mut().unwrap().remove("tp_by_document").expect("kept");
        })
        .await;
    }
    let (kept, _) = read(&mut b).await;
    assert_eq!(stock(&kept), 60000.into());
    // From now on like a company that closed the year itself: whatever reads its purchases knows the day too.
    let from: Option<time::Date> = sqlx::query_scalar("SELECT ledger_rules2_from FROM companies WHERE id = $1::uuid")
        .bind(&s)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(from, Some(time::macros::date!(2026 - 01 - 01)));
}

/// A filed group return beside its members' books: 300,000 of income of June 2025 entered in the Subsidiary after filing,
/// and 360,000 of deductions the Parent's line was filed with too much. The filed figures stay; a disclosure of both
/// settles it.
#[tokio::test]
async fn a_filed_group_return_says_that_its_books_changed() {
    let Some((mut b, db)) = owner("ctg-books-changed").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    for cid in [&p, &s] {
        book_member(&mut b, cid, "2025-02-01", "1010", "4000", "1000000").await;
    }
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let r25 = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        (r["result"]["taxable_income"].clone(), r["books_changed"].clone())
    };
    assert_eq!(r25(&mut b).await, (json!("2000000.00"), json!([])));
    book_member(&mut b, &s, "2025-06-01", "1010", "4000", "300000").await;
    let more = json!({ "company": s, "amount": "300000.00", "revenue": "300000.00" });
    assert_eq!(r25(&mut b).await, (json!("2000000.00"), json!([more])));
    // The difference is one of income: a disclosure gives what the books do.
    assert_eq!(b.ok("GET", &format!("{report}?start=2025-01-01"), None).await["books_anew"], Value::Null);
    edit_group(&mut b, &db, &p, |d| d["tax_group"]["filed"][0]["lines"][0]["contribution"] = json!("640000.00")).await;
    let less = json!({ "company": p, "amount": "360000.00" });
    assert_eq!(r25(&mut b).await, (json!("2000000.00"), json!([less, more])));
    let vd = json!({ "start": "2025-01-01", "rows": [less, more], "reason": "Books corrected",
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-BOOKS" });
    b.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    assert_eq!(r25(&mut b).await.1, json!([]));
}

/// The Subsidiary is on the cash basis in 2024 and in the group (accrual) in 2025. It earns 500,000 a year, 400,000 invoiced
/// in December 2024 and paid in February 2025, 300,000 invoiced in December 2025 and paid in February 2026, and 300,000
/// invoiced in December 2026 and not paid. Its first return after the group goes on with the accrual basis (MD 301/2024
/// Art. 13), though it asks for the cash one: 800,000, 9% above 375,000 is 38,250. In 2027 it may change: the 300,000 taxed
/// in 2026 comes off. Each part is taxed once (CT Law Art. 20(6)).
#[tokio::test]
async fn open_invoices_of_a_cash_basis_member_are_taxed_once() {
    let Some((mut b, _)) = owner("ctg-cash-member").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    let base = format!("/api/companies/{s}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2024-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    for year in ["2024", "2025", "2026"] {
        book_member(&mut b, &s, &format!("{year}-02-01"), "1010", "4000", "500000").await;
    }
    let buyer = customer(&mut b, &s, "Oasis LLC", "100765432100003").await;
    sell(&mut b, &s, &buyer, "2026-12-10", &[("S", "300000")]).await;
    for (issued, net, paid, amount) in
        [("2024-12-10", "400000", "2025-02-10", "420000"), ("2025-12-10", "300000", "2026-02-10", "315000")]
    {
        let id = sell(&mut b, &s, &buyer, issued, &[("S", net)]).await;
        let paid = json!({ "date": paid, "amount": amount, "method": "30" });
        b.ok("POST", &format!("{base}/invoices/{id}/payments"), Some(paid)).await;
    }
    let own = |year: &str| format!("{base}/filings/ct/{year}-01-01");
    let f = b.ok("PUT", &own("2024"), Some(json!({ "ct": { "basis": "cash" } }))).await;
    assert_eq!(f["ct"]["income_before_losses"], "500000.00");
    let r25 = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(line(&r25, &s, "contribution").as_deref(), Some("1200000.00"), "{}", r25["members"]);
    assert_eq!(line(&r25, &s, "basis_change").as_deref(), Some("400000.00"));
    assert_eq!(r25["result"]["income_before_losses"], "1200000.00", "{}", r25["result"]);
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let ended = json!({ "parent": p, "effective_from": "2025-01-01", "effective_to": "2025-12-31",
                        "ownership": { s.clone(): "100" } });
    b.ok("PUT", &format!("{}/tax-group", report.strip_suffix("/corporate-tax").unwrap()), Some(ended)).await;
    let f = b.ok("PUT", &own("2026"), Some(json!({ "ct": { "basis": "cash" } }))).await;
    assert_eq!(
        (&f["ct"]["basis"], &f["ct"]["basis_from_group"], &f["ct"]["basis_change"]),
        (&json!("accrual"), &json!(true), &Value::Null)
    );
    assert_eq!((&f["ct"]["income_before_losses"], &f["ct"]["tax_due"]), (&json!("800000.00"), &json!("38250.00")));
    assert!(has_check(&f, "ct_cash_basis_after_group"), "{}", f["checks"]);
    let f = b.ok("PUT", &own("2027"), Some(json!({ "ct": { "basis": "cash" } }))).await;
    assert_eq!((&f["ct"]["basis"], &f["ct"]["basis_from_group"]), (&json!("cash"), &json!(false)));
    assert_eq!(f["ct"]["basis_change"]["adjustment"], "-300000.00", "{}", f["ct"]);
    assert!(!has_check(&f, "ct_cash_basis_after_group"));
}

/// Ends the Tax Group of `report`, its Subsidiaries `subs` held whole, with 2025.
async fn end_with_2025(b: &mut Browser, report: &str, parent: &str, subs: &[&str]) {
    let own: serde_json::Map<String, Value> = subs.iter().map(|c| (c.to_string(), json!("100"))).collect();
    let ended =
        json!({ "parent": parent, "effective_from": "2025-01-01", "effective_to": "2025-12-31", "ownership": own });
    b.ok("PUT", &format!("{}/tax-group", report.strip_suffix("/corporate-tax").unwrap()), Some(ended)).await;
}

/// A disclosure of the 2025 group return, submitted.
async fn disclose_2025(b: &mut Browser, report: &str, rows: Value, transfers: bool) -> Value {
    let vd = json!({ "start": "2025-01-01", "rows": rows, "transfers": transfers, "reason": "Books corrected",
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-25" });
    b.ok("POST", &format!("{report}/disclosures"), Some(vd)).await
}

/// The group of 2025 is filed with the Subsidiary's 2,900,000 of revenue, and a sale of 200,000 is disclosed later: its
/// 3,100,000 ends Small Business Relief for both companies' 2026 (MD 73/2023 Art. 2), 9% of 1,000,000 - 375,000 = 56,250.
#[tokio::test]
async fn a_disclosed_group_sale_counts_for_small_business_relief() {
    let Some((mut b, _)) = owner("ctg-vd-revenue").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    book_member(&mut b, &s, "2025-02-01", "1010", "4000", "2900000").await;
    book_member(&mut b, &s, "2025-02-01", "6100", "1010", "2000000").await;
    for cid in [&p, &s] {
        book_member(&mut b, cid, "2026-02-01", "1010", "4000", "1000000").await;
    }
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    end_with_2025(&mut b, &report, &p, &[&s]).await;
    let relief = async |b: &mut Browser, cid: &str| {
        let ct = format!("/api/companies/{cid}/filings/ct/2026-01-01");
        let f = b.ok("PUT", &ct, Some(json!({ "sbr_elected": true }))).await;
        (f["ct"]["sbr_blockers"].clone(), f["ct"]["tax_due"].clone())
    };
    for cid in [&p, &s] {
        assert_eq!(relief(&mut b, cid).await, (json!([]), json!("0.00")));
    }
    let below = json!({ "start": "2025-01-01", "rows": [{ "company": s, "amount": "0", "revenue": "-2900000.01" }],
                        "reason": "Books corrected", "aware_on": "2026-11-20" });
    let (status, err) = b.call("POST", &format!("{report}/disclosures?preview=true"), Some(below)).await;
    assert_eq!((status.as_u16(), err["fields"]["rows.0.revenue"].as_str()), (422, Some("out_of_range")), "{err}");
    let rows = json!([{ "company": s, "amount": "200000", "revenue": "200000" }]);
    let vd = disclose_2025(&mut b, &report, rows, false).await;
    assert_eq!((&vd["before"]["revenue"], &vd["after"]["revenue"]), (&json!("2900000.00"), &json!("3100000.00")));
    for cid in [&p, &s] {
        assert_eq!(relief(&mut b, cid).await, (json!(["earlier_period_above_limit"]), json!("56250.00")));
    }
}

/// 30,000,000 of income and 11,000,000 of interest are filed; 2,000,000 more of interest is booked later. The limitation
/// leaves 12,000,000 of the 13,000,000 deductible (CT Law Art. 30; MD 126/2023 Art. 8): 18,000,000 and 9% above 375,000,
/// 1,586,250, with 1,000,000 carried on. A disclosure of -2,000,000 would give 17,000,000, so none is proposed.
#[tokio::test]
async fn interest_above_the_ceiling_is_no_disclosure_by_amounts() {
    let Some((mut b, _)) = owner("ctg-books-interest").await else { return };
    let (p, _, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    book_member(&mut b, &p, "2025-02-01", "1010", "4000", "30000000").await;
    book_member(&mut b, &p, "2025-06-30", "7150", "1010", "11000000").await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let r25 = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        (r["books_changed"].clone(), r["books_anew"].clone())
    };
    assert_eq!(r25(&mut b).await, (json!([]), Value::Null));
    book_member(&mut b, &p, "2025-07-31", "7150", "1010", "2000000").await;
    let anew = json!({ "taxable_income": "18000000.00", "payable": "1586250.00", "losses": "0.00",
                       "interest": "1000000.00" });
    assert_eq!(r25(&mut b).await, (json!([{ "company": p, "amount": "-2000000.00" }]), anew));
}

/// The Parent's goods of AED 600,000, sold to Services for 1,000,000 and held at the end of 2025 in the filed return, had been
/// sold on for 1,200,000 in December. A disclosure takes in the group's 600,000, the 400,000 of the Parent's margin among
/// them, so nothing comes back when Services leaves on 1 January 2026: 9% of 1,000,000 - 375,000 is 56,250, not 92,250.
#[tokio::test]
async fn a_margin_taken_in_by_a_disclosure_does_not_come_back() {
    let Some((mut b, db)) = owner("ctg-vd-margin").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2025-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let cust = customer(&mut b, &p, "Falcon Services LLC", "100345345300003").await;
    let (days, amounts) = (("2025-06-30", "2025-07-15"), ("600000", "1000000", "50000"));
    sell_goods(&mut b, (&p, &s), "100123456700003", &cust, days, amounts, false).await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    sell_pump_on(&mut b, &s).await;
    let r25 = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    let rows = json!([{ "company": p, "amount": "400000.00" },
                      { "company": s, "amount": "200000.00", "revenue": "1200000.00" }]);
    assert_eq!((&r25["books_changed"], &r25["books_anew"]), (&rows, &Value::Null));
    disclose_2025(&mut b, &report, rows, false).await;
    book_member(&mut b, &p, "2026-02-01", "1010", "4000", "1000000").await;
    take_out(&mut b, &gid, json!({ "name": "Falcon", "companies": [p, x] })).await;
    let r26 = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
        (r["result"]["tax"].clone(), r["transfers_disclosed"].clone())
    };
    assert_eq!(r26(&mut b).await, (json!("56250.00"), json!(false)));
    // A disclosure recorded before it said what it left out: the margin comes back, and the report says to check.
    edit_group(&mut b, &db, &p, |d| {
        let vd = d["tax_group"]["filed"][0]["disclosures"][0].as_object_mut().unwrap();
        assert_eq!(vd.remove("held_back"), Some(json!([])));
    })
    .await;
    assert_eq!(r26(&mut b).await, (json!("92250.00"), json!(true)));
}

/// Services sells the pump the Parent sold it on 15 July 2025 on to others, for 1,200,000 in December.
async fn sell_pump_on(b: &mut Browser, s: &str) {
    let base = format!("/api/companies/{s}");
    let items = b.ok("GET", &format!("{base}/items"), None).await;
    let pump = items.as_array().unwrap().iter().find(|i| i["sku"] == "PUMP-2025-07-15").unwrap()["id"].clone();
    let outside = customer(b, s, "Oasis LLC", "100765432100003").await;
    let draft = json!({ "kind": "invoice", "customer_id": outside, "issue_date": "2025-12-10", "currency": "AED",
                        "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "item_id": pump, "description": "Pump", "item_type": "G", "hs_code": "847130",
                                    "quantity": "1", "unit_code": "H87", "unit_price": "1200000", "tax_category": "S" }] });
    let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
}

/// The group ended with the filed 2025, and 400,000 of a transfer's margin is due in it. A disclosure that says it holds the
/// transfers settles them (9% of 400,000 - 375,000 = 2,250), and 300,000 of income entered afterwards is the whole
/// difference left. When the goods turn out to be sold on for 1,200,000, the 200,000 Services made is added, not the margin
/// again.
#[tokio::test]
async fn a_disclosure_says_that_it_holds_the_transfers_due() {
    let Some((mut b, _)) = owner("ctg-vd-transfers").await else { return };
    let ([p, s, x], gid) = three_members(&mut b, "2025-01-01").await;
    let report = format!("/api/groups/{gid}/corporate-tax");
    let cust = customer(&mut b, &p, "Falcon Services LLC", "100345345300003").await;
    let (days, amounts) = (("2025-06-30", "2025-07-15"), ("600000", "1000000", "50000"));
    sell_goods(&mut b, (&p, &s), "100123456700003", &cust, days, amounts, false).await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    end_with_2025(&mut b, &report, &p, &[&s, &x]).await;
    let r25 = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
        (r["transfers_due"].as_array().unwrap().len(), r["books_changed"].clone(), r["books_anew"].clone())
    };
    assert_eq!(r25(&mut b).await, (1, json!([]), Value::Null));
    let vd = disclose_2025(&mut b, &report, json!([{ "company": p, "amount": "400000" }]), true).await;
    assert_eq!((&vd["difference"], &vd["transfers"]), (&json!("2250.00"), &json!(true)));
    assert_eq!(r25(&mut b).await, (0, json!([]), Value::Null));
    book_member(&mut b, &p, "2025-08-01", "1010", "4000", "300000").await;
    let row = json!([{ "company": p, "amount": "300000.00", "revenue": "300000.00" }]);
    assert_eq!(r25(&mut b).await, (0, row.clone(), Value::Null));
    let again = json!({ "start": "2025-01-01", "rows": row.clone(), "transfers": true, "reason": "Books corrected",
                        "aware_on": "2026-11-20" });
    let (status, err) = b.call("POST", &format!("{report}/disclosures?preview=true"), Some(again)).await;
    assert_eq!((status.as_u16(), err["fields"]["transfers"].as_str()), (422, Some("invalid")), "{err}");
    sell_pump_on(&mut b, &s).await;
    let resale = json!({ "company": s, "amount": "200000.00", "revenue": "1200000.00" });
    assert_eq!(r25(&mut b).await, (0, json!([row[0], resale]), Value::Null));
}

/// A first Tax Period of January to June 2026: Holding earns 600,000 and Retail 400,000, Services loses 400,000 and left on 1
/// July. That is the day proposed, the start of the group's next period, and the ended one keeps Services: 9% of
/// 600,000 - 375,000 = 20,250 (CT Law Art. 42(6)).
#[tokio::test]
async fn the_day_proposed_for_leaving_is_a_start_of_the_groups_periods() {
    let Some((mut b, _)) = owner("ctg-leave-short").await else { return };
    let p = company(&mut b, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut b, "Falcon Services LLC", "100345345300003").await;
    let x = company(&mut b, "Falcon Retail LLC", "100456456400003").await;
    let june = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 6,
                       "ct_first_period_start": "2026-01-01", "ct_first_period_end": "2026-06-30" });
    for (cid, debit, credit, amount) in
        [(&p, "1010", "4000", "600000"), (&x, "1010", "4000", "400000"), (&s, "6300", "1010", "400000")]
    {
        b.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(june.clone())).await;
        book_member(&mut b, cid, "2026-02-01", debit, credit, amount).await;
    }
    let g = b.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s, x] }))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    let tg =
        json!({ "parent": p, "effective_from": "2026-01-01", "ownership": { s.clone(): "100", x.clone(): "100" } });
    b.ok("PUT", &format!("/api/groups/{gid}/tax-group"), Some(tg)).await;
    let groups = b.ok("GET", "/api/groups", None).await;
    let day = groups.as_array().unwrap().iter().find(|g| g["id"] == gid.as_str()).unwrap()["left_on"].clone();
    assert_eq!(day, json!({ s.clone(): "2026-07-01", x.clone(): "2026-07-01" }));
    // The loss transfers of a group are proposed for the current Tax Period.
    let moved = b.ok("GET", &format!("/api/groups/{gid}/loss-transfers"), None).await;
    assert_eq!(moved["period_start"], "2026-07-01");
    let body = json!({ "name": "Falcon", "companies": [p, x], "left_on": { s.clone(): day[&s] } });
    b.ok("PUT", &format!("/api/groups/{gid}"), Some(body)).await;
    let r = b.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2026-01-01"), None).await;
    assert_eq!(
        (&r["result"]["taxable_income"], &r["result"]["tax"]),
        (&json!("600000.00"), &json!("20250.00")),
        "{}",
        r["members"]
    );
}

/// The file of a filed group return keeps the audit answers and the members' ownership it was filed with, whatever the
/// Parent's return of the period and the group say later.
#[tokio::test]
async fn a_filed_groups_file_stays_as_filed() {
    let Some((mut b, _)) = owner("ctg-file-frozen").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    book_member(&mut b, &p, "2025-02-01", "1010", "4000", "1000000").await;
    let own = format!("/api/companies/{p}/filings/ct/2025-01-01");
    let answers = |audited: bool, auditor: &str| json!({ "ct": { "audited": audited, "auditor": auditor } });
    b.ok("PUT", &own, Some(answers(true, "Falcon Audit LLC"))).await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let csv = async |b: &mut Browser| {
        let (_, csv) = b.call("GET", &format!("{report}?start=2025-01-01&format=csv"), None).await;
        csv.as_str().unwrap().to_string()
    };
    let filed = csv(&mut b).await;
    assert!(filed.contains("Falcon Audit LLC") && !filed.contains("Oasis Audit LLC"), "{filed}");
    b.ok("PUT", &own, Some(answers(false, "Oasis Audit LLC"))).await;
    let tg = json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "96" } });
    b.ok("PUT", &format!("{}/tax-group", report.strip_suffix("/corporate-tax").unwrap()), Some(tg)).await;
    assert_eq!(csv(&mut b).await, filed);
    let r = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r["audit"]["audited"], true);
}

/// The group's file adds up: the Parent's 1,000,000 less 20,000,000 of interest, the Subsidiary's 500,000 less 200,000 of
/// exempt income and 50,000 of other deductions, together -18,750,000; the limitation leaves 12,000,000 of the interest
/// deductible (CT Law Art. 30; MD 126/2023 Art. 8), so 8,000,000 comes back: -10,750,000. The return's schedule and lines
/// 1-26 follow.
#[tokio::test]
async fn the_group_file_adds_up_and_carries_the_return() {
    let Some((mut b, _)) = owner("ctg-file-sums").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    book_member(&mut b, &p, "2025-02-01", "1010", "4000", "1000000").await;
    book_member(&mut b, &p, "2025-06-30", "7150", "1010", "20000000").await;
    book_member(&mut b, &s, "2025-02-01", "1010", "4000", "500000").await;
    let adjusted = json!({ "adjustments": { "exempt_income": "200000", "other_deductions": "50000" }, "ct": {} });
    b.ok("PUT", &format!("/api/companies/{s}/filings/ct/2025-01-01"), Some(adjusted)).await;
    let (_, csv) = b.call("GET", &format!("{report}?start=2025-01-01&format=csv"), None).await;
    let rows: Vec<Vec<String>> = csv
        .as_str()
        .unwrap()
        .trim_start_matches('\u{feff}')
        .lines()
        .map(|l| l.strip_prefix('"').and_then(|l| l.strip_suffix('"')).expect("quoted cells"))
        .map(|l| l.split("\",\"").map(String::from).collect())
        .collect();
    let d = |x: &str| x.parse::<rust_decimal::Decimal>().unwrap_or_else(|_| panic!("{x}"));
    let row = |label: &str| rows.iter().find(|r| r[0].starts_with(label)).unwrap_or_else(|| panic!("{label}: {csv}"));
    let mut together = [rust_decimal::Decimal::ZERO; 12];
    for (label, contribution) in [("Falcon Holding", "-19000000.00"), ("Falcon Services", "250000.00")] {
        let r = row(label);
        assert_eq!(r[9], contribution, "{r:?}");
        assert_eq!(r[2..9].iter().map(|x| d(x)).sum::<rust_decimal::Decimal>(), d(&r[9]), "{r:?}");
        for c in 2..12 {
            together[c] += d(&r[c]);
        }
    }
    let total = row("Members together");
    assert!((2..12).all(|c| d(&total[c]) == together[c]), "{total:?}");
    assert_eq!(total[9], "-18750000.00");
    for (label, amount) in [
        ("Contributions of the members", "-18750000.00"),
        ("Interest limitation of the group", "8000000.00"),
        ("Taxable income before losses", "-10750000.00"),
        ("Statement of profit or loss: Net profit / (loss)", "-18500000.00"),
        ("Tax summary 1: ", "-18500000.00"),
        ("Tax summary 15: ", "8000000.00"),
        ("Tax summary 19: ", "-10750000.00"),
    ] {
        assert_eq!(d(&row(label)[12]), d(amount), "{label}");
    }
    assert_eq!(d(&row("Tax summary 19: ")[13]), d("-10750000"));
    assert_eq!(rows.iter().filter(|r| r[0].starts_with("Tax summary ")).count(), 26);
    assert!(rows.iter().all(|r| r.len() == 14), "every row has the header's columns");
}

/// The Subsidiary's 500,000 of losses declared on joining, used in the filed 2025 return (1,000,000 of income, tax 11,250),
/// were 100,000. Declared so now, the report names the filed return, and a disclosure with a row of 0 works it out again: 900,000
/// taxed 47,250, 36,000 more (CT Law Art. 42(3), Tax Procedures Law Art. 10).
#[tokio::test]
async fn a_corrected_declaration_reaches_the_filed_return() {
    let Some((mut b, _)) = owner("ctg-declared").await else { return };
    let (p, s, report) = tax_group_pair(&mut b, "2025-01-01", "500000").await;
    let path = format!("{}/tax-group", report.strip_suffix("/corporate-tax").unwrap());
    book_member(&mut b, &s, "2025-02-01", "1010", "4000", "600000").await;
    book_member(&mut b, &p, "2025-02-01", "1010", "4000", "400000").await;
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let tg = json!({ "parent": p, "effective_from": "2025-01-01", "ownership": { s.clone(): "100" },
                     "pre_grouping_losses": { s.clone(): "100000" } });
    b.ok("PUT", &path, Some(tg)).await;
    let r25 = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["result"]["tax"], "11250.00");
    assert_eq!(
        r25["pre_grouping_filed"],
        json!([{ "company": s, "period_start": "2025-01-01", "filed": "500000.00", "declared": "100000.00" }])
    );
    let vd = json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "0" }], "reason": "Losses corrected",
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-25" });
    let vd = b.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    assert_eq!(
        (&vd["before"]["tax_due"], &vd["after"]["tax_due"], &vd["difference"]),
        (&json!("11250.00"), &json!("47250.00"), &json!("36000.00")),
        "{}",
        vd["lines"]
    );
    let r25 = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["pre_grouping_filed"], json!([]));
}

/// No profit after 28,000,000 of depreciation and 12,100,000 of interest: 30% of an EBITDA of 40,100,000 is 12,030,000, so
/// 70,000 is carried on. 100,000 more of income takes the limit to 12,060,000: the tax stays nil and 40,000 is carried, which
/// the disclosure records, and 2026 pays 9% of 1,000,000 - 40,000 - 375,000 = 52,650 (CT Law Art. 30; MD 126/2023).
#[tokio::test]
async fn a_group_disclosure_that_changes_only_carried_interest_is_recorded() {
    let Some((mut b, _)) = owner("ctg-interest-vd").await else { return };
    let (p, _, report) = tax_group_pair(&mut b, "2025-01-01", "0").await;
    for (debit, credit, amount) in
        [("1010", "4000", "40100000"), ("7200", "1010", "28000000"), ("7150", "1010", "12100000")]
    {
        book_member(&mut b, &p, "2025-06-30", debit, credit, amount).await;
    }
    book_member(&mut b, &p, "2026-02-01", "1010", "4000", "1000000").await;
    let r25 = b.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(
        (&r25["result"]["interest"]["disallowed"], &r25["result"]["tax"]),
        (&json!("70000.00"), &json!("0.00")),
        "{}",
        r25["result"]
    );
    b.ok("POST", &format!("{report}/filed"), Some(json!({ "start": "2025-01-01", "filed_on": "2026-06-30" }))).await;
    let vd = json!({ "start": "2025-01-01", "rows": [{ "company": p, "amount": "100000" }], "reason": "A fine left out",
                     "aware_on": "2026-11-20", "submitted_on": "2026-12-01", "reference": "VD-G-INT" });
    let vd = b.ok("POST", &format!("{report}/disclosures"), Some(vd)).await;
    assert_eq!(
        (&vd["difference"], &vd["after"]["interest_cap"]["carried_forward"]),
        (&json!("0.00"), &json!("40000.00"))
    );
    let r26 = b.ok("GET", &format!("{report}?start=2026-01-01"), None).await;
    assert_eq!(r26["result"]["tax"], "52650.00", "{}", r26["result"]);
}

/// A loss of 400,000 of June to December 2023 brought into a Tax Group of July 2024 to June 2025 and out of it unused stays
/// one of 2023: a company under the same owner since 1 January 2024 cannot take it, one held since June 2023 can (CT Law Art.
/// 38(1)(d)): 9% of 1,000,000 - 400,000 - 375,000 is 20,250. Declared as 300,000 on joining, its period is not known.
#[tokio::test]
async fn a_loss_keeps_its_period_through_a_tax_group() {
    let Some((mut b, _)) = owner("ctg-loss-period").await else { return };
    let p = company(&mut b, "Falcon Holding LLC", "100123456700003").await;
    let s = company(&mut b, "Falcon Services LLC", "100345345300003").await;
    let to = company(&mut b, "Falcon Retail LLC", "100456456400003").await;
    for cid in [&p, &s, &to] {
        june_from_2024(&mut b, cid).await;
    }
    book_member(&mut b, &s, "2023-09-30", "6300", "1010", "400000").await;
    book_member(&mut b, &to, "2025-09-30", "1010", "4000", "1000000").await;
    let g = b.ok("POST", "/api/groups", Some(json!({ "name": "Falcon", "companies": [p, s] }))).await;
    let path = format!("/api/groups/{}/tax-group", g["id"].as_str().unwrap());
    let declared = |amount: &str| {
        json!({ "parent": p, "effective_from": "2024-07-01", "effective_to": "2025-06-30",
                "ownership": { s.clone(): "100" }, "pre_grouping_losses": { s.clone(): amount } })
    };
    b.ok("PUT", &path, Some(declared("400000"))).await;
    let own = format!("/api/companies/{s}/filings/ct/2025-07-01");
    let aed = rust_decimal::Decimal::from;
    assert_eq!(brought_in(&b.ok("GET", &own, None).await), [("2023-12-31".to_string(), aed(400_000))]);
    let others = b.ok("POST", "/api/groups", Some(json!({ "name": "Losses", "companies": [s, to] }))).await;
    let transfers = format!("/api/groups/{}/loss-transfers", others["id"].as_str().unwrap());
    let body = |amount: &str, since: &str| {
        json!({ "from": s, "to": to, "period_start": "2025-07-01", "amount": amount, "ownership": "100",
                "owner": "Holding", "held_since": since, "confirmed": true })
    };
    let (status, err) = b.call("PUT", &transfers, Some(body("400000", "2024-01-01"))).await;
    assert_eq!((status.as_u16(), err["fields"]["amount"].as_str()), (422, Some("exceeds_available")), "{err}");
    b.ok("PUT", &transfers, Some(body("400000", "2023-06-01"))).await;
    let received = b.ok("GET", &format!("/api/companies/{to}/filings/ct/2025-07-01"), None).await;
    assert_eq!(received["ct"]["tax_due"], "20250.00");
    b.ok("PUT", &transfers, Some(body("0", "2023-06-01"))).await;
    // The group was told another amount than its own return left: which losses they are is not known.
    b.ok("PUT", &path, Some(declared("300000"))).await;
    assert_eq!(brought_in(&b.ok("GET", &own, None).await), [("2024-06-30".to_string(), aed(300_000))]);
    let (status, err) = b.call("PUT", &transfers, Some(body("300000", "2024-01-01"))).await;
    assert_eq!((status.as_u16(), err["fields"]["amount"].as_str()), (422, Some("loss_period_unknown")), "{err}");
    b.ok("PUT", &transfers, Some(body("300000", "2023-06-01"))).await;
}

/// An error of 9,000 of tax in a Subsidiary's own 2024 return (Executive Regulation of the Tax Procedures Law, Art. 10(1)(b)).
/// In a Tax Group from 2026: found in March 2026, its own 2025 return, due in September, takes it; found in November
/// no return of its own is left, so it is disclosed. A company outside a group has its next return.
#[tokio::test]
async fn a_grouped_companys_small_error_needs_a_disclosure() {
    let Some((mut b, _)) = owner("ctg-small-error").await else { return };
    let (_, s, _) = tax_group_pair(&mut b, "2026-01-01", "0").await;
    let alone = company(&mut b, "Falcon Retail LLC", "100456456400003").await;
    for (cid, aware, route) in
        [(&s, "2026-03-02", "next_return"), (&s, "2026-11-20", "required"), (&alone, "2026-11-20", "next_return")]
    {
        let ct = format!("/api/companies/{cid}/filings/ct/2024-01-01");
        if b.ok("GET", &ct, None).await["status"] != "filed" {
            book_member(&mut b, cid, "2024-06-30", "1010", "4000", "1000000").await;
            file_own(&mut b, &ct, "2025-06-30").await;
        }
        let vd = json!({ "rows": [{ "box": "taxable_income", "amount": "100000" }], "reason": "Income left out",
                         "aware_on": aware });
        let vd = b.ok("POST", &format!("{ct}/disclosures"), Some(vd)).await;
        assert_eq!((&vd["difference"], vd["route"].as_str()), (&json!("9000.00"), Some(route)), "{aware}");
    }
}

/// The thresholds of a VAT group count the group (Decree-Law Art. 14(4), Executive Regulation Art. 12): 10,000 a month
/// sold by the representative and 100,000 by a member are 1,320,000 over twelve months, supplies between them left out,
/// so nobody is told to deregister. The member's own card refers to the group.
#[tokio::test]
async fn registration_thresholds_count_the_whole_vat_group() {
    let Some((mut b, _)) = owner("vg-thresholds").await else { return };
    let a = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut b, "Falcon East LLC", "100765432100003").await;
    vat_group(&mut b, &a, &c, "2025-04-01").await;
    let outsider = customer(&mut b, &a, "Oasis LLC", "100999888700003").await;
    let theirs = customer(&mut b, &c, "Oasis LLC", "100999888700003").await;
    let sister = customer(&mut b, &a, "Falcon East LLC", "100765432100003").await;
    let mut month = fiscenvo::filings::today().replace_day(1).unwrap();
    for _ in 0..12 {
        month = month.previous_day().unwrap().replace_day(1).unwrap();
        let day = month.to_string();
        sell(&mut b, &a, &outsider, &day, &[("S", "10000")]).await;
        sell(&mut b, &c, &theirs, &day, &[("S", "100000")]).await;
    }
    sell(&mut b, &a, &sister, &month.to_string(), &[("S", "5000")]).await;
    let of = async |b: &mut Browser, id: &str| b.ok("GET", &format!("/api/companies/{id}/filings"), None).await;
    let whole = of(&mut b, &a).await;
    let reg = &whole["registration"];
    assert_eq!(
        (&reg["supplies"], &reg["status"], &reg["group"]),
        (&json!("1320000.00"), &Value::Null, &json!("representative"))
    );
    let member = of(&mut b, &c).await;
    assert_eq!((&member["registration"]["status"], &member["registration"]["group"]), (&Value::Null, &json!("member")));
    for r in [&whole, &member] {
        let told = |n: &Value| {
            n["code"].as_str().is_some_and(|c| c.starts_with("vat_registration") || c == "vat_deregistration_due")
        };
        assert!(!r["notices"].as_array().unwrap().iter().any(told), "{}", r["notices"]);
    }
}
