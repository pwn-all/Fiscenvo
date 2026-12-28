//! Custom fields and automation rules (docs/CUSTOMIZATION.md): definitions per record type, validation and
//! required fields, sealed storage, issued documents and PINT AE, exports, imports, the report builder,
//! API tokens and MCP; rules matching and acting, the run log, the dry run, loop and rate guards, and the
//! authority rules run with. `DATABASE_URL_TEST=postgres://… cargo test --test customization`.
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, Inbox, fake_smtp, smtp_rejecting, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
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

async fn owner(app: &Router, inbox: &Inbox) -> (Browser, String, String, String) {
    let email = format!("ceo-{}@falcon.ae", run_id());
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
    let me = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    (b, base, cid, me)
}

/// A member invited with `role`, joined; with their user id.
async fn member(app: &Router, owner: &mut Browser, base: &str, inbox: &Inbox, role: &str) -> (Browser, String) {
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
    let id = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    (b, id)
}

fn address() -> Value {
    json!({ "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" })
}

fn customer(name: &str, custom: Value) -> Value {
    json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": "100765432100003", "allow_duplicate": true,
            "email": format!("{}@example.ae", name.to_lowercase().replace(' ', "")), "address": address(),
            "custom_fields": custom })
}

fn invoice(customer: &str, item: Option<&str>, custom: Value) -> Value {
    json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-11-10", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000", "custom_fields": custom,
            "lines": [{ "description": "Desk", "item_type": "G", "hs_code": "940330", "quantity": "1", "unit_code": "H87",
                        "unit_price": "500", "tax_category": "S", "item_id": item }] })
}

fn field_err(r: &(StatusCode, Value), field: &str) -> Option<String> {
    (r.0 == StatusCode::UNPROCESSABLE_ENTITY).then(|| r.1["fields"][field].as_str().unwrap_or("").to_string())
}

async fn raw(b: &Browser, path: &str) -> (StatusCode, String) {
    let res = b.app.clone().oneshot(b.request("GET", path, "", true)).await.unwrap();
    let status = res.status();
    (status, String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes()).to_string())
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

async fn sealed(db: &sqlx::PgPool, sql: &str, id: &str) -> String {
    let id: uuid::Uuid = id.parse().unwrap();
    let data: Vec<u8> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).bind(id).fetch_one(db).await.unwrap();
    String::from_utf8_lossy(&data).to_string()
}

