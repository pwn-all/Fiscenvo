//! Custom reports (save, run, export, roles, tokens, encryption) and management packs (schedule, Send
//! now, delivery through automation, external recipients). Rules: docs/REPORTS.md.
//! `DATABASE_URL_TEST=postgres://… cargo test --test reports`.
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, Inbox, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::budgets::add_months;
use fiscenvo::{AppState, app, invoices};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::{Date, Duration};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

async fn setup() -> Option<(sqlx::PgPool, Router, Inbox)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    Some((db.clone(), app(AppState::new(db, cfg)), inbox))
}

fn run_id() -> String {
    fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>())
}

async fn owner(app: &Router, inbox: &Inbox, run: &str) -> (Browser, String, String) {
    let email = format!("ceo-{run}@falcon.ae");
    let mut b = Browser::new(app);
    b.register("Aisha", &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    b.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    // Outside e-invoicing: the reports date invoices in the past, which an e-invoice cannot be after the go-live.
    b.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "phase": "b2c_only" }))).await;
    (b, base, email)
}

/// A member invited with `role`, registered, verified and joined.
async fn member(app: &Router, owner: &mut Browser, base: &str, inbox: &Inbox, role: &str) -> Browser {
    let email = format!("{role}-{}@falcon.ae", run_id());
    let token =
        owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await["token"]
            .as_str()
            .unwrap()
            .to_string();
    let mut b = Browser::new(app);
    b.register(role, &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    b
}

async fn customer(b: &mut Browser, base: &str, name: &str, trn: &str) -> String {
    b.ok(
        "POST",
        &format!("{base}/customers"),
        Some(json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn,
                     "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn sell(b: &mut Browser, base: &str, customer: &str, date: Date, currency: &str, net: &str) -> String {
    let mut body = json!({ "kind": "invoice", "customer_id": customer, "issue_date": date.to_string(), "currency": currency,
        "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                    "unit_price": net, "tax_category": "S" }] });
    if currency != "AED" {
        body["exchange_rate"] = json!("3.6725");
    }
    let id = b.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    id
}

async fn bearer(app: &Router, token: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn token(b: &mut Browser, base: &str, name: &str, scope: &str) -> String {
    b.ok("POST", &format!("{base}/tokens"), Some(json!({ "name": name, "scope": scope, "expires_days": 30 }))).await["token"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A file download: status, content type and body.
async fn download(app: &Router, b: &Browser, path: &str) -> (StatusCode, String, Vec<u8>) {
    let res = app.clone().oneshot(b.request("GET", path, "", true)).await.unwrap();
    let status = res.status();
    let kind = res.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    (status, kind, res.into_body().collect().await.unwrap().to_bytes().to_vec())
}

/// The keys of an audit entry's details, sorted.
fn keys(details: &Value) -> Vec<String> {
    let mut k: Vec<String> = details.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn first_of_last_month() -> Date {
    add_months(invoices::today(), -1)
}

#[tokio::test]
async fn custom_reports_save_run_export_and_roles() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let run = run_id();
    let (mut ceo, base, _) = owner(&app, &inbox, &run).await;
    let mut acct = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let mut viewer = member(&app, &mut ceo, &base, &inbox, "viewer").await;
    let m = first_of_last_month();
    let oasis = customer(&mut ceo, &base, "Oasis", "100765432100003").await;
    let gulf = customer(&mut ceo, &base, "Gulf", "100222333444003").await;
    let a = sell(&mut ceo, &base, &oasis, m + Duration::days(4), "AED", "1000").await;
    sell(&mut ceo, &base, &gulf, m + Duration::days(9), "USD", "100").await;
    sell(&mut ceo, &base, &oasis, add_months(m, -1) + Duration::days(2), "AED", "500").await;
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{a}/payments"),
        Some(json!({ "date": (m + Duration::days(6)).to_string(), "amount": "1050", "method": "30" })),
    )
    .await;

    // The allow-list for the builder: payroll is offered to owners and admins only.
    let sources = acct.ok("GET", &format!("{base}/custom-reports/sources"), None).await;
    let payroll = sources["sources"].as_array().unwrap().iter().find(|s| s["key"] == "payroll").unwrap();
    assert_eq!((payroll["admin"].as_bool(), payroll["allowed"].as_bool()), (Some(true), Some(false)));

    let reports = format!("{base}/custom-reports");
    let by_month = json!({
        "name": "Sales by month", "source": "invoices",
        "filters": { "period": "last_month" },
        "group_by": "customer",
        "aggregates": [{ "func": "count" }, { "func": "sum", "field": "net_aed" }, { "func": "sum", "field": "balance_aed" }],
        "sort": { "field": "sum_net_aed", "desc": true },
        "chart": { "kind": "bar", "column": "sum_net_aed" }
    });
    assert_eq!(
        viewer.call("POST", &reports, Some(by_month.clone())).await.0,
        StatusCode::FORBIDDEN,
        "viewers do not build"
    );
    let mut bad = by_month.clone();
    bad["aggregates"][1]["field"] = json!("customer; DROP TABLE invoices");
    bad["filters"]["account"] = json!(["1010"]);
    let (status, err) = acct.call("POST", &reports, Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (err["fields"]["aggregates.1"].as_str(), err["fields"]["filters.account"].as_str()),
        (Some("invalid"), Some("not_supported"))
    );
    let wages = json!({ "name": "Wages", "source": "payroll", "columns": ["employee", "net"] });
    assert_eq!(
        acct.call("POST", &reports, Some(wages.clone())).await.0,
        StatusCode::FORBIDDEN,
        "payroll is admin-only"
    );

    // Live preview, then save.
    let preview = acct.ok("POST", &format!("{reports}/preview"), Some(by_month.clone())).await;
    let rows = preview["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "last month only: {preview}");
    assert_eq!((rows[0][0].as_str(), rows[0][2].as_str()), (Some("Oasis"), Some("1000.00")));
    assert_eq!((rows[1][0].as_str(), rows[1][2].as_str()), (Some("Gulf"), Some("367.25")));
    assert_eq!((rows[0][3].as_str(), rows[1][3].as_str()), (Some("0.00"), Some("385.61")), "Oasis paid in full");
    assert_eq!(preview["totals"][1], "2");
    assert_eq!(preview["from"].as_str(), Some(m.to_string().as_str()));
    let saved = acct.ok("POST", &reports, Some(by_month)).await;
    let id = saved["id"].as_str().unwrap().to_string();
    assert_eq!(saved["name"], "Sales by month");

    // Sealed with the company key.
    let raw: Vec<u8> = sqlx::query_scalar("SELECT data FROM custom_reports WHERE id = $1::uuid")
        .bind(&id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("Sales by month"), "definitions are encrypted");

    // Viewers list and run saved reports but do not export (like the CSV exports).
    let list = viewer.ok("GET", &reports, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let ran = viewer.ok("GET", &format!("{reports}/{id}/run"), None).await;
    assert_eq!(ran["rows"].as_array().unwrap().len(), 2);
    assert_eq!(download(&app, &viewer, &format!("{reports}/{id}/export?format=csv")).await.0, StatusCode::FORBIDDEN);
    let (status, kind, csv) = download(&app, &acct, &format!("{reports}/{id}/export?format=csv")).await;
    let csv = String::from_utf8(csv).unwrap();
    assert_eq!((status, kind.as_str()), (StatusCode::OK, "text/csv; charset=utf-8"));
    assert!(
        csv.contains("\"Customer\",\"Count\",\"Sum of Net (AED)\"") && csv.contains("\"Oasis\",\"1\",\"1000.00\""),
        "{csv}"
    );
    assert!(csv.contains("\"Total\",\"2\",\"1367.25\""), "{csv}");
    let (status, kind, xlsx) = download(&app, &acct, &format!("{reports}/{id}/export?format=xlsx")).await;
    assert_eq!((status, kind.as_str()), (StatusCode::OK, fiscenvo::io::XLSX_TYPE));
    assert!(xlsx.starts_with(b"PK") && String::from_utf8_lossy(&xlsx).contains("<v>1367.25</v>"));
    let (status, kind, pdf) = download(&app, &acct, &format!("{reports}/{id}/export?format=pdf")).await;
    assert_eq!((status, kind.as_str()), (StatusCode::OK, "application/pdf"));
    assert!(pdf.starts_with(b"%PDF-"));
    assert_eq!(
        acct.call("GET", &format!("{reports}/{id}/export?format=json"), None).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let exported = audit.as_array().unwrap().iter().find(|e| e["action"] == "custom_report.exported").unwrap();
    assert_eq!(keys(&exported["details"]), ["format", "report_id"], "identifiers only in the audit log");

    // Listing with relative periods and value filters.
    let listing = json!({ "name": "Open AED", "source": "invoices", "columns": ["number", "customer", "currency", "total"],
                          "filters": { "period": "year_to_date", "currency": ["AED"], "customer": [oasis] } });
    let out = acct.ok("POST", &format!("{reports}/preview"), Some(listing)).await;
    assert!(out["rows"].as_array().unwrap().iter().all(|r| r[1] == "Oasis" && r[2] == "AED"));
    let payments = json!({ "name": "Received", "source": "payments", "group_by": "method",
                           "aggregates": [{ "func": "sum", "field": "amount_aed" }] });
    let out = acct.ok("POST", &format!("{reports}/preview"), Some(payments)).await;
    assert_eq!((out["rows"][0][0].as_str(), out["rows"][0][1].as_str()), (Some("30"), Some("1050.00")));

    // Payroll reports exist for owners and admins only.
    let wages = ceo.ok("POST", &reports, Some(wages)).await;
    let wid = wages["id"].as_str().unwrap();
    assert_eq!(acct.ok("GET", &reports, None).await.as_array().unwrap().len(), 1, "hidden from the accountant");
    assert_eq!(acct.call("GET", &format!("{reports}/{wid}/run"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(acct.call("PUT", &format!("{reports}/{wid}"), Some(saved.clone())).await.0, StatusCode::NOT_FOUND);
    assert_eq!(ceo.ok("GET", &format!("{reports}/{wid}/run"), None).await["rows"], json!([]));

    // API tokens: read runs, write saves, preview is a POST (not for read tokens).
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let read = token(&mut ceo, &base, "Reader", "read").await;
    let write = token(&mut ceo, &base, "Writer", "write").await;
    let (status, ran) = bearer(&app, &read, "GET", &format!("{reports}/{id}/run"), None).await;
    assert_eq!((status, ran["count"].as_u64()), (StatusCode::OK, Some(2)));
    let (status, err) = bearer(&app, &read, "POST", &format!("{reports}/preview"), Some(saved.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")));
    let mut copy = saved.clone();
    copy["name"] = json!("Copy");
    let (status, _) = bearer(&app, &write, "POST", &reports, Some(copy)).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = bearer(&app, &write, "DELETE", &format!("{reports}/{id}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "deleting needs the full scope");

    // Key rotation re-encrypts definitions.
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{reports}/{id}"), None).await["name"], "Sales by month");
    acct.ok("DELETE", &format!("{reports}/{id}"), None).await;
    assert_eq!(acct.call("GET", &format!("{reports}/{id}"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn management_packs_schedule_and_send() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let run = run_id();
    let (mut ceo, base, ceo_email) = owner(&app, &inbox, &run).await;
    let mut acct = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let m = first_of_last_month();
    let oasis = customer(&mut ceo, &base, "Oasis", "100765432100003").await;
    sell(&mut ceo, &base, &oasis, m + Duration::days(4), "AED", "2000").await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let me =
        members["members"].as_array().unwrap().iter().find(|x| x["email"] == ceo_email.as_str()).unwrap()["user_id"]
            .clone();
    let report = ceo
        .ok(
            "POST",
            &format!("{base}/custom-reports"),
            Some(json!({ "name": "Revenue by customer", "source": "invoices", "group_by": "customer",
                         "aggregates": [{ "func": "sum", "field": "net_aed" }] })),
        )
        .await;

    let packs = format!("{base}/report-packs");
    let cfo = format!("cfo-{run}@board.test");
    let pack = json!({
        "name": "Monthly pack", "reports": [report["id"]],
        "standard": ["profit_and_loss", "balance_sheet", "cash_flow", "changes_in_equity", "aged_receivables", "vat_summary"],
        "period": "last_month", "schedule": { "every": "month", "day": 1 },
        "members": [me], "emails": [cfo.to_uppercase()], "formats": ["pdf", "xlsx"]
    });
    assert_eq!(acct.call("POST", &packs, Some(pack.clone())).await.0, StatusCode::FORBIDDEN, "owners and admins only");
    let mut bad = pack.clone();
    bad["emails"] = json!(["not-an-email"]);
    bad["schedule"] = json!({ "every": "month", "day": 31 });
    bad["standard"] = json!(["forecast"]);
    let (status, err) = ceo.call("POST", &packs, Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (
            err["fields"]["emails.0"].as_str(),
            err["fields"]["schedule.day"].as_str(),
            err["fields"]["standard.0"].as_str()
        ),
        (Some("invalid_email"), Some("out_of_range"), Some("invalid"))
    );
    let created = ceo.ok("POST", &packs, Some(pack.clone())).await;
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["emails"][0].as_str(), Some(cfo.as_str()), "addresses are normalised");
    let first = add_months(invoices::today(), 1).to_string();
    assert_eq!(created["next_run"].as_str(), Some(first.as_str()), "the next 1st of a month");

    // Outside recipients are an external effect: API tokens need the full scope.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let write = token(&mut ceo, &base, "Writer", "write").await;
    let full = token(&mut ceo, &base, "Full", "full").await;
    let (status, err) = bearer(&app, &write, "POST", &packs, Some(pack.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")));
    let mut internal = pack.clone();
    internal["emails"] = json!([]);
    internal["name"] = json!("Team only");
    let (status, team) = bearer(&app, &write, "POST", &packs, Some(internal)).await;
    assert_eq!(status, StatusCode::CREATED, "{team}");
    let (status, err) = bearer(&app, &write, "POST", &format!("{packs}/{id}/email"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")));
    let (status, _) = bearer(&app, &full, "PUT", &format!("{packs}/{id}"), Some(pack.clone())).await;
    assert_eq!(status, StatusCode::OK);
    ceo.ok("DELETE", &format!("{packs}/{}", team["id"].as_str().unwrap()), None).await;

    // Send now: one message per recipient, with the PDF and the workbook.
    let sent = ceo.ok("POST", &format!("{packs}/{id}/email"), None).await;
    assert_eq!(
        (sent["status"].as_str(), sent["recipients"].as_u64(), sent["trigger"].as_str()),
        (Some("sent"), Some(2), Some("manual"))
    );
    assert_eq!(sent["period_start"].as_str(), Some(m.to_string().as_str()));
    wait_mail(&inbox, "management pack \"Monthly pack\"").await;
    let to_cfo: Vec<String> = inbox.lock().unwrap().iter().filter(|raw| raw.contains(&cfo)).cloned().collect();
    assert_eq!(to_cfo.len(), 1);
    let raw = &to_cfo[0];
    assert!(!raw.contains(&ceo_email), "outside recipients do not see the other addresses");
    assert!(raw.contains("application/pdf") && raw.contains("spreadsheetml.sheet"), "both formats attached");
    let body = common::decode_mail(raw);
    for title in [
        "Revenue by customer",
        "Profit and loss",
        "Balance sheet",
        "Cash flow",
        "Statement of changes in equity",
        "Aged receivables",
        "VAT summary",
    ] {
        assert!(body.contains(title), "{title} listed in {body}");
    }
    // The pack's statements are the app's (B113, B114): its cash flow sheet is the report beside the month before.
    let end = add_months(m, 1) - Duration::days(1);
    let q = format!("kind=cash_flow&from={m}&to={end}&compare=previous_period&format=xlsx");
    let (_, book) = ceo.call("GET", &format!("{base}/ledger/reports/statement?{q}"), None).await;
    let sheet = |xml: &str, title: &str| -> String {
        let at = xml.find(&format!("<t>{title}</t>")).expect(title);
        xml[at..at + xml[at..].find("</sheetData>").unwrap()].to_string()
    };
    // From the header: the title and note differ.
    let rows = |xml: &str, title: &str| sheet(xml, title).split_once("<row r=\"4\">").unwrap().1.to_string();
    assert_eq!(rows(&workbook(raw), "Cash flow statement"), rows(book.as_str().unwrap(), "Cash flow statement"));
    // The columns of the changes in equity are its parts: the period alone.
    let q = format!("kind=changes_in_equity&from={m}&to={end}&format=xlsx");
    let (_, book) = ceo.call("GET", &format!("{base}/ledger/reports/statement?{q}"), None).await;
    let equity = "Statement of changes in equity";
    assert_eq!(rows(&workbook(raw), equity), rows(book.as_str().unwrap(), equity));
    assert!(!sheet(&workbook(raw), equity).contains("beside"));

    // Due: automation, run by an accountant's visit, sends it once and schedules the next one.
    sqlx::query("UPDATE report_packs SET next_run = $2 WHERE id = $1::uuid")
        .bind(&id)
        .bind(invoices::today() - Duration::days(40))
        .execute(&db)
        .await
        .unwrap();
    let packs_sent = || {
        inbox
            .lock()
            .unwrap()
            .iter()
            .filter(|raw| common::decode_mail(raw).contains("management pack \"Monthly pack\""))
            .count()
    };
    let before = packs_sent();
    let auto = acct.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(auto["packs"], json!({ "sent": 1, "failed": 0 }), "{auto}");
    assert_eq!(packs_sent(), before + 2);
    let again = acct.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(again["packs"], json!({ "sent": 0, "failed": 0 }), "claimed: never twice");
    let detail = ceo.ok("GET", &format!("{packs}/{id}"), None).await;
    assert_eq!(detail["next_run"].as_str(), Some(first.as_str()));
    let history = detail["deliveries"].as_array().unwrap();
    assert_eq!(history.iter().map(|d| d["trigger"].as_str().unwrap()).collect::<Vec<_>>(), ["schedule", "manual"]);
    assert_eq!(history[0]["status"], "sent");
    let listed = ceo.ok("GET", &packs, None).await;
    assert_eq!(listed[0]["deliveries"][0]["trigger"], "schedule", "the list shows the last delivery");

    // Sealed definition; plaintext history and audit carry no figures or addresses.
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM report_packs WHERE id = $1::uuid").bind(&id).fetch_one(&db).await.unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains(&cfo));
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let entry = audit.as_array().unwrap().iter().find(|e| e["action"] == "report_pack.sent").unwrap();
    assert_eq!(keys(&entry["details"]), ["delivery_id", "external", "pack_id", "recipients", "status", "trigger"]);

    // Removing it stops the schedule.
    ceo.ok("DELETE", &format!("{packs}/{id}"), None).await;
    assert_eq!(ceo.ok("GET", &packs, None).await, json!([]));
}

/// Invoice amounts in AED add up as the ledger posts them; a customer's balance counts open credit.
#[tokio::test]
async fn report_amounts_match_the_books() {
    let Some((_, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, _) = owner(&app, &inbox, &run_id()).await;
    let m = first_of_last_month();
    let oasis = customer(&mut ceo, &base, "Oasis", "100765432100003").await;
    let gulf = customer(&mut ceo, &base, "Gulf", "100222333444003").await;
    // USD 9.00 + 0.45 VAT at 3.6725: total AED 34.71 and VAT 1.65, so the net is 33.06 (not 33.05).
    sell(&mut ceo, &base, &gulf, m + Duration::days(1), "USD", "9").await;
    let reports = format!("{base}/custom-reports");
    let listing = json!({ "name": "AED", "source": "invoices", "columns": ["number", "net_aed", "vat_aed", "total_aed"],
                          "filters": { "customer": [gulf] } });
    let out = ceo.ok("POST", &format!("{reports}/preview"), Some(listing)).await;
    assert_eq!(out["rows"][0].as_array().unwrap()[1..], [json!("33.06"), json!("1.65"), json!("34.71")], "{out}");

    // Paid in full, then credited in full: the customer is in credit, with another invoice still open.
    let paid = sell(&mut ceo, &base, &oasis, m + Duration::days(2), "AED", "1000").await;
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{paid}/payments"),
        Some(json!({ "date": (m + Duration::days(3)).to_string(), "amount": "1050", "method": "30" })),
    )
    .await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{paid}/credit-note"), None).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{}/issue", cn["id"].as_str().unwrap()), None).await;
    assert_eq!(cn["totals"]["due"], "1050.00", "an open credit: {cn}");
    sell(&mut ceo, &base, &oasis, m + Duration::days(4), "AED", "500").await;
    let customers = json!({ "name": "Balances", "source": "customers", "columns": ["customer", "revenue_aed", "balance_aed"],
                            "filters": { "customer": [oasis, gulf] }, "sort": { "field": "customer", "desc": false } });
    let out = ceo.ok("POST", &format!("{reports}/preview"), Some(customers)).await;
    assert_eq!(out["rows"], json!([["Gulf", "33.06", "34.71"], ["Oasis", "500.00", "-525.00"]]), "{out}");
}

/// The workbook attached to a raw message, as text (a stored zip: its XML is readable).
fn workbook(raw: &str) -> String {
    use base64::Engine;
    let part = raw.split("\n--").find(|p| p.contains("spreadsheetml.sheet")).expect("a workbook");
    let clean: String = part.split_once("\n\n").unwrap().1.chars().filter(|c| !c.is_whitespace()).collect();
    String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(clean).unwrap()).into_owned()
}

/// Members get the books as they see them (payroll postings for owners, admins and members granted payroll
/// totals), members without key access get nothing, and a pack with no tables left is not sent.
#[tokio::test]
async fn management_packs_follow_each_recipients_role() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let run = run_id();
    let (mut ceo, base, ceo_email) = owner(&app, &inbox, &run).await;
    let mut accountant = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    member(&app, &mut ceo, &base, &inbox, "viewer").await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await["members"].clone();
    let who = |role: &str| members.as_array().unwrap().iter().find(|x| x["role"] == role).unwrap().clone();
    let (acct, viewer) = (who("accountant"), who("viewer"));
    let m = first_of_last_month();
    let employee = json!({
        "name": "Ravi Kumar", "person_id": "12345678", "nationality": "IN", "designation": "Engineer",
        "joining_date": "2023-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
        "basic": "6000", "housing": "2000", "transport": "500", "other_allowances": "0"
    });
    ceo.ok("POST", &format!("{base}/employees"), Some(employee)).await;
    let month = format!("{:04}-{:02}", m.year(), u8::from(m.month()));
    let pay = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": month }))).await;
    ceo.approve_payroll(&format!("{base}/payroll/runs/{}", pay["id"].as_str().unwrap())).await;
    let wages = ceo
        .ok(
            "POST",
            &format!("{base}/custom-reports"),
            Some(json!({ "name": "Wages", "source": "payroll", "columns": ["employee", "net"] })),
        )
        .await;

    let packs = format!("{base}/report-packs");
    let cfo = format!("cfo-{run}@board.test");
    let pack = ceo
        .ok(
            "POST",
            &packs,
            Some(json!({
                "name": "Board pack", "reports": [wages["id"]], "standard": ["profit_and_loss"], "period": "last_month",
                "schedule": { "every": "month", "day": 1 }, "formats": ["xlsx"],
                // A member's address is still that member: the viewer by address only, the accountant both ways.
                "emails": [cfo, viewer["email"], acct["email"]],
                "members": [who("owner")["user_id"], acct["user_id"]]
            })),
        )
        .await;
    let id = pack["id"].as_str().unwrap();
    let sent = ceo.ok("POST", &format!("{packs}/{id}/email"), None).await;
    assert_eq!((sent["status"].as_str(), sent["recipients"].as_u64()), (Some("sent"), Some(4)), "{sent}");
    let mail_to = |address: &str| -> Vec<String> {
        let pack = |raw: &String| common::decode_mail(raw).contains("management pack \"Board pack\"");
        inbox.lock().unwrap().iter().filter(|raw| raw.contains(address) && pack(raw)).cloned().collect()
    };
    for address in [ceo_email.as_str(), cfo.as_str()] {
        let raw = &mail_to(address)[0];
        assert!(common::decode_mail(raw).contains("1. Wages"), "{address} gets the payroll report");
        let book = workbook(raw);
        assert!(book.contains("Salaries and wages") && book.contains("Ravi Kumar"), "{address}: {book}");
    }
    for member in [&acct, &viewer] {
        let address = member["email"].as_str().unwrap().to_lowercase();
        let raw = &mail_to(&address)[0];
        let body = common::decode_mail(raw);
        assert!(!body.contains("Wages") && body.contains("1. Profit and loss"), "{address}: {body}");
        let book = workbook(raw);
        assert!(!book.contains("Salaries and wages") && !book.contains("Ravi Kumar"), "{address}: {book}");
    }

    // A member whose key access waits for an admin's re-grant (after a password reset) is skipped, also
    // when listed by address.
    sqlx::query("UPDATE memberships SET wrapped_dek = NULL WHERE user_id = $1::uuid")
        .bind(viewer["user_id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let sent = ceo.ok("POST", &format!("{packs}/{id}/email"), None).await;
    assert_eq!((sent["status"].as_str(), sent["recipients"].as_u64()), (Some("sent"), Some(3)), "{sent}");
    assert_eq!(mail_to(&viewer["email"].as_str().unwrap().to_lowercase()).len(), 1, "no second pack");

    // Payroll only: nothing left for the accountant, so no empty workbook goes out.
    let only = json!({
        "name": "Board pack", "reports": [wages["id"]], "period": "last_month", "schedule": { "every": "month", "day": 1 },
        "formats": ["xlsx"], "members": [who("owner")["user_id"], acct["user_id"]]
    });
    ceo.ok("PUT", &format!("{packs}/{id}"), Some(only)).await;
    let before = mail_to(acct["email"].as_str().unwrap()).len();
    let sent = ceo.ok("POST", &format!("{packs}/{id}/email"), None).await;
    assert_eq!((sent["status"].as_str(), sent["error"].as_str()), (Some("partial"), Some("build_failed")), "{sent}");
    assert_eq!(mail_to(acct["email"].as_str().unwrap()).len(), before);
    ceo.ok("DELETE", &format!("{base}/custom-reports/{}", wages["id"].as_str().unwrap()), None).await;
    let sent = ceo.ok("POST", &format!("{packs}/{id}/email"), None).await;
    assert_eq!((sent["status"].as_str(), sent["error"].as_str()), (Some("failed"), Some("build_failed")), "{sent}");

    // An accountant's edit cannot make an admin's pack carry payroll: a saved report shows at most what
    // its last saver sees, until an owner or admin saves it again.
    let reports = format!("{base}/custom-reports");
    let sales =
        json!({ "name": "Ledger", "source": "invoices", "group_by": "customer", "aggregates": [{ "func": "count" }] });
    let report = ceo.ok("POST", &reports, Some(sales)).await["id"].as_str().unwrap().to_string();
    let ledger = json!({ "name": "Ledger", "source": "postings", "group_by": "account",
                         "aggregates": [{ "func": "sum", "field": "debit" }] });
    let pack = json!({ "name": "Ledger pack", "reports": [report], "period": "last_month", "formats": ["xlsx"],
                       "schedule": { "every": "month", "day": 1 }, "members": [who("owner")["user_id"]], "emails": [cfo] });
    let ledger_pack = ceo.ok("POST", &packs, Some(pack)).await["id"].as_str().unwrap().to_string();
    // The latest workbook of this pack for the owner and for the outside address.
    let books = || -> [String; 2] {
        let mine = |raw: &&String| common::decode_mail(raw).contains("management pack \"Ledger pack\"");
        let all: Vec<String> = inbox.lock().unwrap().iter().filter(mine).cloned().collect();
        [&ceo_email, &cfo].map(|address| workbook(all.iter().rfind(|raw| raw.contains(address.as_str())).unwrap()))
    };
    accountant.ok("PUT", &format!("{reports}/{report}"), Some(ledger.clone())).await;
    assert_eq!(ceo.ok("POST", &format!("{packs}/{ledger_pack}/email"), None).await["status"], "sent");
    for book in books() {
        assert!(book.contains("Sum of Debit") && !book.contains("Salaries and wages"), "{book}");
    }
    ceo.ok("PUT", &format!("{reports}/{report}"), Some(ledger.clone())).await;
    assert_eq!(ceo.ok("POST", &format!("{packs}/{ledger_pack}/email"), None).await["status"], "sent");
    for book in books() {
        assert!(book.contains("Salaries and wages"), "{book}");
    }

    // Payroll totals granted (to the accountant, and a viewer can have them too): a report the accountant
    // saves now keeps payroll in an admin's pack, and their own pack carries the payroll postings.
    for member in [&acct, &viewer] {
        let path = format!("{base}/members/{}/access", member["user_id"].as_str().unwrap());
        let granted = ceo.ok("PUT", &path, Some(json!({ "access": { "payroll": "totals" } }))).await;
        assert_eq!(granted["access"], json!({ "payroll": "totals" }));
    }
    accountant.ok("PUT", &format!("{reports}/{report}"), Some(ledger)).await;
    assert_eq!(ceo.ok("POST", &format!("{packs}/{ledger_pack}/email"), None).await["status"], "sent");
    for book in books() {
        assert!(book.contains("Salaries and wages"), "{book}");
    }
    let board = json!({ "name": "Board pack", "standard": ["profit_and_loss"], "period": "last_month", "formats": ["xlsx"],
                        "schedule": { "every": "month", "day": 1 }, "members": [acct["user_id"]] });
    ceo.ok("PUT", &format!("{packs}/{id}"), Some(board)).await;
    assert_eq!(ceo.ok("POST", &format!("{packs}/{id}/email"), None).await["status"], "sent");
    let raw = mail_to(&acct["email"].as_str().unwrap().to_lowercase()).pop().unwrap();
    assert!(workbook(&raw).contains("Salaries and wages"), "the accountant's books have payroll totals now");
}

/// Concurrent automation runs send a due pack once; one pack's error does not stop the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn management_packs_are_claimed_once() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, ceo_email) = owner(&app, &inbox, &run_id()).await;
    let mut acct = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let me =
        members["members"].as_array().unwrap().iter().find(|x| x["email"] == ceo_email.as_str()).unwrap()["user_id"]
            .clone();
    let packs = format!("{base}/report-packs");
    let mut ids = Vec::new();
    for name in ["Weekly VAT", "Weekly cash"] {
        let p = json!({ "name": name, "standard": ["vat_summary"], "period": "last_month",
                        "schedule": { "every": "week", "weekday": 1 }, "members": [me], "formats": ["xlsx"] });
        ids.push(ceo.ok("POST", &packs, Some(p)).await["id"].as_str().unwrap().to_string());
    }
    let due = || async {
        sqlx::query("UPDATE report_packs SET next_run = $2 WHERE id = ANY($1::uuid[])")
            .bind(&ids)
            .bind(invoices::today() - Duration::days(3))
            .execute(&db)
            .await
            .unwrap();
    };
    due().await;
    let path = format!("{base}/automation/run");
    let runs = (0..12u64).map(|i| {
        let (app, req) = (app.clone(), acct.request("POST", &path, "", true));
        async move {
            tokio::time::sleep(std::time::Duration::from_micros(400 * i)).await;
            let res = app.oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()["packs"]["sent"].as_u64().unwrap()
        }
    });
    let sent: u64 = futures_util::future::join_all(runs).await.into_iter().sum();
    let deliveries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM report_pack_deliveries WHERE pack_id = ANY($1::uuid[])")
            .bind(&ids)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((sent, deliveries), (2, 2), "each due pack once");

    // A broken company mail setting fails both packs, not the automation run.
    due().await;
    let cid = base.rsplit('/').next().unwrap();
    sqlx::query("UPDATE companies SET smtp_enc = '\\x00'::bytea WHERE id = $1::uuid")
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    let auto = acct.ok("POST", &path, None).await;
    assert_eq!(auto["packs"], json!({ "sent": 0, "failed": 2 }), "{auto}");
}
