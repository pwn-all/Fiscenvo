//! Corporate Tax extensions end to end: the transfer pricing disclosure from tagged counterparties,
//! a Qualifying Free Zone Person's revenue split and de minimis test, and a Tax Group of two
//! companies filing one computation, with the roles each needs. Rules: docs/CORPORATE-TAX.md.
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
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
        Some(json!({ "kind": "business", "name": name, "legal_name": name, "trn": trn,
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    let adj =
        json!({ "qfzp_non_qualifying_income": "100000", "other_deductions": "800000", "foreign_tax_credit": "5000" });
    let f = ceo.ok("PUT", &fct, Some(json!({ "adjustments": adj }))).await;
    assert_eq!(
        (f["ct"]["tax_due"].as_str(), f["ct"]["foreign_tax_credit"].as_str(), f["ct"]["payable"].as_str()),
        (Some("9000.00"), Some("5000.00"), Some("4000.00"))
    );
    ceo.ok("PUT", &fct, Some(json!({ "adjustments": {} }))).await;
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
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax"), None).await;
    assert_eq!(r["period"]["start"], "2026-01-01");
    assert_eq!(r["periods"].as_array().unwrap().len(), 2);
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
    let tagged = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax"), None).await;
    assert_eq!(tagged["result"]["income_before_losses"], res["income_before_losses"], "{}", tagged["members"]);
    assert_eq!(tagged["members"][1]["add_backs"], "0.00");
    // Continuity fails in 2025: B's pre-grouping losses are forfeited for good with the group's
    // (CTL Art. 39(1), 42(5)); 2026 uses only the group's 2025 loss.
    ceo.ok("PUT", &format!("{base}/filings/ct/2025-01-01"), Some(json!({ "ct": { "loss_continuity": false } }))).await;
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax?start=2025-01-01"), None).await;
    assert_eq!(r["result"]["losses_forfeited"], "50000.00", "{}", r["result"]);
    let r = ceo.ok("GET", &format!("/api/groups/{gid}/corporate-tax"), None).await;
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

/// Transfer pricing values and the local file (CT Law Art. 34, 36, 55; MD 97/2023), a Connected Person tested with
/// its Related Parties, losses moved between two companies of the group (Art. 38), and a Tax Group's filed returns
/// carrying the group's losses forward (B133).
#[tokio::test]
async fn tp_values_loss_transfers_and_filed_group_returns() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    // 50,000, nil until the FTA approves it), the consulting 250,000 of market value (+50,000, Art. 36).
    let accrued = |f: &Value| f["ct"]["income_before_losses"].as_str().unwrap().parse::<f64>().unwrap();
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
    assert_eq!(accrued(&f) - plain, 250000.0);
    assert!(has_check(&f, "ct_tp_downward_not_approved"));
    let approved = json!({ "tp_values": { format!("{properties}:services"): { "method": "cup", "market_expenditure": "250000", "downward_approved": true } } });
    ceo.ok("PUT", &format!("{ct}/classification"), Some(approved)).await;
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!(accrued(&f) - plain, 200000.0, "the approved 50,000 is deducted");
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
    let body = |amount: &str, ownership: &str| json!({ "from": l, "to": pco, "period_start": "2026-01-01", "amount": amount, "ownership": ownership, "confirmed": true });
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
    let (status, err) =
        ceo.call("POST", &filed, Some(json!({ "start": "2025-01-01", "filed_on": "2025-12-31" }))).await;
    assert_eq!((status, err["fields"]["filed_on"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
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
    let r26 = ceo.ok("GET", &report, None).await;
    assert_eq!(
        (used(&r26).as_str(), r26["periods"][0]["filed"].as_bool()),
        ("1000000.00", Some(true)),
        "{}",
        r26["result"]
    );
    // A cost booked into 2025 afterwards changes neither the filed 2025 nor the pool 2026 starts from.
    spend(&mut ceo, &pco, "2025-06-01", "50000", "Late bill", None).await;
    let r25 = ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await;
    assert_eq!(r25["result"]["loss_created"], "1000000.00");
    assert_eq!(used(&ceo.ok("GET", &report, None).await), "1000000.00");
    // Taken back, 2025 is computed from the books again and its larger loss reaches 2026.
    let (status, _) = ceo.call("DELETE", &format!("{filed}?start=2025-01-01"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        ceo.ok("GET", &format!("{report}?start=2025-01-01"), None).await["result"]["loss_created"],
        "1050000.00"
    );
    assert_eq!(used(&ceo.ok("GET", &report, None).await), "1050000.00");
}
