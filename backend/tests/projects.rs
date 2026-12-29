//! Projects and time tracking end to end: time, a timer, the timesheet, a tagged expense, invoicing
//! unbilled work, releasing it when the draft is trashed, profitability, and the agent's log_time.
//! `DATABASE_URL_TEST=postgres://… cargo test --test projects` (skipped when unset).
mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn setup() -> Option<(axum::Router, sqlx::PgPool, Browser, String, Value)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pm-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Consulting LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;

    Some((app, db, ceo, base, customer["id"].clone()))
}

async fn hourly(ceo: &mut Browser, base: &str, customer: &Value, name: &str, rate: &str) -> String {
    let p = ceo
        .ok(
            "POST",
            &format!("{base}/projects"),
            Some(json!({
                "name": name, "customer_id": customer, "billing": "project_rate", "hourly_rate": rate
            })),
        )
        .await;
    p["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn projects_time_and_billing() {
    let Some((app, _db, mut ceo, base, customer)) = setup().await else { return };

    // --- Project ------------------------------------------------------------------------------------
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let (status, err) = ceo.call("POST", &format!("{base}/projects"), Some(json!({ "name": "Website" }))).await;
    assert_eq!((status.as_u16(), err["fields"]["customer_id"].as_str()), (422, Some("required")));
    let p = ceo
        .ok(
            "POST",
            &format!("{base}/projects"),
            Some(json!({ "name": "Website redesign", "customer_id": customer, "billing": "project_rate",
                         "hourly_rate": "400", "budget_hours": "10", "budget_amount": "5000",
                         "members": [{ "user_id": me, "cost_rate": "150" }] })),
        )
        .await;
    let pid = p["id"].as_str().unwrap().to_string();
    let project = format!("{base}/projects/{pid}");

    // --- Time ---------------------------------------------------------------------------------------
    let log = |date: &str, minutes: u32, task: &str| json!({ "project_id": pid, "date": date, "minutes": minutes, "task": task, "description": "Work" });
    let design = ceo.ok("POST", &format!("{base}/time-entries"), Some(log("2026-12-07", 120, "Design"))).await;
    assert_eq!((design["billable"].as_bool(), design["rate"].as_str()), (Some(true), Some("400")), "{design}");
    assert_eq!(design["cost_rate"], "150");
    ceo.ok("POST", &format!("{base}/time-entries"), Some(log("2026-12-08", 90, "Build"))).await;
    let (status, err) = ceo.call("POST", &format!("{base}/time-entries"), Some(log("2026-12-08", 0, "Build"))).await;
    assert_eq!((status.as_u16(), err["fields"]["minutes"].as_str()), (422, Some("out_of_range")));

    // A timer survives reloads (it lives on the server) and a second start stops the first.
    let started = ceo.ok("POST", &format!("{base}/timer"), Some(json!({ "project_id": pid, "task": "Calls" }))).await;
    let t1 = started["running"]["id"].clone();
    assert!(started["running"]["running_since"].is_string());
    assert_eq!(ceo.ok("GET", &format!("{base}/timer"), None).await["running"]["id"], t1);
    let again = ceo.ok("POST", &format!("{base}/timer"), Some(json!({ "project_id": pid }))).await;
    assert_eq!((again["stopped"]["id"].clone(), again["stopped"]["minutes"].as_u64()), (t1.clone(), Some(1)));
    let stopped = ceo.ok("POST", &format!("{base}/timer/stop"), None).await;
    assert_eq!(stopped["stopped"]["id"], again["running"]["id"]);
    assert!(ceo.ok("GET", &format!("{base}/timer"), None).await["running"].is_null());
    for id in [t1, stopped["stopped"]["id"].clone()] {
        ceo.ok("DELETE", &format!("{base}/time-entries/{}", id.as_str().unwrap()), None).await;
    }

    // Timesheet: one row per project, a cell creates, changes and removes the single entry there.
    let week = ceo.ok("GET", &format!("{base}/timesheet?week=2026-12-09"), None).await;
    assert_eq!((week["start"].as_str(), week["minutes"].as_u64()), (Some("2026-12-07"), Some(210)));
    assert_eq!(week["rows"][0]["cells"][0]["minutes"], 120);
    let cell = |minutes: u32| json!({ "project_id": pid, "date": "2026-12-09", "minutes": minutes });
    let week = ceo.ok("PUT", &format!("{base}/timesheet"), Some(cell(45))).await;
    assert_eq!(week["rows"][0]["cells"][2]["minutes"], 45);
    let week = ceo.ok("PUT", &format!("{base}/timesheet"), Some(cell(0))).await;
    assert_eq!((week["rows"][0]["cells"][2]["minutes"].as_u64(), week["minutes"].as_u64()), (Some(0), Some(210)));

    // An expense tagged to the project.
    let expense = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-12-08", "supplier_name": "Stock Photos FZ", "supplier_country": "AE",
                         "description": "Image licences", "category": "other", "currency": "AED", "net_amount": "300",
                         "vat_amount": "15", "treatment": "standard", "recoverable_percent": "100", "project_id": pid })),
        )
        .await;

    // --- Invoicing unbilled work ----------------------------------------------------------------------
    let detail = ceo.ok("GET", &project, None).await;
    let f = &detail["figures"];
    assert_eq!((f["unbilled_hours"].as_str(), f["unbilled_time"].as_str()), (Some("3.5"), Some("1400.00")), "{f}");
    assert_eq!(f["unbilled_expenses"], "300.00");
    let entry_ids: Vec<Value> = detail["entries"].as_array().unwrap().iter().map(|e| e["id"].clone()).collect();
    let body = json!({ "entry_ids": entry_ids, "expense_ids": [expense["id"]], "issue_date": "2026-12-10" });
    let out = ceo.ok("POST", &format!("{project}/invoice"), Some(body.clone())).await;
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", out["invoice_id"].as_str().unwrap()), None).await;
    let lines: Vec<(String, String, String)> = inv["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["description"].as_str().unwrap().into(),
                l["quantity"].as_str().unwrap().into(),
                l["unit_price"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        vec![
            ("Website redesign — Design".into(), "2".into(), "400".into()),
            ("Website redesign — Build".into(), "1.5".into(), "400".into()),
            ("Stock Photos FZ — Image licences (expense)".into(), "1".into(), "300.00".into()),
        ]
    );
    assert!(inv["lines"].as_array().unwrap().iter().all(|l| l["project_id"] == pid.as_str()));
    let f = &out["project"]["figures"];
    assert_eq!((f["unbilled_hours"].as_str(), f["draft"].as_str()), (Some("0"), Some("1700.00")), "{f}");

    // Billed work cannot be billed twice or edited.
    let (status, _) = ceo.call("POST", &format!("{project}/invoice"), Some(body.clone())).await;
    assert_eq!(status.as_u16(), 422);
    let (status, err) = ceo
        .call(
            "PUT",
            &format!("{base}/time-entries/{}", entry_ids[0].as_str().unwrap()),
            Some(log("2026-12-08", 60, "Build")),
        )
        .await;
    assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("billed")));

    // Trashing the draft releases the work; bill it again and issue.
    ceo.ok("DELETE", &format!("{base}/invoices/{}", out["invoice_id"].as_str().unwrap()), None).await;
    assert_eq!(ceo.ok("GET", &project, None).await["figures"]["unbilled_hours"], "3.5");
    let out = ceo.ok("POST", &format!("{project}/invoice"), Some(body)).await;
    let iid = out["invoice_id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{iid}/issue"), None).await;

    // --- Profitability -------------------------------------------------------------------------------
    let f = ceo.ok("GET", &project, None).await["figures"].clone();
    assert_eq!((f["revenue"].as_str(), f["expenses"].as_str()), (Some("1700.00"), Some("300.00")), "{f}");
    assert_eq!((f["time_cost"].as_str(), f["margin"].as_str()), (Some("525.00"), Some("875.00")));
    assert_eq!((f["hours_used_percent"].as_str(), f["amount_used_percent"].as_str()), (Some("35.0"), Some("34.0")));
    let list = ceo.ok("GET", &format!("{base}/projects"), None).await;
    assert_eq!(list["projects"][0]["figures"]["revenue"], "1700.00");

    // --- The agent (MCP) logs time by project name ---------------------------------------------------
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Bot", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": { "name": "log_time", "arguments": { "project": "website", "hours": "1.5", "task": "Review" } } });
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(call.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["result"]["isError"], false, "{v}");
    assert_eq!(v["result"]["structuredContent"]["minutes"], 90);
    assert_eq!(ceo.ok("GET", &project, None).await["figures"]["unbilled_hours"], "1.5");
}

