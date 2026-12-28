//! Access per function (FTA checklist 2.12): an owner restricts an accountant and an admin area by area,
//! the server enforces it on routes, exports, the trash, history, API tokens, MCP and the in-app agent, an
//! admin cannot restrict the owner, and every change is audited.
//! `DATABASE_URL_TEST=postgres://… cargo test --test access`.
mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, fake_ai, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, crypto};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn bearer(app: &axum::Router, token: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    req.headers_mut().insert("x-forwarded-for", common::random_ip().parse().unwrap());
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn mcp_call(app: &axum::Router, token: &str, tool: &str, args: Value) -> Value {
    let rpc =
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let (status, v) = bearer(app, token, "POST", "/mcp", Some(rpc)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["result"].clone()
}

fn restricted(r: (StatusCode, Value)) -> bool {
    r.0 == StatusCode::FORBIDDEN && r.1["error"] == "area_restricted"
}

#[tokio::test]
async fn access_per_area() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let (ai_url, seen) = fake_ai().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    cfg.ai_anthropic_url = ai_url;
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let ceo_email = format!("ceo-{run}@access.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let mut members = Vec::new();
    for (name, role) in [("Omar", "accountant"), ("Sara", "admin")] {
        let email = format!("{}-{run}@access.ae", name.to_lowercase());
        let invite =
            ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &email, pw).await;
        verify_email(&mut b, &inbox, &email).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        members.push(b);
    }
    let [mut omar, mut sara] = members.try_into().ok().unwrap();
    let list = ceo.ok("GET", &format!("{base}/members"), None).await;
    let uid = |name: &str| {
        list["members"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap()["user_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (ceo_id, omar_id, sara_id) = (uid("Aisha"), uid("Omar"), uid("Sara"));
    assert_eq!(list["members"][0]["access"], json!({}), "nobody is restricted by default");
    let access = |id: &str| format!("{base}/members/{id}/access");

    // Some records for the checks below.
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let customer_id = customer["id"].as_str().unwrap().to_string();
    let gone = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Walk-in", "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    ceo.ok("DELETE", &format!("{base}/customers/{}", gone["id"].as_str().unwrap()), None).await;
    ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Current", "opening_balance": "1000" })))
        .await;

    // --- The editor: defaults shown, restrict-only, validation ------------------------------------------
    let got = ceo.ok("GET", &access(&omar_id), None).await;
    assert_eq!((got["editable"].as_bool(), got["role"].as_str()), (Some(true), Some("accountant")));
    assert_eq!((got["defaults"]["payroll"].as_str(), got["defaults"]["bank"].as_str()), (Some("none"), Some("full")));
    let (status, err) =
        ceo.call("PUT", &access(&omar_id), Some(json!({ "access": { "nope": "view", "sales": "maybe" } }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        (err["fields"]["access.nope"].as_str(), err["fields"]["access.sales"].as_str()),
        (Some("invalid"), Some("invalid"))
    );
    let set = ceo
        .ok(
            "PUT",
            &access(&omar_id),
            // Payroll is already closed to an accountant and team is view only: neither is stored.
            Some(json!({ "access": { "sales": "none", "bank": "view", "payroll": "none", "team": "view", "tax": "full" } })),
        )
        .await;
    assert_eq!(set["access"], json!({ "sales": "none", "bank": "view" }));
    let set = ceo.ok("PUT", &access(&sara_id), Some(json!({ "access": { "payroll": "none", "team": "view" } }))).await;
    assert_eq!(set["access"], json!({ "payroll": "none", "team": "view" }));

    // Owners are never restricted, and an admin restricts neither the owner nor an admin (themselves included).
    let none = json!({ "access": { "sales": "none" } });
    assert_eq!(ceo.call("PUT", &access(&ceo_id), Some(none.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ceo.ok("GET", &access(&ceo_id), None).await["editable"], false);
    assert!(restricted(sara.call("PUT", &access(&omar_id), Some(none.clone())).await), "Sara's team area is view only");
    ceo.ok("PUT", &access(&sara_id), Some(json!({ "access": { "payroll": "none" } }))).await;
    assert_eq!(sara.call("PUT", &access(&ceo_id), Some(none.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(sara.call("PUT", &access(&sara_id), Some(none.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(omar.call("PUT", &access(&omar_id), Some(json!({ "access": {} }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(sara.ok("GET", &access(&omar_id), None).await["editable"], true);

    // The one grant, payroll totals: only for an accountant's or a viewer's payroll (owners and admins see
    // payroll already), and only from an owner or admin who manages that member.
    let totals = json!({ "access": { "payroll": "totals" } });
    let (status, err) = ceo.call("PUT", &access(&sara_id), Some(totals.clone())).await;
    assert_eq!((status, err["fields"]["access.payroll"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let (status, err) = ceo.call("PUT", &access(&omar_id), Some(json!({ "access": { "sales": "totals" } }))).await;
    assert_eq!((status, err["fields"]["access.sales"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    for target in [&ceo_id, &sara_id] {
        assert_eq!(sara.call("PUT", &access(target), Some(totals.clone())).await.0, StatusCode::FORBIDDEN);
    }
    assert_eq!(omar.call("PUT", &access(&omar_id), Some(totals.clone())).await.0, StatusCode::FORBIDDEN);

    // --- Matrix: the restricted accountant -----------------------------------------------------------
    let shell = omar.ok("GET", &base, None).await;
    assert_eq!(
        (shell["access"]["sales"].as_str(), shell["access"]["bank"].as_str(), shell["access"]["payroll"].as_str()),
        (Some("none"), Some("view"), Some("none"))
    );
    assert_eq!(shell["access"]["purchases"], "full");
    assert!(restricted(omar.call("GET", &format!("{base}/invoices"), None).await));
    assert!(restricted(omar.call("GET", &format!("{base}/customers/{customer_id}"), None).await));
    assert!(restricted(omar.call("POST", &format!("{base}/customers"), Some(json!({}))).await));
    assert_eq!(omar.call("GET", &format!("{base}/bank/accounts"), None).await.0, StatusCode::OK);
    let new_account = json!({ "name": "Savings", "opening_balance": "0" });
    assert!(restricted(omar.call("POST", &format!("{base}/bank/accounts"), Some(new_account.clone())).await));
    for path in ["payroll/runs", "employees"] {
        assert_eq!(omar.call("GET", &format!("{base}/{path}"), None).await.0, StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(omar.call("GET", &format!("{base}/expenses"), None).await.0, StatusCode::OK, "purchases untouched");
    // Exports, reports, history and the trash leak nothing from sales.
    for path in ["dashboard", "export/customers.csv", "custom-reports", "faf/check"] {
        assert!(restricted(omar.call("GET", &format!("{base}/{path}"), None).await), "{path}");
    }
    assert!(restricted(omar.call("GET", &format!("{base}/history/customers/{customer_id}"), None).await));
    assert!(restricted(omar.call("GET", &format!("{base}/customers/{customer_id}/timeline"), None).await));
    let trash = omar.ok("GET", &format!("{base}/trash"), None).await;
    assert!(trash.as_array().unwrap().iter().all(|t| t["type"] != "customer"), "{trash}");
    let trash = ceo.ok("GET", &format!("{base}/trash"), None).await;
    assert!(trash.as_array().unwrap().iter().any(|t| t["type"] == "customer"));
    let restore = format!("{base}/trash/customer/{}/restore", gone["id"].as_str().unwrap());
    assert!(restricted(omar.call("POST", &restore, None).await));
    assert_eq!(omar.ok("POST", &format!("{base}/automation/run"), None).await["skipped"], "access");

    // --- The restricted admin: no payroll, no whole-company copy ------------------------------------
    assert!(restricted(sara.call("GET", &format!("{base}/employees"), None).await));
    assert_eq!(ceo.call("GET", &format!("{base}/employees"), None).await.0, StatusCode::OK);
    assert!(restricted(sara.call("POST", &format!("{base}/export"), Some(json!({}))).await));
    assert_eq!(sara.call("GET", &format!("{base}/invoices"), None).await.0, StatusCode::OK);
    assert_eq!(sara.call("GET", &format!("{base}/dashboard"), None).await.0, StatusCode::OK);
    // Closed payroll pages are no restriction for automation, which never touches payroll.
    assert_ne!(sara.ok("POST", &format!("{base}/automation/run"), None).await["skipped"], "access");

    // --- API tokens, MCP and the in-app agent act with the member's access ---------------------------
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = omar
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Claude", "scope": "full", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(restricted(bearer(&app, &token, "GET", &format!("{base}/invoices"), None).await));
    assert_eq!(bearer(&app, &token, "GET", &format!("{base}/bank/accounts"), None).await.0, StatusCode::OK);
    assert!(restricted(bearer(&app, &token, "POST", &format!("{base}/bank/accounts"), Some(new_account)).await));
    let r = mcp_call(&app, &token, "list_invoices", json!({})).await;
    assert_eq!(r["isError"], true, "{r}");
    assert!(r["content"][0]["text"].as_str().unwrap().contains("access"), "{r}");
    let r = mcp_call(&app, &token, "create_bank_rule", json!({ "pattern": "DEWA", "category": "utilities" })).await;
    assert!(r["content"][0]["text"].as_str().unwrap().contains("access"), "{r}");
    assert_eq!(mcp_call(&app, &token, "list_bank_accounts", json!({})).await["isError"], false);
    assert_eq!(mcp_call(&app, &token, "list_expenses", json!({})).await["isError"], false);

    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    omar.ok("POST", &format!("{base}/chats"), Some(json!({ "message": "What can you do?" }))).await;
    let offered: Vec<String> = {
        let seen = seen.lock().unwrap();
        let body = &seen.last().unwrap().1;
        body["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    };
    for tool in ["list_bank_accounts", "list_expenses", "create_expense"] {
        assert!(offered.iter().any(|t| t == tool), "{tool} should be offered: {offered:?}");
    }
    for tool in ["list_invoices", "create_invoice_draft", "search_customers", "create_bank_rule", "get_dashboard"] {
        assert!(!offered.iter().any(|t| t == tool), "{tool} must not be offered: {offered:?}");
    }

    // --- Audited with identifiers only; lifting a restriction applies to the next request -------------
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let change = audit.as_array().unwrap().iter().find(|a| a["action"] == "member.access_changed").unwrap().clone();
    assert_eq!(change["details"]["user_id"], json!(sara_id), "newest first: Sara's last change");
    assert_eq!(change["details"]["access"], json!({ "payroll": "none" }));
    assert!(!change["details"].to_string().contains("Sara") && !change["details"].to_string().contains('@'));
    ceo.ok("PUT", &access(&omar_id), Some(json!({ "access": {} }))).await;
    assert_eq!(omar.call("GET", &format!("{base}/invoices"), None).await.0, StatusCode::OK);
    assert_eq!(bearer(&app, &token, "GET", &format!("{base}/invoices"), None).await.0, StatusCode::OK);
    assert_eq!(omar.ok("GET", &base, None).await["access"]["sales"], "full");
    // A rule books income on its own from then on: which VAT treatment it has is asked, never assumed.
    let rule = |vat: Value| json!({ "contains": "INTEREST", "direction": "in", "account": "4150", "vat": vat });
    let r = mcp_call(&app, &token, "create_bank_rule", rule(Value::Null)).await;
    assert_eq!((&r["isError"], &r["structuredContent"]["fields"]["vat"]), (&json!(true), &json!("required")), "{r}");
    let r = mcp_call(&app, &token, "create_bank_rule", rule(json!("exempt"))).await;
    assert_eq!((&r["isError"], &r["structuredContent"]["vat"]), (&json!(false), &json!("exempt")), "{r}");

    // Granted payroll totals (sales closed with it), the accountant is restricted only by sales: the payroll
    // pages stay closed by the role, and the grant is audited with identifiers only.
    let both = json!({ "access": { "payroll": "totals", "sales": "none" } });
    assert_eq!(
        ceo.ok("PUT", &access(&omar_id), Some(both)).await["access"],
        json!({ "payroll": "totals", "sales": "none" })
    );
    assert!(restricted(omar.call("GET", &format!("{base}/invoices"), None).await));
    // The grant alone restricts nothing: automation runs, custom reports open, the menu keeps payroll closed.
    assert_eq!(ceo.ok("PUT", &access(&omar_id), Some(totals)).await["access"], json!({ "payroll": "totals" }));
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let change = audit.as_array().unwrap().iter().find(|a| a["action"] == "member.access_changed").unwrap().clone();
    assert_eq!(
        (&change["details"]["user_id"], &change["details"]["access"]),
        (&json!(omar_id), &json!({ "payroll": "totals" }))
    );
    assert_ne!(omar.ok("POST", &format!("{base}/automation/run"), None).await["skipped"], "access");
    assert_eq!(omar.call("GET", &format!("{base}/custom-reports"), None).await.0, StatusCode::OK);
    assert_eq!(omar.ok("GET", &base, None).await["access"]["payroll"], "none");
    for path in ["payroll/runs", "employees"] {
        let (status, err) = omar.call("GET", &format!("{base}/{path}"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{path}");
    }

    // The income in the books behind the e-invoicing phase is the accounting area's (mandate.rs `profile_json`).
    ceo.ok("PUT", &access(&omar_id), Some(json!({ "access": { "accounting": "none" } }))).await;
    let phase = omar.ok("GET", &format!("{base}/einvoicing/profile"), None).await;
    assert!(phase["scope"]["revenue"].is_null() && phase["scope"]["phase"] == "standard", "{phase}");
    let phase = ceo.ok("GET", &format!("{base}/einvoicing/profile"), None).await;
    assert_eq!(phase["scope"]["revenue"]["source"], "books", "{phase}");

    // --- Records of another area, read or written through this one ----------------------------------
    let set = |limits: Value| json!({ "access": limits });
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "team": "none", "purchases": "view" })))).await;
    // Without the team area the member list is names for pickers, nothing more.
    let names = omar.ok("GET", &format!("{base}/members"), None).await;
    assert!(names["members"].as_array().unwrap().iter().all(|m| m.as_object().unwrap().len() == 2), "{names}");
    assert!(!names.to_string().contains('@'), "{names}");
    assert!(ceo.ok("GET", &format!("{base}/members"), None).await.to_string().contains('@'));

    // A self-billed invoice is a purchase: reading it needs the purchases area, changing it full access.
    let supplier = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Copper", "legal_name": "Copper LLC", "trn": "100765432100003", "allow_duplicate": true,
                         "self_billing_agreed": "2026-01-01",
                         "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let self_billed = json!({ "kind": "self_billed", "customer_id": supplier["id"], "issue_date": "2026-06-01",
        "payment_means": "42", "lines": [{ "description": "Scrap collection", "item_type": "S", "quantity": "1",
                                           "unit_price": "1000", "tax_category": "S" }] });
    let sb = ceo.ok("POST", &format!("{base}/invoices"), Some(self_billed.clone())).await;
    let sb_path = format!("{base}/invoices/{}", sb["id"].as_str().unwrap());
    assert_eq!(omar.call("GET", &sb_path, None).await.0, StatusCode::OK);
    assert_eq!(omar.call("GET", &format!("{base}/invoices?kind=self_billed"), None).await.0, StatusCode::OK);
    assert!(restricted(omar.call("POST", &format!("{base}/invoices"), Some(self_billed.clone())).await));
    assert!(restricted(omar.call("PUT", &sb_path, Some(self_billed.clone())).await));
    assert!(restricted(omar.call("POST", &format!("{sb_path}/issue"), None).await));
    assert!(restricted(omar.call("POST", &format!("{sb_path}/credit-note"), None).await));
    assert!(restricted(omar.call("DELETE", &sb_path, None).await));

    // Reconciling a bank line writes the documents it links: an expense needs purchases, an invoice sales.
    let account = ceo.ok("GET", &format!("{base}/bank/accounts"), None).await["accounts"][0]["id"].clone();
    let statement = "Transaction Date;Description;Ref No.;Debit;Credit\n\
                     15/11/2026;CAREEM RIDES;Q1;52.50;\n16/11/2026;TRANSFER FROM CLIENT;Q2;;105.00\n";
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", account.as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "statement" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?status=unmatched"), None).await;
    let line = |r: &str| {
        let items = lines["items"].as_array().unwrap();
        format!(
            "{base}/bank/transactions/{}",
            items.iter().find(|t| t["reference"] == r).unwrap()["id"].as_str().unwrap()
        )
    };
    let rides = json!({ "date": "2026-11-15", "supplier_name": "Careem", "description": "Rides", "category": "travel",
                        "currency": "AED", "net_amount": "50", "vat_amount": "2.50", "treatment": "standard" });
    assert!(restricted(omar.call("POST", &format!("{}/expense", line("Q1")), Some(rides.clone())).await));
    let invoice = json!({ "kind": "invoice", "customer_id": customer_id, "issue_date": "2026-11-10", "currency": "AED",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_price": "100", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice)).await;
    let inv_id = inv["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv_id}/issue"), None).await;
    // Suggestions list open invoices only to sales, expenses only to purchases (view is enough).
    ceo.ok("POST", &format!("{base}/expenses"), Some(rides)).await;
    let suggested = async |b: &mut Browser, r: &str| {
        let s = b.ok("GET", &format!("{}/suggestions", line(r)), None).await;
        s.as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "sales": "none", "purchases": "none" })))).await;
    assert_eq!((suggested(&mut omar, "Q1").await, suggested(&mut omar, "Q2").await), (vec![], vec![]));
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "sales": "view", "purchases": "view" })))).await;
    assert_eq!(
        (suggested(&mut omar, "Q1").await, suggested(&mut omar, "Q2").await),
        (vec!["expense".into()], vec!["invoice".into()])
    );
    let pay = json!({ "links": [{ "kind": "invoice", "id": inv_id }] });
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "sales": "view" })))).await;
    assert!(restricted(omar.call("POST", &format!("{}/match", line("Q2")), Some(pay.clone())).await));
    assert_eq!(ceo.ok("POST", &format!("{}/match", line("Q2")), Some(pay)).await["status"], "matched");
    assert!(restricted(omar.call("POST", &format!("{}/reset", line("Q2")), None).await), "the payment stays");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{inv_id}"), None).await["payment_status"], "paid");
    // A marketplace payout is a sales record too: suggested with a view of sales, matched or undone with full.
    let settlement = json!({ "marketplace": "amazon", "reference": "AMZ-ACCESS",
        "rows": [{ "date": "2026-11-01", "kind": "sale", "amount": "210.00" }],
        "payouts": [{ "date": "2026-11-17", "amount": "210.00" }] });
    let s = ceo.ok("POST", &format!("{base}/marketplaces/import"), Some(settlement)).await;
    let payout = json!({ "links": [{ "kind": "payout", "id": s["settlement"]["payouts"][0]["id"] }] });
    let statement = "Transaction Date;Description;Ref No.;Debit;Credit\n17/11/2026;AMAZON PAYOUT;Q3;;210.00\n";
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", account.as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "payout" })),
    )
    .await;
    let open = ceo.ok("GET", &format!("{base}/bank/transactions?status=unmatched"), None).await;
    let q3 = open["items"].as_array().unwrap().iter().find(|t| t["reference"] == "Q3").unwrap()["id"].clone();
    let q3 = format!("{base}/bank/transactions/{}", q3.as_str().unwrap());
    let kinds = async |b: &mut Browser| {
        let s = b.ok("GET", &format!("{q3}/suggestions"), None).await;
        s.as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "sales": "none" })))).await;
    assert_eq!(kinds(&mut omar).await, Vec::<String>::new());
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "sales": "view" })))).await;
    assert_eq!(kinds(&mut omar).await, ["payout"]);
    assert!(restricted(omar.call("POST", &format!("{q3}/match"), Some(payout.clone())).await));
    assert_eq!(ceo.ok("POST", &format!("{q3}/match"), Some(payout)).await["account"], "1160");
    assert!(restricted(omar.call("POST", &format!("{q3}/reset"), None).await), "the payout stays matched");
    let elsewhere = json!({ "account": "7100" });
    assert!(restricted(omar.call("POST", &format!("{q3}/categorise"), Some(elsewhere)).await));
    let all = ceo.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let now = all["items"].as_array().unwrap().iter().find(|t| t["reference"] == "Q3").unwrap().clone();
    assert_eq!((&now["account"], &now["status"]), (&json!("1160"), &json!("categorised")), "{now}");

    // A project shows its invoices, expenses and profit: it needs sales and purchases; time tracking does not.
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "sales": "none" })))).await;
    assert!(restricted(omar.call("GET", &format!("{base}/projects"), None).await));
    assert_eq!(omar.call("GET", &format!("{base}/time-entries"), None).await.0, StatusCode::OK);

    // With purchases closed, a self-billed invoice is closed too, while sales stay open.
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "purchases": "none" })))).await;
    assert!(restricted(omar.call("GET", &sb_path, None).await));
    assert!(restricted(omar.call("GET", &format!("{base}/invoices?kind=self_billed"), None).await));
    assert_eq!(omar.call("GET", &format!("{base}/invoices"), None).await.0, StatusCode::OK);
    // ...and so are its amendments and, once trashed, its name and its restore.
    let sb_id = sb["id"].as_str().unwrap();
    let mut edited = ceo.ok("GET", &sb_path, None).await;
    edited["lines"][0]["description"] = json!("Scrap and cable collection");
    ceo.ok("PUT", &sb_path, Some(edited)).await;
    let history = format!("{base}/history/invoices/{sb_id}");
    assert_eq!(ceo.ok("GET", &history, None).await.as_array().unwrap().len(), 1);
    assert!(restricted(omar.call("GET", &history, None).await));
    assert_eq!(omar.call("GET", &format!("{base}/history/invoices/{inv_id}"), None).await.0, StatusCode::OK);
    // The amendments of a period across records list it only for an admin who reaches purchases.
    let amendments = format!("{base}/audit/amendments?kind=invoices");
    assert!(ceo.ok("GET", &amendments, None).await.to_string().contains(sb_id));
    ceo.ok("PUT", &access(&sara_id), Some(set(json!({ "payroll": "none", "purchases": "none" })))).await;
    let listed = sara.ok("GET", &amendments, None).await;
    assert!(!listed.to_string().contains(sb_id), "{listed}");
    let (status, file) = sara.call("GET", &format!("{amendments}&format=json"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!file.to_string().contains(sb_id), "nor in its export: {file}");
    ceo.ok("DELETE", &sb_path, None).await;
    assert!(ceo.ok("GET", &format!("{base}/trash"), None).await.to_string().contains(sb_id));
    let trash = omar.ok("GET", &format!("{base}/trash"), None).await;
    assert!(!trash.to_string().contains(sb_id) && !trash.as_array().unwrap().is_empty(), "{trash}");
    assert!(restricted(omar.call("POST", &format!("{base}/trash/invoice/{sb_id}/restore"), None).await));

    // An invoice line that sells a fixed asset (or a credit note that brings it back) changes the register: beyond the
    // sales area it needs full Accounting access, on saving, issuing and drafting the credit note.
    let assets = format!("{base}/ledger/fixed-assets");
    let van = json!({ "name": "Delivery van", "acquired": "2026-01-10", "cost": "60000", "useful_life_months": 60, "paid_from": "1010" });
    let van = ceo.ok("POST", &assets, Some(van)).await["id"].clone();
    let sale = json!({ "kind": "invoice", "customer_id": customer_id, "issue_date": "2026-11-20", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Sale of fixed asset: Delivery van", "item_type": "G", "hs_code": "870421", "quantity": "1",
                    "unit_code": "H87", "unit_price": "50000", "tax_category": "S", "asset_id": van }] });
    for accounting in ["none", "view"] {
        ceo.ok("PUT", &access(&omar_id), Some(set(json!({ "accounting": accounting })))).await;
        assert!(restricted(omar.call("POST", &format!("{base}/invoices"), Some(sale.clone())).await), "{accounting}");
    }
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(sale.clone())).await;
    let draft_path = format!("{base}/invoices/{}", draft["id"].as_str().unwrap());
    assert!(restricted(omar.call("PUT", &draft_path, Some(sale.clone())).await));
    assert!(restricted(omar.call("POST", &format!("{draft_path}/issue"), None).await));
    ceo.ok("POST", &format!("{draft_path}/issue"), None).await;
    assert!(restricted(omar.call("POST", &format!("{draft_path}/credit-note"), None).await));
    let listed = ceo.ok("GET", &assets, None).await;
    assert!(listed.as_array().unwrap().iter().any(|a| a["id"] == van && a["sale"].is_object()), "sold by the owner");
    // Without an asset line the same member sells as before; with full Accounting access it may sell assets too.
    let plain = json!({ "kind": "invoice", "customer_id": customer_id, "issue_date": "2026-11-21", "currency": "AED",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_price": "100", "tax_category": "S" }] });
    assert_eq!(omar.call("POST", &format!("{base}/invoices"), Some(plain)).await.0, StatusCode::CREATED);
    ceo.ok("PUT", &access(&omar_id), Some(set(json!({})))).await;
    let cn = omar.ok("POST", &format!("{draft_path}/credit-note"), None).await;
    assert_eq!(cn["lines"][0]["asset_id"], van);

    // A token granted another company needs the settings area there too, as creating one there does.
    let profile = json!({ "legal_name": "Falcon Two LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2",
        "legal_id_authority": "DET", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let other = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"].clone();
    let other_base = format!("/api/companies/{}", other.as_str().unwrap());
    let invite = ceo
        .ok(
            "POST",
            &format!("{other_base}/invitations"),
            Some(json!({ "email": format!("omar-{run}@access.ae"), "role": "accountant" })),
        )
        .await;
    omar.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    ceo.ok("PUT", &format!("{other_base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &format!("{other_base}/members/{omar_id}/access"), Some(set(json!({ "settings": "none" })))).await;
    let both = json!({ "name": "Both", "scope": "read", "company_ids": [cid, other] });
    assert!(restricted(omar.call("POST", &format!("{base}/tokens"), Some(both)).await));
}

/// B046: the records whose changes move money or decide who approves keep a sealed history, with the previous and the
/// new values: employees (pay and bank details, read only by members who reach payroll), bank rules (made and deleted),
/// the approval thresholds of purchases and of supplier payments, recurring invoices and draft purchase orders.
#[tokio::test]
async fn history_of_money_records() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("hist-{run}@access.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100765432100003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("acc-{run}@access.ae"), "role": "accountant" })),
        )
        .await;
    let mut acc = Browser::new(&app);
    acc.register("Accountant", &format!("acc-{run}@access.ae"), "correct horse battery staple").await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let changes = |h: &Value, i: usize| -> Vec<(String, Value, Value)> {
        h[i]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["field"].as_str().unwrap().into(), c["old"].clone(), c["new"].clone()))
            .collect()
    };
    let has =
        |h: &Value, i: usize, field: &str, old: Value, new: Value| changes(h, i).contains(&(field.into(), old, new));

    // An employee's salary and IBAN: old and new values, for payroll's members only.
    let mut emp = json!({ "name": "Ravi Kumar", "person_id": "12345678", "nationality": "IN", "designation": "Engineer",
                          "joining_date": "2025-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
                          "basic": "6000", "housing": "2000", "transport": "500", "other_allowances": "0" });
    let eid = ceo.ok("POST", &format!("{base}/employees"), Some(emp.clone())).await["id"].as_str().unwrap().to_string();
    (emp["basic"], emp["iban"]) = (json!("6500"), json!("AE950210000000693123456"));
    ceo.ok("PUT", &format!("{base}/employees/{eid}"), Some(emp)).await;
    let h = ceo.ok("GET", &format!("{base}/history/employees/{eid}"), None).await;
    assert!(has(&h, 0, "basic", json!("6000"), json!("6500")), "{h}");
    assert!(has(&h, 0, "iban", json!("AE070331234567890123456"), json!("AE950210000000693123456")), "{h}");
    let (status, body) = acc.call("GET", &format!("{base}/history/employees/{eid}"), None).await;
    assert!(restricted((status, body)), "an accountant never reads pay");
    let sealed: Vec<Vec<u8>> = sqlx::query_scalar("SELECT data FROM revisions WHERE record_id = $1::uuid")
        .bind(&eid)
        .fetch_all(&db)
        .await
        .unwrap();
    assert!(!sealed.is_empty() && sealed.iter().all(|d| !String::from_utf8_lossy(d).contains("6500")), "sealed");
    // HR changes the WPS person ID through People: kept in the same history.
    let mut person = ceo.ok("GET", &format!("{base}/people/{eid}"), None).await;
    person["person_id"] = json!("87654321");
    ceo.ok("PUT", &format!("{base}/people/{eid}"), Some(person)).await;
    let h = ceo.ok("GET", &format!("{base}/history/employees/{eid}"), None).await;
    assert!(has(&h, 0, "person_id", json!("12345678"), json!("87654321")), "{h}");

    // A bank rule that books lines on its own: who made it and what it was, kept after it is deleted.
    let rule = json!({ "contains": "DEWA", "direction": "out", "account": "6100", "auto": true });
    let rid = acc.ok("POST", &format!("{base}/bank/rules"), Some(rule)).await["id"].as_str().unwrap().to_string();
    acc.ok("DELETE", &format!("{base}/bank/rules/{rid}"), None).await;
    let h = acc.ok("GET", &format!("{base}/history/bank_rules/{rid}"), None).await;
    assert_eq!(h.as_array().unwrap().len(), 2, "made, then deleted: {h}");
    assert!(
        has(&h, 0, "contains", json!("DEWA"), Value::Null) && has(&h, 1, "account", Value::Null, json!("6100")),
        "{h}"
    );

    // Approval thresholds of purchases and of supplier payments.
    let approvals = format!("{base}/expense-approvals/settings");
    let saved = ceo.ok("PUT", &approvals, Some(json!({ "enabled": true, "threshold_aed": "5000" }))).await;
    ceo.ok(
        "PUT",
        &approvals,
        Some(json!({ "enabled": true, "threshold_aed": "50000", "updated_at": saved["updated_at"] })),
    )
    .await;
    let h = ceo.ok("GET", &format!("{base}/history/purchasing_settings/{cid}"), None).await;
    assert!(has(&h, 0, "threshold_aed", json!("5000"), json!("50000")), "{h}");
    let payments = format!("{base}/payment-batches/settings");
    ceo.ok("PUT", &payments, Some(json!({ "approval_threshold_aed": "1000" }))).await;
    ceo.ok("PUT", &payments, Some(json!({ "approval_threshold_aed": "9000" }))).await;
    let h = ceo.ok("GET", &format!("{base}/history/payment_batch_settings/{cid}"), None).await;
    assert!(has(&h, 0, "approval_threshold_aed", json!("1000"), json!("9000")), "{h}");

    // A recurring invoice's template, and a draft purchase order's lines.
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100222333444003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .clone();
    let template = |price: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1",
                "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })
    };
    let schedule =
        |price: &str| json!({ "template": template(price), "frequency": "monthly", "start_date": "2027-01-01" });
    let rec =
        acc.ok("POST", &format!("{base}/recurring"), Some(schedule("500"))).await["id"].as_str().unwrap().to_string();
    acc.ok("PUT", &format!("{base}/recurring/{rec}"), Some(schedule("750"))).await;
    let h = acc.ok("GET", &format!("{base}/history/recurring/{rec}"), None).await;
    assert!(changes(&h, 0).iter().any(|(f, _, n)| f == "template.lines.0.unit_price" && n == "750"), "{h}");
    let order = |lines: Value| json!({ "supplier": { "name": "Seat Co", "trn": "100222333444003" }, "issue_date": "2026-12-01", "currency": "AED", "lines": lines });
    let line = |d: &str, q: &str| json!({ "description": d, "quantity": q, "unit_code": "C62", "unit_price": "100", "tax_category": "S" });
    let po = acc.ok("POST", &format!("{base}/purchase-orders"), Some(order(json!([line("Chairs", "2")])))).await;
    let po = po["id"].as_str().unwrap().to_string();
    acc.ok(
        "PUT",
        &format!("{base}/purchase-orders/{po}"),
        Some(order(json!([line("Chairs", "3"), line("Desks", "1")]))),
    )
    .await;
    let h = acc.ok("GET", &format!("{base}/history/purchase_orders/{po}"), None).await;
    let fields: Vec<String> = changes(&h, 0).into_iter().map(|(f, ..)| f).collect();
    assert!(
        fields.iter().any(|f| f.ends_with("lines.0.quantity"))
            && fields.iter().any(|f| f.ends_with("lines.1.description")),
        "{h}"
    );
    // A sales order's lines (what credit control holds), and a draft payroll run's variable pay (payroll's members only).
    let so = acc.ok("POST", &format!("{base}/sales-orders"), Some(template("500"))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    acc.ok("PUT", &format!("{base}/sales-orders/{so}"), Some(template("650"))).await;
    let h = acc.ok("GET", &format!("{base}/history/sales_orders/{so}"), None).await;
    assert!(has(&h, 0, "lines.0.unit_price", json!("500"), json!("650")), "{h}");
    let pr = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let pr = pr["id"].as_str().unwrap().to_string();
    let pay = |variable: &str| json!({ "lines": [{ "employee_id": eid, "variable": variable }] });
    ceo.ok("PUT", &format!("{base}/payroll/runs/{pr}"), Some(pay("300"))).await;
    let h = ceo.ok("GET", &format!("{base}/history/payroll_runs/{pr}"), None).await;
    assert!(has(&h, 0, "lines.0.variable", json!("0"), json!("300")), "{h}");
    let (status, body) = acc.call("GET", &format!("{base}/history/payroll_runs/{pr}"), None).await;
    assert!(restricted((status, body)), "an accountant never reads pay");
    // The company's amendments list them all for an admin, by kind.
    let all = ceo.ok("GET", &format!("{base}/audit/amendments?kind=bank_rules"), None).await;
    assert_eq!(all.as_array().unwrap().len(), 2, "{all}");
}

/// B161: an auditor (an accountant who only reads) for a time: invited with an end date, reads the books, the FAF, the
/// returns, the audit log and its export, the amendments and the integrity check, changes nothing, every read audited;
/// at the end date the membership is gone and the company key rotates at the owner's next visit.
#[tokio::test]
async fn auditors_read_only_until_their_end_date() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@audit.ae"), pw).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let today = fiscenvo::invoices::today();
    let day = |n: i64| (today + time::Duration::days(n)).to_string();
    let email = format!("auditor-{run}@kpmg.example");
    let invite = |body: Value| (format!("{base}/invitations"), body);

    // The invitation: an accountant, with an end date from today to five years out.
    let cases = [
        (json!({ "email": email, "role": "viewer", "auditor": true, "valid_until": day(30) }), "role", "invalid"),
        (json!({ "email": email, "role": "accountant", "auditor": true }), "valid_until", "required"),
        (
            json!({ "email": email, "role": "accountant", "auditor": true, "valid_until": day(-1) }),
            "valid_until",
            "out_of_range",
        ),
        (
            json!({ "email": email, "role": "accountant", "auditor": true, "valid_until": day(5 * 366 + 1) }),
            "valid_until",
            "out_of_range",
        ),
        (json!({ "email": email, "role": "accountant", "valid_until": "31/12/2026" }), "valid_until", "invalid_date"),
    ];
    for (body, field, code) in cases {
        let (path, body) = invite(body);
        let (status, err) = ceo.call("POST", &path, Some(body.clone())).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{body}");
    }
    let (path, body) = invite(json!({ "email": email, "role": "accountant", "auditor": true, "valid_until": day(0) }));
    let inv = ceo.ok("POST", &path, Some(body)).await;
    assert_eq!(
        (inv["invitation"]["auditor"].as_bool(), inv["invitation"]["role"].as_str()),
        (Some(true), Some("accountant"))
    );
    // Valid through the end of its last day, UAE time.
    let end = time::OffsetDateTime::parse(
        inv["invitation"]["valid_until"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert_eq!(
        end.to_offset(time::macros::offset!(+4)),
        today.next_day().unwrap().midnight().assume_offset(time::macros::offset!(+4))
    );
    let mut auditor = Browser::new(&app);
    auditor.register("Kareem", &email, pw).await;
    auditor.ok("POST", "/api/invitations/accept", Some(json!({ "token": inv["token"] }))).await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let me = members["members"].as_array().unwrap().iter().find(|m| m["name"] == "Kareem").unwrap().clone();
    assert_eq!((me["auditor"].as_bool(), me["valid_until"].is_string()), (Some(true), true));
    let uid = me["user_id"].as_str().unwrap().to_string();

    // The audit takes longer: the last day moves, for a member the same way; an auditor's cannot be lifted.
    let until = format!("{base}/members/{uid}/until");
    let moved = ceo.ok("PUT", &until, Some(json!({ "valid_until": day(20) }))).await;
    let ends = (today + time::Duration::days(21)).midnight().assume_offset(time::macros::offset!(+4));
    let parse = |v: &Value| {
        time::OffsetDateTime::parse(v.as_str().unwrap(), &time::format_description::well_known::Rfc3339).unwrap()
    };
    assert_eq!(parse(&moved["valid_until"]), ends);
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let list = members["members"].as_array().unwrap();
    assert_eq!(parse(&list.iter().find(|m| m["user_id"] == uid.as_str()).unwrap()["valid_until"]), ends);
    for (body, code) in [
        (json!({}), "required"),
        (json!({ "valid_until": day(-1) }), "out_of_range"),
        (json!({ "valid_until": "soon" }), "invalid_date"),
    ] {
        let (status, err) = ceo.call("PUT", &until, Some(body)).await;
        assert_eq!((status, &err["fields"]["valid_until"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!(code)), "{err}");
    }
    let owner = list.iter().find(|m| m["role"] == "owner").unwrap()["user_id"].as_str().unwrap();
    let own = format!("{base}/members/{owner}/until");
    assert_eq!(ceo.call("PUT", &own, Some(json!({ "valid_until": day(5) }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(auditor.call("PUT", &until, Some(json!({ "valid_until": day(30) }))).await.0, StatusCode::FORBIDDEN);

    // Reads: the books, the FAF, the returns, the audit log, its export, the amendments, the integrity check.
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    for path in [
        "invoices",
        "ledger/reports/trial-balance?as_of=2026-12-31",
        "faf/check?from=2026-01-01&to=2026-12-31",
        "filings",
        "filings/vat/2026-10-01",
        "audit",
        "audit/export?format=csv",
        "audit/amendments",
        "integrity",
    ] {
        let (status, out) = auditor.call("GET", &format!("{base}/{path}"), None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {out}");
    }
    // Checking a return file stores nothing: it is a read.
    let (status, _) = auditor
        .call("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": "data:text/csv;base64,YQ==" })))
        .await;
    assert_eq!(status, StatusCode::OK);
    // Nothing else: no write of any kind, whatever the area.
    let member = format!("members/{uid}");
    for (method, path) in [
        ("POST", "customers"),
        ("PUT", "tax-settings"),
        ("POST", "automation/run"),
        ("POST", "filings/vat/2026-10-01/approve"),
        ("DELETE", member.as_str()),
        ("POST", "chats"),
    ] {
        let (status, err) = auditor.call(method, &format!("{base}/{path}"), Some(json!({}))).await;
        assert_eq!(
            (status, err["error"].as_str()),
            (StatusCode::FORBIDDEN, Some("auditor_read_only")),
            "{method} {path}"
        );
    }
    // Each read is in the owner's audit log.
    let audit_reads: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND user_id = $2::uuid AND action = 'auditor.read'",
    )
    .bind(&cid)
    .bind(&uid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(audit_reads >= 10, "each read is in the owner's audit log: {audit_reads}");
    // The practice view shows this company's figures too: a read like the others.
    auditor.ok("GET", "/api/practice", None).await;
    auditor.ok("GET", "/api/practice/board", None).await;
    let owners_view = ceo.ok("GET", &format!("{base}/audit?action=auditor.read"), None).await;
    for path in ["/api/practice", "/api/practice/board"] {
        let logged = owners_view.as_array().unwrap().iter().filter(|e| e["details"]["path"] == path).count();
        assert_eq!(logged, 1, "{path}");
    }
    assert!(
        owners_view
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["details"]["path"].as_str().is_some_and(|p| p.ends_with("/integrity")))
    );
    // The review badge on every page change is a count: no record, so not logged as a read.
    assert_eq!(auditor.ok("GET", &format!("{base}/review/count"), None).await["open"], 0);
    let badge: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = 'auditor.read' \
         AND details->>'path' LIKE '%/review%'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(badge, 0);
    // Nor through an automation rule saved before they became an auditor: it acts as its saver, and they change nothing.
    let rule = json!({ "name": "Call new customers", "object": "customer", "event": "created",
                       "actions": [{ "kind": "task", "text": "Call {name}", "days": 1 }] });
    let rule =
        ceo.ok("POST", &format!("{base}/automation-rules"), Some(rule)).await["id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE automation_rules SET created_by = $2::uuid WHERE id = $1::uuid")
        .bind(&rule)
        .bind(&uid)
        .execute(&db)
        .await
        .unwrap();
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let runs = ceo.ok("GET", &format!("{base}/automation-rules/{rule}"), None).await["runs"].clone();
    assert_eq!(
        (runs[0]["status"].as_str(), runs[0]["error"].as_str()),
        (Some("skipped"), Some("owner_access")),
        "{runs}"
    );

    // The end date passes: the next request finds the membership ended and gone.
    sqlx::query("UPDATE memberships SET valid_until = now() - interval '1 second' WHERE company_id = $1::uuid AND user_id = $2::uuid")
        .bind(&cid)
        .bind(&uid)
        .execute(&db)
        .await
        .unwrap();
    let (status, err) = auditor.call("GET", &format!("{base}/invoices"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("membership_expired")));
    assert_eq!(
        auditor.call("GET", &format!("{base}/invoices"), None).await.0,
        StatusCode::NOT_FOUND,
        "no longer a member"
    );
    let (gone, rotate): (bool, bool) = sqlx::query_as(
        "SELECT NOT EXISTS (SELECT 1 FROM memberships WHERE company_id = $1::uuid AND user_id = $2::uuid), rotate_requested \
         FROM companies WHERE id = $1::uuid",
    )
    .bind(&cid)
    .bind(&uid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(gone && rotate);
    // The owner's next visit rotates the company key, as after a revocation.
    assert_eq!(ceo.ok("POST", &format!("{base}/automation/run"), None).await["rotated"], true);
    let expired = ceo.ok("GET", &format!("{base}/audit?action=member.expired"), None).await;
    assert_eq!(expired.as_array().unwrap().len(), 1);

    // Housekeeping ends the memberships no request touched.
    let mate = format!("temp-{run}@audit.ae");
    let (path, body) = invite(json!({ "email": mate, "role": "viewer", "valid_until": day(1) }));
    let inv = ceo.ok("POST", &path, Some(body)).await;
    let mut temp = Browser::new(&app);
    temp.register("Temp", &mate, pw).await;
    temp.ok("POST", "/api/invitations/accept", Some(json!({ "token": inv["token"] }))).await;
    assert_eq!(temp.call("GET", &format!("{base}/invoices"), None).await.0, StatusCode::OK, "until tomorrow's end");
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let uid = members["members"].as_array().unwrap().iter().find(|m| m["name"] == "Temp").unwrap()["user_id"].clone();
    let until = format!("{base}/members/{}/until", uid.as_str().unwrap());
    assert_eq!(ceo.ok("PUT", &until, Some(json!({}))).await["valid_until"], Value::Null, "until revoked");
    ceo.ok("PUT", &until, Some(json!({ "valid_until": day(1) }))).await;
    sqlx::query("UPDATE memberships SET valid_until = now() - interval '1 second' WHERE company_id = $1::uuid AND valid_until IS NOT NULL")
        .bind(&cid)
        .execute(&db)
        .await
        .unwrap();
    assert!(fiscenvo::team::expire(&db, None).await.unwrap() >= 1);
    assert_eq!(temp.call("GET", &format!("{base}/invoices"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(ceo.call("PUT", &until, Some(json!({}))).await.0, StatusCode::NOT_FOUND, "ended: invited again");
    // An invitation whose access ended before anyone accepted it opens nothing.
    let late = format!("late-{run}@audit.ae");
    let (path, body) = invite(json!({ "email": late, "role": "viewer", "valid_until": day(0) }));
    let inv = ceo.ok("POST", &path, Some(body)).await;
    sqlx::query("UPDATE invitations SET valid_until = now() - interval '1 second' WHERE id = $1::uuid")
        .bind(inv["invitation"]["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let mut slow = Browser::new(&app);
    slow.register("Late", &late, pw).await;
    let (status, _) = slow.call("POST", "/api/invitations/accept", Some(json!({ "token": inv["token"] }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Made an owner, a member keeps no end date: a company never loses its last owner to a date.
    let heir = format!("heir-{run}@audit.ae");
    let (path, body) = invite(json!({ "email": heir, "role": "admin", "valid_until": day(3) }));
    let inv = ceo.ok("POST", &path, Some(body)).await;
    let mut next = Browser::new(&app);
    next.register("Heir", &heir, pw).await;
    next.ok("POST", "/api/invitations/accept", Some(json!({ "token": inv["token"] }))).await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let uid = members["members"].as_array().unwrap().iter().find(|m| m["name"] == "Heir").unwrap()["user_id"].clone();
    let promote = json!({ "role": "owner", "password": pw });
    ceo.ok("PUT", &format!("{base}/members/{}/role", uid.as_str().unwrap()), Some(promote)).await;
    let until: Option<time::OffsetDateTime> =
        sqlx::query_scalar("SELECT valid_until FROM memberships WHERE company_id = $1::uuid AND user_id = $2::uuid")
            .bind(&cid)
            .bind(uid.as_str().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(until, None);
}
