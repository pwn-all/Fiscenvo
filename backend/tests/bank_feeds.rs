//! Bank feeds through a fake bank bridge (protocol v1, docs/BANK-CONNECTORS.md): connecting with
//! credentials and through a consent redirect, account mapping, sync through the import pipeline
//! with dedupe, refreshed connections, expired consent, roles, residency and disconnecting; IBAN checks with the bank
//! (`verify_iban`) for suppliers and employees; the bank's notifications (events) paired with statement lines.
mod common;

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::{Json, routing::get, routing::post};
use common::{Browser, test_config};
use fiscenvo::bankfeeds::Bridge;
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use tokio::sync::Notify;

const TOKEN: &str = "bridge-secret";
const SECRET: &str = "very-secret-credential";

#[derive(Default)]
struct Fake {
    calls: Vec<(String, Value)>,
    expired: bool,
    /// The second statements page is this text, with status 200 (cut off, or a gateway's web page).
    second_page: Option<&'static str>,
    /// Every statements page has a next cursor (more than the sync reads in one go).
    endless: bool,
    /// A connect request signals the first and waits for the second before answering.
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
    /// The consent "page" is a script, not an https address.
    script_redirect: bool,
    /// The next `verify_iban` signals the first and waits for the second before answering.
    hold_verify: Option<(Arc<Notify>, Arc<Notify>)>,
}