#[tokio::test]
async fn split_costs_are_rebilled_once_per_project() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    let a = hourly(&mut ceo, &base, &customer, "A", "100").await;
    let b = hourly(&mut ceo, &base, &customer, "B", "100").await;
    let part = |project: &str, amount: &str, vat: &str| {
        json!({"description": "Photos", "category": "other",
        "project_id": project, "net_amount": amount, "vat_amount": vat, "treatment": "standard"})
    };
    let expense = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({
                "date": "2026-03-08", "supplier_name": "Studio", "supplier_country": "AE", "currency": "AED", "description": "Licences",
                "lines": [part(&a, "500", "25"), part(&b, "400", "20"), part(&a, "100", "5")]
            })),
        )
        .await;
    let request = json!({"expense_ids": [expense["id"]]});
    for (pid, expected) in [(a, "600.00"), (b, "400.00")] {
        let project = format!("{base}/projects/{pid}");
        let url = format!("{project}/invoice");
        let before = ceo.ok("GET", &project, None).await;
        assert_eq!(before["figures"]["unbilled_expenses"], expected);
        assert!(before["expenses"][0]["invoice_id"].is_null());
        let out = ceo.ok("POST", &url, Some(request.clone())).await;
        assert_eq!(out["project"]["figures"]["draft"], expected);
        assert_eq!(out["project"]["expenses"][0]["invoice_id"], out["invoice_id"]);
        assert_eq!(ceo.call("POST", &url, Some(request.clone())).await.0.as_u16(), 422);
        if expected == "600.00" {
            let path = format!("{base}/expenses/{}", expense["id"].as_str().unwrap());
            let mut edit = ceo.ok("GET", &path, None).await;
            // Retagging the first line would offer the same 500 again on B.
            edit["lines"][0]["project_id"] = edit["lines"][1]["project_id"].clone();
            let (status, err) = ceo.call("PUT", &path, Some(edit.clone())).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(err["error"], "project_cost_billed");
            edit["lines"][0]["project_id"] = json!(pid);
            edit["notes"] = json!("Original photos");
            ceo.ok("PUT", &path, Some(edit)).await;
        }
    }
}

#[tokio::test]
async fn released_costs_must_still_match_when_a_project_draft_returns() {
    let Some((_app, db, mut ceo, base, customer)) = setup().await else { return };
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"adjusting_entries_only":false}))).await;
    let a = hourly(&mut ceo, &base, &customer, "A", "100").await;
    let b = hourly(&mut ceo, &base, &customer, "B", "100").await;
    let lines = |first: u32, other: u32| {
        [&a, &b]
            .into_iter()
            .zip([first, other])
            .map(|(p, net)| {
                json!({
                    "description": "Photos", "category": "other", "project_id": p, "net_amount": net.to_string(),
                    "vat_amount": (net / 20).to_string(), "treatment": "standard"
                })
            })
            .collect::<Vec<_>>()
    };
    let purchase = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({
                "date": "2026-03-08", "supplier_name": "Studio", "supplier_country": "AE", "currency": "AED",
                "description": "Photographs", "lines": lines(600, 400)
            })),
        )
        .await;
    let source = format!("{base}/expenses/{}", purchase["id"].as_str().unwrap());
    let project = format!("{base}/projects/{a}");
    let selected = json!({"expense_ids": [purchase["id"]]});
    let draft = ceo.ok("POST", &format!("{project}/invoice"), Some(selected.clone())).await;
    let id = draft["invoice_id"].as_str().unwrap();
    let restore = format!("{base}/trash/invoice/{id}/restore");
    let invoice = format!("{base}/invoices/{id}");
    ceo.ok("DELETE", &invoice, None).await;
    let mut edit = ceo.ok("GET", &source, None).await;
    edit["lines"] = json!(lines(600, 440));
    ceo.ok("PUT", &source, Some(edit)).await;
    ceo.ok("POST", &restore, None).await; // Only B's share changed.

    ceo.ok("DELETE", &invoice, None).await;
    let mut edit = ceo.ok("GET", &source, None).await;
    edit["lines"] = json!(lines(700, 440));
    // The edit of A's share started before restoration and holds the purchase first.
    let mut tx = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM expenses WHERE id=$1::uuid FOR UPDATE")
        .bind(purchase["id"].as_str().unwrap())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let mut editor = ceo.clone();
    let (saved, ((status, err), ())) = tokio::join!(editor.call("PUT", &source, Some(edit)), async {
        common::wait_behind(&db, holder, 1).await;
        tokio::join!(ceo.call("POST", &restore, None), async {
            common::wait_behind(&db, holder, 2).await;
            tx.commit().await.unwrap();
        })
    });
    assert!(saved.0.is_success(), "{saved:?}");
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"], "project_work_changed");
    let new = ceo.ok("POST", &format!("{project}/invoice"), Some(selected)).await;
    assert_eq!(new["project"]["figures"]["draft"], "700.00");
}

