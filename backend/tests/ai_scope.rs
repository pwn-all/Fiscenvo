//! AI is switched on per company by an owner or admin, and AI connectors reach only those companies:
//! a token holds the keys of the companies granted to it, never the member's own key.
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn bearer(app: &Router, token: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn mcp(app: &Router, token: &str, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let (status, v) = bearer(app, token, "POST", "/mcp", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

async fn company(b: &mut Browser, name: &str) -> String {
    let profile = json!({
        "legal_name": format!("{name} LLC"), "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn seals(db: &sqlx::PgPool, token: &str) -> Vec<String> {
    let id = uuid::Uuid::parse_str(&token["einv_".len().."einv_".len() + 32]).unwrap();
    sqlx::query_scalar("SELECT company_id::text FROM token_company_keys WHERE token_id = $1 ORDER BY company_id")
        .bind(id)
        .fetch_all(db)
        .await
        .unwrap()
}

async fn key_version(db: &sqlx::PgPool, company: &str) -> i32 {
    sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1::uuid")
        .bind(company)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn ai_reaches_only_companies_where_it_is_switched_on() {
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
    ceo.register("Aisha", &format!("aiscope-{run}@falcon.ae"), pw).await;
    let mut ids = Vec::new();
    for name in ["Alpha", "Bravo", "Charlie", "Delta"] {
        ids.push(company(&mut ceo, name).await);
    }
    let (a, b, c, d) = (&ids[0], &ids[1], &ids[2], &ids[3]);
    let on = |cid: &str| (format!("/api/companies/{cid}/ai/enabled"), json!({ "enabled": true, "consent": true }));

    // Off by default; only an owner or admin switches it on, and only with the responsibility consent.
    let ai = ceo.ok("GET", &format!("/api/companies/{a}/ai"), None).await;
    assert_eq!(ai["ai_enabled"], false);
    let (status, _) = ceo.call("POST", &format!("/api/companies/{a}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no AI at all while it is off");
    let acct_email = format!("aiscope-acct-{run}@falcon.ae");
    let invite = ceo
        .ok(
            "POST",
            &format!("/api/companies/{a}/invitations"),
            Some(json!({ "email": acct_email, "role": "accountant" })),
        )
        .await;
    let mut acct = Browser::new(&app);
    acct.register("Omar", &acct_email, pw).await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (path, body) = on(a);
    assert_eq!(acct.call("PUT", &path, Some(body.clone())).await.0, StatusCode::FORBIDDEN, "accountants cannot");
    let (status, err) = ceo.call("PUT", &path, Some(json!({ "enabled": true }))).await;
    assert_eq!((status, err["fields"]["consent"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let sw = ceo.ok("PUT", &path, Some(body)).await;
    assert_eq!((sw["ai_enabled"].as_bool(), sw["ai_enabled_by"].as_str()), (Some(true), Some("Aisha")));
    assert!(sw["ai_enabled_at"].is_string() && sw["ai_consent_version"] == 1);
    let (path, body) = on(b);
    ceo.ok("PUT", &path, Some(body)).await;
    let me = ceo.ok("GET", "/api/me", None).await;
    let flags: Vec<bool> =
        me["companies"].as_array().unwrap().iter().map(|c| c["ai_enabled"].as_bool().unwrap()).collect();
    assert_eq!(flags, [true, true, false, false]);
    let audit = ceo.ok("GET", &format!("/api/companies/{a}/audit"), None).await;
    assert!(audit.as_array().unwrap().iter().any(|e| e["action"] == "ai.enabled"));

    // A token is granted AI-enabled companies only.
    let new_token =
        |companies: Value| json!({ "name": "Bot", "scope": "write", "expires_days": 30, "company_ids": companies });
    let (status, err) =
        ceo.call("POST", &format!("/api/companies/{a}/tokens"), Some(new_token(json!([a, b, c])))).await;
    assert_eq!(
        (status, err["fields"]["company_ids"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("ai_disabled"))
    );
    let created = ceo.ok("POST", &format!("/api/companies/{a}/tokens"), Some(new_token(json!([a, b])))).await;
    let token = created["token"].as_str().unwrap().to_string();
    let mut granted = vec![a.clone(), b.clone()];
    granted.sort();
    assert_eq!(seals(&db, &token).await, granted, "keys sealed for the two granted companies, none for the others");

    // It reaches those two and nothing else; the others do not even exist for it.
    for cid in [a, b] {
        assert_eq!(
            bearer(&app, &token, "GET", &format!("/api/companies/{cid}/customers"), None).await.0,
            StatusCode::OK
        );
    }
    for cid in [c, d] {
        assert_eq!(
            bearer(&app, &token, "GET", &format!("/api/companies/{cid}/customers"), None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(bearer(&app, &token, "GET", &format!("/api/companies/{cid}"), None).await.0, StatusCode::NOT_FOUND);
    }
    let (_, me) = bearer(&app, &token, "GET", "/api/me", None).await;
    let seen: Vec<&str> = me["companies"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(seen, [a.as_str(), b.as_str()]);
    let (status, err) = bearer(&app, &token, "PUT", &path, Some(json!({ "enabled": false }))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("token_not_allowed")),
        "AI cannot switch AI"
    );

    // MCP: list_companies shows the two, and every call names one of them.
    let tools = mcp(&app, &token, "tools/list", json!({})).await;
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], "list_companies");
    let search = tools.iter().find(|t| t["name"] == "search_customers").unwrap();
    assert!(search["inputSchema"]["required"].as_array().unwrap().contains(&json!("company_id")));
    let listed = mcp(&app, &token, "tools/call", json!({ "name": "list_companies", "arguments": {} })).await;
    let names: Vec<&str> = listed["result"]["structuredContent"]["companies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Alpha LLC", "Bravo LLC"]);
    let call = |args: Value| json!({ "name": "search_customers", "arguments": args });
    assert_eq!(mcp(&app, &token, "tools/call", call(json!({ "query": "x" }))).await["result"]["isError"], true);
    assert_eq!(
        mcp(&app, &token, "tools/call", call(json!({ "query": "x", "company_id": c }))).await["result"]["isError"],
        true,
        "a company that was not granted cannot be named"
    );
    assert_eq!(
        mcp(&app, &token, "tools/call", call(json!({ "query": "x", "company_id": a }))).await["result"]["isError"],
        false
    );

    // A write repeated under its key is done once, over MCP and over the HTTP API; a refused call frees the key.
    let keyed = async |key: &str, path: &str, body: &Value| -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("idempotency-key", key)
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        (status, serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap())
    };
    let address = json!({ "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" });
    let mut create = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": { "name": "create_customer", "arguments": { "company_id": a, "kind": "individual", "street": "Khalifa St",
                    "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } } });
    let key = uuid::Uuid::new_v4().to_string();
    let (_, nameless) = keyed(&key, "/mcp", &create).await;
    assert_eq!(nameless["result"]["isError"], true, "{nameless}");
    create["params"]["arguments"]["name"] = json!("Palm Garden");
    let first = keyed(&key, "/mcp", &create).await;
    assert_eq!(first.1["result"]["isError"], false, "{}", first.1);
    assert_eq!(keyed(&key, "/mcp", &create).await, first);
    let (key, path) = (uuid::Uuid::new_v4().to_string(), format!("/api/companies/{a}/customers"));
    let body = json!({ "kind": "individual", "name": "Oasis Garden", "address": address });
    let first = keyed(&key, &path, &body).await;
    assert_eq!((first.0, keyed(&key, &path, &body).await), (StatusCode::CREATED, first.clone()));
    let customers = ceo.ok("GET", &path, None).await;
    assert_eq!(customers.as_array().unwrap().len(), 2, "{customers}");

    // OAuth grants follow the same rule.
    let (status, err) = ceo
        .call(
            "POST",
            "/api/oauth/authorize",
            Some(json!({ "client_id": uuid::Uuid::now_v7(), "company_ids": [c], "redirect_uri": "https://x.test/cb",
                         "code_challenge": "a".repeat(43), "code_challenge_method": "S256", "scope": "read" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");

    // In-app AI in a company where it is off is refused too.
    let (status, err) = ceo.call("POST", &format!("/api/companies/{c}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("ai_disabled")));
    let (status, _) = ceo
        .call(
            "PUT",
            &format!("/api/companies/{c}/ai"),
            Some(json!({ "provider": "anthropic", "api_key": "k", "consent": true })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a provider is chosen after AI is switched on");

    // Key rotation re-seals the granted key; the token keeps working.
    let before = key_version(&db, a).await;
    ceo.ok("POST", &format!("/api/companies/{a}/rotate-key"), None).await;
    assert_eq!(key_version(&db, a).await, before + 1);
    assert_eq!(bearer(&app, &token, "GET", &format!("/api/companies/{a}/customers"), None).await.0, StatusCode::OK);

    // Switching AI off cuts every connector off at once and rotates the key.
    let before = key_version(&db, b).await;
    // ...but only on an explicit request: an empty body is refused and changes nothing.
    let (status, _) = ceo.call("PUT", &format!("/api/companies/{b}/ai/enabled"), Some(json!({}))).await;
    assert!(status.is_client_error(), "{status}");
    assert_eq!(key_version(&db, b).await, before, "nothing rotated");
    let sw = ceo.ok("PUT", &format!("/api/companies/{b}/ai/enabled"), Some(json!({ "enabled": false }))).await;
    assert_eq!((sw["ai_enabled"].as_bool(), sw["ai_enabled_by"].as_str()), (Some(false), None));
    assert_eq!(key_version(&db, b).await, before + 1, "the key is rotated");
    assert_eq!(seals(&db, &token).await, std::slice::from_ref(a));
    assert_eq!(
        bearer(&app, &token, "GET", &format!("/api/companies/{b}/customers"), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(bearer(&app, &token, "GET", &format!("/api/companies/{a}/customers"), None).await.0, StatusCode::OK);
    let audit = ceo.ok("GET", &format!("/api/companies/{b}/audit"), None).await;
    let off = audit.as_array().unwrap().iter().find(|e| e["action"] == "ai.disabled").unwrap();
    assert_eq!(off["details"]["grants_revoked"], 1);

    // A member's tokens lose the company when the member is removed.
    let acct_token = acct
        .ok("POST", &format!("/api/companies/{a}/tokens"), Some(json!({ "name": "Omar's", "scope": "read" })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        bearer(&app, &acct_token, "GET", &format!("/api/companies/{a}/customers"), None).await.0,
        StatusCode::OK
    );
    let acct_id = acct.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    ceo.ok("DELETE", &format!("/api/companies/{a}/members/{acct_id}"), None).await;
    assert!(seals(&db, &acct_token).await.is_empty());
    assert_eq!(bearer(&app, &acct_token, "GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);

    // With AI off in its last company, the token is gone.
    ceo.ok("PUT", &format!("/api/companies/{a}/ai/enabled"), Some(json!({ "enabled": false }))).await;
    assert_eq!(bearer(&app, &token, "GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM api_tokens WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&token["einv_".len().."einv_".len() + 32]).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// A company with AI on and a full-scope token: the browser, its path, the token and the app.
async fn assisted(name: &str) -> Option<(Router, Browser, String, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("{name}-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = format!("/api/companies/{}", company(&mut ceo, "Falcon").await);
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let scope = json!({ "name": "Bot", "scope": "full", "expires_days": 30 });
    let token = ceo.ok("POST", &format!("{base}/tokens"), Some(scope)).await["token"].as_str().unwrap().to_string();
    Some((app, ceo, base, token))
}

fn day(offset: i64) -> String {
    let uae = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4));
    (uae.date() + time::Duration::days(offset)).to_string()
}

fn num(v: &Value) -> rust_decimal::Decimal {
    v.as_str().unwrap_or_else(|| panic!("{v}")).parse().unwrap()
}

/// A tool changes what it names and keeps the rest of a line: the stock item sold and returned through it moves the stock
/// as on the page. What it does not take comes back by name, and nothing is saved.
#[tokio::test]
async fn a_tool_changes_what_it_names_and_nothing_else() {
    let Some((app, mut ceo, base, token)) = assisted("aichange").await else { return };
    let tool = async |name: &str, args: Value| {
        let v = mcp(&app, &token, "tools/call", json!({ "name": name, "arguments": args })).await;
        (v["result"]["isError"] == true, v["result"]["structuredContent"].clone())
    };
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "DED",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let item = json!({ "name": "Paper A4", "item_type": "G", "hs_code": "480256", "unit_code": "C62", "price": "20",
                       "currency": "AED", "tax_category": "S", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let received = json!({ "kind": "receipt", "date": day(-1), "quantity": "100", "unit_cost": "8" });
    ceo.ok("POST", &format!("{base}/items/{item}/movements"), Some(received)).await;
    let stock = async |b: &mut Browser| {
        let s = b.ok("GET", &format!("{base}/items/{item}"), None).await["stock"].clone();
        (num(&s["on_hand"]), num(&s["value"]))
    };
    let d = |s: &str| s.parse::<rust_decimal::Decimal>().unwrap();

    // Ten pieces, typed on the page; the assistant makes them five from the draft it read.
    let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": day(0), "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Paper A4", "item_type": "G",
        "hs_code": "480256", "quantity": "10", "unit_code": "C62", "unit_price": "20", "tax_category": "S", "item_id": item }] });
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let mut lines = tool("get_invoice", json!({ "invoice": draft })).await.1["lines"].clone();
    lines[0]["quantity"] = json!("5");
    let (failed, out) = tool("update_invoice_draft", json!({ "invoice": draft, "changes": { "lines": lines } })).await;
    assert!(!failed && out["updated"]["total"] == "105.00" && out["updated"]["removed_lines"] == json!([]), "{out}");
    let issued = ceo.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
    assert_eq!(issued["lines"][0]["item_id"], item.as_str(), "{issued}");
    assert_eq!(stock(&mut ceo).await, (d("95"), d("760")), "five sold at 8 each");
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={}", day(0)), None).await;
    let sold = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "5000").cloned().unwrap_or_default();
    assert_eq!(num(&sold["debit"]) - num(&sold["credit"]), d("40"), "{tb}");

    // Four come back, named by the item and the quantity alone.
    let back = json!({ "invoice": issued["number"], "reason_code": "DL8.61.1.D", "lines": [{ "item_id": item, "quantity": 4 }] });
    let (failed, note) = tool("create_credit_note_draft", back).await;
    assert!(!failed && note["created"]["total"] == "84.00", "{note}");
    let note = note["created"]["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    assert_eq!(stock(&mut ceo).await, (d("99"), d("792")));
    let vague = json!({ "invoice": issued["number"], "lines": [{ "description": "Sheets", "unit_price": "1" }] });
    let (failed, out) = tool("create_credit_note_draft", vague).await;
    assert!(failed && out["fields"]["lines.0.description"] == "matches_no_line", "{out}");

    // An exempt line, changed later without losing its reason; a new line takes its item from the catalogue.
    let rent = json!({ "customer_id": customer, "lines": [{ "description": "Flat rent", "unit_price": "5000",
        "tax_category": "E", "exemption_code": "DL8.46.2" }, { "item_id": item, "quantity": "2" }] });
    let (failed, out) = tool("create_invoice_draft", rent).await;
    assert!(!failed && out["created"]["total"] == "5042.00", "5,000 exempt and 40 + 2: {out}");
    let rent = out["created"]["id"].as_str().unwrap().to_string();
    for (changes, field, code) in [
        (json!({ "due": day(30) }), "changes.due", "unknown_field"),
        (json!({ "exchange_rate": "3.67" }), "exchange_rate", "not_taken"),
        (
            json!({ "lines": [{ "description": "Flat rent", "tax_category": "Z", "exemption_code": "DL8.46.2" }] }),
            "lines.0.exemption_code",
            "not_taken",
        ),
        (json!({ "lines": [{ "description": "Something else" }] }), "lines.0.description", "matches_no_line"),
        (json!({ "lines": [] }), "lines", "required"),
        (json!({ "lines": "Flat rent" }), "changes.lines", "invalid"),
    ] {
        let before = ceo.ok("GET", &format!("{base}/invoices/{rent}"), None).await;
        let (failed, out) = tool("update_invoice_draft", json!({ "invoice": rent, "changes": changes })).await;
        assert!(failed && out["fields"][field] == code, "{changes}: {out}");
        assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{rent}"), None).await, before, "nothing saved");
    }
    // Without lines they stay as they are.
    let (failed, out) = tool("update_invoice_draft", json!({ "invoice": rent, "changes": { "notes": "PO 42" } })).await;
    assert!(!failed && out["updated"]["total"] == "5042.00" && out["updated"]["removed_lines"] == json!([]), "{out}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{rent}"), None).await["notes"], "PO 42");
    // An item sold twice, at the retail price and at 50 by contract, given in the other order: three at 50 and one at 100
    // are 250, with VAT 262.50.
    let twice = json!({ "customer_id": customer, "lines": [
        { "item_id": item, "description": "Retail", "unit_price": "100" },
        { "item_id": item, "description": "Contract", "unit_price": "50" }] });
    let (_, out) = tool("create_invoice_draft", twice).await;
    let twice = out["created"]["id"].as_str().unwrap().to_string();
    let change = json!({ "lines": [{ "item_id": item, "description": "Contract", "quantity": "3" },
                                   { "item_id": item, "description": "Retail", "quantity": "1" }] });
    let (failed, out) = tool("update_invoice_draft", json!({ "invoice": twice, "changes": change })).await;
    assert!(!failed && out["updated"]["total"] == "262.50", "{out}");
    let change = json!({ "lines": [{ "item_id": item, "quantity": "3" }, { "item_id": item, "quantity": "1" }] });
    let (failed, out) = tool("update_invoice_draft", json!({ "invoice": twice, "changes": change })).await;
    assert!(failed && out["fields"]["lines.0.description"] == "matches_several_lines", "{out}");
    let changes = json!({ "due_date": day(30), "lines": [{ "description": "Flat rent", "unit_price": "6000" }] });
    let (failed, out) = tool("update_invoice_draft", json!({ "invoice": rent, "changes": changes })).await;
    assert!(!failed && out["updated"]["removed_lines"] == json!(["Paper A4"]), "{out}");
    let after = ceo.ok("GET", &format!("{base}/invoices/{rent}"), None).await;
    assert_eq!(
        (
            after["lines"][0]["exemption_code"].as_str(),
            after["due_date"].as_str(),
            after["totals"]["tax_inclusive"].as_str()
        ),
        (Some("DL8.46.2"), Some(day(30).as_str()), Some("6000.00")),
        "{after}"
    );

    // --- Purchases: a document of two lines is changed line by line, never by a total or category it has no use for.
    let two = json!({ "date": day(-3), "supplier_name": "Shop LLC", "supplier_trn": "100222333444003", "description": "Two", "currency": "AED",
        "lines": [{ "description": "Paper", "category": "office", "net_amount": "100" },
                  { "description": "Hall", "category": "rent", "net_amount": "200" }] });
    let two = ceo.ok("POST", &format!("{base}/expenses"), Some(two)).await;
    assert_eq!((num(&two["net_amount"]), num(&two["vat_amount"])), (d("300"), d("15")), "5 and 10 of VAT: {two}");
    let id = two["id"].as_str().unwrap().to_string();
    let two = ceo.ok("GET", &format!("{base}/expenses/{id}"), None).await;
    for (changes, field) in [
        (json!({ "net_amount": "400", "vat_amount": "20" }), "net_amount"),
        (json!({ "category": "entertainment", "recoverable_percent": "0" }), "category"),
    ] {
        let (failed, out) = tool("update_expense", json!({ "expense_id": id, "changes": changes })).await;
        assert!(failed && out["fields"][field] == "not_taken", "{changes}: {out}");
    }
    let (failed, out) = tool("update_expense", json!({ "expense_id": id, "changes": { "lines": [] } })).await;
    assert!(failed && out["fields"]["lines"] == "required", "the lines and what each recovers stay: {out}");
    assert_eq!(ceo.ok("GET", &format!("{base}/expenses/{id}"), None).await, two, "nothing saved");
    let changes = json!({ "lines": [{ "description": "Paper" }, { "description": "Hall", "category": "entertainment", "net_amount": 400 }] });
    let (failed, out) = tool("update_expense", json!({ "expense_id": id, "changes": changes })).await;
    assert!(!failed, "{out}");
    // 5 of the paper; 20 on the 400 hall for a client dinner, none of it recovered.
    let e = ceo.ok("GET", &format!("{base}/expenses/{id}"), None).await;
    assert_eq!((num(&e["vat_amount"]), num(&e["totals"]["recoverable_vat_aed"])), (d("25"), d("5")), "{e}");
}

/// A purchase gets the VAT and recovery the page fills in, whoever leaves them out: a tool, the API, a recurring bill or a
/// row of a file.
#[tokio::test]
async fn vat_left_out_is_the_same_everywhere() {
    let Some((app, mut ceo, base, token)) = assisted("aivat").await else { return };
    let tool = async |name: &str, args: Value| {
        let v = mcp(&app, &token, "tools/call", json!({ "name": name, "arguments": args })).await;
        assert_eq!(v["result"]["isError"], false, "{v}");
        v["result"]["structuredContent"].clone()
    };
    // (what is given, VAT in dirhams, recovered). 5% of 100.09 is 5.0045 dollars, at 3.6725 AED 18.38.
    let usd = json!({ "treatment": "reverse_charge", "supplier_country": "US", "currency": "USD", "exchange_rate": "3.6725", "net_amount": "100.09" });
    let goods = json!({ "treatment": "import_goods", "supplier_country": "CN", "net_amount": "10000", "import_value": "12000" });
    for (n, (given, vat, recovered)) in [
        (json!({ "net_amount": "1000" }), "50.00", "50.00"),
        (json!({ "net_amount": "1000", "category": "entertainment" }), "50.00", "0.00"),
        (goods, "600.00", "600.00"),
        (usd, "18.38", "18.38"),
    ]
    .into_iter()
    .enumerate()
    {
        let body = |by: &str| {
            let mut b = json!({ "date": day(-3), "supplier_name": "Shop LLC", "description": "Goods", "document_number": format!("{by}-{n}") });
            b.as_object_mut().unwrap().extend(given.as_object().unwrap().clone());
            b
        };
        tool("create_expense", body("tool")).await;
        ceo.ok("POST", &format!("{base}/expenses"), Some(body("api"))).await;
        let file = ceo.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": [body("file")] }))).await;
        assert_eq!(file["created"]["expenses"], 1, "{file}");
        let all = ceo.ok("GET", &format!("{base}/expenses"), None).await;
        for by in ["tool", "api", "file"] {
            let number = format!("{by}-{n}");
            let e = all.as_array().unwrap().iter().find(|e| e["document_number"] == number.as_str()).unwrap();
            let t = &e["totals"];
            assert_eq!(
                (t["vat_aed"].as_str(), t["recoverable_vat_aed"].as_str()),
                (Some(vat), Some(recovered)),
                "{number}: {e}"
            );
        }
    }
    let bill = json!({ "supplier_name": "Gym", "description": "Staff party", "net_amount": "1000", "category": "entertainment" });
    let mut asked = bill.clone();
    (asked["frequency"], asked["start_date"]) = (json!("monthly"), json!(day(10)));
    let by_tool = tool("create_recurring_bill", asked).await["created"]["id"].as_str().unwrap().to_string();
    let schedule = json!({ "frequency": "monthly", "start_date": day(10), "bill": bill });
    let by_api =
        ceo.ok("POST", &format!("{base}/recurring-bills"), Some(schedule)).await["id"].as_str().unwrap().to_string();
    for id in [by_tool, by_api] {
        let r = ceo.ok("GET", &format!("{base}/recurring-bills/{id}"), None).await;
        assert_eq!(
            (num(&r["bill"]["vat_amount"]), num(&r["bill"]["recoverable_percent"])),
            (50.into(), 0.into()),
            "{r}"
        );
    }
}