#[tokio::test]
async fn custom_fields_on_every_record() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, cid, me) = owner(&app, &inbox).await;
    let (mut acct, _) = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let url = |p: &str| format!("{base}/{p}");

    // --- Definitions: one field set per record type, checked, owners and admins only -----------------------
    let defs = json!({ "fields": [
        { "key": "tier", "record": "customer", "label": "Tier", "label_ar": "الفئة", "type": "choice",
          "options": ["Gold", "Silver"], "default": "Silver", "list": true },
        { "key": "manager", "record": "customer", "label": "Account manager", "type": "link", "link": "member" },
        { "key": "vip", "record": "customer", "label": "VIP", "type": "yes_no" },
        { "key": "limit", "record": "customer", "label": "Credit limit", "type": "number" },
        { "key": "contact", "record": "customer", "label": "Contact email", "type": "email" },
        { "key": "po_ref", "record": "sales", "label": "PO reference", "label_ar": "مرجع أمر الشراء", "type": "text",
          "required": true, "print": true },
        { "key": "internal", "record": "sales", "label": "Internal note", "type": "text" },
        { "key": "colour", "record": "item", "label": "Colour", "label_ar": "اللون", "type": "choice",
          "options": ["Red", "Blue"], "print": true },
        { "key": "cost_centre", "record": "purchase", "label": "Cost centre", "type": "text" },
        { "key": "site", "record": "project", "label": "Site", "type": "url" },
        { "key": "source", "record": "deal", "label": "Lead source", "type": "multi_choice", "options": ["Web", "Referral", "Expo"] },
        { "key": "visa_expiry", "record": "employee", "label": "Visa expiry", "type": "date" }
    ] });
    assert_eq!(acct.call("PUT", &url("custom-fields"), Some(defs.clone())).await.0, StatusCode::FORBIDDEN);
    let bad = json!({ "fields": [
        { "key": "Bad Key", "record": "customer", "label": "x", "type": "text" },
        { "key": "kind", "record": "customer", "label": "Kind", "type": "choice" },
        { "key": "note", "record": "customer", "label": "Note", "type": "text", "print": true },
        { "key": "who", "record": "deal", "label": "Who", "type": "link", "link": "planet" },
        { "key": "n", "record": "nowhere", "label": "N", "type": "text" }
    ] });
    let r = ceo.call("PUT", &url("custom-fields"), Some(bad)).await;
    assert_eq!(field_err(&r, "fields.0.key").as_deref(), Some("invalid"), "{r:?}");
    assert_eq!(field_err(&r, "fields.1.options").as_deref(), Some("required"));
    assert_eq!(field_err(&r, "fields.2.print").as_deref(), Some("not_supported"));
    assert_eq!(field_err(&r, "fields.3.link").as_deref(), Some("invalid"));
    assert_eq!(field_err(&r, "fields.4.record").as_deref(), Some("invalid"));
    let saved = ceo.ok("PUT", &url("custom-fields"), Some(defs.clone())).await;
    // Every member's forms read them; a saved field keeps its type.
    assert_eq!(acct.ok("GET", &url("custom-fields"), None).await["fields"].as_array().unwrap().len(), 12);
    let mut retyped = saved;
    retyped["fields"][0]["type"] = json!("text");
    let r = ceo.call("PUT", &url("custom-fields"), Some(retyped)).await;
    assert_eq!(field_err(&r, "fields.0.type").as_deref(), Some("locked"));

    // --- Customers: validation, defaults, links ----------------------------------------------------------
    let r = ceo.call("POST", &url("customers"), Some(customer("Oasis", json!({ "tier": "Bronze" })))).await;
    assert_eq!(field_err(&r, "custom_fields.tier").as_deref(), Some("invalid_choice"));
    let r = ceo.call("POST", &url("customers"), Some(customer("Oasis", json!({ "ghost": "x" })))).await;
    assert_eq!(field_err(&r, "custom_fields.ghost").as_deref(), Some("invalid"));
    let stranger = uuid::Uuid::now_v7().to_string();
    let r = ceo.call("POST", &url("customers"), Some(customer("Oasis", json!({ "manager": stranger })))).await;
    assert_eq!(field_err(&r, "custom_fields.manager").as_deref(), Some("not_found"));
    let c = ceo
        .ok(
            "POST",
            &url("customers"),
            Some(customer(
                "Oasis",
                json!({ "manager": me, "vip": "yes", "limit": "25000.50", "contact": "Buyer@Oasis.AE" }),
            )),
        )
        .await;
    let cust = c["id"].as_str().unwrap().to_string();
    assert_eq!(
        c["custom_fields"],
        json!({ "tier": "Silver", "manager": me, "vip": true, "limit": "25000.5", "contact": "buyer@oasis.ae" })
    );
    // Sealed with the record and the definitions with the company key: nothing readable in the rows.
    let row = sealed(&db, "SELECT data FROM customers WHERE id = $1", &cust).await;
    assert!(!row.contains("25000.5") && !row.contains("Silver") && !row.contains("tier"));
    let cid_uuid: uuid::Uuid = cid.parse().unwrap();
    let settings: Vec<u8> = sqlx::query_scalar("SELECT data FROM custom_fields WHERE company_id = $1")
        .bind(cid_uuid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&settings).contains("Credit limit"));
    // An edit keeps a deleted field's value sent back unchanged, and drops it.
    let mut edit = ceo.ok("GET", &url(&format!("customers/{cust}")), None).await;
    edit["custom_fields"]["tier"] = json!("Gold");
    let saved = ceo.ok("PUT", &url(&format!("customers/{cust}")), Some(edit)).await;
    assert_eq!(saved["custom_fields"]["tier"], "Gold");

    // --- Every other record type --------------------------------------------------------------------------
    let item = ceo
        .ok(
            "POST",
            &url("items"),
            Some(json!({ "name": "Desk", "item_type": "G", "unit_code": "H87", "price": "500", "custom_fields": { "colour": "Red" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = ceo.call("POST", &url("invoices"), Some(invoice(&cust, Some(&item), json!({})))).await;
    assert_eq!(field_err(&r, "custom_fields.po_ref").as_deref(), Some("required"));
    let inv = ceo
        .ok(
            "POST",
            &url("invoices"),
            Some(invoice(&cust, Some(&item), json!({ "po_ref": "PO-778", "internal": "rush" }))),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut quote = invoice(&cust, None, json!({ "po_ref": "Q-PO-1" }));
    quote["due_date"] = json!("2026-12-31");
    let q = ceo.ok("POST", &url("quotes"), Some(quote)).await["id"].as_str().unwrap().to_string();
    let converted = ceo.ok("POST", &url(&format!("quotes/{q}/convert")), None).await;
    let draft = converted["invoice_id"].as_str().unwrap().to_string();
    assert_eq!(ceo.ok("GET", &url(&format!("invoices/{draft}")), None).await["custom_fields"]["po_ref"], "Q-PO-1");
    let expense = json!({ "date": "2026-11-15", "supplier_name": "Careem", "description": "Rides", "category": "travel",
                          "currency": "AED", "net_amount": "50", "vat_amount": "2.50", "treatment": "standard",
                          "custom_fields": { "cost_centre": "HQ" } });
    assert_eq!(ceo.ok("POST", &url("expenses"), Some(expense)).await["custom_fields"]["cost_centre"], "HQ");
    let po = json!({ "supplier": { "name": "Seat Co", "trn": "100222333444003" }, "issue_date": "2026-05-01", "currency": "AED",
                     "lines": [{ "description": "Chair", "quantity": "10", "unit_code": "H87", "unit_price": "100", "tax_category": "S" }],
                     "custom_fields": { "cost_centre": "Ops" } });
    assert_eq!(ceo.ok("POST", &url("purchase-orders"), Some(po)).await["custom_fields"]["cost_centre"], "Ops");
    let project = |site: &str| {
        json!({ "name": "Villa", "customer_id": cust, "billing": "project_rate", "hourly_rate": "100",
                "custom_fields": { "site": site } })
    };
    let r = ceo.call("POST", &url("projects"), Some(project("javascript:alert(1)"))).await;
    assert_eq!(field_err(&r, "custom_fields.site").as_deref(), Some("invalid_url"));
    assert_eq!(
        ceo.ok("POST", &url("projects"), Some(project("https://villa.ae/p"))).await["custom_fields"]["site"],
        "https://villa.ae/p"
    );
    let deal = ceo
        .ok(
            "POST",
            &url("crm/deals"),
            Some(json!({ "title": "Fit-out", "customer_id": cust, "value": "1000", "custom_fields": { "source": ["Expo", "Web"] } })),
        )
        .await;
    assert_eq!(deal["custom_fields"]["source"], json!(["Web", "Expo"]), "kept in the options' order");
    let employee = json!({ "name": "Ravi Kumar", "person_id": "12345678", "nationality": "IN", "designation": "Engineer",
        "joining_date": "2023-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
        "basic": "6000", "housing": "2000", "transport": "500", "other_allowances": "0",
        "custom_fields": { "visa_expiry": "2027-01-31" } });
    assert_eq!(ceo.ok("POST", &url("employees"), Some(employee)).await["custom_fields"]["visa_expiry"], "2027-01-31");

    // --- Issued invoices: printed values frozen and locked, item attributes in PINT AE ---------------------
    ceo.ok("POST", &url(&format!("invoices/{inv}/issue")), None).await;
    let issued = ceo.ok("GET", &url(&format!("invoices/{inv}")), None).await;
    assert_eq!(issued["printed"], json!([{ "name": "PO reference", "name_ar": "مرجع أمر الشراء", "value": "PO-778" }]));
    assert_eq!(issued["lines"][0]["attributes"], json!([{ "name": "Colour", "name_ar": "اللون", "value": "Red" }]));
    let (status, xml) = raw(&ceo, &url(&format!("invoices/{inv}/xml"))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(xml.contains("<cac:AdditionalItemProperty><cbc:Name>Colour</cbc:Name><cbc:Value>Red</cbc:Value></cac:AdditionalItemProperty>"), "{xml}");
    assert!(!xml.contains("PO-778") && !xml.contains("rush"), "sales fields never reach the XML");
    assert_eq!(raw(&ceo, &url(&format!("invoices/{inv}/pdf"))).await.0, StatusCode::OK);
    let set = |id: &str| url(&format!("custom-fields/values/invoice/{id}"));
    let r = ceo.call("PUT", &set(&inv), Some(json!({ "values": { "po_ref": "PO-999" } }))).await;
    assert_eq!(field_err(&r, "custom_fields.po_ref").as_deref(), Some("locked"));
    let v = ceo.ok("PUT", &set(&inv), Some(json!({ "values": { "internal": "paid by cheque" } }))).await;
    assert_eq!(v["custom_fields"], json!({ "po_ref": "PO-778", "internal": "paid by cheque" }));
    // The amendment history keeps the change.
    let history = ceo.ok("GET", &url(&format!("history/invoices/{inv}")), None).await;
    assert!(history.to_string().contains("paid by cheque"), "{history}");

    // --- Exports and imports --------------------------------------------------------------------------------
    let (_, csv) = raw(&ceo, &url("export/customers.csv")).await;
    let head = csv.lines().next().unwrap();
    assert!(head.ends_with(",\"cf_tier\",\"cf_manager\",\"cf_vip\",\"cf_limit\",\"cf_contact\""), "{head}");
    assert!(csv.contains("\"Gold\"") && csv.contains("\"yes\""), "{csv}");
    let (_, inv_csv) = raw(&ceo, &url("export/invoices.csv")).await;
    assert!(inv_csv.contains("cf_po_ref") && inv_csv.contains("PO-778"));
    let rows = json!({ "rows": [
        { "kind": "business", "name": "Imported", "legal_name": "Imported LLC", "address": address(), "cf_tier": "Gold", "cf_limit": "100" },
        { "kind": "business", "name": "Broken", "legal_name": "Broken LLC", "address": address(), "cf_tier": "Bronze" }
    ] });
    let report = ceo.ok("POST", &url("import/customers"), Some(rows)).await;
    assert_eq!(report["created"]["customers"], 1, "{report}");
    assert_eq!(report["errors"][0]["fields"]["custom_fields.tier"], "invalid_choice", "{report}");

    // --- The report builder -----------------------------------------------------------------------------------
    let sources = ceo.ok("GET", &url("custom-reports/sources"), None).await;
    let customers = sources["sources"].as_array().unwrap().iter().find(|s| s["key"] == "customers").unwrap();
    let tier = customers["fields"].as_array().unwrap().iter().find(|f| f["key"] == "cf.tier").unwrap();
    assert_eq!((tier["label"].as_str(), tier["group"].as_bool()), (Some("Tier"), Some(true)));
    assert!(!customers["fields"].to_string().contains("cf.manager"), "links are left out");
    let out = ceo
        .ok(
            "POST",
            &url("custom-reports/preview"),
            Some(json!({ "source": "customers", "group_by": "cf.tier",
                         "aggregates": [{ "func": "count" }, { "func": "sum", "field": "cf.limit" }] })),
        )
        .await;
    assert_eq!(out["rows"], json!([["Gold", "2", "25100.5"]]), "{out}");
    let out = ceo
        .ok(
            "POST",
            &url("custom-reports/preview"),
            Some(json!({ "source": "invoices", "columns": ["number", "cf.po_ref"] })),
        )
        .await;
    assert!(out["rows"].to_string().contains("PO-778"));
    let r = ceo
        .call("POST", &url("custom-reports/preview"), Some(json!({ "source": "customers", "columns": ["cf.nope"] })))
        .await;
    assert_eq!(field_err(&r, "columns.0").as_deref(), Some("invalid"));

    // --- Access per area, API tokens and MCP ------------------------------------------------------------------
    let acct_id = acct.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    ceo.ok("PUT", &url(&format!("members/{acct_id}/access")), Some(json!({ "access": { "sales": "view" } }))).await;
    let r = acct
        .call(
            "PUT",
            &url(&format!("custom-fields/values/customer/{cust}")),
            Some(json!({ "values": { "vip": false } })),
        )
        .await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    assert_eq!(acct.call("GET", &url("custom-fields"), None).await.0, StatusCode::OK);
    ceo.ok("PUT", &url("ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &url("tokens"), Some(json!({ "name": "Zap", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let r = bearer(&app, &token, "PUT", &url("custom-fields"), Some(defs.clone())).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")));
    let r = bearer(
        &app,
        &token,
        "PUT",
        &url(&format!("custom-fields/values/customer/{cust}")),
        Some(json!({ "values": { "vip": "no" } })),
    )
    .await;
    assert_eq!((r.0, &r.1["custom_fields"]["vip"]), (StatusCode::OK, &json!(false)));
    let (_, got) = bearer(&app, &token, "GET", &url(&format!("customers/{cust}")), None).await;
    assert_eq!(got["custom_fields"]["tier"], "Gold", "the API reads them with the record");
    let rpc = |name: &str, args: Value| json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
    let (_, listed) =
        bearer(&app, &token, "POST", "/mcp", Some(rpc("get_custom_fields", json!({ "record": "sales" })))).await;
    assert_eq!(listed["result"]["isError"], false, "{listed}");
    assert!(listed["result"]["content"][0]["text"].as_str().unwrap().contains("po_ref"));
    let (_, set_mcp) = bearer(
        &app,
        &token,
        "POST",
        "/mcp",
        Some(rpc("set_custom_fields", json!({ "object": "customer", "id": cust, "values": { "limit": "999" } }))),
    )
    .await;
    assert_eq!(set_mcp["result"]["isError"], false, "{set_mcp}");
    assert_eq!(ceo.ok("GET", &url(&format!("customers/{cust}")), None).await["custom_fields"]["limit"], "999");
}

async fn automation(b: &mut Browser, base: &str) -> Value {
    b.ok("POST", &format!("{base}/automation/run"), None).await["rules"].clone()
}

async fn runs(b: &mut Browser, base: &str, rule: &str) -> Vec<Value> {
    b.ok("GET", &format!("{base}/automation-rules/{rule}"), None).await["runs"].as_array().unwrap().clone()
}

#[tokio::test]
async fn automation_rules() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, cid, me) = owner(&app, &inbox).await;
    let (mut admin, admin_id) = member(&app, &mut ceo, &base, &inbox, "admin").await;
    let (mut acct, _) = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let url = |p: &str| format!("{base}/{p}");
    ceo.ok(
        "PUT",
        &url("custom-fields"),
        Some(json!({ "fields": [
            { "key": "tier", "record": "customer", "label": "Tier", "type": "choice", "options": ["Gold", "Silver"] },
            { "key": "tags", "record": "customer", "label": "Tags", "type": "multi_choice", "options": ["VIP", "Export"] },
            { "key": "owner", "record": "customer", "label": "Owner", "type": "link", "link": "member" }
        ] })),
    )
    .await;
    let hook = ceo
        .ok("POST", &url("webhooks"), Some(json!({ "url": "http://127.0.0.1:9/hook", "events": ["customer.created"] })))
        .await["endpoint"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // --- Definitions are checked; owners and admins only -------------------------------------------------------
    let gold = json!({
        "name": "Gold onboarding", "object": "customer", "event": "created",
        "conditions": [{ "field": "cf.tier", "op": "eq", "value": "Gold" }],
        "actions": [
            { "kind": "notify", "members": [me], "text": "New Gold customer {name} ({cf.tier})" },
            { "kind": "add_tag", "field": "tags", "value": "VIP" },
            { "kind": "assign_owner", "field": "owner", "member": admin_id },
            { "kind": "task", "text": "Call {name}", "days": 2 },
            { "kind": "email", "to": "customer", "subject": "Welcome {name}", "text": "Dear {name}, welcome to {company}." },
            { "kind": "webhook", "endpoint": hook }
        ]
    });
    assert_eq!(acct.call("POST", &url("automation-rules"), Some(gold.clone())).await.0, StatusCode::FORBIDDEN);
    let mut bad = gold.clone();
    bad["event"] = json!("exploded");
    bad["conditions"][0]["field"] = json!("cf.nope");
    bad["actions"][1]["value"] = json!("Nope");
    bad["actions"][4]["to"] = json!("everyone");
    let r = ceo.call("POST", &url("automation-rules"), Some(bad)).await;
    assert_eq!(field_err(&r, "event").as_deref(), Some("invalid"), "{r:?}");
    assert_eq!(field_err(&r, "conditions.0.field").as_deref(), Some("invalid"));
    assert_eq!(field_err(&r, "actions.1.field").as_deref(), Some("invalid"));
    assert_eq!(field_err(&r, "actions.4.to").as_deref(), Some("invalid"));
    let r = ceo
        .call("POST", &url("automation-rules"), Some(json!({ "name": "x", "object": "deal", "event": "created" })))
        .await;
    assert_eq!(field_err(&r, "actions").as_deref(), Some("required"));
    let rule_a = ceo.ok("POST", &url("automation-rules"), Some(gold.clone())).await["id"].as_str().unwrap().to_string();
    // A second rule reacts to the first one's tag, and tags again: its own change must not run it again.
    let echo = json!({ "name": "Tag echo", "object": "customer", "event": "field_changed", "field": "tags",
                       "actions": [{ "kind": "add_tag", "field": "tags", "value": "Export" }] });
    let rule_b = ceo.ok("POST", &url("automation-rules"), Some(echo)).await["id"].as_str().unwrap().to_string();

    // --- A matching record: every action, as the rule's saver, logged ---------------------------------------
    let silver = ceo.ok("POST", &url("customers"), Some(customer("Plain", json!({ "tier": "Silver" })))).await;
    let c = ceo.ok("POST", &url("customers"), Some(customer("Oasis", json!({ "tier": "Gold" })))).await;
    let cust = c["id"].as_str().unwrap().to_string();
    // The dry run on that record: what would happen, nothing done or logged.
    let dry = ceo.ok("POST", &url("automation-rules/test"), Some(json!({ "rule": gold, "record_id": cust }))).await;
    assert_eq!((dry["matched"].as_bool(), dry["conditions"][0]["actual"].as_str()), (Some(true), Some("Gold")));
    assert_eq!(dry["actions"][0]["text"], "New Gold customer Oasis (Gold)");
    assert_eq!(dry["actions"][4]["subject"], "Welcome Oasis");
    let dry =
        ceo.ok("POST", &url("automation-rules/test"), Some(json!({ "rule": gold, "record_id": silver["id"] }))).await;
    assert_eq!(dry["matched"], false);
    assert!(runs(&mut ceo, &base, &rule_a).await.is_empty());

    let done = automation(&mut ceo, &base).await;
    assert_eq!(done["ran"], 1, "only the Gold customer: {done}");
    let log = runs(&mut ceo, &base, &rule_a).await;
    assert_eq!(log.len(), 1);
    assert_eq!(
        (log[0]["status"].as_str(), log[0]["actions"].as_i64(), log[0]["record_id"].as_str()),
        (Some("ok"), Some(6), Some(cust.as_str()))
    );
    let after = ceo.ok("GET", &url(&format!("customers/{cust}")), None).await;
    assert_eq!(after["custom_fields"]["tags"], json!(["VIP"]));
    assert_eq!(after["custom_fields"]["owner"], admin_id.as_str());
    let bell = ceo.ok("GET", &url("notifications"), None).await;
    assert_eq!(bell["alerts"][0]["text"], "New Gold customer Oasis (Gold)", "{bell}");
    assert_eq!(admin.ok("GET", &url("notifications"), None).await["alerts"], json!([]), "only the members named");
    let tasks = ceo.ok("GET", &url("crm/tasks"), None).await;
    let task = tasks.as_array().unwrap().iter().find(|t| t["title"] == "Call Oasis").expect("task created");
    assert_eq!(task["assignee_id"], me.as_str(), "assigned to the rule's saver");
    // Through the company's mail (here the server's), to the customer's address.
    wait_mail(&inbox, "Dear Oasis, welcome to Falcon Trading LLC.").await;
    let sent = inbox.lock().unwrap().iter().find(|m| m.contains("Subject: Welcome Oasis")).cloned().unwrap();
    assert!(sent.contains("To: oasis@example.ae") && sent.contains("Reply-To: billing@falcon.ae"), "{sent}");
    let cid_uuid: uuid::Uuid = cid.parse().unwrap();
    let hooked: Vec<String> =
        sqlx::query_scalar("SELECT data::text FROM webhook_events WHERE company_id = $1 AND type = 'automation.rule'")
            .bind(cid_uuid)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(hooked.len(), 1);
    assert!(
        hooked[0].contains(&rule_a) && hooked[0].contains(&cust) && !hooked[0].contains("Oasis"),
        "thin: {hooked:?}"
    );
    // Dismissing a notice.
    let notice = bell["alerts"][0]["id"].as_str().unwrap();
    assert_eq!(ceo.call("DELETE", &url(&format!("notifications/{notice}")), None).await.0, StatusCode::NO_CONTENT);

    // --- The loop guard: B runs on A's tag, then never on its own --------------------------------------------
    automation(&mut ceo, &base).await;
    automation(&mut ceo, &base).await;
    let b_log = runs(&mut ceo, &base, &rule_b).await;
    let statuses: Vec<(&str, &str)> =
        b_log.iter().map(|r| (r["status"].as_str().unwrap(), r["error"].as_str().unwrap_or(""))).rev().collect();
    assert_eq!(statuses, vec![("ok", ""), ("skipped", "loop")], "{b_log:?}");
    let tags = ceo.ok("GET", &url(&format!("customers/{cust}")), None).await["custom_fields"]["tags"].clone();
    assert_eq!(tags, json!(["VIP", "Export"]));
    assert_eq!(automation(&mut ceo, &base).await["ran"], 0, "nothing left");

    // --- The rate guard: a company's hourly budget of runs ----------------------------------------------------
    let key = format!("automation-runs:{cid}");
    sqlx::query(
        "INSERT INTO rate_limits (key, hits, expires_at) VALUES ($1, 100, now() + interval '1 hour') \
                 ON CONFLICT (key) DO UPDATE SET hits = 100, expires_at = EXCLUDED.expires_at",
    )
    .bind(&key)
    .execute(&db)
    .await
    .unwrap();
    let flood = ceo.ok("POST", &url("customers"), Some(customer("Flood", json!({ "tier": "Gold" })))).await;
    let done = automation(&mut ceo, &base).await;
    assert_eq!((done["ran"].as_i64(), done["skipped"].as_i64()), (Some(0), Some(1)), "{done}");
    let log = runs(&mut ceo, &base, &rule_a).await;
    assert_eq!(
        (log[0]["status"].as_str(), log[0]["error"].as_str(), log[0]["record_id"].as_str()),
        (Some("skipped"), Some("rate_limited"), flood["id"].as_str())
    );
    sqlx::query("DELETE FROM rate_limits WHERE key = $1").bind(&key).execute(&db).await.unwrap();

    // --- Authority: the saver's access as of each run ---------------------------------------------------------
    let stage_rule = json!({ "name": "Stage watch", "object": "deal", "event": "stage_changed",
                             "conditions": [{ "field": "stage", "op": "eq", "value": "qualified" }],
                             "actions": [{ "kind": "notify", "members": [admin_id], "text": "{title} qualified" }] });
    let rule_c = admin.ok("POST", &url("automation-rules"), Some(stage_rule)).await["id"].as_str().unwrap().to_string();
    let deal = ceo
        .ok("POST", &url("crm/deals"), Some(json!({ "title": "Fit-out", "customer_id": cust, "value": "1000" })))
        .await;
    let deal_id = deal["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &url(&format!("crm/deals/{deal_id}/stage")), Some(json!({ "stage": "qualified" }))).await;
    automation(&mut ceo, &base).await;
    assert_eq!(runs(&mut ceo, &base, &rule_c).await[0]["status"], "ok");
    assert_eq!(admin.ok("GET", &url("notifications"), None).await["alerts"][0]["text"], "Fit-out qualified");
    // The owner closes CRM to the admin who saved it: the rule stops, whoever's visit runs it.
    ceo.ok("PUT", &url(&format!("members/{admin_id}/access")), Some(json!({ "access": { "crm": "none" } }))).await;
    ceo.ok("POST", &url(&format!("crm/deals/{deal_id}/stage")), Some(json!({ "stage": "lead" }))).await;
    ceo.ok("POST", &url(&format!("crm/deals/{deal_id}/stage")), Some(json!({ "stage": "qualified" }))).await;
    automation(&mut ceo, &base).await;
    let log = runs(&mut ceo, &base, &rule_c).await;
    assert_eq!(
        (log[0]["status"].as_str(), log[0]["error"].as_str()),
        (Some("skipped"), Some("owner_access")),
        "{log:?}"
    );
    // Nor can a member lend a rule access they lack: the restricted admin cannot save a CRM rule.
    let r = admin
        .call(
            "PUT",
            &url(&format!("automation-rules/{rule_c}")),
            Some(json!({ "name": "x", "object": "deal", "event": "created",
        "actions": [{ "kind": "task", "text": "x" }] })),
        )
        .await;
    assert_eq!(r.0, StatusCode::FORBIDDEN);
    // An edit makes the editor the member the rule acts as.
    let mut edited = ceo.ok("GET", &url(&format!("automation-rules/{rule_c}")), None).await;
    assert_eq!(edited["saved_by"], admin_id.as_str());
    edited["actions"][0]["members"] = json!([me]);
    let edited = ceo.ok("PUT", &url(&format!("automation-rules/{rule_c}")), Some(edited)).await;
    assert_eq!(edited["saved_by"], me.as_str());

    // --- A time-based rule: overdue invoices, once each --------------------------------------------------------
    let overdue = json!({ "name": "Overdue", "object": "invoice", "event": "overdue", "days": 5,
                          "actions": [{ "kind": "notify", "members": [me], "text": "{number} is {days_overdue} days late" }] });
    let rule_d =
        ceo.ok("POST", &url("automation-rules"), Some(overdue.clone())).await["id"].as_str().unwrap().to_string();
    let mut late = invoice(&cust, None, json!({}));
    late["issue_date"] = json!("2026-01-01");
    late["due_date"] = json!("2026-01-10");
    let inv = ceo.ok("POST", &url("invoices"), Some(late)).await["id"].as_str().unwrap().to_string();
    let number =
        ceo.ok("POST", &url(&format!("invoices/{inv}/issue")), None).await["number"].as_str().unwrap().to_string();
    automation(&mut ceo, &base).await;
    let log = runs(&mut ceo, &base, &rule_d).await;
    assert_eq!((log.len(), log[0]["record_id"].as_str()), (1, Some(inv.as_str())));
    let bell = ceo.ok("GET", &url("notifications"), None).await;
    assert!(bell["alerts"][0]["text"].as_str().unwrap().starts_with(&format!("{number} is ")), "{bell}");
    // Due again tomorrow, and never twice for one invoice.
    let rule_uuid: uuid::Uuid = rule_d.parse().unwrap();
    sqlx::query("UPDATE automation_rules SET next_run = current_date - 1 WHERE id = $1")
        .bind(rule_uuid)
        .execute(&db)
        .await
        .unwrap();
    automation(&mut ceo, &base).await;
    assert_eq!(runs(&mut ceo, &base, &rule_d).await.len(), 1);

    // A restricted member's visit runs nothing; rules are owner and admin pages.
    assert_eq!(acct.call("GET", &url("automation-rules"), None).await.0, StatusCode::FORBIDDEN);
    let list = ceo.ok("GET", &url("automation-rules"), None).await;
    assert_eq!(list["rules"].as_array().unwrap().len(), 4);
    assert_eq!(ceo.call("DELETE", &url(&format!("automation-rules/{rule_b}")), None).await.0, StatusCode::NO_CONTENT);
    // Its deliveries to the closed port would come due again while `tests/webhooks.rs` counts what is sent.
    assert_eq!(ceo.call("DELETE", &url(&format!("webhooks/{hook}")), None).await.0, StatusCode::NO_CONTENT);

    // The same record can be visited by the daily schedule and need a later overdue notice.
    let daily = json!({"name":"Daily", "object":"invoice", "event":"daily",
        "actions":[{"kind":"notify","members":[me],"text":"Check {number}"}]});
    let changed = ceo.ok("POST", &url("automation-rules"), Some(daily)).await["id"].as_str().unwrap().to_string();
    automation(&mut ceo, &base).await;
    let edited = ceo.ok("PUT", &url(&format!("automation-rules/{changed}")), Some(overdue)).await;
    let next = edited["next_run"].clone();
    sqlx::query("UPDATE automation_rules SET next_run = current_date - 1 WHERE id=$1::uuid")
        .bind(&changed)
        .execute(&db)
        .await
        .unwrap();
    automation(&mut ceo, &base).await;
    let history = runs(&mut ceo, &base, &changed).await;
    let triggers: Vec<_> =
        history.iter().filter(|r| r["record_id"] == inv).map(|r| r["trigger"].as_str().unwrap()).collect();
    assert_eq!(triggers, ["overdue", "daily"]);
    assert_eq!(next, fiscenvo::invoices::today().to_string());
}

/// Rules act with the saver's access to everything they read and change (a deal's stage, stock levels, a
/// folder's files), never lose a tag, reach every record of a daily rule in turn, run once a day though
/// edited, assign deals only to members; an issued invoice's later printed field never locks its other fields.
#[tokio::test]
async fn automation_rule_integrity() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, cid, me) = owner(&app, &inbox).await;
    let (mut admin, admin_id) = member(&app, &mut ceo, &base, &inbox, "admin").await;
    let (_, acct_id) = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let url = |p: &str| format!("{base}/{p}");
    let fields = json!([{ "key": "tags", "record": "customer", "label": "Tags", "type": "multi_choice", "options": ["VIP", "Export"] }]);
    let saved = ceo.ok("PUT", &url("custom-fields"), Some(json!({ "fields": fields }))).await;
    let budget = format!("automation-runs:{cid}");
    let reset = || async {
        sqlx::query("DELETE FROM rate_limits WHERE key = $1").bind(&budget).execute(&db).await.unwrap();
    };
    let logged = |rule: &str| {
        let rule: uuid::Uuid = rule.parse().unwrap();
        let db = db.clone();
        async move {
            sqlx::query_as::<_, (Option<uuid::Uuid>, String, Option<String>)>(
                "SELECT record_id, status, error FROM automation_runs WHERE rule_id = $1 ORDER BY created_at",
            )
            .bind(rule)
            .fetch_all(&db)
            .await
            .unwrap()
        }
    };
    let rid = |v: &Value| v["id"].as_str().unwrap().to_string();

    // --- A deal's stage needs CRM write when the rule runs, not only when it was saved -------------------
    let stage = json!({ "name": "Qualify", "object": "deal", "event": "created",
                        "actions": [{ "kind": "set_field", "field": "stage", "value": "qualified" }] });
    let stage_rule = rid(&admin.ok("POST", &url("automation-rules"), Some(stage)).await);
    let owner_rule = json!({ "name": "To the accountant", "object": "deal", "event": "created",
                             "actions": [{ "kind": "assign_owner", "member": acct_id }] });
    let owner_rule = rid(&ceo.ok("POST", &url("automation-rules"), Some(owner_rule)).await);
    ceo.ok(
        "PUT",
        &url(&format!("members/{admin_id}/access")),
        Some(json!({ "access": { "crm": "view", "inventory": "none" } })),
    )
    .await;
    // The accountant leaves: deals are no longer theirs to own.
    assert!(ceo.call("DELETE", &url(&format!("members/{acct_id}")), None).await.0.is_success());
    let deal = rid(&ceo.ok("POST", &url("crm/deals"), Some(json!({ "title": "Fit-out", "value": "1000" }))).await);
    reset().await;
    automation(&mut ceo, &base).await;
    assert_eq!(logged(&stage_rule).await[0].2.as_deref(), Some("access"), "CRM view only");
    assert_eq!(logged(&owner_rule).await[0].2.as_deref(), Some("invalid_value"), "a departed member");
    let d = ceo.ok("GET", &url(&format!("crm/deals/{deal}")), None).await;
    assert!(d["stage"] != "qualified" && d["owner_id"] != acct_id.as_str(), "{d}");

    // --- Stock levels and batches are inventory's ------------------------------------------------------
    let low = json!({ "name": "Low stock", "object": "item", "event": "below_reorder",
                      "actions": [{ "kind": "notify", "members": [admin_id], "text": "{name} is low" }] });
    let (status, err) = admin.call("POST", &url("automation-rules"), Some(low.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    let probe = json!({ "rule": low, "record_id": uuid::Uuid::now_v7() });
    assert_eq!(admin.call("POST", &url("automation-rules/test"), Some(probe)).await.0, StatusCode::FORBIDDEN);
    let mut to_admin = low.clone();
    to_admin["actions"][0]["members"] = json!([admin_id]);
    let r = ceo.call("POST", &url("automation-rules"), Some(to_admin)).await;
    assert_eq!(field_err(&r, "actions.0.members").as_deref(), Some("invalid"), "nor told to a member without it");

    // --- Two tags added by one rule: both kept --------------------------------------------------------
    let tag = json!({ "name": "Tag", "object": "customer", "event": "created",
                      "conditions": [{ "field": "name", "op": "eq", "value": "Tagged" }],
                      "actions": [{ "kind": "add_tag", "field": "tags", "value": "VIP" }, { "kind": "add_tag", "field": "tags", "value": "Export" }] });
    ceo.ok("POST", &url("automation-rules"), Some(tag)).await;
    let tagged = rid(&ceo.ok("POST", &url("customers"), Some(customer("Tagged", json!({})))).await);
    automation(&mut ceo, &base).await;
    let c = ceo.ok("GET", &url(&format!("customers/{tagged}")), None).await;
    assert_eq!(c["custom_fields"]["tags"], json!(["VIP", "Export"]));

    // --- A daily rule over more records than one run takes: each gets its turn; an edit runs it no twice --
    let daily = json!({ "name": "Daily", "object": "customer", "event": "daily",
                        "conditions": [{ "field": "name", "op": "contains", "value": "Bulk" }],
                        "actions": [{ "kind": "notify", "members": [me], "text": "{name}" }] });
    let daily_rule = rid(&ceo.ok("POST", &url("automation-rules"), Some(daily.clone())).await);
    let mut bulk = Vec::new();
    for i in 1..=51 {
        bulk.push(rid(&ceo.ok("POST", &url("customers"), Some(customer(&format!("Bulk {i:02}"), json!({})))).await));
    }
    reset().await;
    automation(&mut ceo, &base).await;
    assert_eq!(logged(&daily_rule).await.len(), 50, "fifty a run");
    let mut edited = daily.clone();
    edited["name"] = json!("Daily, renamed");
    ceo.ok("PUT", &url(&format!("automation-rules/{daily_rule}")), Some(edited)).await;
    automation(&mut ceo, &base).await;
    assert_eq!(logged(&daily_rule).await.len(), 50, "already ran today");
    // The next day: the one left out first.
    sqlx::query("UPDATE automation_rules SET next_run = current_date WHERE id = $1")
        .bind(daily_rule.parse::<uuid::Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    reset().await;
    automation(&mut ceo, &base).await;
    let runs = logged(&daily_rule).await;
    let last: uuid::Uuid = bulk[50].parse().unwrap();
    assert_eq!((runs.len(), runs[50].0), (100, Some(last)), "Bulk 51's turn");

    // --- A file rule run by a visitor who cannot see the folder: the saver's files still count ------------
    let board = rid(&ceo.ok("POST", &url("files/folders"), Some(json!({ "name": "Board", "members": [me] }))).await);
    use base64::Engine as _;
    let csv = format!("data:text/csv;base64,{}", base64::engine::general_purpose::STANDARD.encode(b"a,b\n1,2\n"));
    let minutes = rid(&ceo
        .ok("POST", &url("files"), Some(json!({ "folder_id": board, "filename": "minutes.csv", "file": csv })))
        .await);
    let files = json!({ "name": "Files", "object": "file", "event": "daily",
                        "actions": [{ "kind": "notify", "members": [me], "text": "{name}" }] });
    let files_rule = rid(&ceo.ok("POST", &url("automation-rules"), Some(files)).await);
    let (mut viewer, _) = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    reset().await;
    viewer.ok("POST", &url("automation/run"), None).await;
    let runs = logged(&files_rule).await;
    assert_eq!(runs.iter().map(|r| r.0).collect::<Vec<_>>(), [Some(minutes.parse().unwrap())], "{runs:?}");

    // --- An invoice issued before a required printed field existed: its other fields stay editable ---------
    let cust = rid(&ceo.ok("POST", &url("customers"), Some(customer("Oasis", json!({})))).await);
    let inv = rid(&ceo.ok("POST", &url("invoices"), Some(invoice(&cust, None, json!({})))).await);
    ceo.ok("POST", &url(&format!("invoices/{inv}/issue")), None).await;
    let fields = json!([
        { "key": "tags", "record": "customer", "label": "Tags", "type": "multi_choice", "options": ["VIP", "Export"] },
        { "key": "po_ref", "record": "sales", "label": "PO reference", "type": "text", "required": true, "print": true },
        { "key": "note", "record": "sales", "label": "Note", "type": "text" }
    ]);
    ceo.ok("PUT", &url("custom-fields"), Some(json!({ "fields": fields, "updated_at":saved["updated_at"] }))).await;
    let set = ceo
        .ok(
            "PUT",
            &url(&format!("custom-fields/values/invoice/{inv}")),
            Some(json!({ "values": { "note": "Call first" } })),
        )
        .await;
    assert_eq!(set["custom_fields"]["note"], "Call first");
    let r = ceo
        .call(
            "PUT",
            &url(&format!("custom-fields/values/invoice/{inv}")),
            Some(json!({ "values": { "po_ref": "PO-1" } })),
        )
        .await;
    assert_eq!(field_err(&r, "custom_fields.po_ref").as_deref(), Some("locked"), "still not printed afterwards");
}

/// The reminder of an overdue invoice whose letter was refused goes out the next day, once, although the rule's own first
/// step filled the field its condition wants empty; the notice sent before it is not sent again. A notice nobody gets is a
/// failure, sent once somebody is named; who was only told by it is no assignee once they have left.
#[tokio::test]
async fn a_rule_that_failed_does_the_rest_the_next_day() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let refused = format!("full-{}@oasis.ae", run_id());
    let (smtp, inbox) = smtp_rejecting(Some(refused.clone())).await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let (mut ceo, base, _, me) = owner(&app, &inbox).await;
    let url = |p: &str| format!("{base}/{p}");
    let fields = json!([{ "key": "chase", "record": "sales", "label": "Chase", "type": "text" }]);
    ceo.ok("PUT", &url("custom-fields"), Some(json!({ "fields": fields }))).await;
    let mut oasis = customer("Oasis", json!({}));
    oasis["email"] = json!(refused);
    let oasis = ceo.ok("POST", &url("customers"), Some(oasis)).await["id"].as_str().unwrap().to_string();
    let mut late = invoice(&oasis, None, json!({}));
    (late["issue_date"], late["due_date"]) = (json!("2026-01-01"), json!("2026-01-10"));
    let inv = ceo.ok("POST", &url("invoices"), Some(late)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &url(&format!("invoices/{inv}/issue")), None).await;
    let rule = json!({ "name": "Overdue", "object": "invoice", "event": "overdue", "days": 1,
        "conditions": [{ "field": "cf.chase", "op": "empty" }], "actions": [
        { "kind": "set_field", "field": "chase", "value": "started" },
        { "kind": "notify", "members": [me], "text": "{number} is late" },
        { "kind": "email", "to": "customer", "subject": "Please pay {number}", "text": "It is late" }] });
    let rule = ceo.ok("POST", &url("automation-rules"), Some(rule)).await["id"].as_str().unwrap().to_string();
    let next_day = async |b: &mut Browser, rule: &String| {
        sqlx::query("UPDATE automation_rules SET next_run = current_date - 1 WHERE id = $1::uuid")
            .bind(rule)
            .execute(&db)
            .await
            .unwrap();
        automation(b, &base).await;
        let log = runs(b, &base, rule).await;
        (log.len(), log[0]["status"].as_str().unwrap().to_string(), log[0]["actions"].as_i64().unwrap())
    };
    let letters = || inbox.lock().unwrap().iter().filter(|m| m.contains("Please pay")).count();
    assert_eq!(next_day(&mut ceo, &rule).await, (1, "failed".into(), 2));
    assert_eq!(letters(), 0);
    let mut c = ceo.ok("GET", &url(&format!("customers/{oasis}")), None).await;
    c["email"] = json!("accounts@oasis.ae");
    ceo.ok("PUT", &url(&format!("customers/{oasis}")), Some(c)).await;
    assert_eq!(next_day(&mut ceo, &rule).await, (2, "ok".into(), 3));
    assert_eq!(next_day(&mut ceo, &rule).await, (2, "ok".into(), 3), "done: no third run");
    assert_eq!(letters(), 1);
    let bell = ceo.ok("GET", &url("notifications"), None).await;
    let told = bell["alerts"].as_array().unwrap().iter().filter(|a| a["rule_id"] == rule.as_str()).count();
    assert_eq!(told, 1, "the notice is not repeated");

    let (_mia, left) = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let tell = |action: Value| json!({ "name": "Tell", "object": "invoice", "event": "overdue", "days": 1, "actions": [action] });
    let notify = |who: &str| tell(json!({ "kind": "notify", "members": [who], "text": "{number} is late" }));
    let rule = ceo.ok("POST", &url("automation-rules"), Some(notify(&left))).await["id"].as_str().unwrap().to_string();
    ceo.ok("DELETE", &url(&format!("members/{left}")), None).await;
    assert_eq!(next_day(&mut ceo, &rule).await, (1, "failed".into(), 0));
    assert_eq!(runs(&mut ceo, &base, &rule).await[0]["error"], "no_recipients");
    let path = url(&format!("automation-rules/{rule}"));
    let task = tell(json!({ "kind": "task", "member": left, "text": "Call" }));
    let refused = ceo.call("PUT", &path, Some(task)).await;
    assert_eq!(field_err(&refused, "actions.0.member").as_deref(), Some("invalid"), "{}", refused.1);
    ceo.ok("PUT", &path, Some(notify(&me))).await;
    assert_eq!(next_day(&mut ceo, &rule).await, (2, "ok".into(), 1), "told the next day");
}

/// A task made by a rule on employees quotes a salary: it goes to and is shown to nobody who may not read payroll, in the
/// lists, the bell and the trash alike.
#[tokio::test]
async fn a_task_about_payroll_is_for_those_who_read_payroll() {
    let Some((_db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, ..) = owner(&app, &inbox).await;
    let url = |p: &str| format!("{base}/{p}");
    let (mut omar, omar_id) = member(&app, &mut ceo, &base, &inbox, "admin").await;
    let closed = json!({ "access": { "payroll": "none" } });
    ceo.ok("PUT", &url(&format!("members/{omar_id}/access")), Some(closed)).await;
    let amal = json!({ "name": "Amal", "person_id": "12345678", "nationality": "AE", "designation": "Engineer",
        "joining_date": "2023-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
        "basic": "18000", "housing": "0", "transport": "0", "other_allowances": "0" });
    let made = ceo.ok("POST", &url("employees"), Some(amal.clone())).await["id"].as_str().unwrap().to_string();
    let task = |who: Value| {
        json!({ "name": "Pay", "object": "employee", "event": "updated",
                "actions": [{ "kind": "task", "text": "Check {name} basic AED {basic}", "member": who }] })
    };
    let refused = ceo.call("POST", &url("automation-rules"), Some(task(json!(omar_id)))).await;
    assert_eq!(field_err(&refused, "actions.0.member").as_deref(), Some("invalid"), "{}", refused.1);
    ceo.ok("POST", &url("automation-rules"), Some(task(Value::Null))).await;
    let mut raise = amal;
    raise["designation"] = json!("Lead engineer");
    ceo.ok("PUT", &url(&format!("employees/{made}")), Some(raise)).await;
    automation(&mut ceo, &base).await;

    let all = url("crm/tasks?scope=all&include_done=true");
    let mine = ceo.ok("GET", &all, None).await;
    assert!(mine[0]["title"].as_str().unwrap().starts_with("Check Amal basic AED 18000"), "{mine}");
    assert_eq!(omar.ok("GET", &all, None).await, json!([]));
    let path = url(&format!("crm/tasks/{}", mine[0]["id"].as_str().unwrap()));
    let mut over = mine[0].clone();
    over["assignee_id"] = json!(omar_id);
    let refused = ceo.call("PUT", &path, Some(over)).await;
    assert_eq!(field_err(&refused, "assignee_id").as_deref(), Some("invalid"), "{}", refused.1);
    assert_eq!(omar.call("DELETE", &path, None).await.0, StatusCode::NOT_FOUND);
    ceo.ok("DELETE", &path, None).await;
    assert_eq!(omar.ok("GET", &url("trash"), None).await, json!([]));
    let restore = url(&format!("trash/task/{}/restore", mine[0]["id"].as_str().unwrap()));
    assert_eq!(omar.call("POST", &restore, None).await.0, StatusCode::NOT_FOUND);
    ceo.ok("POST", &restore, None).await;
}