#[tokio::test]
async fn time_edits_keep_prices_and_currency_until_repriced() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    let pid = hourly(&mut ceo, &base, &customer, "A", "100").await;
    let project = format!("{base}/projects/{pid}");
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let rate = |hourly: &str, cost: &str, currency: &str| {
        json!({"name":"A", "customer_id":customer,
        "billing":"project_rate", "hourly_rate":hourly, "currency": currency, "members":[{"user_id":me, "cost_rate":cost}]})
    };
    ceo.ok("PUT", &project, Some(rate("100", "40", "AED"))).await;
    let mut time = json!({"project_id":pid, "date":"2026-03-03", "minutes":60});
    let entry = ceo.ok("POST", &format!("{base}/time-entries"), Some(time.clone())).await;
    let path = format!("{base}/time-entries/{}", entry["id"].as_str().unwrap());
    ceo.ok("PUT", &project, Some(rate("150", "60", "AED"))).await;
    time["description"] = json!("Details");
    let edit = ceo.ok("PUT", &path, Some(time.clone())).await;
    assert_eq!((&edit["rate"], &edit["cost_rate"]), (&json!("100"), &json!("40")));
    assert_eq!(ceo.call("PUT", &project, Some(rate("150", "60", "USD"))).await.0.as_u16(), 409);
    time["minutes"] = json!(90);
    ceo.ok("PUT", &format!("{base}/timesheet"), Some(time.clone())).await;
    assert_eq!(ceo.ok("GET", &project, None).await["figures"]["unbilled_time"], "150.00");
    time["reprice"] = json!(true);
    let edit = ceo.ok("PUT", &path, Some(time)).await;
    assert_eq!((&edit["rate"], &edit["cost_rate"]), (&json!("150"), &json!("60")));
}

#[tokio::test]
async fn billing_rechecks_time_versions_under_lock() {
    let Some((_app, db, mut ceo, base, customer)) = setup().await else { return };
    let a = hourly(&mut ceo, &base, &customer, "A", "100").await;
    let b = hourly(&mut ceo, &base, &customer, "B", "200").await;
    let input = json!({"project_id":a, "date":"2026-03-03", "minutes":60});
    let entry = ceo.ok("POST", &format!("{base}/time-entries"), Some(input.clone())).await;
    let id = entry["id"].as_str().unwrap();
    let path = format!("{base}/time-entries/{id}");
    let invoice = format!("{base}/projects/{a}/invoice");
    let mut tab = ceo.clone();
    for target in [&a, &b] {
        let mut tx = db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM time_entries WHERE id=$1::uuid FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let edit = json!({"project_id":target, "date":"2026-03-03", "minutes":120});
        let bill = json!({"entry_ids":[id]});
        let (result, (saved, ())) = tokio::join!(tab.call("PUT", &path, Some(edit)), async {
            common::wait_behind(&db, holder, 1).await;
            tokio::join!(ceo.call("POST", &invoice, Some(bill)), async {
                common::wait_behind(&db, holder, 2).await;
                tx.commit().await.unwrap();
            })
        });
        assert!(result.0.is_success(), "{result:?}");
        assert_eq!(saved.0.as_u16(), 409, "the selected entry changed: {saved:?}");
    }
    let project = ceo.ok("GET", &format!("{base}/projects/{b}"), None).await;
    assert_eq!(project["figures"]["unbilled_time"], "400.00");
    assert_eq!(ceo.ok("GET", &format!("{base}/projects/{a}"), None).await["invoices"], json!([]));
}

#[tokio::test]
async fn missing_member_rate_never_consumes_the_selected_time() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    let pid = hourly(&mut ceo, &base, &customer, "A", "200").await;
    let path = format!("{base}/projects/{pid}");
    let log = json!({"project_id":pid,"date":"2026-03-03","minutes":60});
    let entries = format!("{base}/time-entries");
    let a = ceo.ok("POST", &entries, Some(log.clone())).await;
    let mut project = json!({"name":"A","customer_id":customer,"billing":"member_rate"});
    ceo.ok("PUT", &path, Some(project.clone())).await;
    let b = ceo.ok("POST", &entries, Some(log.clone())).await;
    let selected = json!({"entry_ids":[a["id"], b["id"]]});
    let url = format!("{path}/invoice");
    let (status, err) = ceo.call("POST", &url, Some(selected.clone())).await;
    assert_eq!((status.as_u16(), err["fields"]["entry_ids"].as_str()), (422, Some("missing_rate")));
    let detail = ceo.ok("GET", &path, None).await;
    assert_eq!(detail["invoices"], json!([]));
    assert_eq!(detail["figures"]["unbilled_hours"], "2");
    project["hourly_rate"] = json!("150");
    ceo.ok("PUT", &path, Some(project)).await;
    let mut update = log;
    update["reprice"] = json!(true);
    ceo.ok("PUT", &format!("{entries}/{}", b["id"].as_str().unwrap()), Some(update)).await;
    let out = ceo.ok("POST", &url, Some(selected)).await;
    assert_eq!(out["project"]["figures"]["draft"], "350.00");
}

#[tokio::test]
async fn invoicing_minutes_matches_the_recorded_value_to_the_fils() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    for (rate, minutes, expected) in
        [("600", vec![1], "10.00"), ("100", vec![1, 1, 1], "5.00"), ("123.45", vec![1439], "2960.74")]
    {
        let pid = hourly(&mut ceo, &base, &customer, "Design", rate).await;
        let mut ids = Vec::new();
        for m in minutes {
            let time = json!({"project_id":pid,"date":"2026-03-03","minutes":m});
            ids.push(ceo.ok("POST", &format!("{base}/time-entries"), Some(time)).await["id"].clone());
        }
        let path = format!("{base}/projects/{pid}");
        let figures = ceo.ok("GET", &path, None).await["figures"].clone();
        assert_eq!((&figures["unbilled_time"], &figures["used_amount"]), (&json!(expected), &json!(expected)));
        let bill = ceo.ok("POST", &format!("{path}/invoice"), Some(json!({"entry_ids":ids}))).await;
        assert_eq!(bill["project"]["figures"]["draft"], expected);
    }
}

