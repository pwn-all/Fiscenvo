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