/// `verify_iban` by the IBAN's last digit: 0 no account, 9 another holder, 1 not offered to this client, 2 refused,
/// 3 an answer about another IBAN, 4 the bank unavailable; any other the holder.
fn verify_answer(b: &Value) -> (StatusCode, Value) {
    let iban = b["iban"].as_str().unwrap_or_default();
    let answer = |valid: bool, result: &str, title: Option<&str>| {
        json!({ "iban": iban, "valid": valid, "result": result, "account_title": title, "bank_name": "Demo Bank",
                "bic": "DEMOAEAD", "reference": format!("REF-{}", &iban[iban.len().saturating_sub(4)..]),
                "checked_at": "2026-12-14T10:00:00Z" })
    };
    let error = |status: StatusCode, code: &str| (status, json!({ "error": code, "message": "fake" }));
    // As the bridge does: the expected name is one line.
    if b["name"].as_str().is_some_and(|n| n.chars().any(char::is_control)) {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    match iban.chars().last() {
        Some('0') => (StatusCode::OK, answer(false, "not_matched", None)),
        Some('9') => (StatusCode::OK, answer(true, "not_matched", Some("OasXXX RetXXX"))),
        Some('1') => error(StatusCode::NOT_IMPLEMENTED, "not_supported"),
        Some('2') => error(StatusCode::BAD_REQUEST, "invalid_request"),
        Some('3') => (StatusCode::OK, json!({ "iban": "AE070331234567890123456", "valid": true, "result": "matched" })),
        Some('4') => error(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        _ => (StatusCode::OK, answer(true, "matched", Some("FalXXX SupXXX LLCXXX"))),
    }
}

type Shared = Arc<Mutex<Fake>>;

fn authorised(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
}

/// A bridge with three providers: "demo" (credentials, a test environment), "demo-redirect" (consent page) and
/// "demo-live" (credentials, live).
async fn fake_bridge() -> (String, Shared) {
    let fake: Shared = Arc::default();
    let rec = |f: &Shared, path: &str, body: &Value| f.lock().unwrap().calls.push((path.into(), body.clone()));
    let deny = || (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid_request", "message": "token" })));
    let f1 = fake.clone();
    let f2 = fake.clone();
    let f3 = fake.clone();
    let f4 = fake.clone();
    let f5 = fake.clone();
    let f6 = fake.clone();
    let f7 = fake.clone();
    let router = axum::Router::new()
        .route(
            "/v1/providers",
            get(move |h: HeaderMap| async move {
                if !authorised(&h) {
                    return deny();
                }
                (StatusCode::OK, Json(json!({ "providers": [
                    { "id": "demo", "name": "Demo Bank", "country": "AE", "auth": "credentials",
                      "fields": [{ "name": "client_id", "label": "Client id", "secret": false, "required": true },
                                 { "name": "client_secret", "label": "Client secret", "secret": true, "required": true }],
                      "features": ["statements", "balances", "verify_iban"], "sandbox": true },
                    { "id": "demo-redirect", "name": "Demo Consent Bank", "country": "AE", "auth": "redirect",
                      "fields": [], "features": ["statements"] },
                    { "id": "demo-live", "name": "Demo Live Bank", "country": "AE", "auth": "credentials",
                      "fields": [{ "name": "client_id", "label": "Client id", "secret": false, "required": true }],
                      "features": ["statements", "verify_iban"] }] })))
            }),
        )
        .route(
            "/v1/connections",
            post(move |h: HeaderMap, Json(b): Json<Value>| async move {
                rec(&f1, "connect", &b);
                let hold = f1.lock().unwrap().hold.clone();
                if let Some((arrived, go)) = hold {
                    arrived.notify_one();
                    go.notified().await;
                }
                if !authorised(&h) {
                    return deny();
                }
                if b["provider"] == "demo-redirect" {
                    let scheme = if f1.lock().unwrap().script_redirect { "javascript:alert(1)//" } else { "https://" };
                    let url = format!("{scheme}consent.example/authorize?state={}", b["state"].as_str().unwrap());
                    return (StatusCode::OK, Json(json!({ "status": "redirect", "redirect_url": url, "pending": "pend-1" })));
                }
                if b["credentials"]["client_secret"] == "wrong" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid_credentials", "message": "no" })));
                }
                (StatusCode::OK, Json(json!({ "status": "connected", "connection": "conn-1" })))
            }),
        )
        .route(
            "/v1/connections/complete",
            post(move |Json(b): Json<Value>| async move {
                rec(&f2, "complete", &b);
                if b["pending"] == "pend-1" && b["callback"]["code"] == "ok" {
                    (StatusCode::OK, Json(json!({ "status": "connected", "connection": "conn-r1" })))
                } else {
                    (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_request", "message": "callback" })))
                }
            }),
        )
        .route(
            "/v1/accounts",
            post(move |Json(b): Json<Value>| async move {
                rec(&f3, "accounts", &b);
                Json(json!({ "connection": "conn-2", "accounts": [
                    { "id": "ext-aed", "name": "Current", "iban": "AE070331234567890123456", "currency": "AED" },
                    { "id": "ext-usd", "name": "Dollar", "currency": "USD" }] }))
            }),
        )
        .route(
            "/v1/statements",
            post(move |Json(b): Json<Value>| async move {
                rec(&f4, "statements", &b);
                if f4.lock().unwrap().expired {
                    let error = json!({ "error": "consent_expired", "message": "again" });
                    return (StatusCode::UNAUTHORIZED, Json(error)).into_response();
                }
                if let Some(text) = f4.lock().unwrap().second_page.filter(|_| !b["cursor"].is_null()) {
                    return text.into_response();
                }
                if f4.lock().unwrap().endless {
                    let n: u32 = b["cursor"].as_str().and_then(|c| c.trim_start_matches('c').parse().ok()).unwrap_or(0) + 1;
                    let line = json!({ "id": format!("e{n}"), "booking_date": "2026-12-04", "amount": "1.00", "currency": "AED" });
                    return Json(json!({ "lines": [line], "next_cursor": format!("c{n}") })).into_response();
                }
                let line = |id: &str, date: &str, amount: &str| {
                    json!({ "id": id, "booking_date": date, "amount": amount, "currency": "AED", "description": format!("Line {id}") })
                };
                let page = if b["cursor"].is_null() {
                    json!({ "lines": [line("t1", "2026-12-01", "500.00"), line("t2", "2026-12-02", "-120.50")], "next_cursor": "p2" })
                } else {
                    json!({ "connection": "conn-3", "lines": [
                        line("t3", "2026-12-03", "250.00"),
                        { "id": "t4", "booking_date": "2026-12-03", "amount": "10.00", "currency": "USD", "description": "Other currency" },
                        { "id": "t5", "booking_date": "03/12/2026", "amount": "1", "currency": "AED" }] })
                };
                Json(page).into_response()
            }),
        )
        .route(
            "/v1/balances",
            post(move |Json(b): Json<Value>| async move {
                rec(&f5, "balances", &b);
                Json(json!({ "current": "1600.00", "available": "1600.00", "currency": "AED", "as_of": "2026-12-03T10:00:00Z" }))
            }),
        )
        .route(
            "/v1/connections/revoke",
            post(move |Json(b): Json<Value>| async move {
                rec(&f6, "revoke", &b);
                Json(json!({ "ok": true }))
            }),
        )
        .route(
            "/v1/verify_iban",
            post(move |h: HeaderMap, Json(b): Json<Value>| async move {
                rec(&f7, "verify_iban", &b);
                let hold = f7.lock().unwrap().hold_verify.take();
                if let Some((arrived, go)) = hold {
                    arrived.notify_one();
                    go.notified().await;
                }
                if !authorised(&h) {
                    return deny();
                }
                let (status, body) = verify_answer(&b);
                (status, Json(body))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, fake)
}

async fn member(app: &axum::Router, owner: &mut Browser, base: &str, role: &str, run: &str) -> Browser {
    let email = format!("{role}-{run}@falcon.ae");
    let token =
        owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await["token"]
            .as_str()
            .unwrap()
            .to_string();
    let mut b = Browser::new(app);
    b.register(role, &email, "correct horse battery staple").await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    b
}

#[tokio::test]
async fn bank_feeds_through_the_bridge() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url.clone(), token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("feeds-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let feeds = format!("{base}/bank-feeds");
    let main = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "1000" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut viewer = member(&app, &mut ceo, &base, "viewer", &run).await;
    let mut acct = member(&app, &mut ceo, &base, "accountant", &run).await;

    let list = ceo.ok("GET", &feeds, None).await;
    assert_eq!((list["configured"].as_bool(), list["connections"].as_array().map(Vec::len)), (Some(true), Some(0)));
    let providers = ceo.ok("GET", &format!("{feeds}/providers"), None).await;
    assert_eq!(providers["providers"][0]["name"], "Demo Bank");

    // --- Roles: viewers read, accountants sync, only owners and admins connect -------------------------
    let connect = json!({ "provider": "demo", "credentials": { "client_id": "C-1", "client_secret": SECRET } });
    assert_eq!(viewer.call("GET", &feeds, None).await.0, StatusCode::OK);
    assert_eq!(viewer.call("POST", &feeds, Some(connect.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acct.call("POST", &feeds, Some(connect.clone())).await.0, StatusCode::FORBIDDEN);

    // --- Credentials: checked against the provider's fields, refused by the bank ---------------------
    let (status, err) =
        ceo.call("POST", &feeds, Some(json!({ "provider": "demo", "credentials": { "client_id": "C-1" } }))).await;
    assert_eq!(
        (status, err["fields"]["credentials.client_secret"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let bad = json!({ "provider": "demo", "credentials": { "client_id": "C-1", "client_secret": "wrong" } });
    let (status, err) = ceo.call("POST", &feeds, Some(bad)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bank_invalid_credentials")));

    // --- Connected: no secret comes back or stays readable ---------------------------------------------
    let c = ceo.ok("POST", &feeds, Some(connect)).await;
    assert_eq!(c["status"], "connected");
    assert!(!c.to_string().contains(SECRET) && !c.to_string().contains("conn-1"), "{c}");
    let id = c["id"].as_str().unwrap().to_string();
    let raw: Vec<u8> = sqlx::query_scalar("SELECT data FROM bank_feeds WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&id).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = String::from_utf8_lossy(&raw);
    assert!(!raw.contains(SECRET) && !raw.contains("conn-1"), "sealed");

    // --- Accounts and mapping ------------------------------------------------------------------------------
    let a = ceo.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
    assert_eq!(a["accounts"].as_array().unwrap().len(), 2);
    let (status, err) =
        ceo.call("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-usd": main } }))).await;
    assert_eq!(
        (status, err["fields"]["mapping.ext-usd"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("other_currency"))
    );
    assert_eq!(
        acct.call("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": {} }))).await.0,
        StatusCode::FORBIDDEN
    );
    let m = ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    assert_eq!(m["accounts"][0]["mapped_name"], "Main");

    // --- Sync: through the import pipeline, other currencies and malformed lines skipped ----------------
    let s = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let r = &s["accounts"][0];
    assert_eq!(
        (r["imported"].as_u64(), r["skipped"].as_u64(), r["invalid"].as_u64()),
        (Some(3), Some(1), Some(1)),
        "{s}"
    );
    // Opening 1,000 + 500 − 120.50 + 250 = 1,629.50 in the books; the bank says 1,600.
    assert_eq!((r["balance"]["book"].as_str(), r["balance"]["difference"].as_str()), (Some("1629.50"), Some("-29.50")));
    let txs = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await;
    assert_eq!(txs["total"], 3);
    {
        let f = fake.lock().unwrap();
        let sent: Vec<&str> =
            f.calls.iter().filter(|c| c.0 == "statements").filter_map(|c| c.1["connection"].as_str()).collect();
        assert_eq!(sent, ["conn-2", "conn-2"], "the refreshed connection from /accounts is used");
        assert!(
            f.calls.iter().filter(|c| c.0 != "connect").all(|c| c.1.get("credentials").is_none()),
            "credentials sent once"
        );
    }
    // Again: nothing new, the bridge line ids dedupe; the connection from the last page is used now.
    let again = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(
        (again["accounts"][0]["imported"].as_u64(), again["accounts"][0]["duplicates"].as_u64()),
        (Some(0), Some(3))
    );
    assert_eq!(fake.lock().unwrap().calls.iter().rfind(|c| c.0 == "statements").unwrap().1["connection"], "conn-3");
    assert_eq!(ceo.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await["total"], 3);

    // --- A portable backup never carries live connector secrets ------------------------------------------
    let backup =
        ceo.ok("POST", &format!("{base}/export"), Some(json!({ "password": "correct horse battery staple" }))).await;
    assert!(backup["modules"].get("bank_feeds").is_none() && backup["modules"].get("data_migrations").is_none());
    assert!(!backup.to_string().contains("conn-"), "no bridge connection in the backup");

    // --- A mapping change waits for a running sync (each saves the whole connection row) ---------------
    let lease = fiscenvo::try_lock(&db, &format!("bankfeed:{id}")).await.unwrap().unwrap();
    let (status, err) =
        ceo.call("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("sync_running")));
    lease.release().await;

    // --- Remapping starts the new account's own history: no checkpoint from the old one -------------
    let account = async |b: &mut Browser, name: &str| {
        b.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": name, "opening_balance": "0" }))).await["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let second = account(&mut ceo, "Second").await;
    ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": second } }))).await;
    let s = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(s["accounts"][0]["imported"].as_u64(), Some(3), "{s}");
    let from =
        fake.lock().unwrap().calls.iter().rfind(|c| c.0 == "statements" && c.1["cursor"].is_null()).unwrap().1["from"]
            .as_str()
            .unwrap()
            .to_string();
    let window = (fiscenvo::invoices::today() - time::Duration::days(90)).to_string();
    assert_eq!(from, window, "the first-sync window, not the old account's checkpoint");

    // --- A page that breaks off is no empty last page: the sync fails and the next one brings every line -------------
    let broken = account(&mut ceo, "Broken").await;
    ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": broken } }))).await;
    for text in [r#"{ "lines": [{ "id": "t3", "booking_da"#, "<html>Sign in to the network</html>", r#"{ "ok": true }"#]
    {
        fake.lock().unwrap().second_page = Some(text);
        let (status, err) = acct.call("POST", &format!("{feeds}/{id}/sync"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("bank_unavailable")), "{text}");
        let list = ceo.ok("GET", &feeds, None).await;
        assert_eq!(list["connections"][0]["last_error"], "provider_unavailable", "{text}");
    }
    fake.lock().unwrap().second_page = None;
    let s = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(s["accounts"][0]["imported"].as_u64(), Some(3), "both pages: {s}");

    // --- An account with statement lines: the feed takes over after them, never repeating them ---------
    let third = account(&mut ceo, "Third").await;
    let csv = "Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n02/12/2026;FROM A STATEMENT;R1;;500.00;500.00\n";
    ceo.ok("POST", &format!("{base}/bank/accounts/{third}/import"), Some(json!({ "content": csv }))).await;
    let m = ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": third } }))).await;
    assert_eq!(m["accounts"][0]["from"], "2026-12-03", "{m}");
    let s = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(s["accounts"][0]["imported"].as_u64(), Some(1), "only t3 (3 Dec) is after the statement: {s}");
    assert_eq!(ceo.ok("GET", &format!("{base}/bank/transactions?account_id={third}"), None).await["total"], 2);

    // --- A fetch longer than one sync resumes from its cursor before the checkpoint moves --------------
    let fourth = account(&mut ceo, "Fourth").await;
    ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": fourth } }))).await;
    fake.lock().unwrap().endless = true;
    let s = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(s["accounts"][0]["incomplete"], true, "{s}");
    fake.lock().unwrap().endless = false;
    let before = fake.lock().unwrap().calls.len();
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let first_call = fake.lock().unwrap().calls[before..].iter().find(|c| c.0 == "statements").unwrap().1.clone();
    assert!(first_call["cursor"].as_str().is_some_and(|c| c.starts_with('c')), "resumed: {first_call}");

    // --- Expired consent: the connection needs reconnecting ------------------------------------------
    fake.lock().unwrap().expired = true;
    let (status, err) = acct.call("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_consent_expired")));
    let list = viewer.ok("GET", &feeds, None).await;
    assert_eq!(
        (list["connections"][0]["status"].as_str(), list["connections"][0]["last_error"].as_str()),
        (Some("needs_reconnect"), Some("consent_expired"))
    );
    assert_eq!(acct.call("POST", &format!("{feeds}/{id}/sync"), None).await.0, StatusCode::CONFLICT, "not connected");

    // --- Consent redirect: an https page only, and the state must be ours -------------------------------
    fake.lock().unwrap().script_redirect = true;
    let (status, err) = ceo.call("POST", &feeds, Some(json!({ "provider": "demo-redirect" }))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("bank_unavailable")),
        "never sent to the browser"
    );
    fake.lock().unwrap().script_redirect = false;
    let r = ceo.ok("POST", &feeds, Some(json!({ "provider": "demo-redirect" }))).await;
    assert_eq!(r["status"], "redirect");
    let pending = r["id"].as_str().unwrap().to_string();
    let state = r["redirect_url"].as_str().unwrap().split("state=").nth(1).unwrap().to_string();
    let sent = fake.lock().unwrap().calls.iter().rfind(|c| c.0 == "connect").unwrap().1.clone();
    assert!(sent["redirect_uri"].as_str().unwrap().ends_with("/bank-feeds/callback"));
    let complete = format!("{feeds}/{pending}/complete");
    let (status, err) =
        ceo.call("POST", &complete, Some(json!({ "state": "forged", "callback": { "code": "ok" } }))).await;
    assert_eq!((status, err["fields"]["state"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let done =
        ceo.ok("POST", &complete, Some(json!({ "state": state, "callback": { "code": "ok", "state": state } }))).await;
    assert_eq!(done["status"], "connected");

    // --- Disconnect: revoked at the bridge, gone here --------------------------------------------------
    assert_eq!(ceo.call("DELETE", &format!("{feeds}/{pending}"), None).await.0, StatusCode::NO_CONTENT);
    let revoked = fake.lock().unwrap().calls.iter().rfind(|c| c.0 == "revoke").unwrap().1.clone();
    assert_eq!(revoked["connection"], "conn-r1");
    assert_eq!(ceo.ok("GET", &feeds, None).await["connections"].as_array().unwrap().len(), 1);

    // --- Residency: a bridge outside the allowed hosts is refused ------------------------------------------
    let mut cfg = test_config(url);
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    (cfg.residency_ae, cfg.residency_hosts) = (true, vec!["bank-bridge.example.ae".into()]);
    let app2 = fiscenvo::app(AppState::new(db.clone(), cfg));
    let mut again = Browser::new(&app2);
    assert_eq!(again.login_mfa(&ceo_email, "correct horse battery staple").await.0, StatusCode::OK);
    let (status, err) = again.call("GET", &format!("{feeds}/providers"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("residency_blocked")));
}

#[tokio::test]
async fn a_company_bridge_set_in_the_panel() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge().await;
    // No operator bridge. The fake listens on loopback: allowed only with the development switch, as for
    // every URL an admin enters (a second instance below runs without it).
    let mut cfg = test_config(url.clone());
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("bridge-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let feeds = format!("{base}/bank-feeds");
    let bridge = format!("{feeds}/bridge");
    let mut acct = member(&app, &mut ceo, &base, "accountant", &run).await;
    assert_eq!(ceo.ok("GET", &feeds, None).await["configured"], false);
    assert_eq!(acct.call("GET", &bridge, None).await.0, StatusCode::FORBIDDEN);
    let own = json!({ "url": bridge_url, "token": TOKEN });
    assert_eq!(acct.call("PUT", &bridge, Some(own.clone())).await.0, StatusCode::FORBIDDEN);

    // Saved write-only; Test connection lists the providers with the company's token.
    let (status, err) = ceo.call("PUT", &bridge, Some(json!({ "url": bridge_url }))).await;
    assert_eq!((status, err["fields"]["token"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    ceo.ok("PUT", &bridge, Some(json!({ "url": bridge_url, "token": "wrong" }))).await;
    let (status, _) = ceo.call("POST", &format!("{bridge}/test"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "the bridge refused the token");
    let saved = ceo.ok("PUT", &bridge, Some(own)).await;
    assert_eq!((saved["own"].as_bool(), saved["has_token"].as_bool()), (Some(true), Some(true)));
    assert!(!ceo.ok("GET", &bridge, None).await.to_string().contains(TOKEN), "the token is never returned");
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(ceo.ok("POST", &format!("{bridge}/test"), None).await["providers"], 3, "re-sealed by key rotation");
    ceo.ok("PUT", &bridge, Some(json!({ "url": bridge_url }))).await; // the token is kept for the same URL
    assert_eq!(ceo.ok("GET", &feeds, None).await["configured"], true);
    let connect = json!({ "provider": "demo", "credentials": { "client_id": "C-1", "client_secret": SECRET } });
    let c = ceo.ok("POST", &feeds, Some(connect)).await;
    assert!(fake.lock().unwrap().calls.iter().any(|c| c.0 == "connect"), "through the company's bridge");

    // A connection belongs to its bridge: no change of bridge while one exists.
    let elsewhere = json!({ "url": "https://bridge.example.ae", "token": "t" });
    let (status, err) = ceo.call("PUT", &bridge, Some(elsewhere.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_feeds_connected")));
    let (status, err) = ceo.call("DELETE", &bridge, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_feeds_connected")));
    ceo.ok("DELETE", &format!("{feeds}/{}", c["id"].as_str().unwrap()), None).await;

    // The bridge changes while a connection is being made at the old one: that connection is not stored.
    let mut admin = member(&app, &mut ceo, &base, "admin", &run).await;
    let (arrived, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    fake.lock().unwrap().hold = Some((arrived.clone(), go.clone()));
    let connect = json!({ "provider": "demo", "credentials": { "client_id": "C-2", "client_secret": SECRET } });
    let ((status, err), changed) = tokio::join!(ceo.call("POST", &feeds, Some(connect)), async {
        arrived.notified().await;
        let changed = admin.call("PUT", &bridge, Some(elsewhere)).await.0;
        go.notify_one();
        changed
    });
    assert_eq!(changed, StatusCode::OK, "no connection yet");
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bridge_changed")));
    let last = fake.lock().unwrap().calls.last().cloned().unwrap();
    assert_eq!(
        last,
        ("revoke".into(), json!({ "provider": "demo", "connection": "conn-1" })),
        "revoked at the old bridge"
    );
    assert_eq!(ceo.ok("GET", &feeds, None).await["connections"], json!([]));
    assert_eq!(ceo.call("DELETE", &bridge, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ceo.ok("GET", &feeds, None).await["configured"], false);
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1::uuid AND action IN ('bankfeed.bridge_saved', 'bankfeed.bridge_removed')",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(audited.len(), 5, "four saves and the removal");
    assert!(audited.iter().all(|d| !d.contains(TOKEN)));

    // Without the development switch only public https addresses are accepted.
    let strict = fiscenvo::app(AppState::new(db.clone(), test_config(url)));
    let mut again = Browser::new(&strict);
    assert_eq!(again.login_mfa(&ceo_email, "correct horse battery staple").await.0, StatusCode::OK);
    for url in [bridge_url.as_str(), "http://bridge.example.ae", "https://10.0.0.7"] {
        let (status, err) = again.call("PUT", &bridge, Some(json!({ "url": url, "token": TOKEN }))).await;
        assert_eq!(
            (status, err["fields"]["url"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("public_https")),
            "{url}"
        );
    }
}

/// "Verify with your bank" (docs/BANK-CONNECTORS.md "IBAN verification"): a supplier's and an employee's UAE IBAN go
/// to the connection that offers `verify_iban`; the answer is sealed as evidence, the same question is answered from
/// the last day, a mismatch warns on the purchase and the payroll run, and nothing is ever blocked.
#[tokio::test]
async fn iban_checks_with_the_bank() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url.clone(), token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("iban-{run}@falcon.ae"), pw).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let mut viewer = member(&app, &mut ceo, &base, "viewer", &run).await;
    let mut acct = member(&app, &mut ceo, &base, "accountant", &run).await;
    let asked = |f: &Shared| f.lock().unwrap().calls.iter().filter(|c| c.0 == "verify_iban").count();
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let supplier =
        |iban: &str| json!({ "name": "Falcon Supplies LLC", "country": "AE", "iban": iban, "address": dubai });
    let sid = ceo.ok("POST", &format!("{base}/suppliers"), Some(supplier("AE070331234567890123456"))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let check = format!("{base}/suppliers/{sid}/iban-check");

    // --- No connection offers it yet: hidden, and refused ----------------------------------------------
    let st = viewer.ok("GET", &check, None).await;
    assert_eq!(
        (st["iban"].as_str(), st["available"].as_bool(), st["last"].is_null()),
        (Some("AE070331234567890123456"), Some(false), true)
    );
    let (status, err) = acct.call("POST", &check, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
    let connect = json!({ "provider": "demo", "credentials": { "client_id": "C-1", "client_secret": SECRET } });
    ceo.ok("POST", &format!("{base}/bank-feeds"), Some(connect)).await;
    let st = viewer.ok("GET", &check, None).await;
    assert_eq!(
        (st["available"].as_bool(), st["sandbox"].as_bool(), st["provider"].as_str()),
        (Some(true), Some(true), Some("Demo Bank"))
    );

    // --- Viewers read; accountants and above ask the bank, with the supplier's name ------------------
    assert_eq!(viewer.call("POST", &check, None).await.0, StatusCode::FORBIDDEN);
    let first = acct.ok("POST", &check, None).await;
    assert_eq!(
        (
            first["result"].as_str(),
            first["valid"].as_bool(),
            first["warn"].as_bool(),
            first["account_title"].as_str(),
            first["reference"].as_str(),
            first["sandbox"].as_bool()
        ),
        (Some("matched"), Some(true), Some(false), Some("FalXXX SupXXX LLCXXX"), Some("REF-3456"), Some(true)),
        "{first}"
    );
    {
        let f = fake.lock().unwrap();
        let sent = &f.calls.iter().rfind(|c| c.0 == "verify_iban").unwrap().1;
        assert_eq!(
            (sent["provider"].as_str(), sent["connection"].as_str(), sent["iban"].as_str(), sent["name"].as_str()),
            (Some("demo"), Some("conn-1"), Some("AE070331234567890123456"), Some("Falcon Supplies LLC"))
        );
        assert!(sent.get("credentials").is_none());
    }

    // --- The same question within a day: the stored answer, the bank is not asked again ----------------
    let again = ceo.ok("POST", &check, None).await;
    assert_eq!((again["id"].as_str(), again["cached"].as_bool()), (first["id"].as_str(), Some(true)));
    assert_eq!(asked(&fake), 1);
    assert_eq!(viewer.ok("GET", &check, None).await["last"]["id"], first["id"]);

    // --- Sealed as evidence; the audit log has ids only ------------------------------------------------------
    let raw: Vec<u8> = sqlx::query_scalar("SELECT data FROM iban_checks WHERE id = $1::uuid")
        .bind(first["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = String::from_utf8_lossy(&raw);
    assert!(!raw.contains("AE0703312345") && !raw.contains("FalXXX") && !raw.contains("Falcon"), "sealed");
    let audit: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1::uuid AND action = 'iban.checked'",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(audit.len(), 1);
    assert!(audit.iter().all(|a| !a.contains("AE07") && !a.contains("Falcon") && a.contains(&sid)), "{audit:?}");

    // --- Another company's records are out of reach ------------------------------------------------------
    let mut other = Browser::new(&app);
    other.register("Omar", &format!("other-{run}@oasis.ae"), pw).await;
    let mut theirs = profile.clone();
    theirs["legal_name"] = json!("Oasis Retail LLC");
    let cid2 = other.ok("POST", "/api/companies", Some(json!({ "profile": theirs }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        other.call("POST", &format!("/api/companies/{cid2}/suppliers/{sid}/iban-check"), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        other.call("GET", &format!("/api/companies/{cid2}/suppliers/{sid}/iban-check"), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(!other.call("GET", &check, None).await.0.is_success());

    // --- Another holder: the purchase goes ahead and warns -------------------------------------------------
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(supplier("AE230331234567890123459"))).await;
    let mismatch = acct.ok("POST", &check, None).await;
    assert_eq!(
        (mismatch["result"].as_str(), mismatch["warn"].as_bool(), mismatch["cached"].as_bool()),
        (Some("not_matched"), Some(true), None),
        "a new IBAN is a new question"
    );
    let purchase = json!({ "date": "2026-12-01", "supplier_name": "Falcon Supplies LLC", "description": "Goods",
                           "category": "cost_of_sales", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
                           "treatment": "standard" });
    let pid = acct.ok("POST", &format!("{base}/expenses"), Some(purchase)).await["id"].as_str().unwrap().to_string();
    let v = acct.ok("GET", &format!("{base}/expenses/{pid}/verification"), None).await;
    assert_eq!(
        (v["supplier"]["iban_check"]["warn"].as_bool(), v["supplier"]["iban_check"]["account_title"].as_str()),
        (Some(true), Some("OasXXX RetXXX")),
        "{v}"
    );
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(supplier("AE720331234567890123450"))).await;
    let none = acct.ok("POST", &check, None).await;
    assert_eq!((none["valid"].as_bool(), none["warn"].as_bool()), (Some(false), Some(true)), "no such account");

    // --- Failures belong to the call: nothing stored, the connection stays connected ------------------------
    for (iban, status, code) in [
        ("AE180331234567890123452", StatusCode::UNPROCESSABLE_ENTITY, "bank_invalid_request"),
        ("AE880331234567890123453", StatusCode::BAD_GATEWAY, "bank_unavailable"),
        ("AE610331234567890123454", StatusCode::BAD_GATEWAY, "bank_unavailable"),
    ] {
        ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(supplier(iban))).await;
        let (s, e) = acct.call("POST", &check, None).await;
        assert_eq!((s, e["error"].as_str()), (status, Some(code)), "{iban}");
    }
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM iban_checks WHERE company_id = $1::uuid")
        .bind(&cid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored, 3);
    assert_eq!(ceo.ok("GET", &format!("{base}/bank-feeds"), None).await["connections"][0]["status"], "connected");

    // --- A name imported with a tab or a line break goes to the bank as one line --------------------------------
    let mut imported = supplier("AE500331234567890123458");
    imported["name"] = json!("Falcon\tSupplies\nLLC");
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(imported)).await;
    assert_eq!(acct.ok("POST", &check, None).await["name"], "Falcon Supplies LLC");
    assert_eq!(
        fake.lock().unwrap().calls.iter().rfind(|c| c.0 == "verify_iban").unwrap().1["name"],
        "Falcon Supplies LLC"
    );

    // --- Not a UAE IBAN: nothing to verify ------------------------------------------------------------------
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(supplier("GB82WEST12345698765432"))).await;
    let st = viewer.ok("GET", &check, None).await;
    assert_eq!((st["iban"].as_str(), st["available"].as_bool()), (None, Some(false)));
    let (status, err) = acct.call("POST", &check, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("iban_not_verifiable")));

    // --- API tokens: a read token sees it, only a full token asks the bank ---------------------------------
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(supplier("AE070331234567890123456"))).await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await; // tokens need it
    let mut api = Browser::new(&app);
    for (scope, method, expected) in [
        ("read", "GET", StatusCode::OK),
        ("read", "POST", StatusCode::FORBIDDEN),
        ("write", "POST", StatusCode::FORBIDDEN),
        ("full", "POST", StatusCode::OK),
    ] {
        let token = ceo
            .ok(
                "POST",
                &format!("{base}/tokens"),
                Some(json!({ "name": format!("t-{scope}-{method}"), "scope": scope })),
            )
            .await["token"]
            .as_str()
            .unwrap()
            .to_string();
        let req = axum::http::Request::builder()
            .method(method)
            .uri(&check)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::empty())
            .unwrap();
        let (s, body) = api.send(req).await;
        assert_eq!(s, expected, "{scope} {method}: {body}");
    }

    // --- The register of checks carries the bank's latest answer as evidence --------------------------------
    let answers = json!({ "performed_on": "2026-12-01", "person": "legal", "incorporation": true, "identity_document": true,
                          "met": false, "premises": "visit", "premises_fit": true, "risk_address": false, "risk_staff": false,
                          "risk_volume": false, "bank_confirmation": true, "public_review": true });
    acct.ok("POST", &format!("{base}/suppliers/{sid}/checks"), Some(answers)).await;
    let (status, csv) = ceo.call("GET", &format!("{base}/suppliers/checks/export?format=csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    let csv = csv.as_str().unwrap_or_default().to_string();
    assert!(csv.contains("IBAN checked with the bank") && csv.contains("matched · AE070331234567890123456"), "{csv}");

    // --- Employees: owners and admins check salary IBANs; the run warns before the WPS file ---------------
    let employee = |name: &str, person: &str, iban: &str| {
        json!({ "name": name, "person_id": person, "nationality": "IN", "designation": "Engineer", "joining_date": "2026-01-01",
                "routing_code": "803320101", "iban": iban, "basic": "6000", "housing": "2000", "transport": "500",
                "other_allowances": "0" })
    };
    let ravi = ceo
        .ok("POST", &format!("{base}/employees"), Some(employee("Ravi Kumar", "12345678", "AE230331234567890123459")))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let lena = ceo
        .ok("POST", &format!("{base}/employees"), Some(employee("Lena Haddad", "12345679", "AE070331234567890123456")))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let salary = |id: &str| format!("{base}/employees/{id}/iban-check");
    assert_eq!(acct.call("GET", &salary(&ravi), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acct.call("POST", &salary(&ravi), None).await.0, StatusCode::FORBIDDEN);
    let r = ceo.ok("POST", &salary(&ravi), None).await;
    assert_eq!((r["result"].as_str(), r["warn"].as_bool()), (Some("not_matched"), Some(true)));
    assert_eq!(fake.lock().unwrap().calls.iter().rfind(|c| c.0 == "verify_iban").unwrap().1["name"], "Ravi Kumar");
    assert_eq!(ceo.ok("POST", &salary(&lena), None).await["result"], "matched");
    let pay = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!(
        pay["iban_warnings"],
        json!([{ "employee_id": ravi, "result": "not_matched", "valid": true }]),
        "only Ravi's IBAN warns"
    );
    // An employee deleted before any pay takes their checks along: nothing is left for them to evidence.
    let omar = ceo
        .ok("POST", &format!("{base}/employees"), Some(employee("Omar Saleh", "12345681", "AE340331234567890123455")))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(ceo.ok("POST", &salary(&omar), None).await["result"], "matched");
    assert_eq!(ceo.call("DELETE", &format!("{base}/employees/{omar}"), None).await.0, StatusCode::NO_CONTENT);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM iban_checks WHERE subject_id = $1::uuid")
        .bind(&omar)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);

    // --- Switched to a live connection: a test environment's answer of the same question is not reused ---------
    let feeds = format!("{base}/bank-feeds");
    let old = ceo.ok("GET", &feeds, None).await["connections"][0]["id"].as_str().unwrap().to_string();
    ceo.ok("DELETE", &format!("{feeds}/{old}"), None).await;
    ceo.ok("POST", &feeds, Some(json!({ "provider": "demo-live", "credentials": { "client_id": "C-1" } }))).await;
    let before = asked(&fake);
    let live = acct.ok("POST", &check, None).await;
    assert_eq!(
        (live["cached"].as_bool(), live["sandbox"].as_bool(), live["result"].as_str()),
        (None, Some(false), Some("matched")),
        "asked again: {live}"
    );
    assert_eq!(asked(&fake), before + 1);
    assert_eq!(acct.ok("POST", &check, None).await["cached"], true, "a live answer is reused within the day");

    // --- Settings: owners and admins turn IBAN checks off; nothing asks the bank until it is on again ----------
    let switch = format!("{base}/tax-settings/iban-checks");
    assert_eq!(acct.call("PUT", &switch, Some(json!({ "off": true }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ceo.ok("PUT", &switch, Some(json!({ "off": true }))).await["iban_checks_off"], true);
    let st = viewer.ok("GET", &check, None).await;
    assert_eq!(
        (st["available"].as_bool(), st["off"].as_bool(), st["last"]["id"].as_str()),
        (Some(false), Some(true), live["id"].as_str())
    );
    let (status, err) = acct.call("POST", &check, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("iban_checks_off")));
    assert_eq!(asked(&fake), before + 1);
    // Saving the verification policy keeps the switch as it is.
    let policy = format!("{base}/tax-settings/verification");
    ceo.ok("PUT", &policy, Some(json!({ "responsibilities": "The accountant checks new suppliers." }))).await;
    assert_eq!(ceo.ok("GET", &policy, None).await["iban_checks_off"], true);
    let audit: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1::uuid AND action = 'verification.iban_checks_updated'",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(audit, vec![r#"{"off": true}"#.to_string()]);
    // Switched off by one admin while another saves the policy: neither edit undoes the other.
    let sealed_off: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM supplier_check_settings WHERE company_id = $1::uuid")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap();
    ceo.ok("PUT", &switch, Some(json!({ "off": false }))).await;
    // The switch's write, as it commits: the policy's lock taken and the row written.
    let mut switching = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("supplier_check_settings:{cid}"))
        .execute(&mut *switching)
        .await
        .unwrap();
    sqlx::query("UPDATE supplier_check_settings SET data = $2 WHERE company_id = $1::uuid")
        .bind(&cid)
        .bind(&sealed_off)
        .execute(&mut *switching)
        .await
        .unwrap();
    let (mut admin, path) = (ceo.clone(), policy.clone());
    let saving = tokio::spawn(async move {
        admin.call("PUT", &path, Some(json!({ "responsibilities": "The reviewer checks every IBAN." }))).await
    });
    for n in 0.. {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' \
             AND (strpos(query, 'FROM supplier_check_settings') > 0 OR strpos(query, 'pg_advisory_xact_lock') > 0)",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        assert!(n < 500, "the policy's save never waited");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    switching.commit().await.unwrap();
    assert_eq!(saving.await.unwrap().0, StatusCode::OK);
    let p = ceo.ok("GET", &policy, None).await;
    assert_eq!(
        (p["iban_checks_off"].as_bool(), p["responsibilities"].as_str()),
        (Some(true), Some("The reviewer checks every IBAN.")),
        "{p}"
    );
    ceo.ok("PUT", &switch, Some(json!({ "off": false }))).await;
    assert_eq!(viewer.ok("GET", &check, None).await["available"], true);

    // --- Asked twice at once: the second missed the stored answer while the first was at the bank and waits (here on the
    // rate limit) until the first has kept it; it gets that answer, the bank is asked once.
    let gulf =
        json!({ "name": "Gulf Supplies LLC", "country": "AE", "iban": "AE070331234567890123456", "address": dubai });
    let gid = ceo.ok("POST", &format!("{base}/suppliers"), Some(gulf)).await["id"].as_str().unwrap().to_string();
    let twice = format!("{base}/suppliers/{gid}/iban-check");
    let (arrived, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let before = asked(&fake);
    fake.lock().unwrap().hold_verify = Some((arrived.clone(), go.clone()));
    let ask = |b: &Browser| {
        let (mut b, path) = (b.clone(), twice.clone());
        tokio::spawn(async move { b.call("POST", &path, None).await })
    };
    let one = ask(&acct);
    arrived.notified().await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM rate_limits WHERE key = $1 FOR UPDATE")
        .bind(format!("iban-check:{cid}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    let two = ask(&ceo);
    common::wait_blocked(&db, 1, "INSERT INTO rate_limits").await;
    go.notify_one();
    let one = one.await.unwrap();
    tx.commit().await.unwrap();
    let two = two.await.unwrap();
    assert_eq!((one.0, two.0), (StatusCode::OK, StatusCode::OK), "{one:?} {two:?}");
    assert_eq!((two.1["id"].clone(), two.1["cached"].as_bool()), (one.1["id"].clone(), Some(true)), "{two:?}");
    assert_eq!(asked(&fake), before + 1, "the bank is asked once");

    // --- The bank turns the service off for this client: hidden for a day -----------------------------------
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(supplier("AE450331234567890123451"))).await;
    let (status, err) = acct.call("POST", &check, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
    assert_eq!(viewer.ok("GET", &check, None).await["available"], false);
    assert_eq!(ceo.ok("GET", &salary(&lena), None).await["available"], false, "for every IBAN of this connection");
    assert_eq!(ceo.ok("GET", &format!("{base}/bank-feeds"), None).await["connections"][0]["status"], "connected");

    // --- The bridge cannot be reached: not offered, and a call says so -----------------------------------------
    let mut cfg = test_config(url);
    cfg.bank_bridge = Some(Bridge { url: "http://127.0.0.1:9".into(), token: TOKEN.into() });
    let down = fiscenvo::app(AppState::new(db.clone(), cfg));
    let mut ceo2 = Browser::new(&down);
    assert_eq!(ceo2.login_mfa(&format!("iban-{run}@falcon.ae"), pw).await.0, StatusCode::OK);
    assert_eq!(ceo2.ok("GET", &salary(&lena), None).await["available"], false);
    let lisa = ceo2
        .ok("POST", &format!("{base}/employees"), Some(employee("Lisa Ray", "12345680", "AE500331234567890123458")))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, err) = ceo2.call("POST", &salary(&lisa), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("bank_unavailable")));
}

/// A bridge whose bank sends notifications: a queue of events that leave only when acknowledged.
#[derive(Default)]
struct Notifier {
    /// Waiting events, oldest first.
    queue: Vec<Value>,
    /// What the statements call answers.
    lines: Vec<Value>,
    /// Lines of a page past the 200 one sync reads (`lines` are on the first one); empty: one page only.
    later: Vec<Value>,
    /// Every events call: the ids it acknowledged.
    acks: Vec<Vec<String>>,
    /// Acknowledgements are lost: everything comes again.
    forget: bool,
    /// The events call answers this error.
    fail: Option<(StatusCode, &'static str)>,
}

type Notifications = Arc<Mutex<Notifier>>;

async fn notify_bridge() -> (String, Notifications) {
    let fake: Notifications = Arc::default();
    let (f1, f2) = (fake.clone(), fake.clone());
    let router = axum::Router::new()
        .route(
            "/v1/providers",
            get(|| async {
                Json(json!({ "providers": [{ "id": "notify", "name": "Notifying Bank", "country": "AE", "auth": "credentials",
                    "fields": [], "features": ["statements", "events"] }] }))
            }),
        )
        .route("/v1/connections", post(|| async { Json(json!({ "status": "connected", "connection": "nconn-1" })) }))
        .route(
            "/v1/accounts",
            post(|| async {
                Json(json!({ "accounts": [{ "id": "ext-aed", "name": "Current", "currency": "AED" },
                                          { "id": "ext-other", "name": "Other", "currency": "AED" }] }))
            }),
        )
        .route(
            "/v1/statements",
            post(move |Json(b): Json<Value>| {
                let f = f1.lock().unwrap();
                let page: usize = b["cursor"].as_str().map_or(0, |c| c.parse().unwrap());
                let next = (!f.later.is_empty() && page < 200).then(|| (page + 1).to_string());
                let lines = match page {
                    0 => f.lines.clone(),
                    200 => f.later.clone(),
                    _ => Vec::new(),
                };
                async move { Json(json!({ "lines": lines, "next_cursor": next })) }
            }),
        )
        .route(
            "/v1/events",
            post(move |Json(b): Json<Value>| {
                let mut f = f2.lock().unwrap();
                let ack: Vec<String> =
                    b["ack"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(str::to_string)).collect();
                f.acks.push(ack.clone());
                let answer = if let Some((status, code)) = f.fail {
                    (status, Json(json!({ "error": code, "message": "events" })))
                } else {
                    if !f.forget {
                        f.queue.retain(|e| !ack.iter().any(|a| e["id"] == *a));
                    }
                    // Two per answer, so acknowledging takes several calls.
                    let page: Vec<Value> = f.queue.iter().take(2).cloned().collect();
                    (StatusCode::OK, Json(json!({ "events": page, "more": f.queue.len() > 2 })))
                };
                async move { answer }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, fake)
}

fn notified(id: &str, account: &str, date: &str, amount: &str, reference: Option<&str>) -> Value {
    json!({ "id": id, "at": format!("{date}T09:30:00+04:00"), "kind": "transaction", "account": account,
            "line": { "id": format!("n-{id}"), "booking_date": date, "amount": amount, "currency": "AED",
                      "description": format!("Notified {id}"), "bank_reference": reference } })
}

fn booked(id: &str, date: &str, amount: &str, reference: &str) -> Value {
    json!({ "id": id, "booking_date": date, "amount": amount, "currency": "AED", "description": format!("Statement {id}"),
            "counterparty": "Oasis Retail LLC", "balance_after": "900.00", "bank_reference": reference })
}

async fn bearer(app: &axum::Router, token: &str, method: &str, path: &str) -> StatusCode {
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(axum::body::Body::from(json!({ "enabled": false }).to_string()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

/// Two lines notified on Saturday 31 October, reconciled and ignored that day, are booked on Monday 2 November. They
/// keep their day, so October's statement of 10,000.00 is 1,070.00 away. Undone, both take the bank's day and October
/// signs with no difference.
#[tokio::test]
async fn an_undone_line_moves_to_the_day_the_bank_booked_it() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = notify_bridge().await;
    let mut cfg = test_config(url);
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("booked-{run}@falcon.ae"), "correct horse battery staple").await;
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let feeds = format!("{base}/bank-feeds");
    let main = json!({ "name": "Main", "opening_balance": "10000", "opening_date": "2026-10-01" });
    let main = b.ok("POST", &format!("{base}/bank/accounts"), Some(main)).await;
    let (acc, code) = (main["id"].as_str().unwrap(), main["ledger_code"].as_str().unwrap());
    let journal = json!({ "date": "2026-10-01", "memo": "Opening balance",
                          "lines": [{ "account": code, "debit": "10000" }, { "account": "3000", "credit": "10000" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let id = b.ok("POST", &feeds, Some(json!({ "provider": "notify" }))).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
    b.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": acc } }))).await;

    fake.lock().unwrap().queue = vec![
        notified("e1", "ext-aed", "2026-10-31", "-1050.00", Some("R1")),
        notified("e2", "ext-aed", "2026-10-31", "-20.00", Some("R2")),
    ];
    b.ok("POST", &format!("{base}/automation/run"), None).await;
    let line = async |b: &mut Browser, amount: &str| {
        let all = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
        let items = all["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{all}");
        items.iter().find(|l| l["amount"] == amount).unwrap().clone()
    };
    let (fee, small) = (line(&mut b, "-1050.00").await, line(&mut b, "-20.00").await);
    let path = |l: &Value, action: &str| format!("{base}/bank/transactions/{}/{action}", l["id"].as_str().unwrap());
    b.ok("POST", &path(&fee, "categorise"), Some(json!({ "account": "7100" }))).await;
    b.ok("POST", &path(&small, "ignore"), Some(json!({ "ignored": true }))).await;
    fake.lock().unwrap().lines =
        vec![booked("s1", "2026-11-02", "-1050.00", "R1"), booked("s2", "2026-11-02", "-20.00", "R2")];
    b.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let kept = line(&mut b, "-1050.00").await;
    assert_eq!(
        (kept["date"].as_str(), kept["booked_on"].as_str(), kept["status"].as_str()),
        (Some("2026-10-31"), Some("2026-11-02"), Some("categorised"))
    );
    let october = format!("{base}/bank/accounts/{acc}/reconciliation?date=2026-10-31&statement_balance=10000");
    assert_eq!(b.ok("GET", &october, None).await["difference"], "1070.00");

    b.ok("POST", &path(&fee, "reset"), None).await;
    b.ok("POST", &path(&small, "ignore"), Some(json!({ "ignored": false }))).await;
    b.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    for amount in ["-1050.00", "-20.00"] {
        let l = line(&mut b, amount).await;
        assert_eq!((l["date"].as_str(), &l["booked_on"]), (Some("2026-11-02"), &Value::Null), "{l}");
    }
    let sign = json!({ "date": "2026-10-31", "statement_balance": "10000" });
    let signed = b.ok("POST", &format!("{base}/bank/accounts/{acc}/reconciliations"), Some(sign)).await;
    let left: rust_decimal::Decimal = signed["difference"].as_str().unwrap().parse().unwrap();
    assert_eq!((signed["status"].as_str(), left.is_zero()), (Some("locked"), true), "{signed}");
}

#[tokio::test]
async fn bank_notifications_between_statements() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = notify_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url.clone(), token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("notify-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile.clone() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let feeds = format!("{base}/bank-feeds");
    let main = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "1000" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut acct = member(&app, &mut ceo, &base, "accountant", &run).await;
    let mut viewer = member(&app, &mut ceo, &base, "viewer", &run).await;
    let mut admin = member(&app, &mut ceo, &base, "admin", &run).await;
    let id = ceo.ok("POST", &feeds, Some(json!({ "provider": "notify" }))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let lines = async |b: &mut Browser| {
        let v = b.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await;
        let mut items = v["items"].as_array().unwrap().clone();
        items.sort_by_key(|l| l["amount"].as_str().unwrap_or_default().to_string());
        items
    };
    let automation = async |b: &mut Browser| b.ok("POST", &format!("{base}/automation/run"), None).await;

    // --- Notified lines arrive between statements, marked, through the import path -----------------------
    let day = "2026-12-14";
    fake.lock().unwrap().queue = vec![
        notified("e1", "ext-aed", day, "-100.00", Some("R1")),
        notified("e2", "ext-aed", day, "250.00", Some("R2")),
        json!({ "id": "e3", "at": "2026-12-14T11:00:00+04:00", "kind": "payment_status", "status": "completed" }),
        notified("e4", "ext-other", day, "-7.00", Some("R9")),
        notified("e5", "ext-aed", day, "-8.00", None),
    ];
    let r = automation(&mut acct).await;
    assert_eq!(r["bank_feeds"]["notified"], 2, "{r}");
    let got = lines(&mut ceo).await;
    assert_eq!(got.len(), 2, "unmapped account and a line without the bank's reference left out: {got:?}");
    assert!(got.iter().all(|l| l["provisional"] == true));
    {
        let f = fake.lock().unwrap();
        assert!(f.queue.is_empty(), "everything acknowledged, payment status and skipped events too");
        assert_eq!(f.acks[0], Vec::<String>::new());
        assert_eq!(f.acks[1], ["e1", "e2"], "each answer acknowledged with the next call");
    }
    let list = viewer.ok("GET", &feeds, None).await;
    let events = &list["connections"][0]["events"];
    assert_eq!(
        (events["enabled"].as_bool(), events["refused"].as_bool(), events["last_at"].as_str()),
        (Some(true), Some(false), Some("2026-12-14T07:00:00Z")),
        "the newest notification's time: {list}"
    );
    let imports = ceo.ok("GET", &format!("{base}/bank/imports?account_id={main}"), None).await;
    assert_eq!(imports[0]["format"], "notification");

    // --- At least once: lost acknowledgements bring the same events again, and nothing is added twice ---
    fake.lock().unwrap().forget = true;
    fake.lock().unwrap().queue = vec![
        notified("e1", "ext-aed", day, "-100.00", Some("R1")),
        notified("e2", "ext-aed", day, "250.00", Some("R2")),
    ];
    let r = automation(&mut acct).await;
    assert_eq!(r["bank_feeds"]["notified"], 0, "{r}");
    assert_eq!(lines(&mut ceo).await.len(), 2);
    fake.lock().unwrap().forget = false;
    automation(&mut acct).await;
    assert!(fake.lock().unwrap().queue.is_empty());

    // --- The statement pairs with the notified lines: reconciliation kept, the statement's text taken ----
    let debit = lines(&mut ceo).await.into_iter().find(|l| l["amount"] == "-100.00").unwrap();
    let debit_id = debit["id"].as_str().unwrap().to_string();
    acct.ok("POST", &format!("{base}/bank/transactions/{debit_id}/categorise"), Some(json!({ "account": "7100" })))
        .await;
    fake.lock().unwrap().lines = vec![
        booked("s1", "2026-12-16", "-100.00", "R1"),
        booked("s2", day, "250.00", "R2"),
        booked("s3", day, "-4.00", "R3"),
    ];
    let s = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(
        (s["accounts"][0]["imported"].as_u64(), s["accounts"][0]["duplicates"].as_u64()),
        (Some(1), Some(2)),
        "{s}"
    );
    let got = lines(&mut ceo).await;
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got.iter().all(|l| l["provisional"] == false));
    let paired = got.iter().find(|l| l["id"] == debit_id.as_str()).unwrap();
    assert_eq!(paired["date"], day);
    assert_eq!(s["accounts"][0]["issues"], json!([{"line":debit_id,"code":"date_kept","booking_date":"2026-12-16"}]));
    let saved = viewer.ok("GET", &feeds, None).await;
    assert_eq!(saved["connections"][0]["last"]["accounts"][0]["issues"], s["accounts"][0]["issues"]);
    assert_eq!(
        (paired["status"].as_str(), paired["description"].as_str()),
        (Some("categorised"), Some("Notified e1")),
        "the same line, still reconciled: its postings keep their text"
    );
    let credit = got.iter().find(|l| l["amount"] == "250.00").unwrap();
    assert_eq!(
        (credit["description"].as_str(), credit["counterparty"].as_str(), credit["balance"].as_str()),
        (Some("Statement s2"), Some("Oasis Retail LLC"), Some("900.00")),
        "a line not reconciled yet takes the statement's text and balance"
    );
    // Statements again (overlap), a notification after its statement, repeated: nothing new.
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    fake.lock().unwrap().queue = vec![notified("e6", "ext-aed", day, "-4.00", Some("R3"))];
    automation(&mut acct).await;
    fake.lock().unwrap().queue = vec![notified("e6", "ext-aed", day, "-4.00", Some("R3"))];
    automation(&mut acct).await;
    assert_eq!(lines(&mut ceo).await.len(), 3);

    // --- One to one: two identical charges under one reference are two lines ----------------------------
    fake.lock().unwrap().queue =
        vec![notified("e7", "ext-aed", day, "-4.00", Some("R4")), notified("e8", "ext-aed", day, "-4.00", Some("R4"))];
    automation(&mut acct).await;
    assert_eq!(lines(&mut ceo).await.len(), 5);
    fake.lock().unwrap().lines = vec![booked("s4a", day, "-4.00", "R4"), booked("s4b", day, "-4.00", "R4")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let got = lines(&mut ceo).await;
    assert_eq!(got.len(), 5, "{got:?}");
    assert!(got.iter().all(|l| l["provisional"] == false));
    // Opening 1,000 − 100 + 250 − 4 − 4 − 4.
    let account = ceo.ok("GET", &format!("{base}/bank/accounts"), None).await;
    let main_acc = account["accounts"].as_array().unwrap().iter().find(|a| a["id"] == main.as_str()).unwrap().clone();
    assert_eq!(main_acc["balance"], "1138.00", "{main_acc}");

    // --- The bank gives a notified line and its statement line the same id: the statement still confirms it ---
    let mut same = notified("e10", "ext-aed", day, "-6.00", Some("R6"));
    same["line"]["id"] = json!("s6");
    fake.lock().unwrap().queue = vec![same];
    automation(&mut acct).await;
    fake.lock().unwrap().lines = vec![booked("s6", "2026-12-15", "-6.25", "R6")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let got = lines(&mut ceo).await;
    let six: Vec<&Value> = got.iter().filter(|l| l["amount"] == "-6.25").collect();
    assert_eq!(six[0]["date"], "2026-12-15");
    assert!(!got.iter().any(|l| l["amount"] == "-6.00"));
    assert_eq!(
        (six.len(), six[0]["provisional"].as_bool(), six[0]["description"].as_str()),
        (1, Some(false), Some("Statement s6")),
        "one line, no longer notified: {got:?}"
    );
    // ...also with another posting of the same reference and amount listed before it: that one is a line of its own.
    let mut own = notified("e30", "ext-aed", day, "-3.00", Some("R30"));
    own["line"]["id"] = json!("s30");
    fake.lock().unwrap().queue = vec![own];
    automation(&mut acct).await;
    fake.lock().unwrap().lines = vec![booked("s31", day, "-3.00", "R30"), booked("s30", day, "-3.00", "R30")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let got = lines(&mut ceo).await;
    let three: Vec<&Value> = got.iter().filter(|l| l["amount"] == "-3.00").collect();
    assert_eq!(three.len(), 2, "both postings, once each: {got:?}");
    assert!(three.iter().all(|l| l["provisional"] == false), "{got:?}");
    // Paired under one id, a line pairs with nothing else: a later posting of the same reference and amount (notified,
    // then its statement, both under its own id) is a line of its own.
    let same_id = |event: &str, line: &str, amount: &str, reference: &str| {
        let mut n = notified(event, "ext-aed", day, amount, Some(reference));
        n["line"]["id"] = json!(line);
        n
    };
    fake.lock().unwrap().queue = vec![same_id("e40", "s40", "-2.00", "R40")];
    automation(&mut acct).await;
    fake.lock().unwrap().lines = vec![booked("s40", day, "-2.00", "R40")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    fake.lock().unwrap().queue = vec![same_id("e41", "s41", "-2.00", "R40")];
    automation(&mut acct).await;
    fake.lock().unwrap().lines = vec![booked("s40", day, "-2.00", "R40"), booked("s41", day, "-2.00", "R40")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let got = lines(&mut ceo).await;
    let two: Vec<&Value> = got.iter().filter(|l| l["amount"] == "-2.00").collect();
    assert_eq!(two.len(), 2, "both postings: {got:?}");
    assert!(two.iter().all(|l| l["provisional"] == false), "{got:?}");
    // The statement first, its notification (same id) after it, listed behind another posting's of the same reference
    // and amount: the late one is recorded on its line, the other is a line of its own until its statement.
    fake.lock().unwrap().lines = vec![booked("s50", day, "-1.50", "R50")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    fake.lock().unwrap().queue = vec![same_id("e51", "s51", "-1.50", "R50"), same_id("e50", "s50", "-1.50", "R50")];
    automation(&mut acct).await;
    let got = lines(&mut ceo).await;
    let two: Vec<&Value> = got.iter().filter(|l| l["amount"] == "-1.50").collect();
    assert_eq!(two.len(), 2, "{got:?}");
    fake.lock().unwrap().lines = vec![booked("s50", day, "-1.50", "R50"), booked("s51", day, "-1.50", "R50")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let got = lines(&mut ceo).await;
    let two: Vec<&Value> = got.iter().filter(|l| l["amount"] == "-1.50").collect();
    assert_eq!(two.len(), 2, "both postings: {got:?}");
    assert!(two.iter().all(|l| l["provisional"] == false), "{got:?}");

    // --- A notified receipt matched to an invoice; its statement arrives while the match is being undone: the undo
    // finishes (payment and match go together), and the statement pairs with the line at the next sync -------------
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
        "trn": "100765432100003", "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "Abu Dhabi DED",
        "address": { "street": "Khalifa Street", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": day, "currency": "AED",
        "payment_means": "10", "transaction_flags": "00000000",
        "lines": [{ "description": "Shelving", "item_type": "S", "quantity": "1", "unit_code": "C62",
                    "unit_price": "100", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    fake.lock().unwrap().queue = vec![notified("e70", "ext-aed", day, "105.00", Some("R70"))];
    automation(&mut acct).await;
    let receipt = lines(&mut ceo).await.into_iter().find(|l| l["amount"] == "105.00").unwrap();
    let receipt = receipt["id"].as_str().unwrap().to_string();
    let to_invoice = json!({ "links": [{ "kind": "invoice", "id": inv }] });
    acct.ok("POST", &format!("{base}/bank/transactions/{receipt}/match"), Some(to_invoice)).await;
    let due =
        async |b: &mut Browser| b.ok("GET", &format!("{base}/invoices/{inv}"), None).await["totals"]["due"].clone();
    assert_eq!(due(&mut ceo).await, "0.00");
    // The undo is held as it takes the payment off (the invoice locked); the statement is read meanwhile.
    let mut gate = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *gate).await.unwrap();
    sqlx::query("SELECT 1 FROM invoices WHERE id = $1::uuid FOR UPDATE").bind(&inv).execute(&mut *gate).await.unwrap();
    let (mut tab, reset) = (acct.clone(), format!("{base}/bank/transactions/{receipt}/reset"));
    let resetting = tokio::spawn(async move { tab.call("POST", &reset, None).await });
    common::wait_behind(&db, holder, 1).await;
    fake.lock().unwrap().lines = vec![booked("s70", day, "105.00", "R70")];
    let (status, body) = acct.call("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")), "{body}");
    gate.commit().await.unwrap();
    let (status, body) = resetting.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    let line = lines(&mut ceo).await.into_iter().find(|l| l["id"] == receipt.as_str()).unwrap();
    assert_eq!((line["status"].as_str(), due(&mut ceo).await), (Some("unmatched"), json!("105.00")), "{line}");
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let got = lines(&mut ceo).await;
    let receipts: Vec<&Value> = got.iter().filter(|l| l["amount"] == "105.00").collect();
    assert_eq!((receipts.len(), receipts[0]["provisional"].as_bool()), (1, Some(false)), "{got:?}");
    let matched = receipts[0]["status"] == "matched";
    assert_eq!(due(&mut ceo).await, if matched { "0.00" } else { "105.00" }, "the line and the invoice agree");

    // --- The bridge fails: nothing taken, nothing acknowledged; the next run takes them ----------------
    fake.lock().unwrap().queue = vec![notified("e9", "ext-aed", "2026-12-15", "75.00", Some("R5"))];
    fake.lock().unwrap().fail = Some((StatusCode::BAD_GATEWAY, "provider_unavailable"));
    let r = automation(&mut acct).await;
    assert_eq!(r["bank_feeds"]["notified"], 0, "{r}");
    fake.lock().unwrap().fail = None;
    assert_eq!(automation(&mut acct).await["bank_feeds"]["notified"], 1);

    // --- The bridge is down: the run goes on ---------------------------------------------------------------
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: "http://127.0.0.1:9".into(), token: TOKEN.into() });
    let down = fiscenvo::app(AppState::new(db.clone(), cfg));
    let mut away = Browser::new(&down);
    assert_eq!(
        away.login_mfa(&format!("notify-{run}@falcon.ae"), "correct horse battery staple").await.0,
        StatusCode::OK
    );
    let (status, r) = away.call("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!((status, r["bank_feeds"]["notified"].as_u64()), (StatusCode::OK, Some(0)), "{r}");

    // --- The bank does not send them for this client: hidden until the accounts are loaded again -------
    fake.lock().unwrap().fail = Some((StatusCode::NOT_IMPLEMENTED, "not_supported"));
    automation(&mut acct).await;
    let calls = fake.lock().unwrap().acks.len();
    assert_eq!(viewer.ok("GET", &feeds, None).await["connections"][0]["events"]["refused"], true);
    automation(&mut acct).await;
    assert_eq!(fake.lock().unwrap().acks.len(), calls, "not asked again");
    fake.lock().unwrap().fail = None;
    ceo.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
    assert_eq!(ceo.ok("GET", &feeds, None).await["connections"][0]["events"]["refused"], false);
    automation(&mut acct).await;
    assert!(fake.lock().unwrap().acks.len() > calls);

    // --- Owners and admins switch them; nobody else, no API token, no other company ----------------------
    let switch = format!("{feeds}/{id}/events");
    for b in [&mut acct, &mut viewer] {
        assert_eq!(b.call("PUT", &switch, Some(json!({ "enabled": false }))).await.0, StatusCode::FORBIDDEN);
    }
    // API tokens need the owner's consent to outside access first.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Ops", "scope": "full", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(bearer(&app, &token, "PUT", &switch).await, StatusCode::FORBIDDEN, "session only");
    let write = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Ops2", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        bearer(&app, &write, "POST", &format!("{base}/automation/run")).await,
        StatusCode::FORBIDDEN,
        "pulling notifications runs with automation: the full scope"
    );
    let mut other = Browser::new(&app);
    other.register("Omar", &format!("notify-other-{run}@falcon.ae"), "correct horse battery staple").await;
    let other_cid = other.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _) = other
        .call("PUT", &format!("/api/companies/{other_cid}/bank-feeds/{id}/events"), Some(json!({ "enabled": false })))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another company's connection");
    assert_eq!(other.call("PUT", &switch, Some(json!({ "enabled": false }))).await.0, StatusCode::NOT_FOUND);
    let off = admin.ok("PUT", &switch, Some(json!({ "enabled": false }))).await;
    assert_eq!(off["events"]["enabled"], false);
    fake.lock().unwrap().queue = vec![notified("e10", "ext-aed", "2026-12-15", "5.00", Some("R6"))];
    let calls = fake.lock().unwrap().acks.len();
    automation(&mut acct).await;
    assert_eq!(fake.lock().unwrap().acks.len(), calls, "off: not asked");
    ceo.ok("PUT", &switch, Some(json!({ "enabled": true }))).await;
    assert_eq!(automation(&mut acct).await["bank_feeds"]["notified"], 1);
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1::uuid AND action = 'bankfeed.events_changed' ORDER BY created_at",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(audited.len(), 2);
    assert!(
        audited[0].contains(&id) && audited[0].contains("false") && !audited[0].contains("Main"),
        "ids only: {audited:?}"
    );
    // The other company's automation never sees this company's notifications.
    let r = other.ok("POST", &format!("/api/companies/{other_cid}/automation/run"), None).await;
    assert_eq!(r["bank_feeds"]["notified"], 0);

    // --- A signed-off reconciliation: a notified line inside it is not taken, the queue moves on -----------
    let statement = ceo
        .ok("GET", &format!("{base}/bank/accounts/{main}/reconciliation?date={day}&statement_balance=0"), None)
        .await;
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{main}/reconciliations"),
        Some(json!({ "date": day, "statement_balance": statement["expected"] })),
    )
    .await;
    fake.lock().unwrap().queue = vec![
        notified("e11", "ext-aed", "2026-12-13", "-60.00", Some("R7")),
        notified("e12", "ext-aed", "2026-12-16", "-70.00", Some("R8")),
    ];
    assert_eq!(automation(&mut acct).await["bank_feeds"]["notified"], 1);
    assert!(fake.lock().unwrap().queue.is_empty(), "both acknowledged");
    assert!(lines(&mut ceo).await.iter().all(|l| l["amount"] != "-60.00"));

    // --- A line the account has without the bank's reference (a file, a sync from before notifications): a
    // notification on or before its day could never pair with it and is not taken; a later one is -----------
    let mut plain = booked("s9", "2026-12-17", "-9.00", "R11");
    plain["bank_reference"] = Value::Null;
    fake.lock().unwrap().lines = vec![plain];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    fake.lock().unwrap().queue = vec![
        notified("e13", "ext-aed", "2026-12-17", "-9.00", Some("R11")),
        notified("e14", "ext-aed", "2026-12-18", "-11.00", Some("R12")),
    ];
    assert_eq!(automation(&mut acct).await["bank_feeds"]["notified"], 1);
    let got = lines(&mut ceo).await;
    assert_eq!(got.iter().filter(|l| l["amount"] == "-9.00").count(), 1, "not twice: {got:?}");
    assert!(got.iter().any(|l| l["amount"] == "-11.00" && l["provisional"] == true));

    // --- Automatic rules wait for the statement: a notified line is booked by them once its statement pairs ---
    ceo.ok("POST", &format!("{base}/bank/rules"), Some(json!({ "contains": "p15", "account": "6600", "auto": true })))
        .await;
    fake.lock().unwrap().queue = vec![notified("p15", "ext-aed", "2026-12-18", "-15.00", Some("R13"))];
    assert_eq!(automation(&mut acct).await["bank_feeds"]["notified"], 1);
    let line = async |b: &mut Browser| lines(b).await.into_iter().find(|l| l["amount"] == "-15.00").unwrap();
    let l = line(&mut ceo).await;
    assert_eq!((l["provisional"].as_bool(), l["status"].as_str()), (Some(true), Some("unmatched")), "{l}");
    fake.lock().unwrap().lines = vec![booked("p15", "2026-12-18", "-15.00", "R13")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let l = line(&mut ceo).await;
    assert_eq!((l["provisional"].as_bool(), l["status"].as_str()), (Some(false), Some("categorised")), "{l}");

    // --- Mapped again (as after a reconnect): the feed takes over after the last line a statement brought, so a
    // notified line still pairs and a posting the bank did not notify is not skipped ------------------------------
    fake.lock().unwrap().queue = vec![notified("e16", "ext-aed", "2026-12-19", "-16.00", Some("R14"))];
    assert_eq!(automation(&mut acct).await["bank_feeds"]["notified"], 1);
    let spare = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Spare", "opening_balance": "0" })))
        .await["id"]
        .clone();
    let mut m = Value::Null;
    for to in [spare, json!(main)] {
        m = ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": to } }))).await;
    }
    assert_eq!(m["accounts"][0]["from"], "2026-12-19", "the day after the last statement line: {m}");
    fake.lock().unwrap().lines =
        vec![booked("s16", "2026-12-19", "-16.00", "R14"), booked("s17", "2026-12-19", "-17.00", "R15")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let got = lines(&mut ceo).await;
    assert!(got.iter().any(|l| l["amount"] == "-17.00"), "not notified, still brought: {got:?}");
    let paired: Vec<&Value> = got.iter().filter(|l| l["amount"] == "-16.00").collect();
    assert_eq!((paired.len(), paired[0]["provisional"].as_bool()), (1, Some(false)), "{got:?}");

    // --- A notified line its statement never brings: undoing its notification batch drops it, and keeps the
    // batch's other line, which its statement brought meanwhile (the next sync would not bring it back) ----------
    fake.lock().unwrap().queue = vec![
        notified("e20", "ext-aed", "2026-12-20", "-20.00", Some("R20")),
        notified("e21", "ext-aed", "2026-12-20", "-21.00", Some("R21")),
    ];
    assert_eq!(automation(&mut acct).await["bank_feeds"]["notified"], 2);
    fake.lock().unwrap().lines = vec![booked("s20", "2026-12-20", "-20.00", "R20")];
    acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    fake.lock().unwrap().lines = vec![];
    let imports = ceo.ok("GET", &format!("{base}/bank/imports?account_id={main}"), None).await;
    let batch = imports.as_array().unwrap().iter().find(|i| i["format"] == "notification").unwrap()["id"].clone();
    let (status, _) = acct.call("DELETE", &format!("{base}/bank/imports/{}", batch.as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let got = lines(&mut ceo).await;
    assert!(got.iter().all(|l| l["amount"] != "-21.00"), "the unconfirmed line is gone: {got:?}");
    let kept: Vec<&Value> = got.iter().filter(|l| l["amount"] == "-20.00").collect();
    assert_eq!((kept.len(), kept[0]["provisional"].as_bool()), (1, Some(false)), "the statement's line stays: {got:?}");
    // A changed reconciled amount waits for reset while unrelated lines continue to arrive.
    fake.lock().unwrap().queue = vec![notified("chg", "ext-aed", "2026-12-21", "-25.00", Some("CHG"))];
    automation(&mut acct).await;
    let changed = lines(&mut ceo).await.into_iter().find(|l| l["description"] == "Notified chg").unwrap();
    let path = format!("{base}/bank/transactions/{}", changed["id"].as_str().unwrap());
    acct.ok("POST", &format!("{path}/categorise"), Some(json!({"account":"7100"}))).await;
    fake.lock().unwrap().lines =
        vec![booked("n-chg", "2026-12-21", "-25.50", "CHG"), booked("clean", "2026-12-22", "-45.00", "OK")];
    let partial = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(partial["imported"], 1);
    assert_eq!(partial["accounts"][0]["skipped"], 1);
    assert_eq!(partial["accounts"][0]["issues"][0]["line"], changed["id"]);
    assert_eq!(partial["accounts"][0]["issues"][0]["code"], "feed_line_changed");
    acct.ok("POST", &format!("{path}/reset"), None).await;
    let retry = acct.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    assert_eq!(retry["accounts"][0]["issues"], json!([]));
    let got = lines(&mut ceo).await;
    assert!(got.iter().any(|l| l["id"] == changed["id"] && l["amount"] == "-25.50" && l["provisional"] == false));
    assert_eq!(got.iter().filter(|l| l["amount"] == "-45.00").count(), 1);
}

/// The bank is connected again after its consent ran out: the feed starts five days before the last line it brought, so
/// what the bank booked since on those days arrives, each line once. A line entered by hand ahead of today holds no feed
/// back; lines of a statement file are never repeated.
#[tokio::test]
async fn a_bank_connected_again_brings_its_late_lines_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = notify_bridge().await;
    let mut cfg = test_config(url);
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("again-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let feeds = format!("{base}/bank-feeds");
    let today = fiscenvo::invoices::today();
    let day = |ago: i64| (today - time::Duration::days(ago)).to_string();
    let account = async |b: &mut Browser, name: &str| {
        let new = json!({ "name": name, "opening_balance": "1000", "opening_date": day(60) });
        b.ok("POST", &format!("{base}/bank/accounts"), Some(new)).await["id"].as_str().unwrap().to_string()
    };
    // A new connection to the same bank, its account mapped: the feed's id and the date it starts from.
    let connect = async |b: &mut Browser, acc: &str| {
        let id = b.ok("POST", &feeds, Some(json!({ "provider": "notify" }))).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
        b.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": acc } }))).await;
        id
    };
    let sync = async |b: &mut Browser, id: &str| {
        let s = b.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
        s["accounts"][0]["imported"].as_u64().unwrap()
    };
    let amounts = async |b: &mut Browser, acc: &str| {
        let v = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
        let mut out: Vec<String> =
            v["items"].as_array().unwrap().iter().map(|l| l["amount"].as_str().unwrap().to_string()).collect();
        out.sort();
        out
    };
    // Notified and reconciled the day before the bank booked it, a line stays on its day. The bank connected again under other
    // ids is taken over after the day it was booked, so the same money is not brought once more.
    let kept = account(&mut b, "Booked a day later").await;
    let id = connect(&mut b, &kept).await;
    fake.lock().unwrap().queue = vec![notified("k1", "ext-aed", &day(3), "250.00", Some("RK"))];
    b.ok("POST", &format!("{base}/automation/run"), None).await;
    let shown = b.ok("GET", &format!("{base}/bank/transactions?account_id={kept}"), None).await;
    let line = shown["items"][0]["id"].as_str().unwrap_or_else(|| panic!("{shown}"));
    let other = json!({ "account": "4100", "vat": "out_of_scope" });
    b.ok("POST", &format!("{base}/bank/transactions/{line}/categorise"), Some(other)).await;
    for id_there in ["k", "renumbered"] {
        fake.lock().unwrap().lines = vec![booked(id_there, &day(2), "250.00", "RK")];
        let feed = if id_there == "k" { id.clone() } else { connect(&mut b, &kept).await };
        sync(&mut b, &feed).await;
        let shown = b.ok("GET", &format!("{base}/bank/transactions?account_id={kept}"), None).await;
        let lines: Vec<(&Value, &Value)> =
            shown["items"].as_array().unwrap().iter().map(|l| (&l["amount"], &l["date"])).collect();
        assert_eq!(lines, [(&json!("250.00"), &json!(day(3)))], "{id_there}");
    }

    let (a, z) = (booked("a", &day(8), "100.00", "RA"), booked("z", &day(1), "200.00", "RZ"));
    let (late, same_day) = (booked("late", &day(2), "-40.00", "RL"), booked("c", &day(1), "5000.00", "RC"));

    let main = account(&mut b, "Main").await;
    fake.lock().unwrap().lines = vec![a.clone(), z.clone()];
    let first = connect(&mut b, &main).await;
    assert_eq!(sync(&mut b, &first).await, 2);
    // Entered by hand ahead: it moves no start either.
    let entry =
        json!({ "date": (today + time::Duration::days(10)).to_string(), "amount": "-10.00", "description": "Ahead" });
    b.ok("POST", &format!("{base}/bank/accounts/{main}/entries"), Some(entry.clone())).await;
    fake.lock().unwrap().lines = vec![a.clone(), late.clone(), z.clone(), same_day.clone()];
    let again = connect(&mut b, &main).await;
    assert_eq!((sync(&mut b, &again).await, sync(&mut b, &again).await), (2, 0));
    assert_eq!(amounts(&mut b, &main).await, ["-10.00", "-40.00", "100.00", "200.00", "5000.00"]);

    let ahead = account(&mut b, "Entry ahead").await;
    b.ok("POST", &format!("{base}/bank/accounts/{ahead}/entries"), Some(entry)).await;
    let id = connect(&mut b, &ahead).await;
    assert_eq!(sync(&mut b, &id).await, 4);

    // Its last line came from a file: the feed takes over the day after it.
    let file = async |b: &mut Browser, acc: &str, ago: i64| {
        let d = today - time::Duration::days(ago);
        let csv = format!(
            "Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n{:02}/{:02}/{};FROM A STATEMENT;R1;;200.00;1200.00\n",
            d.day(),
            d.month() as u8,
            d.year()
        );
        b.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(json!({ "content": csv }))).await;
    };
    let filed = account(&mut b, "From a file").await;
    file(&mut b, &filed, 1).await;
    let id = connect(&mut b, &filed).await;
    assert_eq!(sync(&mut b, &id).await, 0);
    assert_eq!(amounts(&mut b, &filed).await, ["200.00"]);

    // A file, then the feed, then the bank connected again: the file's day stays the file's.
    let mixed = account(&mut b, "A file, then the feed").await;
    file(&mut b, &mixed, 3).await;
    let new = booked("n", &day(1), "70.00", "RN");
    fake.lock().unwrap().lines = vec![booked("f", &day(3), "200.00", "RF"), new.clone()];
    let id = connect(&mut b, &mixed).await;
    assert_eq!(sync(&mut b, &id).await, 1);
    let late_too = booked("l", &day(2), "-5.00", "RL");
    fake.lock().unwrap().lines = vec![booked("f", &day(3), "200.00", "RF"), late_too, new];
    let id = connect(&mut b, &mixed).await;
    assert_eq!((sync(&mut b, &id).await, sync(&mut b, &id).await), (1, 0));
    assert_eq!(amounts(&mut b, &mixed).await, ["-5.00", "200.00", "70.00"]);

    // The line the account ended with is on a page of the second sync: the late one of the first page still arrives, once.
    let paged = account(&mut b, "Many pages").await;
    fake.lock().unwrap().lines = vec![a.clone(), z.clone()];
    let id = connect(&mut b, &paged).await;
    assert_eq!(sync(&mut b, &id).await, 2);
    let id = connect(&mut b, &paged).await;
    {
        let mut f = fake.lock().unwrap();
        (f.lines, f.later) = (vec![late], vec![z]);
    }
    let mut taken = Vec::new();
    for _ in 0..5 {
        taken.push(sync(&mut b, &id).await);
    }
    assert_eq!(taken, [0, 0, 1, 0, 0]);
    assert_eq!(amounts(&mut b, &paged).await, ["-40.00", "100.00", "200.00"]);

    // A line one feed notified and its statement confirmed is that feed's: another feed, with ids of its own, connected
    // again after its first line, does not bring that day once more.
    let switched = account(&mut b, "One feed, then another").await;
    let id = connect(&mut b, &switched).await;
    {
        let mut f = fake.lock().unwrap();
        (f.lines, f.later) = (Vec::new(), Vec::new());
        f.queue = vec![notified("sw", "ext-aed", &day(4), "1000.00", Some("RS"))];
    }
    assert_eq!(sync(&mut b, &id).await, 0);
    assert_eq!(amounts(&mut b, &switched).await, ["1000.00"], "notified");
    fake.lock().unwrap().lines = vec![booked("sw-1", &day(4), "1000.00", "RS")];
    assert_eq!(sync(&mut b, &id).await, 0, "confirmed");
    let other = async |b: &mut Browser| {
        let id = b.ok("POST", &feeds, Some(json!({ "provider": "notify" }))).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
        let mapping = json!({ "mapping": { "ext-other": switched } });
        b.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(mapping)).await;
        id
    };
    let own = [booked("o-1", &day(4), "1000.00", "OS"), booked("o-2", &day(2), "200.00", "OT")];
    fake.lock().unwrap().lines = own.to_vec();
    let id = other(&mut b).await;
    assert_eq!(sync(&mut b, &id).await, 1);
    let id = other(&mut b).await;
    assert_eq!((sync(&mut b, &id).await, sync(&mut b, &id).await), (0, 0));
    assert_eq!(amounts(&mut b, &switched).await, ["1000.00", "200.00"]);
}

/// A statement's ids are the bank's postings, whatever order notifications and statements come in: two postings of the
/// same reference and amount are two lines, one posting is one line, every line confirmed by the statement in the end
/// (the bank giving a notification its statement line's id, or ids of their own; repeats; separate pulls).
#[tokio::test]
async fn statement_ids_are_the_postings() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = notify_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("postings-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let feeds = format!("{base}/bank-feeds");
    let main = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let id = ceo.ok("POST", &feeds, Some(json!({ "provider": "notify" }))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let day = "2026-12-14";
    // Steps: a notification of posting `p` under the statement's id ("N") or one of its own ("n"), or a statement pull
    // listing postings ("S"). Expected: the postings the statement listed, one line each.
    type Steps<'a> = &'a [(&'a str, &'a str)];
    let cases: &[(&str, Steps, usize)] = &[
        ("statement, the other's notification, both statements", &[("S", "a"), ("N", "b"), ("S", "ab")], 2),
        ("…its own notification late", &[("S", "a"), ("N", "b"), ("N", "a"), ("S", "ab")], 2),
        ("…in separate pulls", &[("S", "a"), ("N", "b"), ("S", "a"), ("S", "b"), ("S", "ab")], 2),
        ("notification taken by the other's statement", &[("N", "b"), ("S", "a"), ("S", "ab")], 2),
        ("…then its own statement alone", &[("N", "b"), ("S", "a"), ("N", "a"), ("S", "b")], 2),
        ("repeats", &[("S", "a"), ("N", "b"), ("N", "b"), ("S", "ab"), ("S", "ab"), ("N", "b")], 2),
        ("ids of their own", &[("S", "a"), ("n", "b"), ("S", "ab"), ("n", "a")], 2),
        ("ids of their own, notified first", &[("n", "a"), ("n", "b"), ("S", "ab"), ("n", "a")], 2),
        ("one posting, same id", &[("N", "a"), ("S", "a"), ("S", "a"), ("N", "a")], 1),
        ("one posting, own ids", &[("n", "a"), ("S", "a"), ("n", "a"), ("S", "a")], 1),
    ];
    let mut event = 0;
    for (n, (case, steps, want)) in cases.iter().enumerate() {
        let (amount, reference) = (format!("-{}.25", n + 10), format!("P{n}"));
        let line = |p: char| format!("s{n}{p}");
        for (kind, postings) in steps.iter() {
            if *kind == "S" {
                fake.lock().unwrap().lines =
                    postings.chars().map(|p| booked(&line(p), day, &amount, &reference)).collect();
                ceo.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
                continue;
            }
            for p in postings.chars() {
                event += 1;
                let mut e = notified(&format!("m{event}"), "ext-aed", day, &amount, Some(&reference));
                if *kind == "N" {
                    e["line"]["id"] = json!(line(p));
                } else {
                    e["line"]["id"] = json!(format!("n{n}{p}"));
                }
                fake.lock().unwrap().queue = vec![e];
                ceo.ok("POST", &format!("{base}/automation/run"), None).await;
            }
        }
        let v = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await;
        let got: Vec<&Value> =
            v["items"].as_array().unwrap().iter().filter(|l| l["amount"] == amount.as_str()).collect();
        assert_eq!(got.len(), *want, "{case}: {got:?}");
        assert!(got.iter().all(|l| l["provisional"] == false), "{case}: {got:?}");
    }
}