#[tokio::test]
async fn project_revenue_and_fixed_fee_use_discounted_converted_totals() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    let project = ceo
        .ok(
            "POST",
            &format!("{base}/projects"),
            Some(json!({
                "name":"Advisory", "customer_id":customer, "billing":"fixed_fee", "fixed_fee":"1000"
            })),
        )
        .await;
    let url = format!("{base}/projects/{}", project["id"].as_str().unwrap());
    let bill = json!({ "kind":"invoice", "customer_id":customer, "issue_date":"2026-03-08",
        "currency":"USD", "exchange_rate":"3.67", "payment_means":"30", "transaction_flags":"00000000",
        "lines":[{"project_id":project["id"], "description":"Advice","item_type":"S","quantity":"1","unit_code":"HUR","unit_price":"100","tax_category":"S"}],
        "adjustments":[{"reason":"Discount","amount":"10","tax_category":"S"}] });
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(bill)).await;
    let detail = ceo.ok("GET", &url, None).await;
    assert_eq!(detail["figures"]["draft"], "330.30");
    assert_eq!(detail["figures"]["fee_remaining"], "669.70");
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let issued = ceo.ok("GET", &url, None).await;
    assert_eq!(issued["figures"]["revenue"], "330.30");
    assert_eq!(issued["figures"]["fee_remaining"], "669.70");
}

#[tokio::test]
async fn restored_drafts_cannot_reuse_billed_time_or_costs() {
    let Some((_app, db, mut ceo, base, customer)) = setup().await else { return };
    let pid = hourly(&mut ceo, &base, &customer, "A", "100").await;
    let path = format!("{base}/projects/{pid}/invoice");
    let time = ceo
        .ok(
            "POST",
            &format!("{base}/time-entries"),
            Some(json!({
                "project_id":pid,"date":"2026-03-03","minutes":60
            })),
        )
        .await;
    let cost = ceo.ok("POST", &format!("{base}/expenses"), Some(json!({
        "date":"2026-03-03", "supplier_name":"Studio", "supplier_country":"AE", "project_id":pid,
        "description":"Licences","category":"other","currency":"AED","net_amount":"100","vat_amount":"5","treatment":"standard"
    }))).await;
    for selected in [json!({"entry_ids":[time["id"]]}), json!({"expense_ids":[cost["id"]]})] {
        let d = ceo.ok("POST", &path, Some(selected.clone())).await;
        let old = d["invoice_id"].as_str().unwrap();
        let invoice = format!("{base}/invoices/{old}");
        let restore = format!("{base}/trash/invoice/{old}/restore");
        ceo.ok("DELETE", &invoice, None).await;
        ceo.ok("POST", &restore, None).await;
        ceo.ok("DELETE", &invoice, None).await;
        let new = ceo.ok("POST", &path, Some(selected)).await;
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", new["invoice_id"].as_str().unwrap()), None).await;
        assert_eq!(ceo.call("POST", &restore, None).await.0.as_u16(), 409);
        // A draft already restored before the collision was detected cannot be issued either.
        sqlx::query("UPDATE invoices SET deleted_at=NULL WHERE id=$1::uuid").bind(old).execute(&db).await.unwrap();
        assert_eq!(ceo.call("POST", &format!("{invoice}/issue"), None).await.0.as_u16(), 409);
        ceo.ok("DELETE", &invoice, None).await;
    }
}

/// Exempt projects invoice with their exemption reason, the domestic reverse charge is refused, a supplier
/// credit note or a repeated id is never billed, a refused invoice leaves no draft behind, and time billed
/// while it is being edited or deleted stays as billed.
#[tokio::test]
async fn exempt_projects_and_billing_races() {
    let Some((_app, db, mut ceo, base, customer)) = setup().await else { return };
    let project = |tax: &str, code: Option<&str>| {
        json!({ "name": "Loan advisory", "customer_id": customer, "billing": "project_rate", "hourly_rate": "500",
                "tax_category": tax, "exemption_code": code })
    };
    let (status, err) = ceo.call("POST", &format!("{base}/projects"), Some(project("E", None))).await;
    assert_eq!((status.as_u16(), err["fields"]["exemption_code"].as_str()), (422, Some("required")));
    let (status, err) = ceo.call("POST", &format!("{base}/projects"), Some(project("AE", None))).await;
    assert_eq!((status.as_u16(), err["fields"]["tax_category"].as_str()), (422, Some("invalid")), "goods only");
    let p = ceo.ok("POST", &format!("{base}/projects"), Some(project("E", Some("DL8.46.1")))).await;
    let pid = p["id"].as_str().unwrap().to_string();
    let invoice_url = format!("{base}/projects/{pid}/invoice");
    let log = |date: &str| json!({ "project_id": pid, "date": date, "minutes": 60, "task": "Advice" });
    let first = ceo.ok("POST", &format!("{base}/time-entries"), Some(log("2026-12-07"))).await;
    let expense = |credit_note: bool| {
        json!({ "date": "2026-12-08", "supplier_name": "Data Co", "supplier_country": "AE", "description": "Credit report",
                "category": "other", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard",
                "recoverable_percent": "0", "project_id": pid, "credit_note": credit_note })
    };
    let cost = ceo.ok("POST", &format!("{base}/expenses"), Some(expense(false))).await;
    let refund = ceo.ok("POST", &format!("{base}/expenses"), Some(expense(true))).await;
    // Goods into a customs warehouse, then their release, which books only the import VAT: the goods count once.
    let import = |date: &str, net: &str, vat: &str, customs: &str, permit: &str| {
        json!({ "date": date, "supplier_name": "Shenzhen Parts Ltd", "supplier_country": "CN", "description": "Servers",
                "category": "cost_of_sales", "currency": "AED", "net_amount": net, "vat_amount": vat,
                "treatment": "import_goods", "customs": customs, "permit_no": permit, "recoverable_percent": "100",
                "customs_release": customs != "suspended", "project_id": pid })
    };
    ceo.ok("POST", &format!("{base}/expenses"), Some(import("2026-12-08", "1000", "0", "suspended", "BOE-1"))).await;
    let release = import("2026-12-09", "1050", "52.50", "reverse_charge", "BOE-2");
    let release = ceo.ok("POST", &format!("{base}/expenses"), Some(release)).await;
    let figures = ceo.ok("GET", &format!("{base}/projects/{pid}"), None).await["figures"].clone();
    assert_eq!(
        (figures["expenses"].as_str(), figures["unbilled_expenses"].as_str()),
        (Some("1000.00"), Some("1000.00"))
    );

    // A repeated expense, a supplier credit note or a release from customs is refused, and nothing is left behind.
    let drafts = async |b: &mut Browser| b.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len();
    for ids in [json!([cost["id"], cost["id"]]), json!([refund["id"]]), json!([release["id"]])] {
        let (status, err) = ceo.call("POST", &invoice_url, Some(json!({ "expense_ids": ids }))).await;
        assert_eq!((status.as_u16(), err["fields"]["expense_ids"].as_str()), (422, Some("invalid")), "{ids}");
    }
    assert_eq!(drafts(&mut ceo).await, 0, "no orphaned draft");
    let out = ceo
        .ok(
            "POST",
            &invoice_url,
            Some(json!({ "entry_ids": [first["id"]], "expense_ids": [cost["id"]], "issue_date": "2026-12-10" })),
        )
        .await;
    let iid = out["invoice_id"].as_str().unwrap().to_string();
    let inv = ceo.ok("GET", &format!("{base}/invoices/{iid}"), None).await;
    assert!(
        inv["lines"].as_array().unwrap().iter().all(|l| l["tax_category"] == "E" && l["exemption_code"] == "DL8.46.1"),
        "{inv}"
    );

    // Time billed by another request while it is being edited or deleted stays as billed.
    for method in ["PUT", "DELETE"] {
        let entry = ceo.ok("POST", &format!("{base}/time-entries"), Some(log("2026-12-09"))).await;
        let eid = entry["id"].as_str().unwrap().to_string();
        let mut tx = db.begin().await.unwrap();
        sqlx::query("UPDATE time_entries SET invoice_id = $2::uuid WHERE id = $1::uuid")
            .bind(&eid)
            .bind(&iid)
            .execute(&mut *tx)
            .await
            .unwrap();
        let (mut tab, url, pool) = (ceo.clone(), format!("{base}/time-entries/{eid}"), &db);
        let body = (method == "PUT").then(|| log("2026-12-09"));
        let (res, _) = tokio::join!(tab.call(method, &url, body), async move {
            common::wait_blocked(pool, 1, "time_entries").await;
            tx.commit().await.unwrap();
        });
        assert_eq!((res.0.as_u16(), res.1["error"].as_str()), (409, Some("billed")), "{method}");
        let billed: Option<String> =
            sqlx::query_scalar("SELECT invoice_id::text FROM time_entries WHERE id = $1::uuid")
                .bind(&eid)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(billed.as_deref(), Some(iid.as_str()), "{method}");
    }
}

