//! FTA Audit File: the Appendix 5 layout (markers, field counts, footers), reconciliation with the VAT
//! return and the trial balance, the date range, the audit entry and roles.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

/// The rows between `start` and the row beginning with `end`, and that end row.
fn table<'a>(rows: &'a [Vec<&'a str>], start: &str, end: &str) -> (Vec<&'a Vec<&'a str>>, &'a Vec<&'a str>) {
    let i = rows.iter().position(|r| r[0] == start).unwrap_or_else(|| panic!("{start} missing"));
    let j = rows.iter().position(|r| r[0] == end).unwrap_or_else(|| panic!("{end} missing"));
    (rows[i + 1..j].iter().collect(), &rows[j])
}

#[tokio::test]
async fn fta_audit_file() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("faf-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading, LLC", "legal_name_ar": "فالكون للتجارة", "legal_form": "llc", "legal_id_type": "TL",
        "legal_id": "1", "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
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
    let customer = |name: &str, trn: Option<&str>, country: &str| {
        let mut c = json!({ "kind": "business", "name": name, "legal_name": name,
                            "address": { "street": "Main St", "city": "City", "country": country } });
        if let Some(t) = trn {
            c["trn"] = json!(t);
            c["address"]["emirate"] = json!("AUH");
        } else {
            c["address"]["region"] = json!("NY");
        }
        c
    };
    let oasis =
        ceo.ok("POST", &format!("{base}/customers"), Some(customer("Oasis LLC", Some("100765432100003"), "AE"))).await;
    let globex = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Globex Inc", None, "US"))).await;
    let mut issue = async |c: &Value, date: &str, currency: &str, lines: Value| {
        let mut body = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": date, "currency": currency,
                               "payment_means": "30", "transaction_flags": "00000000", "lines": lines });
        if currency != "AED" {
            body["exchange_rate"] = json!("3.6725");
            body["transaction_flags"] = json!("00000001"); // export
        }
        let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await;
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await
    };
    let line = |desc: &str, price: &str, cat: &str| json!({ "description": desc, "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": cat });
    // Three lines whose line VAT (1.67 each) does not add up to the category VAT (5.00).
    let first = issue(
        &oasis,
        "2026-10-15",
        "AED",
        json!([line("A", "33.33", "S"), line("B", "33.33", "S"), line("C", "33.33", "S")]),
    )
    .await;
    issue(&globex, "2026-11-10", "USD", json!([line("Consulting abroad", "1000", "Z")])).await;
    issue(&oasis, "2027-01-05", "AED", json!([line("Next year", "500", "S")])).await; // outside the range
    let cn = ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", first["id"].as_str().unwrap()), None).await;
    let mut cn_input = cn.clone();
    cn_input["issue_date"] = json!("2026-12-01");
    cn_input["lines"] = json!([line("A", "33.33", "S")]);
    ceo.ok("PUT", &format!("{base}/invoices/{}", cn["id"].as_str().unwrap()), Some(cn_input)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", cn["id"].as_str().unwrap()), None).await;
    let expense = |date: &str, supplier: &str, net: &str, vat: &str, treatment: &str, category: &str, extra: Value| {
        let mut e = json!({ "date": date, "supplier_name": supplier, "supplier_country": "AE", "description": "Cost, monthly",
                            "category": category, "currency": "AED", "net_amount": net, "vat_amount": vat,
                            "treatment": treatment, "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        e
    };
    for e in [
        expense(
            "2026-10-20",
            "DEWA",
            "1000",
            "50",
            "standard",
            "utilities",
            json!({ "supplier_trn": "100111222333003" }),
        ),
        expense(
            "2026-11-05",
            "Atlantis",
            "800",
            "40",
            "standard",
            "entertainment",
            json!({ "recoverable_percent": "0" }),
        ),
        expense(
            "2026-12-02",
            "Cloud Co",
            "100",
            "5",
            "reverse_charge",
            "software",
            json!({ "supplier_country": "US", "currency": "USD", "exchange_rate": "3.6725" }),
        ),
    ] {
        ceo.ok("POST", &format!("{base}/expenses"), Some(e)).await;
    }

    // --- The file: markers in order, field counts, footers that add up --------------------------------
    let q = "from=2026-10-01&to=2026-12-31";
    let check = ceo.ok("GET", &format!("{base}/faf/check?{q}"), None).await;
    assert_eq!(check["ok"], true, "{check}");
    let faf = ceo.ok("GET", &format!("{base}/faf?{q}"), None).await;
    assert_eq!(faf["name"], "100123456700003_FAF_2026-10-01_2026-12-31.csv");
    let content = faf["content"].as_str().unwrap();
    assert!(content.ends_with("\r\n"));
    let rows: Vec<Vec<&str>> = content.lines().map(|l| l.split(',').collect()).collect();
    let markers: Vec<&str> =
        rows.iter().filter(|r| r[0].ends_with("Start") || r[0].ends_with("End")).map(|r| r[0]).collect();
    assert_eq!(
        markers,
        [
            "CompInfoStart",
            "CompInfoEnd",
            "PurcDataStart",
            "PurcDataEnd",
            "SuppDataStart",
            "SuppDataEnd",
            "GLDataStart",
            "GLDataEnd"
        ]
    );
    let (company, _) = table(&rows, "CompInfoStart", "CompInfoEnd");
    assert_eq!(company.len(), 1);
    let c = company[0];
    assert_eq!(c.len(), 12);
    assert_eq!((c[0], c[1], c[2]), ("Falcon Trading  LLC", "فالكون للتجارة", "100123456700003"), "commas removed");
    assert_eq!((c[7], c[8], c[11]), ("01-10-2026", "31-12-2026", "FAFv1.0.0"));
    // ProductVersion names the build: a test binary is never the official release.
    assert_eq!(c[10], fiscenvo::version::product());
    assert!(c[10].starts_with(&format!("Fiscenvo {} (community build", env!("CARGO_PKG_VERSION"))), "{}", c[10]);

    let (purchases, pend) = table(&rows, "PurcDataStart", "PurcDataEnd");
    assert_eq!(purchases.len(), 3);
    assert!(purchases.iter().all(|r| r.len() == 13));
    assert_eq!(purchases.iter().map(|r| r[9]).collect::<Vec<_>>(), ["SR", "SR", "RC"]);
    let usd = purchases[2];
    assert_eq!((usd[7], usd[8], usd[10], usd[11], usd[12]), ("367.25", "18.36", "USD", "100.00", "5.00"));
    let sum = |rs: &[&Vec<&str>], i: usize| rs.iter().map(|r| d(r[i])).sum::<Decimal>();
    assert_eq!((d(pend[1]), d(pend[2]), pend[3]), (sum(&purchases, 7), sum(&purchases, 8), "3"));

    let (supplies, send) = table(&rows, "SuppDataStart", "SuppDataEnd");
    assert!(supplies.iter().all(|r| r.len() == 13));
    assert_eq!(supplies.len(), 5, "3 lines + export + credit note line; next year's invoice left out");
    assert!(supplies.iter().all(|r| r[2].ends_with("-2026")), "date range respected");
    let vats: Vec<&str> = supplies[..3].iter().map(|r| r[7]).collect();
    assert_eq!(vats, ["1.67", "1.67", "1.66"], "line VAT adds up to the 5.00 the return reports");
    let export = supplies.iter().find(|r| r[8] == "ZR").unwrap();
    assert_eq!(
        (export[0], export[6], export[9], export[10], export[11]),
        ("Globex Inc", "3672.50", "US", "USD", "1000.00")
    );
    let credit = supplies.iter().find(|r| r[6].starts_with('-')).unwrap();
    assert_eq!((credit[6], credit[7]), ("-33.33", "-1.67"));
    assert_eq!((d(send[1]), d(send[2]), send[3]), (sum(&supplies, 6), sum(&supplies, 7), "5"));

    // --- Reconciles with the VAT return of the same quarter -------------------------------------------
    let filing = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let boxes = filing["vat"]["boxes"].as_array().unwrap().clone();
    let box_vat = |pick: &dyn Fn(&str) -> bool| {
        boxes
            .iter()
            .filter(|b| b["box"].as_str().is_some_and(pick))
            .filter_map(|b| b["vat"].as_str().map(d))
            .sum::<Decimal>()
    };
    let sr_vat: Decimal = supplies.iter().filter(|r| r[8] == "SR").map(|r| d(r[7])).sum();
    assert_eq!(sr_vat, box_vat(&|b| ["1a", "1b", "1c", "1d", "1e", "1f", "1g"].contains(&b)), "output VAT");
    assert_eq!(check["purchases"]["return_recoverable_vat"].as_str().map(d), Some(box_vat(&|b| b == "9" || b == "10")));
    assert_eq!(check["purchases"]["recoverable_vat"], check["purchases"]["return_recoverable_vat"]);

    // --- General ledger: balanced, and each account closes at its trial balance ------------------------
    let (gl, gend) = table(&rows, "GLDataStart", "GLDataEnd");
    assert!(gl.iter().all(|r| r.len() == 11));
    assert_eq!((gend[1], gend[4]), (gend[2], "AED"));
    assert_eq!(gend[3], gl.len().to_string());
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31&to=2026-12-31"), None).await;
    for r in tb["rows"].as_array().unwrap() {
        let code = r["code"].as_str().unwrap();
        let last = gl.iter().rev().find(|g| g[1] == code).unwrap_or_else(|| panic!("{code} has no GL line"));
        assert_eq!(d(last[10]), d(r["debit"].as_str().unwrap()) - d(r["credit"].as_str().unwrap()), "account {code}");
    }

    // --- The companion file (B047): master files and where each listing row comes from ---------------------
    let master = ceo.ok("GET", &format!("{base}/faf/master-files?{q}"), None).await;
    assert_eq!(master["summary"]["file"]["ok"], true, "{master}");
    assert_eq!(master["name"], "100123456700003_FAF_master_2026-10-01_2026-12-31.csv");
    let again = ceo.ok("GET", &format!("{base}/faf?{q}"), None).await;
    assert_eq!(again["content"], faf["content"], "the FAF itself is the same file");
    let text = master["content"].as_str().unwrap();
    let mrows: Vec<Vec<&str>> = text.lines().map(|l| l.split(',').collect()).collect();
    let sorted = |rs: &[&Vec<&str>], i: usize| {
        let mut v: Vec<String> = rs.iter().map(|r| r[i].to_string()).collect();
        v.sort();
        v
    };
    // Each supplier and customer of the listings once, with the listing's name and TRN.
    let (sups, s_end) = table(&mrows, "SuppMasterStart", "SuppMasterEnd");
    assert_eq!((sorted(&sups, 1), s_end[1]), (vec!["Atlantis".to_string(), "Cloud Co".into(), "DEWA".into()], "3"));
    let dewa = sups.iter().find(|r| r[1] == "DEWA").unwrap();
    assert_eq!((dewa[2], dewa[7]), ("100111222333003", "N"));
    let cloud = sups.iter().find(|r| r[1] == "Cloud Co").unwrap();
    assert_eq!((cloud[3], cloud[7]), ("US", "Y"), "its reverse charge");
    let (custs, _) = table(&mrows, "CustMasterStart", "CustMasterEnd");
    assert_eq!(sorted(&custs, 1), ["Globex Inc", "Oasis LLC"]);
    let g = custs.iter().find(|r| r[1] == "Globex Inc").unwrap();
    assert_eq!((g[0], g[3], g[6]), (globex["id"].as_str().unwrap(), "US", "ZR"));
    let o = custs.iter().find(|r| r[1] == "Oasis LLC").unwrap();
    assert_eq!((o[0], o[2], o[4]), (oasis["id"].as_str().unwrap(), "100765432100003", "AUH"));
    // One cross-reference per listing row, in the file's order, each to its document, party and ledger transactions.
    let (xref, x_end) = table(&mrows, "XRefStart", "XRefEnd");
    assert_eq!(
        (xref.len(), x_end[1].to_string()),
        (purchases.len() + supplies.len(), (purchases.len() + supplies.len()).to_string())
    );
    // InvoiceNo and LineNo as the listings write them (a purchase row has PermitNo before LineNo).
    let expected: Vec<(&str, &str)> =
        purchases.iter().map(|r| (r[3], r[5])).chain(supplies.iter().map(|r| (r[3], r[4]))).collect();
    assert_eq!(xref.iter().map(|x| (x[1], x[2])).collect::<Vec<_>>(), expected);
    let transactions: std::collections::HashSet<&str> = gl.iter().map(|r| r[5]).collect();
    for x in &xref {
        assert!(!x[3].is_empty() && !x[4].is_empty() && !x[6].is_empty(), "{x:?}");
        assert!(x[6].split(' ').all(|t| transactions.contains(t)), "{x:?}");
    }
    assert_eq!(xref.iter().filter(|x| x[0] == "SUPP" && x[4] == oasis["id"].as_str().unwrap()).count(), 4);
    let master2 = ceo.ok("GET", &format!("{base}/faf/master-files?{q}"), None).await;
    assert_eq!(master2["content"], master["content"], "the same ids in every export");
    // Sealed like the FAF: a changed byte is a changed file.
    use base64::Engine as _;
    let seal_check = async |ceo: &mut Browser, content: &str| {
        let file = format!("data:text/csv;base64,{}", base64::engine::general_purpose::STANDARD.encode(content));
        let body = json!({ "file": file, "seal": master["seal"] });
        ceo.ok("POST", &format!("{base}/filings/check-file"), Some(body)).await["status"].clone()
    };
    assert_eq!(seal_check(&mut ceo, text).await, "unchanged");
    assert_eq!(seal_check(&mut ceo, &text.replacen("DEWA", "DEWB", 1)).await, "changed");
    // Products: an item sold in January 2027, with its code and tax code.
    let item = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper A4", "sku": "PA4", "item_type": "S", "unit_code": "C62", "price": "25", "tax_category": "S" })),
        )
        .await;
    let mut sold = line("Paper A4", "25", "S");
    sold["item_id"] = item["id"].clone();
    let body = json!({ "kind": "invoice", "customer_id": oasis["id"], "issue_date": "2027-01-10", "currency": "AED",
                       "payment_means": "30", "transaction_flags": "00000000", "lines": [sold] });
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let jan = ceo.ok("GET", &format!("{base}/faf/master-files?from=2027-01-01&to=2027-01-31"), None).await;
    let jrows: Vec<Vec<&str>> = jan["content"].as_str().unwrap().lines().map(|l| l.split(',').collect()).collect();
    let (products, _) = table(&jrows, "ProdMasterStart", "ProdMasterEnd");
    assert_eq!(products.len(), 1, "{}", jan["content"]);
    assert_eq!(
        (products[0][0], products[0][1], products[0][2], products[0][3]),
        (item["id"].as_str().unwrap(), "PA4", "Paper A4", "SR")
    );
    let (jx, _) = table(&jrows, "XRefStart", "XRefEnd");
    assert_eq!(jx.iter().filter(|x| x[5] == item["id"].as_str().unwrap()).count(), 1);

    // --- Exports are audited; a viewer cannot export ---------------------------------------------------
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = 'faf.exported'")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(audited, 2, "the check alone is not an export (two downloads above)");
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("view-{run}@falcon.ae"), "role": "viewer" })),
        )
        .await;
    let mut viewer = Browser::new(&app);
    viewer.register("Vera", &format!("view-{run}@falcon.ae"), PW).await;
    viewer.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(viewer.call("GET", &format!("{base}/faf?{q}"), None).await.0, StatusCode::FORBIDDEN);
    let (status, err) = ceo.call("GET", &format!("{base}/faf?from=2026-12-31&to=2026-01-01"), None).await;
    assert_eq!((status, err["fields"]["to"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
}