/// Work is billed while an invoice or its re-issued copy holds it. 15 hours at 200 and a cost of 100 are billed as
/// 3,100; crediting the cost alone frees nothing, crediting the 3,000 too frees both: 1.5 hours are then billed as 300
/// with the 100.
#[tokio::test]
async fn work_of_an_invoice_credited_in_full_is_billed_again() {
    let Some((_app, db, mut ceo, base, customer)) = setup().await else { return };
    let pid = hourly(&mut ceo, &base, &customer, "Audit", "200").await;
    let project = format!("{base}/projects/{pid}");
    let log = |minutes: u32| json!({ "project_id": pid, "date": "2026-03-03", "minutes": minutes });
    let time = ceo.ok("POST", &format!("{base}/time-entries"), Some(log(900))).await;
    let entry = format!("{base}/time-entries/{}", time["id"].as_str().unwrap());
    let cost = ceo.ok("POST", &format!("{base}/expenses"), Some(json!({
        "date":"2026-03-03", "supplier_name":"Studio", "supplier_country":"AE", "project_id":pid,
        "description":"Licences","category":"other","currency":"AED","net_amount":"100","vat_amount":"5","treatment":"standard"
    }))).await;
    let work = json!({ "entry_ids": [time["id"]], "expense_ids": [cost["id"]] });
    let bill = async |ceo: &mut Browser| -> String {
        let out = ceo.ok("POST", &format!("{project}/invoice"), Some(work.clone())).await;
        out["invoice_id"].as_str().unwrap().to_string()
    };
    let figure = async |ceo: &mut Browser| {
        let f = ceo.ok("GET", &project, None).await["figures"].clone();
        ["hours", "unbilled_time", "unbilled_expenses", "revenue"]
            .map(|k| f[k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap().normalize().to_string())
    };
    let is = |a: [&str; 4]| a.map(str::to_string);
    let first = bill(&mut ceo).await;
    ceo.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
    assert_eq!(figure(&mut ceo).await, is(["15", "0", "0", "3100"]));
    // Two credit notes, a line each.
    for (n, line) in [(1, 1), (2, 0)] {
        let mut note = ceo.ok("POST", &format!("{base}/invoices/{first}/credit-note"), None).await;
        let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
        note["lines"] = json!([note["lines"][line]]);
        ceo.ok("PUT", &path, Some(note)).await;
        ceo.ok("POST", &format!("{path}/issue"), None).await;
        if n == 1 {
            let (status, err) = ceo.call("PUT", &entry, Some(log(90))).await;
            assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("billed")), "a part credit frees nothing");
            assert_eq!(figure(&mut ceo).await, is(["15", "0", "0", "3000"]));
        }
    }
    assert_eq!(figure(&mut ceo).await, is(["15", "3000", "100", "0"]));
    ceo.ok("PUT", &entry, Some(log(90))).await;
    let second = bill(&mut ceo).await;
    // One invoice holds it: not billed twice.
    let twice = ceo.call("POST", &format!("{project}/invoice"), Some(work.clone())).await;
    assert_eq!(twice.0.as_u16(), 422);
    ceo.ok("POST", &format!("{base}/invoices/{second}/issue"), None).await;
    assert_eq!(figure(&mut ceo).await, is(["1.5", "0", "0", "400"]));

    // Credited and re-issued: the copy holds the work, also once issued; in the trash it frees it.
    let out = ceo.ok("POST", &format!("{base}/invoices/{second}/reissue"), Some(json!({}))).await;
    let copy = out["draft"]["id"].as_str().unwrap().to_string();
    let held = ceo.ok("GET", &project, None).await;
    assert_eq!((&held["entries"][0]["invoice_id"], &held["expenses"][0]["invoice_id"]), (&json!(copy), &json!(copy)));
    assert_eq!(ceo.call("PUT", &entry, Some(log(60))).await.1["error"], "billed");
    ceo.ok("DELETE", &format!("{base}/invoices/{copy}"), None).await;
    assert_eq!(figure(&mut ceo).await, is(["1.5", "300", "100", "0"]));
    let restore = format!("{base}/trash/invoice/{copy}/restore");
    ceo.ok("POST", &restore, None).await;
    ceo.ok("DELETE", &format!("{base}/invoices/{copy}"), None).await;
    let third = bill(&mut ceo).await;
    assert_eq!(ceo.call("POST", &restore, None).await.0.as_u16(), 409, "the work is on another invoice now");
    ceo.ok("DELETE", &format!("{base}/invoices/{third}"), None).await;

    // An invoice credited before its work was freed gives it up on the company's next visit, once.
    sqlx::query("UPDATE time_entries SET invoice_id = $1::uuid WHERE id = $2::uuid")
        .bind(&first)
        .bind(time["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(figure(&mut ceo).await[1], "0");
    let run = format!("{base}/automation/run");
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["projects"], 1);
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["projects"], 0);
    assert_eq!(figure(&mut ceo).await[1], "300");
}

fn dec(v: &Value) -> rust_decimal::Decimal {
    v.as_str().unwrap_or_else(|| panic!("a decimal, not {v}")).parse().unwrap()
}

async fn fixed_fee(ceo: &mut Browser, base: &str, customer: &Value, fee: &str, currency: &str) -> (Value, String) {
    let body = json!({ "name": "Fit-out", "customer_id": customer, "billing": "fixed_fee", "fixed_fee": fee, "currency": currency });
    let id = ceo.ok("POST", &format!("{base}/projects"), Some(body)).await["id"].clone();
    let url = format!("{base}/projects/{}", id.as_str().unwrap());
    (id, url)
}

/// Costs passed on to the customer leave a fixed fee as it is, on a draft, an issued invoice and a credit note, and with a
/// discount of the whole document.
#[tokio::test]
async fn only_the_fee_uses_up_a_fixed_fee() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    let (pid, project) = fixed_fee(&mut ceo, &base, &customer, "10000", "AED").await;
    let left = async |ceo: &mut Browser| dec(&ceo.ok("GET", &project, None).await["figures"]["fee_remaining"]);
    let travel = json!({ "date": "2026-03-03", "supplier_name": "Studio", "supplier_country": "AE", "project_id": pid,
        "description": "Flights", "category": "travel", "currency": "AED", "net_amount": "1500", "vat_amount": "0",
        "treatment": "zero" });
    let travel = ceo.ok("POST", &format!("{base}/expenses"), Some(travel)).await;
    let first = json!({ "expense_ids": [travel["id"]], "fixed_amount": "4000", "issue_date": "2026-03-08" });
    let first = ceo.ok("POST", &format!("{project}/invoice"), Some(first)).await["invoice_id"].clone();
    let first = format!("{base}/invoices/{}", first.as_str().unwrap());
    assert_eq!(left(&mut ceo).await, 6000.into(), "a draft counts, its travel does not");
    let issued = ceo.ok("POST", &format!("{first}/issue"), None).await;
    assert_eq!(dec(&issued["totals"]["tax_exclusive"]), 5500.into());
    assert_eq!(left(&mut ceo).await, 6000.into());
    // The travel is credited, then the fee.
    for (travel, remaining) in [(true, 6000), (false, 10000)] {
        let mut note = ceo.ok("POST", &format!("{first}/credit-note"), None).await;
        let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
        let lines = note["lines"].as_array().unwrap().clone();
        note["lines"] = lines.into_iter().filter(|l| (l["project_work"] == true) == travel).collect();
        assert_eq!(note["lines"].as_array().unwrap().len(), 1);
        ceo.ok("PUT", &path, Some(note)).await;
        ceo.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!(left(&mut ceo).await, remaining.into(), "{travel}");
    }
    // 1,000 of the fee and 500 of a cost (named as documents of earlier versions name it) less 150: the fee's share of the
    // 1,350 is 900.
    let line = |what: &str, price: &str| {
        json!({ "project_id": pid, "description": what, "item_type": "S", "quantity": "1", "unit_code": "C62",
                "unit_price": price, "tax_category": "S" })
    };
    let bill = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-03-09", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000",
        "lines": [line("Second stage", "1000"), line("Studio — Hotel (expense)", "500")],
        "adjustments": [{ "reason": "Discount", "amount": "150", "tax_category": "S" }] });
    ceo.ok("POST", &format!("{base}/invoices"), Some(bill)).await;
    assert_eq!(left(&mut ceo).await, 9100.into());
}

/// An advance billed for the project counts with the invoice that deducts it, once: a fee of USD 1,000 with 200 asked in
/// advance is used up by the final invoice, and open again when that is credited.
#[tokio::test]
async fn an_advance_counts_once_towards_the_fee() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    let (pid, project) = fixed_fee(&mut ceo, &base, &customer, "1000", "USD").await;
    let left = async |ceo: &mut Browser| {
        let f = ceo.ok("GET", &project, None).await["figures"].clone();
        (dec(&f["fee_remaining"]), dec(&f["revenue"]))
    };
    let line = |quantity: &str, price: &str, deposit: Value| {
        json!({ "project_id": pid, "description": "Design", "item_type": "S", "quantity": quantity, "unit_code": "C62",
                "unit_price": price, "tax_category": "S", "deposit_id": deposit })
    };
    let bill = |deposit: bool, lines: Value| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-03-08", "currency": "USD",
                "exchange_rate": "3.67", "payment_means": "30", "transaction_flags": "00000000", "deposit": deposit,
                "lines": lines })
    };
    let advance = bill(true, json!([line("1", "200", Value::Null)]));
    let advance = ceo.ok("POST", &format!("{base}/invoices"), Some(advance)).await["id"].clone();
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", advance.as_str().unwrap()), None).await;
    assert_eq!(left(&mut ceo).await, (1000.into(), 0.into()));
    let last = bill(false, json!([line("1", "1000", Value::Null), line("-1", "200", advance)]));
    let last = ceo.ok("POST", &format!("{base}/invoices"), Some(last)).await["id"].clone();
    let last = format!("{base}/invoices/{}", last.as_str().unwrap());
    assert_eq!(left(&mut ceo).await.0, 0.into(), "the draft bills all of it");
    ceo.ok("POST", &format!("{last}/issue"), None).await;
    // USD 1,000 at 3.67, the advance included.
    assert_eq!(left(&mut ceo).await, (0.into(), 3670.into()));
    let note = ceo.ok("POST", &format!("{last}/credit-note"), None).await["id"].clone();
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", note.as_str().unwrap()), None).await;
    assert_eq!(left(&mut ceo).await, (1000.into(), 0.into()));
}

/// Goods from stock cost the project what the valuation takes out for its invoices and deliveries, less what comes back,
/// and not a second time when their purchase is tagged to it. A member who may not see the inventory sees no such cost.
#[tokio::test]
async fn goods_from_stock_cost_the_project() {
    let Some((app, _db, mut ceo, base, customer)) = setup().await else { return };
    let pid = hourly(&mut ceo, &base, &customer, "Bathroom", "200").await;
    let project = format!("{base}/projects/{pid}");
    let figures = async |b: &mut Browser| b.ok("GET", &project, None).await["figures"].clone();
    let sum = async |b: &mut Browser| {
        let f = b.ok("GET", &project, None).await["figures"].clone();
        ["revenue", "expenses", "stock_cost", "margin"].map(|k| dec(&f[k]))
    };
    let is = |x: [i64; 4]| x.map(rust_decimal::Decimal::from);
    let item = async |b: &mut Browser, name: &str| {
        let item = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721",
                           "track_stock": true });
        b.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone()
    };
    let receive = async |b: &mut Browser, item: &Value, quantity: &str, cost: &str, purchase: Value| {
        let m = json!({ "kind": "receipt", "date": "2026-10-01", "quantity": quantity, "unit_cost": cost,
                        "expense_id": purchase });
        b.ok("POST", &format!("{base}/items/{}/movements", item.as_str().unwrap()), Some(m)).await;
    };
    let line = |item: &Value, quantity: &str, price: &str| {
        json!({ "project_id": pid, "item_id": item, "description": "Goods", "item_type": "G", "hs_code": "690721",
                "quantity": quantity, "unit_code": "H87", "unit_price": price, "tax_category": "S" })
    };
    let doc = |lines: Value| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-10-10", "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000", "lines": lines })
    };
    let sell = async |b: &mut Browser, lines: Value| -> String {
        let draft = b.ok("POST", &format!("{base}/invoices"), Some(doc(lines))).await["id"].clone();
        let url = format!("{base}/invoices/{}", draft.as_str().unwrap());
        b.ok("POST", &format!("{url}/issue"), None).await;
        url
    };
    // 100 tiles at 40 sold at 50.
    let tiles = item(&mut ceo, "Tiles").await;
    receive(&mut ceo, &tiles, "100", "40", Value::Null).await;
    let sold = sell(&mut ceo, json!([line(&tiles, "100", "50")])).await;
    assert_eq!(sum(&mut ceo).await, is([5000, 0, 4000, 1000]));
    let f = figures(&mut ceo).await;
    assert_eq!((dec(&f["margin_percent"]), dec(&f["used_amount"])), (20.into(), 4000.into()));
    let list = ceo.ok("GET", &format!("{base}/projects"), None).await;
    assert_eq!(list["projects"][0]["figures"], f, "the list says the same");
    // Who may not see the inventory sees neither the cost nor what would tell it.
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("omar-{run}@falcon.ae");
    let invite = json!({ "email": email, "role": "accountant" });
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(invite)).await;
    let mut omar = Browser::new(&app);
    omar.register("Omar", &email, "correct horse battery staple").await;
    omar.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(figures(&mut omar).await, f);
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let omar_id =
        members["members"].as_array().unwrap().iter().find(|m| m["name"] == "Omar").unwrap()["user_id"].clone();
    let access = json!({ "access": { "inventory": "none" } });
    ceo.ok("PUT", &format!("{base}/members/{}/access", omar_id.as_str().unwrap()), Some(access)).await;
    let hidden = figures(&mut omar).await;
    for key in ["stock_cost", "margin", "margin_percent", "used_amount", "amount_used_percent"] {
        assert_eq!(hidden[key], Value::Null, "{key}");
    }
    assert_eq!(hidden["revenue"], f["revenue"]);
    // All of them come back.
    let mut note = ceo.ok("POST", &format!("{sold}/credit-note"), None).await;
    note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
    ceo.ok("PUT", &path, Some(note)).await;
    ceo.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(sum(&mut ceo).await, is([0, 0, 0, 0]));

    // Ten bought for the project at 50 (tagged) and ten more in stock at 50: 15 sold at 80 cost it the 500 of its own
    // purchase and a third of their 750.
    let grout = item(&mut ceo, "Grout").await;
    let purchase = json!({ "date": "2026-10-01", "supplier_name": "Mason", "supplier_country": "AE", "project_id": pid,
        "description": "Grout", "category": "cost_of_sales", "currency": "AED", "net_amount": "500", "vat_amount": "0",
        "treatment": "zero" });
    let purchase = ceo.ok("POST", &format!("{base}/expenses"), Some(purchase)).await["id"].clone();
    receive(&mut ceo, &grout, "10", "50", purchase).await;
    receive(&mut ceo, &grout, "10", "50", Value::Null).await;
    sell(&mut ceo, json!([line(&grout, "8", "80")])).await;
    assert_eq!(sum(&mut ceo).await, is([640, 500, 0, 140]), "its own purchase only");
    sell(&mut ceo, json!([line(&grout, "7", "80")])).await;
    assert_eq!(sum(&mut ceo).await, is([1200, 500, 250, 450]));

    // Five tiles of a sales order cost 200 once they are delivered, and no more when they are invoiced.
    let mut order = doc(json!([line(&tiles, "5", "50")]));
    order["issue_date"] = json!(fiscenvo::invoices::today().to_string());
    let order = ceo.ok("POST", &format!("{base}/sales-orders"), Some(order)).await["id"].clone();
    let order = format!("{base}/sales-orders/{}", order.as_str().unwrap());
    ceo.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    ceo.ok("POST", &format!("{order}/deliver"), Some(json!({ "deliver": true }))).await;
    assert_eq!(sum(&mut ceo).await, is([1200, 500, 450, 250]));
    let bill = ceo.ok("POST", &format!("{order}/invoice"), None).await["invoice_id"].clone();
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", bill.as_str().unwrap()), None).await;
    assert_eq!(sum(&mut ceo).await, is([1450, 500, 450, 500]));
}

/// Ten tiles at 40 ordered for project A. Four are delivered and invoiced at 50 to project B: they cost B 160 of its 200.
/// The six delivered afterwards and not invoiced cost A 240, as everything delivered did before the invoice.
#[tokio::test]
async fn delivered_goods_belong_to_the_project_of_the_invoice_that_bills_them() {
    let Some((_, _db, mut ceo, base, customer)) = setup().await else { return };
    let a = hourly(&mut ceo, &base, &customer, "Bathroom", "200").await;
    let b = hourly(&mut ceo, &base, &customer, "Kitchen", "200").await;
    let costs = async |ceo: &mut Browser| {
        let mut out = Vec::new();
        for p in [&a, &b] {
            let f = ceo.ok("GET", &format!("{base}/projects/{p}"), None).await["figures"].clone();
            out.push((dec(&f["stock_cost"]), dec(&f["margin"])));
        }
        out
    };
    let is = |x: [(i64, i64); 2]| x.map(|(cost, margin)| (cost.into(), margin.into())).to_vec();
    let item = json!({ "name": "Tiles", "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721",
                       "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone();
    let receipt = json!({ "kind": "receipt", "date": "2026-10-01", "quantity": "100", "unit_cost": "40" });
    ceo.ok("POST", &format!("{base}/items/{}/movements", item.as_str().unwrap()), Some(receipt)).await;
    let order = json!({ "customer_id": customer, "issue_date": fiscenvo::invoices::today().to_string(), "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "project_id": a, "item_id": item, "description": "Tiles", "item_type": "G", "hs_code": "690721",
                    "quantity": "10", "unit_code": "H87", "unit_price": "50", "tax_category": "S" }] });
    let order = ceo.ok("POST", &format!("{base}/sales-orders"), Some(order)).await["id"].clone();
    let order = format!("{base}/sales-orders/{}", order.as_str().unwrap());
    ceo.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let deliver = |quantity: &str| Some(json!({ "deliver": true, "lines": [{ "line": 0, "quantity": quantity }] }));
    ceo.ok("POST", &format!("{order}/deliver"), deliver("4")).await;
    assert_eq!(costs(&mut ceo).await, is([(160, -160), (0, 0)]));
    let bill = ceo.ok("POST", &format!("{order}/invoice"), None).await["invoice_id"].clone();
    let bill = format!("{base}/invoices/{}", bill.as_str().unwrap());
    let mut draft = ceo.ok("GET", &bill, None).await;
    draft["lines"][0]["project_id"] = json!(b);
    ceo.ok("PUT", &bill, Some(draft)).await;
    ceo.ok("POST", &format!("{bill}/issue"), None).await;
    assert_eq!(costs(&mut ceo).await, is([(0, 0), (160, 40)]));
    ceo.ok("POST", &format!("{order}/deliver"), deliver("6")).await;
    assert_eq!(costs(&mut ceo).await, is([(240, -240), (160, 40)]));
}

/// Monday shows one hour at AED 200. Somebody corrects it to three hours with a description, then the sheet's cell is
/// cleared: refused, so AED 600.00 (3 × 200) stays to bill. A cell shown empty does not overwrite time entered since.
#[tokio::test]
async fn a_timesheet_cell_is_changed_only_as_it_was_shown() {
    let Some((_app, _db, mut ceo, base, customer)) = setup().await else { return };
    let pid = hourly(&mut ceo, &base, &customer, "Shop", "200").await;
    let other = hourly(&mut ceo, &base, &customer, "Office", "200").await;
    let (sheet, times) = (format!("{base}/timesheet"), format!("{base}/time-entries"));
    let time = json!({ "project_id": pid, "date": "2026-12-07", "minutes": 60 });
    let entry = ceo.ok("POST", &times, Some(time.clone())).await;
    let path = format!("{times}/{}", entry["id"].as_str().unwrap());
    let week = ceo.ok("GET", &format!("{sheet}?week=2026-12-07"), None).await;
    let shown = week["rows"][0]["cells"].clone();
    assert_eq!((&shown[0]["updated_at"], &shown[1]["updated_at"]), (&entry["updated_at"], &Value::Null));
    let cell = |day: usize, minutes: u32| {
        json!({ "project_id": pid, "date": shown[day]["date"], "minutes": minutes, "entries": shown[day]["entries"],
                "updated_at": shown[day]["updated_at"] })
    };

    let mut longer = time.clone();
    (longer["minutes"], longer["description"]) = (json!(180), json!("Fitting"));
    ceo.ok("PUT", &path, Some(longer)).await;
    for minutes in [0, 90] {
        let (status, e) = ceo.call("PUT", &sheet, Some(cell(0, minutes))).await;
        assert_eq!((status.as_u16(), e["error"].as_str()), (409, Some("time_changed")), "{e}");
    }
    let stale = format!("{path}?updated_at={}", entry["updated_at"].as_str().unwrap().replace('+', "%2B"));
    assert_eq!(ceo.call("DELETE", &stale, None).await.1["error"], "time_changed");
    let now = ceo.ok("GET", &path, None).await;
    assert_eq!((now["minutes"].as_u64(), now["description"].as_str()), (Some(180), Some("Fitting")));
    let project = ceo.ok("GET", &format!("{base}/projects/{pid}"), None).await;
    assert_eq!(project["figures"]["unbilled_time"], "600.00");

    // Tuesday was shown empty; an hour was entered since.
    let tuesday = json!({ "project_id": pid, "date": "2026-12-08", "minutes": 60 });
    ceo.ok("POST", &times, Some(tuesday)).await;
    assert_eq!(ceo.call("PUT", &sheet, Some(cell(1, 30))).await.1["error"], "time_changed");
    // As the sheet shows it now, the cell is cleared.
    let shown = ceo.ok("GET", &format!("{sheet}?week=2026-12-07"), None).await["rows"][0]["cells"][1].clone();
    let clear = json!({ "project_id": pid, "date": "2026-12-08", "minutes": 0, "entries": 1, "updated_at": shown["updated_at"] });
    let week = ceo.ok("PUT", &sheet, Some(clear)).await;
    assert_eq!(week["minutes"], 180);

    // Moved to another project, the entry is found by itself.
    let mut moved = time;
    (moved["project_id"], moved["minutes"]) = (json!(other), json!(90));
    ceo.ok("PUT", &path, Some(moved)).await;
    let found = ceo.ok("GET", &path, None).await;
    assert_eq!((&found["project_id"], found["project_name"].as_str()), (&json!(other), Some("Office")));
}

/// Ten tiles at 40 sold for 500 to project A, invoiced again to project B with a credit note between: B has the sale and its
/// cost, A neither, and the tiles left once.
#[tokio::test]
async fn a_re_issued_invoice_takes_the_cost_of_its_goods_along() {
    let Some((_, _db, mut ceo, base, customer)) = setup().await else { return };
    let a = hourly(&mut ceo, &base, &customer, "Bathroom", "200").await;
    let b = hourly(&mut ceo, &base, &customer, "Kitchen", "200").await;
    let tiles = json!({ "name": "Tiles", "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721",
                        "track_stock": true });
    let tiles = ceo.ok("POST", &format!("{base}/items"), Some(tiles)).await["id"].as_str().unwrap().to_string();
    let receipt = json!({ "kind": "receipt", "date": "2026-10-01", "quantity": "10", "unit_cost": "40" });
    ceo.ok("POST", &format!("{base}/items/{tiles}/movements"), Some(receipt)).await;
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-10-10", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "project_id": a, "item_id": tiles,
        "description": "Tiles", "item_type": "G", "hs_code": "690721", "quantity": "10", "unit_code": "H87",
        "unit_price": "50", "tax_category": "S" }] });
    let invoices = format!("{base}/invoices");
    let sale = ceo.ok("POST", &invoices, Some(sale)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{invoices}/{sale}/issue"), None).await;
    let mut copy = ceo.ok("POST", &format!("{invoices}/{sale}/reissue"), Some(json!({}))).await["draft"].clone();
    copy["lines"][0]["project_id"] = json!(b);
    let url = format!("{invoices}/{}", copy["id"].as_str().unwrap());
    ceo.ok("PUT", &url, Some(copy)).await;
    ceo.ok("POST", &format!("{url}/issue"), None).await;
    for (project, revenue, cost) in [(&a, 0, 0), (&b, 500, 400)] {
        let f = ceo.ok("GET", &format!("{base}/projects/{project}"), None).await["figures"].clone();
        assert_eq!((dec(&f["revenue"]), dec(&f["stock_cost"])), (revenue.into(), cost.into()), "{f}");
    }
}
