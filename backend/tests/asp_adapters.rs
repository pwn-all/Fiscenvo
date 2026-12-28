//! Native ASP adapters (asp.rs, docs/E-INVOICING.md "Connecting an ASP"): A-Cube and Flick, each against a
//! fake of its API. A retry after a lost answer never files a document twice, the providers' answers map to
//! our states, and a secret never follows another provider or account.
//! `DATABASE_URL_TEST=postgres://… cargo test --test asp_adapters` (skipped when unset).
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};
use tokio::sync::Notify;

const TIN: &str = "1001234567";
const PARTICIPANT: &str = "019fc2bd-5623-7e33-aeca-a95afb39541a";

/// What the fake providers hold. `lose` makes the next filing succeed while its answer is an error, `hang` while no
/// answer comes at all; `garble`
/// answers the next Flick status with a proxy's HTML page (200). `acube_logins` counts A-Cube sign-ins,
/// `acube_pages` the pages of its outgoing list read, `acube_body` keeps the last XML A-Cube received, `tdd`
/// makes A-Cube serve Tax Data Documents (`tdd_html`: a firewall's page in their place, 200), `deny` refuses every
/// A-Cube session (401), `stranger` answers a status check with another document, `detail` is what Flick says about its documents from then on.
#[derive(Default)]
struct Fake {
    acube: Vec<Value>,
    acube_posts: usize,
    acube_logins: usize,
    acube_pages: usize,
    acube_body: String,
    tdd: bool,
    tdd_html: bool,
    stranger: bool,
    deny: bool,
    flick: Vec<Value>,
    flick_posts: usize,
    acube_syncs: usize,
    detail: Option<Value>,
    lose: bool,
    hang: bool,
    garble: bool,
}

/// The buyer TIN A-Cube's fake refuses, as an unknown Peppol participant.
const UNKNOWN_TIN: &str = "1009998887";
type Shared = Arc<Mutex<Fake>>;

fn number(xml: &str) -> String {
    leaf(xml, "<cbc:ID>")
}

fn leaf(xml: &str, open: &str) -> String {
    xml.split_once(open).and_then(|(_, r)| r.split_once('<')).unwrap().0.to_string()
}

fn xml_in(h: &HeaderMap) -> bool {
    h.get("content-type").is_some_and(|v| v == "application/xml")
}

/// A-Cube (docs.acubeapi.com/openapi/gov-ae-api.json): JWT sign-in, then bearer calls on the API host.
fn acube(fake: Shared) -> axum::Router {
    let authed = |h: &HeaderMap| h.get("authorization").is_some_and(|v| v == "Bearer jwt-1");
    let (f0, f1, f2, f3, f4, f5) = (fake.clone(), fake.clone(), fake.clone(), fake.clone(), fake.clone(), fake);
    axum::Router::new()
        .route(
            "/login",
            post(move |Json(b): Json<Value>| {
                let fake = f0.clone();
                async move {
                    let ok = b == json!({ "email": "ops@falcon.ae", "password": "pw", "environment": "sandbox" });
                    if ok {
                        fake.lock().unwrap().acube_logins += 1;
                        Json(json!({ "token": "jwt-1" })).into_response()
                    } else {
                        (StatusCode::UNAUTHORIZED, Json(json!({ "code": 401, "message": "Invalid credentials." })))
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/invoices",
            get(move |h: HeaderMap, Query(q): Query<HashMap<String, String>>| {
                let fake = f1.clone();
                async move {
                    assert!(authed(&h));
                    assert_eq!((q["direction"].as_str(), q["tin"].as_str()), ("outgoing", TIN), "{q:?}");
                    // Pages, newest first.
                    let (page, per): (usize, usize) = (q["page"].parse().unwrap(), q["itemsPerPage"].parse().unwrap());
                    let all = {
                        let mut f = fake.lock().unwrap();
                        if f.deny {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        f.acube_pages += 1;
                        f.acube.clone()
                    };
                    Json(Value::Array(all.into_iter().skip((page - 1) * per).take(per).collect())).into_response()
                }
            })
            .post(move |h: HeaderMap, body: String| {
                let fake = f2.clone();
                async move {
                    assert!(authed(&h) && xml_in(&h) && body.contains("<Invoice "));
                    let (doc, hang) = {
                    let mut f = fake.lock().unwrap();
                    f.acube_body = body.clone();
                    // An unknown buyer is refused by A-Cube's checks before anything is filed.
                    if body.contains(&format!(">{UNKNOWN_TIN}<")) {
                        let v = json!({ "status": 422, "detail": "invalid", "violations": [
                            { "propertyPath": "", "message": "[aligned-ibr-ae-01] The buyer is not a Peppol participant" }] });
                        return (StatusCode::UNPROCESSABLE_ENTITY, Json(v)).into_response();
                    }
                    f.acube_posts += 1;
                    let doc = json!({ "uuid": format!("ac-{}", f.acube_posts), "status": "processed",
                                      "invoiceNumber": number(&body), "direction": "outgoing",
                                      "invoiceDate": format!("{}T00:00:00+00:00", leaf(&body, "<cbc:IssueDate>")) });
                    f.acube.insert(0, doc.clone());
                    if std::mem::take(&mut f.lose) {
                        return (StatusCode::BAD_GATEWAY, "<html>proxy timeout</html>").into_response();
                    }
                    (doc, std::mem::take(&mut f.hang))
                    };
                    if hang {
                        std::future::pending::<()>().await;
                    }
                    (StatusCode::CREATED, Json(doc)).into_response()
                }
            }),
        )
        .route(
            "/invoices/{id}",
            get(move |h: HeaderMap, Path(id): Path<String>| {
                let fake = f3.clone();
                async move {
                    assert!(authed(&h));
                    // The buyer's ASP has answered with an MLS acceptance since.
                    let f = fake.lock().unwrap();
                    match f.acube.iter().find(|d| d["uuid"] == id.as_str()) {
                        Some(_) if f.stranger => Json(json!({ "uuid": "other-1", "status": "accepted" })).into_response(),
                        Some(d) => Json(json!({ "uuid": d["uuid"], "status": "accepted" })).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/invoices/{id}/tdd",
            get(move |h: HeaderMap, Path(id): Path<String>| {
                let fake = f4.clone();
                async move {
                    assert!(authed(&h));
                    if fake.lock().unwrap().tdd_html {
                        return (StatusCode::OK, "<html><body>Request blocked</body></html>").into_response();
                    }
                    if !fake.lock().unwrap().tdd {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    let body = format!("<TaxDataDocument><ID>{id}</ID></TaxDataDocument>");
                    ([("content-type", "application/xml")], body).into_response()
                }
            }),
        )
        .route(
            "/credit-notes",
            get(|| async { Json(json!([])) }).post(|h: HeaderMap| async move {
                assert!(xml_in(&h));
                let v = json!({ "status": 422, "detail": "invalid", "violations": [
                { "propertyPath": "", "message": "[ibr-cl-03] Credit note reason code is not valid" }] });
                (StatusCode::UNPROCESSABLE_ENTITY, Json(v))
            }),
        )
        .route(
            "/legal-entities",
            get(|| async {
                Json(json!([{ "uuid": "le-0", "tin": "1009990001", "status": "Reserved" },
                    { "uuid": "le-1", "tin": TIN, "status": "Active", "nameEn": "Falcon Trading L.L.C",
                      "vatTrn": "100123456700003", "isEnabled": true, "smpSyncAt": "2026-12-01T10:00:00+00:00",
                      "registrySyncAt": null,
                      "enabledCapabilities": [{ "key": "billing.invoice" }, { "key": "billing.credit_note" }] }]))
            }),
        )
        .route(
            "/legal-entities/{uuid}/sync",
            post(move |h: HeaderMap, Path(uuid): Path<String>| {
                let fake = f5.clone();
                async move {
                    assert!(authed(&h));
                    if uuid != "le-1" {
                        return StatusCode::NOT_FOUND;
                    }
                    fake.lock().unwrap().acube_syncs += 1;
                    StatusCode::ACCEPTED
                }
            }),
        )
}

/// Flick (developer.flick.network uae-api-references.yaml): every call scoped to the participant.
fn flick(fake: Shared) -> axum::Router {
    let refused = || {
        let body =
            json!({ "error": "Authorization Failed", "message": "Credential is not scoped to this participant" });
        (StatusCode::FORBIDDEN, Json(body)).into_response()
    };
    let authed = |h: &HeaderMap, pid: &str| {
        pid == PARTICIPANT && h.get("x-flick-auth-key").is_some_and(|v| v == "flick_ae_test")
    };
    let (f1, f2) = (fake.clone(), fake);
    axum::Router::new()
        .route(
            "/v1/participants/{pid}",
            get(move |h: HeaderMap, Path(pid): Path<String>| async move {
                if !authed(&h, &pid) {
                    return refused();
                }
                Json(json!({ "status": "success", "data": { "id": pid } })).into_response()
            }),
        )
        .route(
            "/v1/participants/{pid}/documents/native",
            post(move |h: HeaderMap, Path(pid): Path<String>, Query(q): Query<HashMap<String, String>>, body: String| {
                let fake = f1.clone();
                async move {
                    if !authed(&h, &pid) {
                        return refused();
                    }
                    assert!(xml_in(&h) && q.get("no_error").is_some_and(|v| v == "true"), "{q:?}");
                    if body.contains("<CreditNote ") {
                        let v = json!({ "status": "bad_request", "message": "Document is invalid", "errors": [
                            { "path": "Document", "code": "ibr-cl-03", "message": "Credit note reason code is not valid", "severity": "error" },
                            { "path": "Document", "code": "ibr-099", "message": "Only a warning", "severity": "warning" }] });
                        return (StatusCode::BAD_REQUEST, Json(v)).into_response();
                    }
                    let mut f = fake.lock().unwrap();
                    let n = number(&body);
                    if let Some(d) = f.flick.iter().find(|d| d["number"] == n.as_str()) {
                        let data = json!({ "document_id": d["id"], "document_identifier": n, "status": "processing",
                                           "reporting_status": "processing", "exchange_status": "processing", "is_duplicate": true });
                        let message = format!("This document identifier is already in use by document {}.", d["id"]);
                        return Json(json!({ "status": "success", "message": message, "data": data })).into_response();
                    }
                    f.flick_posts += 1;
                    let id = uuid::Uuid::new_v4().to_string();
                    f.flick.push(json!({ "id": id, "number": n }));
                    if std::mem::take(&mut f.lose) {
                        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "status": "unavailable", "message": "Try again" })))
                            .into_response();
                    }
                    let data = json!({ "document_id": id, "document_identifier": n, "status": "processing",
                                       "reporting_status": "processing", "exchange_status": "processing", "is_duplicate": false });
                    (StatusCode::ACCEPTED, Json(json!({ "status": "success", "data": data }))).into_response()
                }
            }),
        )
        .route(
            "/v1/participants/{pid}/documents/{id}",
            get(move |h: HeaderMap, Path((pid, id)): Path<(String, String)>| {
                let fake = f2.clone();
                async move {
                    if !authed(&h, &pid) {
                        return refused();
                    }
                    if std::mem::take(&mut fake.lock().unwrap().garble) {
                        return (StatusCode::OK, "<html>Gateway</html>").into_response();
                    }
                    if !fake.lock().unwrap().flick.iter().any(|d| d["id"] == id.as_str()) {
                        return (StatusCode::NOT_FOUND, Json(json!({ "status": "not_found", "message": "Document not found" })))
                            .into_response();
                    }
                    let mut data = json!({ "id": id, "status": "failed",
                        "reporting": { "status": "failed", "settled": true, "ok": false },
                        "exchange": { "status": "processing", "settled": false, "ok": null },
                        "errors": [{ "type": "reporting", "code": "REPORTING_FAILED", "message": "The FTA refused the tax data document." }] });
                    if let Some(d) = fake.lock().unwrap().detail.clone() {
                        data = json!({ "id": id, "errors": [] });
                        data.as_object_mut().unwrap().extend(d.as_object().unwrap().clone());
                    }
                    Json(json!({ "status": "success", "data": data })).into_response()
                }
            }),
        )
}

#[tokio::test]
async fn acube_and_flick_adapters() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = acube(fake.clone()).merge(flick(fake.clone()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    // Another server on the same database, which stops a request after three seconds.
    let mut hasty = AppState::new(db.clone(), cfg.clone());
    hasty.time_limit = |_| std::time::Duration::from_secs(3);
    let hasty = fiscenvo::app(hasty);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("asp-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    // E-invoicing from the start of 2027 (voluntarily: the books here show no Revenue for the first phase).
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
        "trn": "100765432100003", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer =
        ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].as_str().unwrap().to_string();
    let issue = async |b: &mut Browser| {
        let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-05", "currency": "AED",
            "payment_means": "30", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
            "unit_price": "100", "tax_category": "S" }] });
        let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        id
    };
    let einv = format!("{base}/einvoicing");

    // --- Settings: each native adapter needs its account and secret --------------------------------
    let (status, err) =
        ceo.call("PUT", &einv, Some(json!({ "provider": "acube", "endpoint_url": "https://evil.example" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let fields = &err["fields"];
    assert_eq!(
        (fields["endpoint_url"].as_str(), fields["account"].as_str()),
        (Some("invalid"), Some("required")),
        "{err}"
    );
    assert_eq!(fields["api_key"], "required", "{err}");
    // An endpoint with a user name, a query or a fragment: refused (it would swallow the path or show in messages).
    for url in ["https://user:pw@asp.example", "https://asp.example/api?key=1", "https://asp.example/#x"] {
        let (status, err) = ceo.call("PUT", &einv, Some(json!({ "provider": "http", "endpoint_url": url }))).await;
        assert_eq!(
            (status, err["fields"]["endpoint_url"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_url")),
            "{url}: {err}"
        );
    }
    let acube_settings =
        json!({ "provider": "acube", "endpoint_url": fake_url, "account": "ops@falcon.ae", "api_key": "wrong" });
    let saved = ceo.ok("PUT", &einv, Some(acube_settings)).await;
    assert_eq!((saved["account"].as_str(), saved["has_api_key"].as_bool()), (Some("ops@falcon.ae"), Some(true)));
    assert!(saved.get("api_key").is_none(), "the secret is write-only");
    let (status, err) = ceo.call("POST", &format!("{einv}/test"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("refused the email or password"), "{err}");
    ceo.ok(
        "PUT",
        &einv,
        Some(json!({ "provider": "acube", "endpoint_url": fake_url, "account": "ops@falcon.ae", "api_key": "pw" })),
    )
    .await;
    // Saved again without the secret: the stored one stays with the same provider, URL and account.
    let saved = ceo
        .ok("PUT", &einv, Some(json!({ "provider": "acube", "endpoint_url": fake_url, "account": "ops@falcon.ae" })))
        .await;
    assert_eq!(saved["has_api_key"], true);
    assert_eq!(ceo.ok("POST", &format!("{einv}/test"), None).await["ok"], true);
    // The company as A-Cube has it registered (its legal entity, found by TIN among the account's): onboarding status,
    // the registry data A-Cube took from EmaraTax (its legal name differs from the profile's) and the capabilities it
    // publishes; asked, A-Cube publishes them on Peppol again.
    let reg = ceo.ok("GET", &format!("{einv}/registration"), None).await;
    assert_eq!(
        reg["registration"],
        json!({ "found": true, "id": "le-1", "status": "Active", "enabled": true, "name_en": "Falcon Trading L.L.C",
                "vat_trn": "100123456700003", "capabilities": ["billing.invoice", "billing.credit_note"],
                "smp_sync_at": "2026-12-01T10:00:00+00:00", "registry_sync_at": null, "differs": ["legal_name"] }),
        "{reg}"
    );
    assert_eq!(ceo.ok("POST", &format!("{einv}/registration/sync"), None).await["registration"]["status"], "Active");
    assert_eq!(fake.lock().unwrap().acube_syncs, 1);

    // --- A-Cube: the answer to the filing is lost; the retry finds the document instead of filing it again
    // Meanwhile 149 newer documents were filed: the lost one is 150th, on the list's second page.
    let inv = issue(&mut ceo).await;
    fake.lock().unwrap().lose = true;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    let queued = ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!(queued["einvoice"]["status"], "queued", "{queued}");
    assert_eq!(queued["einvoice"]["attempts"].as_array().map(Vec::len), Some(1), "the failed attempt is logged");
    {
        let mut f = fake.lock().unwrap();
        for n in 0..149 {
            let other = json!({ "uuid": format!("other-{n}"), "status": "accepted", "invoiceNumber": format!("OTHER-{n}"),
                                "direction": "outgoing", "invoiceDate": "2027-01-06T00:00:00+00:00" });
            f.acube.insert(0, other);
        }
        // The buyer's side has accepted it by now: the FTA's side is still to come.
        f.acube.iter_mut().find(|d| d["uuid"] == "ac-1").unwrap()["status"] = json!("accepted");
    }
    let sent = ceo.ok("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["einvoice"]["asp_ref"].as_str()),
        (Some("accepted"), Some("ac-1")),
        "{sent}"
    );
    assert_eq!(sent["einvoice"]["reporting"]["status"], "pending", "accepted is not yet reported: {sent}");
    assert!(sent["einvoice"]["next_at"].is_string(), "asked again until it is: {sent}");
    // An answer about another document says nothing about this one.
    fake.lock().unwrap().stranger = true;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    fake.lock().unwrap().stranger = false;
    let kept = ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!(kept["einvoice"], sent["einvoice"]);
    assert_eq!(fake.lock().unwrap().acube_posts, 1, "filed once");
    assert_eq!(fake.lock().unwrap().acube_logins, 1, "one sign-in serves every call");
    assert_eq!(fake.lock().unwrap().acube_pages, 3, "the first hand-over reads the latest page, the retry pages on");
    // The XML A-Cube received is kept byte for byte, with its hash (MD 243/2025 Art. 11 as replaced by MD 197/2026).
    let body = fake.lock().unwrap().acube_body.clone();
    let record = ceo.ok("GET", &format!("{base}/invoices/{inv}/einvoice"), None).await;
    let kept = record.as_array().unwrap().iter().find(|r| r["kind"] == "sent").unwrap().clone();
    assert_eq!(kept["sha256"].as_str(), Some(crypto::hex(&crypto::sha256(body.as_bytes())).as_str()), "{record}");
    assert_eq!(
        (kept["uuid"].as_str(), kept["spec"].as_str()),
        (sent["uuid"].as_str(), Some("urn:peppol:pint:billing-1@ae-1"))
    );
    let xml = |b: &mut Browser| {
        let path = format!("{base}/invoices/{inv}/xml");
        let mut b = b.clone();
        async move { b.ok("GET", &path, None).await.as_str().unwrap().to_string() }
    };
    assert_eq!(xml(&mut ceo).await, body);
    // Whatever would change the XML generated now (a new generator, the profile edited) changes nothing sent.
    sqlx::query("UPDATE invoices SET number = 'X-1' WHERE id = $1::uuid").bind(&inv).execute(&db).await.unwrap();
    let mut changed = ceo.ok("GET", &base, None).await["profile"].clone();
    changed["legal_name"] = json!("Falcon Trading Renamed LLC");
    ceo.ok("PUT", &base, Some(json!({ "profile": changed }))).await;
    assert_eq!(xml(&mut ceo).await, body, "byte for byte");
    // A new company key re-encrypts the archive with everything else: the same bytes come back.
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(xml(&mut ceo).await, body, "after key rotation");
    sqlx::query("UPDATE invoices SET number = $2 WHERE id = $1::uuid")
        .bind(&inv)
        .bind(number(&body))
        .execute(&db)
        .await
        .unwrap();
    // Accepted by the buyer's ASP, the FTA's tax data not confirmed yet: reported only once A-Cube serves the TDD.
    let now = ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(
        (now["einvoice"]["status"].as_str(), now["einvoice"]["message"].as_str()),
        (Some("accepted"), Some("A-Cube: accepted"))
    );
    assert_eq!(
        (now["einvoice"]["exchange"]["status"].as_str(), now["einvoice"]["reporting"]["status"].as_str()),
        (Some("accepted"), Some("pending")),
        "{now}"
    );
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let unreported = vat["checks"].as_array().unwrap().iter().find(|c| c["code"] == "einvoice_not_reported").cloned();
    assert_eq!(unreported.map(|c| c["refs"].clone()), Some(json!([inv])), "{vat}");
    // A firewall's page answering in the TDD's place (200, HTML) is no Tax Data Document: still not reported.
    fake.lock().unwrap().tdd_html = true;
    let now = ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(now["einvoice"]["reporting"]["status"], "pending", "{now}");
    fake.lock().unwrap().tdd_html = false;
    // While a hand-over or another check holds the document, a check waits its turn.
    let lease = format!("einvoice:{inv}");
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(&lease)
    .execute(&db)
    .await
    .unwrap();
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("einvoice_busy")), "{err}");
    sqlx::query("DELETE FROM job_leases WHERE key = $1").bind(&lease).execute(&db).await.unwrap();
    fake.lock().unwrap().tdd = true;
    let now = ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(now["einvoice"]["reporting"]["status"], "reported", "{now}");
    let record = ceo.ok("GET", &format!("{base}/invoices/{inv}/einvoice"), None).await;
    let kinds: Vec<&str> = record.as_array().unwrap().iter().map(|r| r["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["sent", "status", "status", "tdd"], "{record}");
    // Asked again, the provider says nothing new: no new version, no amendment, no archive row.
    let history = format!("{base}/history/invoices/{inv}");
    let versions = ceo.ok("GET", &history, None).await.as_array().unwrap().len();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(ceo.ok("GET", &history, None).await.as_array().unwrap().len(), versions);
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{inv}/einvoice"), None).await, record);
    // Accepted: corrected by a credit note only.
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/einvoice/correct"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_correctable")), "{err}");
    // A credit note A-Cube's Schematron refuses is rejected, with its reason.
    let cn =
        ceo.ok("POST", &format!("{base}/invoices/{inv}/credit-note"), None).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{cn}/issue"), None).await;
    let refused = ceo.ok("POST", &format!("{base}/invoices/{cn}/submit"), None).await;
    assert_eq!(refused["einvoice"]["status"], "rejected", "{refused}");
    assert!(refused["einvoice"]["message"].as_str().unwrap().contains("[ibr-cl-03]"), "{refused}");
    // A-Cube refuses a new session too: it said nothing about the document, which waits in the queue.
    let denied = issue(&mut ceo).await;
    fake.lock().unwrap().deny = true;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{denied}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    let waiting = ceo.ok("GET", &format!("{base}/invoices/{denied}"), None).await;
    assert_eq!(waiting["einvoice"]["status"], "queued", "{waiting}");
    fake.lock().unwrap().deny = false;

    // --- Flick: A-Cube's password does not follow; the participant id must be one ---------------------
    let (status, err) =
        ceo.call("PUT", &einv, Some(json!({ "provider": "flick", "endpoint_url": fake_url, "account": "abc" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (err["fields"]["account"].as_str(), err["fields"]["api_key"].as_str()),
        (Some("invalid"), Some("required")),
        "{err}"
    );
    let flick_settings =
        |key: &str| json!({ "provider": "flick", "endpoint_url": fake_url, "account": PARTICIPANT, "api_key": key });
    ceo.ok("PUT", &einv, Some(flick_settings("flick_ae_other"))).await;
    let (status, err) = ceo.call("POST", &format!("{einv}/test"), None).await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY);
    assert!(err["message"].as_str().unwrap().contains("not scoped"), "{err}");
    ceo.ok("PUT", &einv, Some(flick_settings("flick_ae_test"))).await;
    assert_eq!(ceo.ok("POST", &format!("{einv}/test"), None).await["ok"], true);

    // A lost answer, then the retry: Flick answers the duplicate with the document it already holds.
    let inv = issue(&mut ceo).await;
    fake.lock().unwrap().lose = true;
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY);
    let sent = ceo.ok("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    let filed = fake.lock().unwrap().flick[0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["einvoice"]["asp_ref"].as_str()),
        (Some("submitted"), Some(filed.as_str())),
        "{sent}"
    );
    assert!(sent["einvoice"]["message"].as_str().unwrap().contains("already filed"), "{sent}");
    assert_eq!(fake.lock().unwrap().flick_posts, 1, "filed once");
    // The FTA refused the tax data and that track has settled: failed, with Flick's reason.
    let now = ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(
        (now["einvoice"]["status"].as_str(), now["einvoice"]["message"].as_str()),
        (Some("failed"), Some("Flick: The FTA refused the tax data document.")),
        "{now}"
    );
    // Its delivery still runs: Flick keeps the document, and its number, and the buyer may yet have it. Neither
    // corrected under its number nor sent again until both tracks have ended.
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/einvoice/correct"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_correctable")), "{err}");
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(fake.lock().unwrap().flick_posts, 1, "nothing filed again");
    // A 200 without Flick's answer in it (a proxy's page) changes nothing: the invoice stays failed.
    fake.lock().unwrap().garble = true;
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY);
    let kept = ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!(kept["einvoice"]["status"], "failed", "{kept}");
    // Both tracks have ended without success: it is corrected under its number. Flick answers the number with the
    // version it still holds: nothing new is filed, the corrected XML is not kept as sent, and it is refused, saying
    // what to do.
    fake.lock().unwrap().detail = Some(json!({ "status": "failed",
        "reporting": { "status": "failed", "settled": true, "ok": false },
        "exchange": { "status": "failed", "settled": true, "ok": false } }));
    let ended = ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(
        (ended["einvoice"]["status"].as_str(), ended["einvoice"]["exchange"]["status"].as_str()),
        (Some("failed"), Some("rejected")),
        "{ended}"
    );
    let fixed = ceo.ok("POST", &format!("{base}/invoices/{inv}/einvoice/correct"), Some(json!({}))).await;
    assert_eq!(fixed["einvoice"]["status"], "rejected", "{fixed}");
    assert!(fixed["einvoice"]["message"].as_str().unwrap().contains(&format!("(reference {filed})")), "{fixed}");
    assert_eq!(fake.lock().unwrap().flick_posts, 1, "nothing filed again");
    let record = ceo.ok("GET", &format!("{base}/invoices/{inv}/einvoice"), None).await;
    let sent = record.as_array().unwrap().iter().filter(|r| r["kind"] == "sent").count();
    assert_eq!(sent, 1, "only the version Flick holds: {record}");
    fake.lock().unwrap().detail = None;
    // The credit note A-Cube rejected goes again, to Flick, whose Schematron refuses it too (warnings left out).
    let refused = ceo.ok("POST", &format!("{base}/invoices/{cn}/submit"), None).await;
    assert_eq!(
        (refused["einvoice"]["status"].as_str(), refused["einvoice"]["message"].as_str()),
        (Some("rejected"), Some("Flick: ibr-cl-03: Credit note reason code is not valid")),
        "{refused}"
    );

    // Delivered to the buyer while the FTA has not confirmed its tax data: each track as Flick says.
    let delivered = issue(&mut ceo).await;
    let sent = ceo.ok("POST", &format!("{base}/invoices/{delivered}/submit"), None).await;
    let tracks = |v: &Value| {
        let e = &v["einvoice"];
        let s = |p: &str| e.pointer(p).and_then(Value::as_str).map(str::to_string);
        (s("/status"), s("/exchange/status"), s("/reporting/status"), s("/reporting/reference"))
    };
    let some = |x: &str| Some(x.to_string());
    assert_eq!(tracks(&sent), (some("submitted"), some("pending"), some("pending"), None), "{sent}");
    fake.lock().unwrap().detail = Some(json!({ "status": "processing",
        "exchange": { "status": "delivered", "settled": true, "ok": true },
        "reporting": { "status": "processing", "settled": false, "ok": null }, "references": { "reporting_reference": null } }));
    let now = ceo.ok("POST", &format!("{base}/invoices/{delivered}/refresh"), None).await;
    assert_eq!(tracks(&now), (some("submitted"), some("accepted"), some("pending"), None), "{now}");
    let reported = json!({ "status": "completed",
        "exchange": { "status": "delivered", "settled": true, "ok": true },
        "reporting": { "status": "reported", "settled": true, "ok": true }, "references": { "reporting_reference": "R1" } });
    // The same answer about another document changes nothing.
    let mut stranger = reported.clone();
    stranger["id"] = json!(uuid::Uuid::new_v4());
    fake.lock().unwrap().detail = Some(stranger);
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{delivered}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    assert_eq!(tracks(&ceo.ok("GET", &format!("{base}/invoices/{delivered}"), None).await), tracks(&now));
    fake.lock().unwrap().detail = Some(reported);
    let now = ceo.ok("POST", &format!("{base}/invoices/{delivered}/refresh"), None).await;
    assert_eq!(tracks(&now), (some("accepted"), some("accepted"), some("reported"), some("R1")), "{now}");

    // --- Credit and re-issue an accepted e-invoice: a credit note that settles it, and a draft copy, linked ---------
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{delivered}/einvoice/correct"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_correctable")));
    // While another hand-over or re-issue holds the document, nothing is credited.
    let lease = format!("einvoice:{delivered}");
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(&lease)
    .execute(&db)
    .await
    .unwrap();
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{delivered}/reissue"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("einvoice_busy")), "{err}");
    sqlx::query("DELETE FROM job_leases WHERE key = $1").bind(&lease).execute(&db).await.unwrap();
    // The invoice cannot be marked as re-issued (every write to it refused, as writes racing it three times would):
    // no credit note is issued, so a retry never credits the invoice twice.
    let credit_notes = async |b: &mut Browser| {
        b.ok("GET", &format!("{base}/invoices?kind=credit_note"), None).await.as_array().unwrap().len()
    };
    let before = credit_notes(&mut ceo).await;
    let block = format!("block_reissue_{run}");
    let ddl = [
        format!(
            "CREATE FUNCTION {block}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             IF OLD.id = '{delivered}' THEN RETURN NULL; END IF; RETURN NEW; END $$"
        ),
        format!("CREATE TRIGGER {block} BEFORE UPDATE ON invoices FOR EACH ROW EXECUTE FUNCTION {block}()"),
    ];
    for sql in ddl {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&db).await.unwrap();
    }
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{delivered}/reissue"), Some(json!({}))).await;
    for sql in [format!("DROP TRIGGER {block} ON invoices"), format!("DROP FUNCTION {block}()")] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&db).await.unwrap();
    }
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoice_changed")), "{err}");
    assert_eq!(credit_notes(&mut ceo).await, before, "nothing credited");
    let unmarked = ceo.ok("GET", &format!("{base}/invoices/{delivered}"), None).await;
    assert_eq!(unmarked["reissued_as"], Value::Null, "{unmarked}");
    let out = ceo.ok("POST", &format!("{base}/invoices/{delivered}/reissue"), Some(json!({}))).await;
    let (cn, copy) = (&out["credit_note"], &out["draft"]);
    assert_eq!((cn["status"].as_str(), cn["kind"].as_str()), (Some("issued"), Some("credit_note")), "{out}");
    assert_eq!(
        (cn["credit_note"]["original_invoice_id"].as_str(), cn["credit_note"]["reason_code"].as_str()),
        (Some(delivered.as_str()), Some("DL8.61.1.A"))
    );
    assert_eq!(
        (copy["status"].as_str(), copy["replaces"].as_str()),
        (Some("draft"), Some(delivered.as_str())),
        "{out}"
    );
    assert_eq!(copy["lines"], now["lines"]);
    assert_eq!(cn["payments"][0]["date"], cn["issue_date"].as_str().unwrap().max("2027-01-05"));
    let original = ceo.ok("GET", &format!("{base}/invoices/{delivered}"), None).await;
    assert_eq!(
        (original["reissued_as"].as_str(), original["payment_status"].as_str()),
        (copy["id"].as_str(), Some("paid")),
        "the credit note settled it: {original}"
    );
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{delivered}/reissue"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "re-issued once");

    // --- Correct and resubmit: A-Cube refuses an unknown buyer; its TIN is fixed and the document corrected under its
    // number and amounts, with a new UUID (BTAE-07) ---------------------------------------------------------------
    ceo.ok(
        "PUT",
        &einv,
        Some(json!({ "provider": "acube", "endpoint_url": fake_url, "account": "ops@falcon.ae", "api_key": "pw" })),
    )
    .await;
    let desert = json!({ "kind": "business", "name": "Desert Co", "legal_name": "Desert Co LLC", "trn": "100999888700003",
        "address": { "street": "Corniche", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let desert_id =
        ceo.ok("POST", &format!("{base}/customers"), Some(desert.clone())).await["id"].as_str().unwrap().to_string();
    let draft = json!({ "kind": "invoice", "customer_id": desert_id,"purchase_order":"PO-123", "issue_date": "2027-01-05", "currency": "AED",
        "payment_means": "30", "lines": [{ "description": "Laptop", "item_type": "G", "hs_code": "847130", "quantity": "2",
        "unit_code": "H87", "unit_price": "1500", "tax_category": "S" }] });
    let refused_id = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{refused_id}/issue"), None).await;
    let pages = fake.lock().unwrap().acube_pages;
    let invoice = format!("{base}/invoices/{refused_id}");
    let attempted = ceo.ok("GET", &format!("{invoice}/xml"), None).await;
    let refused = ceo.ok("POST", &format!("{base}/invoices/{refused_id}/submit"), None).await;
    assert_eq!(refused["einvoice"]["status"], "rejected", "{refused}");
    assert!(refused["einvoice"]["message"].as_str().unwrap().contains("not a Peppol participant"), "{refused}");
    let correct = format!("{base}/invoices/{refused_id}/einvoice/correct");
    let mut lines = issued["lines"].clone();
    lines[0]["unit_price"] = json!("1400");
    let (status, err) = ceo.call("POST", &correct, Some(json!({ "lines": lines }))).await;
    assert_eq!(
        (status, err["fields"]["lines.0.unit_price"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("as_issued"))
    );
    let mut fixed = desert;
    fixed["tin"] = json!("1009998888");
    ceo.ok("PUT", &format!("{base}/customers/{desert_id}"), Some(fixed)).await;
    let mut lines = issued["lines"].clone();
    lines[0]["name"] = json!("Laptop 14 inch");
    let corrected = ceo
        .ok("POST", &correct, Some(json!({ "lines": lines, "purchase_order":"", "buyer_reference": "PO-77" })))
        .await;
    assert_eq!(
        (corrected["number"].as_str(), corrected["totals"].clone()),
        (issued["number"].as_str(), issued["totals"].clone())
    );
    assert!(corrected["purchase_order"].is_null());
    assert_ne!(corrected["uuid"], issued["uuid"], "a new UUID");
    assert_eq!(corrected["einvoice"]["status"], "submitted", "{corrected}");
    assert_eq!(fake.lock().unwrap().acube_pages, pages + 2, "no unanswered attempt: the latest page only, twice");
    let body = fake.lock().unwrap().acube_body.clone();
    assert!(body.contains(">1009998888<") && body.contains("Laptop 14 inch") && body.contains(">PO-77<"), "{body}");
    assert!(body.contains(corrected["uuid"].as_str().unwrap()) && !body.contains(issued["uuid"].as_str().unwrap()));
    let records = ceo.ok("GET", &format!("{invoice}/einvoice"), None).await;
    let rejected = records
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "attempt" && r["uuid"] == issued["uuid"])
        .expect("original refused XML");
    let record = rejected["id"].as_str().unwrap();
    assert_eq!(ceo.ok("GET", &format!("{invoice}/xml?record={record}"), None).await, attempted);
    assert_eq!(
        ceo.call("GET", &format!("{base}/invoices/{delivered}/xml?record={record}"), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(ceo.ok("GET", &format!("{invoice}/xml"), None).await, body);
    let history = ceo.ok("GET", &format!("{base}/history/invoices/{refused_id}"), None).await;
    assert!(history.to_string().contains("1009998887"), "the refused version stays in the history: {history}");

    // --- The server stops after A-Cube took the document and before it could note anything: found again, behind 100 newer
    // ones, and not filed twice ----------------------------------------------------------------------------------
    let stopped = issue(&mut ceo).await;
    fake.lock().unwrap().hang = true;
    let mut elsewhere = ceo.clone();
    elsewhere.app = hasty;
    let submit = format!("{base}/invoices/{stopped}/submit");
    let (status, err) = elsewhere.call("POST", &submit, None).await;
    let interrupted = (StatusCode::SERVICE_UNAVAILABLE, Some("request_interrupted"));
    assert_eq!((status, err["error"].as_str()), interrupted, "{err}");
    let kept = ceo.ok("GET", &format!("{base}/invoices/{stopped}"), None).await;
    assert!(kept["einvoice"]["attempts"].as_array().is_none_or(Vec::is_empty), "{kept}");
    let (posts, reference) = {
        let mut f = fake.lock().unwrap();
        let reference = f.acube[0]["uuid"].as_str().unwrap().to_string();
        for n in 0..100 {
            let newer = json!({ "uuid": format!("newer-{n}"), "status": "accepted", "invoiceNumber": format!("NEWER-{n}"),
                                "direction": "outgoing", "invoiceDate": "2027-01-06T00:00:00+00:00" });
            f.acube.insert(0, newer);
        }
        (f.acube_posts, reference)
    };
    sqlx::query("DELETE FROM job_leases WHERE key = $1")
        .bind(format!("einvoice:{stopped}"))
        .execute(&db)
        .await
        .unwrap();
    let sent = ceo.ok("POST", &submit, None).await;
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["einvoice"]["asp_ref"].as_str()),
        (Some("submitted"), Some(reference.as_str())),
        "{sent}"
    );
    assert_eq!(fake.lock().unwrap().acube_posts, posts, "filed once");

    // Back to the sandbox: no secret is kept for it, and Flick's key is gone with it.
    let saved = ceo.ok("PUT", &einv, Some(json!({ "provider": "sandbox" }))).await;
    assert_eq!((saved["has_api_key"].as_bool(), &saved["account"]), (Some(false), &Value::Null));
}

/// The bridge protocol (docs/E-INVOICING.md "Bridge protocol"): each filing's Idempotency-Key and number (a key seen
/// before files nothing new); `down` answers 503 while the provider is out; `report` adds the delivery and
/// reporting fields to status answers, which older bridges leave out; `hold` keeps the next filing's answer until
/// the test lets it go (it says when the filing arrived); `refuse` rejects filings (422) and `last` keeps the last
/// XML filed; `by_number` answers with the document number as its reference (one reference for every version of a
/// number) and `holds` names a UUID it holds the number with instead of the one filed.
#[derive(Default)]
struct Bridge {
    filed: Vec<(String, String)>,
    down: bool,
    report: bool,
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
    refuse: bool,
    last: String,
    by_number: bool,
    holds: Option<String>,
    /// A gateway answers in the bridge's place: 404 with its own page. `lose`: the next filing is taken and its answer
    /// lost on the way. `says`: fields laid over the status answers.
    gateway: bool,
    lose: bool,
    says: Option<Value>,
}

fn bridge(b: Arc<Mutex<Bridge>>) -> axum::Router {
    let b2 = b.clone();
    axum::Router::new()
        .route(
            "/documents",
            post(move |h: HeaderMap, body: String| {
                let b = b.clone();
                async move {
                    let hold = b.lock().unwrap().hold.take();
                    if let Some((arrived, go)) = hold {
                        arrived.notify_one();
                        go.notified().await;
                    }
                    let mut f = b.lock().unwrap();
                    if f.down {
                        return (StatusCode::SERVICE_UNAVAILABLE, "<html>maintenance</html>").into_response();
                    }
                    if f.gateway {
                        let page = axum::response::Html("<html><h1>404 Not Found</h1><hr>nginx</html>");
                        return (StatusCode::NOT_FOUND, page).into_response();
                    }
                    let reference = f.by_number.then(|| format!("N-{}", number(&body)));
                    if f.refuse {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({ "id": reference, "message": "Refused by the ASP's checks" })),
                        )
                            .into_response();
                    }
                    f.last = body.clone();
                    let key = h.get("idempotency-key").unwrap().to_str().unwrap().to_string();
                    if let Some(held) = f.holds.clone() {
                        return Json(json!({ "id": reference, "status": "accepted", "uuid": held })).into_response();
                    }
                    if !f.filed.iter().any(|(k, _)| *k == key) {
                        f.filed.push((key.clone(), number(&body)));
                    }
                    if std::mem::take(&mut f.lose) {
                        return (StatusCode::BAD_GATEWAY, "cut").into_response();
                    }
                    let reference = reference.unwrap_or_else(|| format!("B-{key}"));
                    Json(json!({ "id": reference, "status": "submitted" })).into_response()
                }
            }),
        )
        .route(
            "/documents/{id}",
            get(move |Path(id): Path<String>| {
                let b = b2.clone();
                async move {
                    let mut v = json!({ "id": id, "status": "accepted", "uuid":null });
                    if let Some(uuid) = b.lock().unwrap().holds.clone() {
                        v["uuid"] = json!(uuid);
                    }
                    if b.lock().unwrap().report {
                        v["id"] = Value::Null;
                        v["exchange_status"] = json!("accepted");
                        v["reporting_status"] = json!("reported");
                        v["reporting_reference"] = json!("FTA-9");
                    }
                    if let Some(says) = b.lock().unwrap().says.clone() {
                        v.as_object_mut().unwrap().extend(says.as_object().unwrap().clone());
                    }
                    Json(v)
                }
            }),
        )
        // The participant lookup: TIN 1007654321 is on Peppol, 1009999999 meets a proxy's error page.
        .route(
            "/participants/{id}",
            get(|Path(id): Path<String>| async move {
                if id.ends_with("1009999999") {
                    return (StatusCode::BAD_GATEWAY, "<html>proxy error</html>").into_response();
                }
                Json(json!({ "is_registered": id.ends_with("1007654321") })).into_response()
            }),
        )
}

/// Only a live transmission counts (B012); sending on issue, the queue across an outage and a restart, B2C left
/// out, recurring invoices and bulk submission (B014).
#[tokio::test]
async fn sandbox_queue_and_bulk() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Arc::new(Mutex::new(Bridge::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = bridge(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg.clone()));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("queue-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    // E-invoicing from the start of 2027 (voluntarily: the books here show no Revenue for the first phase).
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
    let business = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
        "trn": "100765432100003", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let business =
        ceo.ok("POST", &format!("{base}/customers"), Some(business)).await["id"].as_str().unwrap().to_string();
    let consumer = json!({ "kind": "individual", "name": "Mariam", "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let consumer =
        ceo.ok("POST", &format!("{base}/customers"), Some(consumer)).await["id"].as_str().unwrap().to_string();
    let draft = |customer: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-05",
        "currency": "AED", "payment_means": "30", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1",
        "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] })
    };
    let issue = async |b: &mut Browser, customer: &str| {
        let id =
            b.ok("POST", &format!("{base}/invoices"), Some(draft(customer))).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await
    };
    let einv = format!("{base}/einvoicing");
    let step = async |b: &mut Browser| b.ok("GET", &format!("{base}/setup"), None).await["steps"]["einvoicing"].clone();
    let checks = async |b: &mut Browser, code: &str| {
        let vat = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
        vat["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["code"] == code)
            .map(|c| c["refs"].clone())
            .unwrap_or(json!([]))
    };

    // --- The built-in sandbox validates and transmits nothing: not set up, not sent ----------------------------------
    ceo.ok("PUT", &einv, Some(json!({ "provider": "sandbox" }))).await;
    let inv = issue(&mut ceo, &business).await;
    let id = inv["id"].as_str().unwrap().to_string();
    let validated = ceo.ok("POST", &format!("{base}/invoices/{id}/submit"), None).await;
    assert_eq!(
        (validated["einvoice"]["status"].as_str(), validated["einvoice"]["env"].as_str()),
        (Some("accepted"), Some("sandbox"))
    );
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{id}/submit"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "validated in the sandbox once");
    assert_eq!(step(&mut ceo).await, "todo");
    assert_eq!(checks(&mut ceo, "einvoice_not_sent").await, json!([id]));

    // --- A live provider: the same document goes once, under its number and UUID ----------------------------------
    let live =
        |auto: bool| json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "k", "auto_submit": auto });
    let saved = ceo.ok("PUT", &einv, Some(live(false))).await;
    assert_eq!((saved["environment"].as_str(), saved["auto_submit"].as_bool()), (Some("live"), Some(false)));
    assert_eq!(step(&mut ceo).await, "done");
    let sent = ceo.ok("POST", &format!("{base}/invoices/{id}/submit"), None).await;
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["einvoice"]["env"].as_str()),
        (Some("submitted"), Some("live"))
    );
    assert_eq!((sent["number"].clone(), sent["uuid"].clone()), (inv["number"].clone(), inv["uuid"].clone()));
    let filed = |b: &Arc<Mutex<Bridge>>| b.lock().unwrap().filed.clone();
    assert_eq!(
        filed(&fake),
        [(inv["uuid"].as_str().unwrap().to_string(), inv["number"].as_str().unwrap().to_string())]
    );
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{id}/submit"), None).await;
    assert_eq!((status, err["message"].as_str()), (StatusCode::CONFLICT, Some("Already submitted")));
    assert_eq!(checks(&mut ceo, "einvoice_not_sent").await, json!([]));
    // A bridge that says nothing about reporting: unconfirmed until it does (older answers still work).
    let now = ceo.ok("POST", &format!("{base}/invoices/{id}/refresh"), None).await;
    assert_eq!((now["einvoice"]["status"].as_str(), &now["einvoice"]["reporting"]), (Some("accepted"), &Value::Null));
    assert_eq!(checks(&mut ceo, "einvoice_not_reported").await, json!([id]));
    fake.lock().unwrap().report = true;
    let now = ceo.ok("POST", &format!("{base}/invoices/{id}/refresh"), None).await;
    assert_eq!(
        (now["einvoice"]["reporting"]["status"].as_str(), now["einvoice"]["reporting"]["reference"].as_str()),
        (Some("reported"), Some("FTA-9"))
    );
    assert_eq!(checks(&mut ceo, "einvoice_not_reported").await, json!([]));

    // --- Sent on issue, in the same request; never a consumer's simplified tax invoice -----------------------------
    ceo.ok("PUT", &einv, Some(live(true))).await;
    let auto = issue(&mut ceo, &business).await;
    assert_eq!(auto["einvoice"]["status"], "submitted", "{auto}");
    let b2c = issue(&mut ceo, &consumer).await;
    assert_eq!((b2c["b2c"].as_bool(), b2c["einvoice"]["status"].as_str()), (Some(true), Some("not_sent")));
    assert_eq!(filed(&fake).len(), 2);

    // --- An outage: the document is queued with its attempt; a restart keeps it; it goes once the provider is back --
    fake.lock().unwrap().down = true;
    let queued = issue(&mut ceo, &business).await;
    let qid = queued["id"].as_str().unwrap().to_string();
    assert_eq!(queued["einvoice"]["status"], "queued", "{queued}");
    assert_eq!(queued["einvoice"]["attempts"][0]["outcome"], "error");
    assert!(queued["einvoice"]["next_at"].is_string(), "{queued}");
    ceo.app = fiscenvo::app(AppState::new(db.clone(), cfg.clone())); // a restart: the queue is in the database
    let after = ceo.ok("GET", &format!("{base}/invoices/{qid}"), None).await;
    assert_eq!(after["einvoice"]["status"], "queued");
    let automate =
        async |b: &mut Browser| b.ok("POST", &format!("{base}/automation/run"), None).await["einvoices"].clone();
    assert_eq!(automate(&mut ceo).await["submitted"], 0, "the next try is five minutes after the failed one");
    sqlx::query("UPDATE invoices SET einvoice_next_at = now() WHERE id = $1::uuid")
        .bind(&qid)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(automate(&mut ceo).await["failed"], 1, "still down: one more attempt");
    let twice = ceo.ok("GET", &format!("{base}/invoices/{qid}"), None).await;
    assert_eq!(twice["einvoice"]["attempts"].as_array().map(Vec::len), Some(2));
    fake.lock().unwrap().down = false;
    sqlx::query("UPDATE invoices SET einvoice_next_at = now() WHERE id = $1::uuid")
        .bind(&qid)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(automate(&mut ceo).await["submitted"], 1);
    let delivered = ceo.ok("GET", &format!("{base}/invoices/{qid}"), None).await;
    assert_eq!(delivered["einvoice"]["status"], "submitted", "{delivered}");
    let key = queued["uuid"].as_str().unwrap();
    assert_eq!(filed(&fake).iter().filter(|(k, _)| k == key).count(), 1, "delivered once, under its own key");
    assert_eq!(automate(&mut ceo).await["submitted"], 0, "nothing left to send");
    // Checked by the automation run once due: accepted, with nobody pressing Refresh.
    sqlx::query("UPDATE invoices SET einvoice_next_at = now() WHERE id = $1::uuid")
        .bind(&qid)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(automate(&mut ceo).await["checked"], 1);
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{qid}"), None).await["einvoice"]["status"], "accepted");

    // --- The bridge moves: documents under way are asked for at its new address, and only an answer naming their own UUID
    // counts there; a last slash is the same address --------------------------------------------------------------------
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let new_url = format!("http://{}", listener.local_addr().unwrap());
    let router = bridge(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let at = |url: &str| json!({ "provider": "http", "endpoint_url": url, "api_key": "k", "auto_submit": true });
    let (first, second) = (issue(&mut ceo, &business).await, issue(&mut ceo, &business).await);
    let doc = |inv: &Value| format!("{base}/invoices/{}", inv["id"].as_str().unwrap());
    ceo.ok("PUT", &einv, Some(at(&format!("{fake_url}/")))).await;
    let now = ceo.ok("POST", &format!("{}/refresh", doc(&first)), None).await;
    assert_eq!(now["einvoice"]["status"], "accepted", "{now}");
    ceo.ok("PUT", &einv, Some(at(&new_url))).await;
    for held in [None, first["uuid"].as_str()] {
        fake.lock().unwrap().holds = held.map(str::to_string);
        let (status, err) = ceo.call("POST", &format!("{}/refresh", doc(&second)), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{held:?}");
        assert_eq!(ceo.ok("GET", &doc(&second), None).await["einvoice"]["status"], "submitted");
    }
    fake.lock().unwrap().holds = second["uuid"].as_str().map(str::to_string);
    let sent_at = second["einvoice"]["sent_at"].clone();
    let now = ceo.ok("POST", &format!("{}/refresh", doc(&second)), None).await;
    assert_eq!((now["einvoice"]["status"].as_str(), &now["einvoice"]["sent_at"]), (Some("accepted"), &sent_at));
    fake.lock().unwrap().holds = None;
    ceo.ok("PUT", &einv, Some(live(true))).await;

    // --- A recurring invoice issued by the automation run is sent as it is issued -----------------------------------
    let today =
        time::OffsetDateTime::now_utc().to_offset(time::UtcOffset::from_hms(4, 0, 0).unwrap()).date().to_string();
    let schedule = json!({ "name": "Retainer", "template": draft(&business), "frequency": "monthly", "start_date": today,
        "auto_issue": true });
    ceo.ok("POST", &format!("{base}/recurring"), Some(schedule)).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    let recurring = list.as_array().unwrap().iter().find(|i| i["issue_date"] == today.as_str()).unwrap().clone();
    assert_eq!(
        (recurring["status"].as_str(), recurring["einvoice_status"].as_str()),
        (Some("issued"), Some("submitted"))
    );

    // --- Several at once ---------------------------------------------------------------------------------------------
    ceo.ok("PUT", &einv, Some(live(false))).await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let i = issue(&mut ceo, &business).await;
        assert_eq!(i["einvoice"]["status"], "not_sent");
        ids.push(i["id"].as_str().unwrap().to_string());
    }
    let before = filed(&fake).len();
    let stranger = uuid::Uuid::new_v4().to_string();
    let out = ceo
        .ok("POST", &format!("{base}/einvoices/submit"), Some(json!({ "ids": [ids[0], ids[1], ids[2], stranger] })))
        .await;
    let results = out["results"].as_array().unwrap();
    assert!(results[..3].iter().all(|r| r["status"] == "submitted"), "{out}");
    assert_eq!(results[3]["error"], "not_found");
    assert_eq!(filed(&fake).len(), before + 3);
    let (status, err) = ceo.call("POST", &format!("{base}/einvoices/submit"), Some(json!({ "ids": [] }))).await;
    assert_eq!((status, err["fields"]["ids"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    // The bell counts what waits or was refused.
    let bell = ceo.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert_eq!(bell["einvoices"], json!({ "refused": 0, "queued": 0, "late": 0 }), "{bell}");

    // --- A buyer outside e-invoicing (predefined endpoint 9900000098): reported to the FTA, nobody to deliver to ------
    let outside = json!({ "kind": "business", "name": "Mission", "legal_name": "Mission LLC", "trn": "100765432100003", "allow_duplicate": true,
        "peppol_endpoint": "9900000098", "address": { "street": "Embassies", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let outside = ceo.ok("POST", &format!("{base}/customers"), Some(outside)).await["id"].as_str().unwrap().to_string();
    let only = issue(&mut ceo, &outside).await["id"].as_str().unwrap().to_string();
    let sent = ceo.ok("POST", &format!("{base}/invoices/{only}/submit"), None).await;
    assert_eq!(sent["einvoice"]["exchange"]["status"], "not_required", "{sent}");
    // The bridge says the buyer's side accepted it: still nothing to deliver; reported, so complete.
    let now = ceo.ok("POST", &format!("{base}/invoices/{only}/refresh"), None).await;
    assert_eq!(
        (now["einvoice"]["exchange"]["status"].as_str(), now["einvoice"]["reporting"]["status"].as_str()),
        (Some("not_required"), Some("reported")),
        "{now}"
    );
    assert_eq!(now["einvoice"]["next_at"], Value::Null, "nothing left to check");

    // --- What the FTA has taken stays known, whatever the provider says later: neither corrected nor sent again --------
    let doc = issue(&mut ceo, &business).await["id"].as_str().unwrap().to_string();
    let path = format!("{base}/invoices/{doc}");
    ceo.ok("POST", &format!("{path}/submit"), None).await;
    fake.lock().unwrap().says = Some(json!({ "status": "submitted", "exchange_status": "pending",
        "reporting_status": "reported", "reporting_reference": "R" }));
    let now = ceo.ok("POST", &format!("{path}/refresh"), None).await;
    assert_eq!(
        (now["einvoice"]["reporting"]["reference"].as_str(), &now["einvoice"]["accepted_at"]),
        (Some("R"), &Value::Null)
    );
    fake.lock().unwrap().says = Some(json!({ "status": "failed", "exchange_status": "rejected",
        "reporting_status": "failed", "reporting_reference": null }));
    let now = ceo.ok("POST", &format!("{path}/refresh"), None).await;
    let reporting = &now["einvoice"]["reporting"];
    assert_eq!(
        (now["einvoice"]["status"].as_str(), reporting["status"].as_str(), reporting["reference"].as_str()),
        (Some("failed"), Some("reported"), Some("R")),
        "{now}"
    );
    assert_eq!(reporting["contradicted"], "failed", "shown to the user: {now}");
    let sent = filed(&fake).len();
    for (method, body) in [("submit", None), ("einvoice/correct", Some(json!({})))] {
        let (status, err) = ceo.call("POST", &format!("{path}/{method}"), body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{method}: {err}");
    }
    assert_eq!(filed(&fake).len(), sent);
    let after = ceo.ok("GET", &path, None).await;
    assert_eq!((&after["uuid"], &after["einvoice"]["reporting"]["reference"]), (&now["uuid"], &json!("R")));
    fake.lock().unwrap().says = None;
    assert!(!checks(&mut ceo, "einvoice_not_reported").await.as_array().unwrap().contains(&json!(only)));
}

/// The company key rotated while the provider was being asked: what the answer would have archived, sealed with the
/// retired key, is refused rather than kept where nothing could open it again (nor rotate the key once more).
#[tokio::test]
async fn a_key_rotated_while_the_provider_answers() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Arc::new(Mutex::new(Bridge::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = bridge(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("rotate-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/einvoicing"),
        Some(json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "k" })),
    )
    .await;
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
        "trn": "100765432100003", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer =
        ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].as_str().unwrap().to_string();
    let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-05", "currency": "AED",
        "payment_means": "30", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
        "unit_price": "100", "tax_category": "S" }] });
    let id = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;

    let (arrived, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    fake.lock().unwrap().hold = Some((arrived.clone(), go.clone()));
    let mut sender = ceo.clone();
    let path = format!("{base}/invoices/{id}/submit");
    let sent = tokio::spawn(async move { sender.call("POST", &path, None).await });
    tokio::time::timeout(std::time::Duration::from_secs(60), arrived.notified()).await.expect("the filing arrives");
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    go.notify_one();
    let (status, err) = sent.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("key_rotated")), "{err}");
    // Nothing sealed with the retired key: the record opens, the XML is served, and the key rotates once more.
    let kept = ceo.ok("GET", &format!("{base}/invoices/{id}/einvoice"), None).await;
    assert_eq!(kept.as_array().unwrap().len(), 1);
    assert_eq!(kept[0]["kind"], "attempt");
    assert!(ceo.ok("GET", &format!("{base}/invoices/{id}/xml"), None).await.as_str().unwrap().contains("<Invoice"));
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    // Sent again, under the same Idempotency-Key: the bridge files nothing new, and the answer is kept this time.
    let again = ceo.ok("POST", &format!("{base}/invoices/{id}/submit"), None).await;
    assert_eq!(again["einvoice"]["status"], "submitted", "{again}");
    assert_eq!(fake.lock().unwrap().filed.len(), 1, "filed once");
    let kinds: Vec<String> = ceo
        .ok("GET", &format!("{base}/invoices/{id}/einvoice"), None)
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["sent", "status"]);
}

/// Correct and resubmit takes the parties' details again from their records as issuing does: a VAT group member's
/// sale keeps the group's TRN, a self-billed invoice paid by credit transfer names the supplier's IBAN from its
/// profile, and a deemed supply stays paid by no means.
#[tokio::test]
async fn a_corrected_einvoice_takes_the_records_again() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Arc::new(Mutex::new(Bridge::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = bridge(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("correct-{run}@falcon.ae"), "correct horse battery staple").await;
    let company = async |b: &mut Browser, name: &str, trn: &str| {
        let profile = json!({ "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
            "legal_id_authority": "DET", "vat_registered": true, "trn": trn,
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
            "bank": { "iban": "AE070331234567890123456" } });
        let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
        b.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(calendar)).await;
        cid
    };
    let a = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let c = company(&mut ceo, "Falcon East LLC", "100765432100003").await;
    let g = ceo.ok("POST", "/api/groups", Some(json!({ "name": "Trading", "companies": [a, c] }))).await;
    let registration = json!({ "trn": "100444444400003", "representative": a, "members": [
        { "company": a, "joined": "2026-04-01" }, { "company": c, "joined": "2026-04-01" }] });
    ceo.ok("PUT", &format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap()), Some(registration)).await;
    let base = format!("/api/companies/{a}");
    let live = json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "k" });
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(live)).await;
    let customer = async |b: &mut Browser, body: Value| {
        b.ok("POST", &format!("{base}/customers"), Some(body)).await["id"].as_str().unwrap().to_string()
    };
    let oasis = customer(
        &mut ceo,
        json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
        "trn": "100999888700003", "legal_id_type": "TL", "legal_id": "CN-1234567", "legal_id_authority": "ADDED",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
    )
    .await;
    let line = json!([{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100",
                        "tax_category": "S" }]);
    let refused = async |b: &mut Browser, draft: Value| {
        let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        let sent = b.ok("POST", &format!("{base}/invoices/{id}/submit"), None).await;
        assert_eq!(sent["einvoice"]["status"], "rejected", "{sent}");
        id
    };
    // A bridge that keeps one reference for every version of a number: a correction is no earlier version.
    (fake.lock().unwrap().refuse, fake.lock().unwrap().by_number) = (true, true);

    let mut metals = json!({"kind":"business","name":"Gold","legal_name":"Gold LLC","trn":"100666666600003",
        "trn_verified_on":"2026-12-01","rc_declarations":[{"goods_types":["DL8.48.8.1"],"received_on":"2026-12-01"}],
        "legal_id_type":"TL","legal_id":"TL-99","legal_id_authority":"DET",
        "address":{"street":"SZR","city":"Dubai","emirate":"DXB","country":"AE"}});
    let metal_id = customer(&mut ceo, metals.clone()).await;
    let rc = refused(
        &mut ceo,
        json!({"kind":"invoice","customer_id":metal_id,"issue_date":"2027-01-05",
        "currency":"AED","payment_means":"30","lines":[{"description":"Gold jewellery","item_type":"G",
        "unit_code":"C62","hs_code":"711319","gtin":"04012345123456","quantity":"1","unit_price":"10000",
        "tax_category":"AE","rc_goods_type":"DL8.48.8.1"}]}),
    )
    .await;
    metals["trn"] = json!("100888888800003");
    ceo.ok("PUT", &format!("{base}/customers/{metal_id}"), Some(metals)).await;
    let attempts = fake.lock().unwrap().filed.len();
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{rc}/einvoice/correct"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["fields"]["lines.0.tax_category"], "rc_conditions_unmet");
    assert_eq!(fake.lock().unwrap().filed.len(), attempts);

    // A VAT group member's sale carries the group's TRN, the corrected one too (not the member's own of before).
    let sale = json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2027-01-05", "currency": "AED",
        "payment_means": "30", "lines": line });
    let sale = refused(&mut ceo, sale).await;
    // A deemed supply (flag 2): nothing is paid for it.
    let gift = json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2027-01-05", "currency": "AED",
        "payment_means": "1", "transaction_flags": "01000000", "lines": line });
    let gift = refused(&mut ceo, gift).await;
    // A self-billed invoice paid in cash, refused; the supplier's IBAN is in its profile since.
    let mut supplier_details = json!({ "kind": "business", "name": "Copper Scrap", "legal_name": "Copper Scrap LLC",
        "trn": "100555666100003", "self_billing_agreed": "2026-01-01", "legal_id_type": "TL", "legal_id": "CN-7654321",
        "legal_id_authority": "DET",
        "address": { "street": "Port Rd", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let copper = customer(&mut ceo, supplier_details.clone()).await;
    let bought = json!({ "kind": "self_billed", "customer_id": copper, "issue_date": "2027-01-05", "payment_means": "10",
        "lines": line });
    let bought = refused(&mut ceo, bought).await;
    supplier_details["trn"] = json!("100555666700003");
    ceo.ok("PUT", &format!("{base}/customers/{copper}"), Some(supplier_details)).await;
    let supplier = json!({ "name": "Copper Scrap LLC", "trn": "100555666700003", "country": "AE", "iban": "AE950210000000693123456" });
    ceo.ok("POST", &format!("{base}/suppliers"), Some(supplier)).await;
    fake.lock().unwrap().refuse = false;

    let correct = async |b: &mut Browser, id: &str, body: Value| {
        let done = b.ok("POST", &format!("{base}/invoices/{id}/einvoice/correct"), Some(body)).await;
        assert_eq!(done["einvoice"]["status"], "submitted", "{done}");
        done
    };
    let sale_url = format!("{base}/invoices/{sale}");
    let old = ceo.ok("GET", &sale_url, None).await;
    correct(&mut ceo, &sale, json!({})).await;
    fake.lock().unwrap().holds = Some(old["uuid"].as_str().unwrap().to_string());
    fake.lock().unwrap().report = true;
    let (status, err) = ceo.call("POST", &format!("{sale_url}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")));
    let pending = ceo.ok("GET", &sale_url, None).await;
    assert_eq!(pending["einvoice"]["status"], "submitted");
    assert!(pending["einvoice"]["reporting"].is_null());
    fake.lock().unwrap().holds = None;
    fake.lock().unwrap().report = false;
    let xml = fake.lock().unwrap().last.clone();
    assert!(xml.contains(">100444444400003<") && !xml.contains("100123456700003"), "{xml}");
    let gift = correct(&mut ceo, &gift, json!({ "payment_means": "30" })).await;
    assert_eq!(gift["payment_means"], "1", "{gift}");
    assert!(!fake.lock().unwrap().last.contains("PayeeFinancialAccount"), "no account to pay into");
    // A bridge that answers with the version it holds the number with (its `uuid`): refused, nothing filed.
    fake.lock().unwrap().holds = Some("0f8fad5b-d9cb-469f-a165-70867728950e".into());
    let path = format!("{base}/invoices/{bought}/einvoice/correct");
    let original = ceo.ok("GET", &format!("{base}/invoices/{bought}"), None).await;
    let purchase = format!("{base}/expenses/{}", original["expense_id"].as_str().unwrap());
    assert_eq!(ceo.ok("GET", &purchase, None).await["supplier_trn"], "100555666100003");
    sqlx::query("UPDATE companies SET books_closed_until = '2027-01-31' WHERE id = $1::uuid")
        .bind(&a)
        .execute(&db)
        .await
        .unwrap();
    let (status, err) = ceo.call("POST", &path, Some(json!({"payment_means":"30"}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{bought}"), None).await["uuid"], original["uuid"]);
    sqlx::query("UPDATE companies SET books_closed_until = NULL WHERE id = $1::uuid")
        .bind(&a)
        .execute(&db)
        .await
        .unwrap();
    let stale = ceo.ok("POST", &path, Some(json!({ "payment_means": "30" }))).await;
    assert_eq!(stale["einvoice"]["status"], "rejected", "{stale}");
    assert!(stale["einvoice"]["message"].as_str().unwrap().contains("0f8fad5b-d9cb-469f-a165-70867728950e"), "{stale}");
    fake.lock().unwrap().holds = None;
    correct(&mut ceo, &bought, json!({ "payment_means": "30" })).await;
    let xml = fake.lock().unwrap().last.clone();
    assert!(xml.contains("AE950210000000693123456"), "the supplier's account: {xml}");
    assert_eq!(ceo.ok("GET", &purchase, None).await["supplier_trn"], "100555666700003");
    let file = ceo.ok("GET", &format!("{purchase}/attachment"), None).await;
    assert_eq!(file, xml);
    let versions = ceo.ok("GET", &format!("{purchase}/attachments"), None).await;
    assert_eq!(versions.as_array().unwrap().len(), 3);

    fake.lock().unwrap().refuse = true;
    let external = refused(
        &mut ceo,
        json!({"kind":"invoice","customer_id":oasis,"issue_date":"2027-01-05",
        "currency":"AED","payment_means":"30","lines":line}),
    )
    .await;
    let path = format!("{base}/customers/{oasis}");
    let mut member = ceo.ok("GET", &path, None).await;
    member["trn"] = json!("100765432100003");
    ceo.ok("PUT", &path, Some(member)).await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{external}/einvoice/correct"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("group_treatment_changed")));
}

/// Status webhooks (docs/E-INVOICING.md "Checks"): with the owner's grant, Flick's signed events and A-Cube's
/// token-carrying ones have the document they name checked at once, through the provider. Nothing in a body is believed
/// but which document; an event is taken once; another company's document is out of reach; revoking, another provider
/// or a replaced PLUGIN_KEY ends it, while a rotated company key and a restore keep or drop it consistently.
#[tokio::test]
async fn status_webhooks_apply_at_once() {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = acube(fake.clone()).merge(flick(fake.clone()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let state = AppState::new(db.clone(), cfg.clone());
    let app = app(state.clone());
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("hook-{run}@falcon.ae"), pw).await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let company = async |b: &mut Browser| {
        let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let base = format!("/api/companies/{cid}");
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
        b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
        b.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
        let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
            "trn": "100765432100003", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
        let customer =
            b.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].as_str().unwrap().to_string();
        (cid, base, customer)
    };
    let (cid, base, customer) = company(&mut ceo).await;
    // Issued and handed over: Flick and A-Cube both answer "still processing".
    let sent = async |b: &mut Browser, base: &str, customer: &str| {
        let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-05", "currency": "AED",
            "payment_means": "30", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
            "unit_price": "100", "tax_category": "S" }] });
        let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        let s = b.ok("POST", &format!("{base}/invoices/{id}/submit"), None).await;
        assert_eq!(s["einvoice"]["status"], "submitted", "{s}");
        (id, s["einvoice"]["asp_ref"].as_str().unwrap().to_string())
    };
    let settled = async |b: &mut Browser, path: &str, want: &str| {
        for _ in 0..150 {
            let v = b.ok("GET", path, None).await;
            if v["einvoice"]["status"] == want {
                return v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("{path} never became {want}");
    };
    let post = async |path: &str, body: &str, headers: &[(&str, &str)]| {
        let mut req = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("x-forwarded-for", common::random_ip());
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap().status()
    };
    let sign = |secret: &str, body: &str| {
        use hmac::{Hmac, KeyInit, Mac};
        let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        format!("sha256={}", crypto::hex(&mac.finalize().into_bytes()))
    };
    let event = |id: &str, doc: &str| {
        json!({ "id": id, "event": "document.completed", "timestamp": "2027-01-05T10:00:00Z", "participant_id": PARTICIPANT,
                "attempt": 1, "data": { "document_id": doc, "document_identifier": "INV-1", "direction": "outgoing",
                "status": "completed" } })
        .to_string()
    };
    let audited = async |action: &str| {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = $2")
            .bind(&cid)
            .bind(action)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let next_at = async |id: &str| {
        sqlx::query_scalar::<_, Option<time::OffsetDateTime>>(
            "SELECT einvoice_next_at FROM invoices WHERE id = $1::uuid",
        )
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap()
    };
    let einv = format!("{base}/einvoicing");
    let hook = format!("{einv}/webhook");
    let path_of = |v: &Value| v["url"].as_str().map(|u| u[u.find("/api/").unwrap()..].to_string());
    let flick_settings = |account: &str| json!({ "provider": "flick", "endpoint_url": fake_url, "account": account, "api_key": "flick_ae_test" });

    // --- Only the owner, in a session, for a provider that sends webhooks ---------------------------------
    let off = ceo.ok("GET", &hook, None).await;
    assert_eq!((off["available"].as_bool(), off["on"].as_bool(), off["url"].as_str()), (Some(true), Some(false), None));
    let (status, err) = ceo.call("PUT", &hook, Some(json!({ "on": true }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("webhooks_unsupported")), "{err}");
    ceo.ok("PUT", &einv, Some(flick_settings(PARTICIPANT))).await;
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("hook-admin-{run}@falcon.ae"), "role": "admin" })),
        )
        .await;
    let mut admin = Browser::new(&app);
    admin.register("Omar", &format!("hook-admin-{run}@falcon.ae"), pw).await;
    admin.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (status, _) = admin.call("PUT", &hook, Some(json!({ "on": true, "secret": "whsec_0123456789abcdef" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "an admin sees it but does not grant it");
    assert_eq!(admin.ok("GET", &hook, None).await["on"], false);
    // An API token never grants it (a person's decision), even with the full scope.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token =
        ceo.ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "erp", "scope": "full" }))).await["token"]
            .as_str()
            .unwrap()
            .to_string();
    let req = Request::builder()
        .method("PUT")
        .uri(&hook)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(r#"{"on":true}"#))
        .unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let (status, err) = ceo.call("PUT", &hook, Some(json!({ "on": true, "secret": "short" }))).await;
    assert_eq!(
        (status, err["fields"]["secret"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "{err}"
    );
    // Without PLUGIN_KEY the server cannot hold the grant: a clear 409, and no address answers.
    let mut bare = cfg.clone();
    bare.plugins.key = None;
    let bare_app = app_for(AppState::new(db.clone(), bare));
    let mut owner_elsewhere = Browser::new(&bare_app);
    owner_elsewhere.register("Aisha", &format!("hook-bare-{run}@falcon.ae"), pw).await;
    let (bare_cid, ..) = company(&mut owner_elsewhere).await;
    let bare_base = format!("/api/companies/{bare_cid}");
    owner_elsewhere.ok("PUT", &format!("{bare_base}/einvoicing"), Some(flick_settings(PARTICIPANT))).await;
    let (status, err) =
        owner_elsewhere.call("PUT", &format!("{bare_base}/einvoicing/webhook"), Some(json!({ "on": true }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("background_unavailable")), "{err}");
    assert_eq!(owner_elsewhere.ok("GET", &format!("{bare_base}/einvoicing/webhook"), None).await["available"], false);

    // --- Granted; the address answers only with Flick's signature over the very body ---------------------
    let on = ceo.ok("PUT", &hook, Some(json!({ "on": true }))).await;
    assert_eq!((on["on"].as_bool(), on["has_secret"].as_bool()), (Some(true), Some(false)), "{on}");
    let url = path_of(&on).unwrap();
    assert!(url.starts_with(&format!("/api/einvoice-hooks/flick/{cid}/")), "{url}");
    assert_eq!(path_of(&admin.ok("GET", &hook, None).await).as_deref(), Some(url.as_str()), "admins see the address");
    assert_eq!(audited("einvoice.webhook_granted").await, 1);
    let (inv, filed) = sent(&mut ceo, &base, &customer).await;
    let hashed: Option<Vec<u8>> = sqlx::query_scalar("SELECT einvoice_ref_hash FROM invoices WHERE id = $1::uuid")
        .bind(&inv)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(hashed.as_deref(), Some(crypto::sha256(filed.as_bytes()).as_slice()));
    let secret = "whsec_3pQ7rTfWm2XkL9vNc5BdYh8JgZaE4sUw6yKnQxRtM1o";
    let body = event("evt_1", &filed);
    assert_eq!(
        post(&url, &body, &[("x-flick-signature", &sign(secret, &body))]).await,
        StatusCode::UNAUTHORIZED,
        "no secret yet"
    );
    let set = ceo.ok("PUT", &hook, Some(json!({ "on": true, "secret": secret }))).await;
    assert_eq!((set["has_secret"].as_bool(), path_of(&set)), (Some(true), Some(url.clone())), "{set}");
    assert!(set.get("secret").is_none(), "write-only");
    assert_eq!(audited("einvoice.webhook_secret_updated").await, 1);
    fake.lock().unwrap().detail = Some(json!({ "status": "completed",
        "exchange": { "status": "delivered", "settled": true, "ok": true },
        "reporting": { "status": "reported", "settled": true, "ok": true }, "references": { "reporting_reference": "R1" } }));
    let tampered = body.replace("evt_1", "evt_2");
    for (what, headers) in [
        ("missing", vec![]),
        ("another secret", vec![("x-flick-signature", sign("whsec_other", &body))]),
        ("another body", vec![("x-flick-signature", sign(secret, &tampered))]),
        ("no scheme", vec![("x-flick-signature", sign(secret, &body).replace("sha256=", ""))]),
    ] {
        let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert_eq!(post(&url, &body, &h).await, StatusCode::UNAUTHORIZED, "{what}");
    }
    let wrong_address = format!("{}x", &url[..url.len() - 1]);
    assert_eq!(
        post(&wrong_address, &body, &[("x-flick-signature", &sign(secret, &body))]).await,
        StatusCode::NOT_FOUND
    );
    let other_company = url.replace(&cid, &uuid::Uuid::now_v7().to_string());
    assert_eq!(
        post(&other_company, &body, &[("x-flick-signature", &sign(secret, &body))]).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await["einvoice"]["status"], "submitted");
    // Calls to a wrong address (the company id is no secret) never use up the real address's limit of 120 a minute.
    for _ in 0..121 {
        assert_eq!(post(&wrong_address, &body, &[]).await, StatusCode::NOT_FOUND);
    }
    // Signed: accepted at once, and the status comes from Flick (the body's own status is not read).
    assert_eq!(post(&url, &body, &[("x-flick-signature", &sign(secret, &body))]).await, StatusCode::ACCEPTED);
    let now = settled(&mut ceo, &format!("{base}/invoices/{inv}"), "accepted").await;
    assert_eq!(now["einvoice"]["reporting"]["reference"], "R1", "{now}");
    assert_eq!(next_at(&inv).await, None, "nothing left to check");
    // Flick delivers at least once: the same event again is answered and does nothing (not even a mark).
    let again = event("evt_1", &filed);
    assert_eq!(post(&url, &again, &[("x-flick-signature", &sign(secret, &again))]).await, StatusCode::OK);
    assert_eq!(next_at(&inv).await, None);
    // A document of no company here, and a received one: answered, nothing touched.
    let unknown = event("evt_3", &uuid::Uuid::now_v7().to_string());
    assert_eq!(post(&url, &unknown, &[("x-flick-signature", &sign(secret, &unknown))]).await, StatusCode::ACCEPTED);
    let received = r#"{"id":"evt_4","event":"document.received","data":{"document_id":"x","direction":"incoming"}}"#;
    assert_eq!(post(&url, received, &[("x-flick-signature", &sign(secret, received))]).await, StatusCode::ACCEPTED);
    // Signed bodies that are not what Flick sends never reach a server error.
    for odd in ["", "null", "[]", r#"{"id":5}"#, r#"{"id":"evt_5","data":{"document_id":["x"]}}"#, "\u{0}"] {
        let s = post(&url, odd, &[("x-flick-signature", &sign(secret, odd))]).await;
        assert!(s.is_success() || s.is_client_error(), "{odd:?} → {s}");
    }

    // --- Another company's document is out of reach of this address ----------------------------------
    let (other_cid, other_base, other_customer) = company(&mut ceo).await;
    ceo.ok("PUT", &format!("{other_base}/einvoicing"), Some(flick_settings(PARTICIPANT))).await;
    let (theirs, their_ref) = sent(&mut ceo, &other_base, &other_customer).await;
    let before = next_at(&theirs).await;
    let foreign = event("evt_6", &their_ref);
    assert_eq!(post(&url, &foreign, &[("x-flick-signature", &sign(secret, &foreign))]).await, StatusCode::ACCEPTED);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(next_at(&theirs).await, before);
    assert_eq!(
        ceo.ok("GET", &format!("{other_base}/invoices/{theirs}"), None).await["einvoice"]["status"],
        "submitted"
    );
    assert_eq!(ceo.ok("GET", &format!("{other_base}/einvoicing/webhook"), None).await["on"], false);
    let _ = other_cid;

    // --- A rotated company key keeps the grant (its sealed copy follows, as a plugin's) -----------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let (second, second_ref) = sent(&mut ceo, &base, &customer).await;
    let ev = event("evt_7", &second_ref);
    assert_eq!(post(&url, &ev, &[("x-flick-signature", &sign(secret, &ev))]).await, StatusCode::ACCEPTED);
    settled(&mut ceo, &format!("{base}/invoices/{second}"), "accepted").await;

    // --- A restore lands without it (grants are not in backups); the source keeps its own -----------------
    let copy = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .map(|c| format!("/api/companies/{c}"))
        .unwrap();
    common::backup_into(&mut ceo, &base, &copy, pw).await;
    let restored = ceo.ok("GET", &format!("{copy}/einvoicing/webhook"), None).await;
    assert_eq!((restored["on"].as_bool(), restored["url"].as_str()), (Some(false), None), "{restored}");
    assert_eq!(ceo.ok("GET", &hook, None).await["on"], true);

    // --- Revoked: the sealed key is gone, the company key rotates, the address is dead --------------------
    let version = |c: &str| {
        let db = db.clone();
        let c = c.to_string();
        async move {
            sqlx::query_scalar::<_, i32>("SELECT key_version FROM companies WHERE id = $1::uuid")
                .bind(c)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    let sealed_copies = async || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM token_company_keys k JOIN api_tokens t ON t.id = k.token_id \
             WHERE k.company_id = $1::uuid AND t.kind = 'plugin'",
        )
        .bind(&cid)
        .fetch_one(&db)
        .await
        .unwrap()
    };
    assert_eq!(sealed_copies().await, 1);
    let v0 = version(&cid).await;
    let (third, third_ref) = sent(&mut ceo, &base, &customer).await;
    let off = ceo.ok("PUT", &hook, Some(json!({ "on": false }))).await;
    assert_eq!((off["on"].as_bool(), off["url"].as_str()), (Some(false), None));
    assert_eq!((sealed_copies().await, version(&cid).await), (0, v0 + 1));
    assert_eq!(audited("einvoice.webhook_revoked").await, 1);
    let ev = event("evt_8", &third_ref);
    assert_eq!(post(&url, &ev, &[("x-flick-signature", &sign(secret, &ev))]).await, StatusCode::NOT_FOUND);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{third}"), None).await["einvoice"]["status"], "submitted");

    // --- Granted again: a new address. Another Flick participant revokes it ------------------------------
    let again = ceo.ok("PUT", &hook, Some(json!({ "on": true, "secret": secret }))).await;
    let url2 = path_of(&again).unwrap();
    assert_ne!(url2, url);
    ceo.ok(
        "PUT",
        &einv,
        Some(json!({ "provider": "flick", "endpoint_url": fake_url, "account": PARTICIPANT, "auto_submit": true })),
    )
    .await;
    assert_eq!(ceo.ok("GET", &hook, None).await["on"], true, "the same account keeps it");
    ceo.ok("PUT", &einv, Some(flick_settings("019fc2bd-5623-7e33-aeca-a95afb39541b"))).await;
    assert_eq!(ceo.ok("GET", &hook, None).await["on"], false);
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT details->>'reason' FROM audit_log WHERE company_id = $1::uuid AND action = 'einvoice.webhook_revoked' \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("provider_changed"));
    assert_eq!(post(&url2, &ev, &[("x-flick-signature", &sign(secret, &ev))]).await, StatusCode::NOT_FOUND);

    // --- A-Cube: its shared token in the header the event destination is given --------------------------
    let acube_settings =
        json!({ "provider": "acube", "endpoint_url": fake_url, "account": "ops@falcon.ae", "api_key": "pw" });
    ceo.ok("PUT", &einv, Some(acube_settings)).await;
    let token = "acube-hook-token-0123456789";
    let on = ceo.ok("PUT", &hook, Some(json!({ "on": true, "secret": token }))).await;
    let url3 = path_of(&on).unwrap();
    assert!(url3.starts_with(&format!("/api/einvoice-hooks/acube/{cid}/")), "{url3}");
    assert_eq!(on["token_header"], "x-auth-token");
    let (fourth, fourth_ref) = sent(&mut ceo, &base, &customer).await;
    let ev = json!({ "eventId": "01a0ab23-2611-7c3e-9d41-5b7e8f0a1c22", "eventType": "invoice.outbound", "status": "accepted",
                     "invoiceUuid": fourth_ref })
    .to_string();
    assert_eq!(post(&url3, &ev, &[]).await, StatusCode::UNAUTHORIZED, "no token");
    assert_eq!(post(&url3, &ev, &[("x-auth-token", "acube-hook-token-0123456788")]).await, StatusCode::UNAUTHORIZED);
    let flick_path = url3.replacen("/acube/", "/flick/", 1);
    assert_eq!(
        post(&flick_path, &ev, &[("x-auth-token", token)]).await,
        StatusCode::NOT_FOUND,
        "the address is A-Cube's"
    );
    assert_eq!(post(&url3, &ev, &[("x-auth-token", token)]).await, StatusCode::ACCEPTED);
    settled(&mut ceo, &format!("{base}/invoices/{fourth}"), "accepted").await;
    // Its tax report is still pending (no Tax Data Document yet): the next check stays where it was put.
    let planned = next_at(&fourth).await;
    assert_eq!(post(&url3, &ev, &[("x-auth-token", token)]).await, StatusCode::OK, "taken once");
    assert_eq!(next_at(&fourth).await, planned);

    // --- A document handed over before webhooks were taken in is found as soon as the owner turns them on -------------
    ceo.ok("PUT", &hook, Some(json!({ "on": false }))).await;
    let (fifth, fifth_ref) = sent(&mut ceo, &base, &customer).await;
    sqlx::query("UPDATE invoices SET einvoice_ref_hash = NULL WHERE id = $1::uuid")
        .bind(&fifth)
        .execute(&db)
        .await
        .unwrap();
    let on = ceo.ok("PUT", &hook, Some(json!({ "on": true, "secret": token }))).await;
    let url3 = path_of(&on).unwrap();
    let ev5 = json!({ "eventId": "01a0ab23-2611-7c3e-9d41-5b7e8f0a1c23", "eventType": "invoice.outbound",
                      "status": "accepted", "invoiceUuid": fifth_ref })
    .to_string();
    assert_eq!(post(&url3, &ev5, &[("x-auth-token", token)]).await, StatusCode::ACCEPTED);
    settled(&mut ceo, &format!("{base}/invoices/{fifth}"), "accepted").await;

    // --- The owner who granted it stops being one: revoked at once (sealed key gone, audited), shown off ------------
    let email = format!("hook-owner-{run}@falcon.ae");
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": "admin" }))).await;
    let mut partner = Browser::new(&app);
    partner.register("Mariam", &email, pw).await;
    partner.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let aisha =
        members["members"].as_array().unwrap().iter().find(|m| m["email"] == format!("hook-{run}@falcon.ae")).unwrap()
            ["user_id"]
            .as_str()
            .unwrap()
            .to_string();
    let mariam = members["members"].as_array().unwrap().iter().find(|m| m["email"] == email).unwrap()["user_id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("PUT", &format!("{base}/members/{mariam}/role"), Some(json!({ "role": "owner", "password": pw }))).await;
    let v1 = version(&cid).await;
    let role = json!({ "role": "admin", "password": pw });
    partner.ok("PUT", &format!("{base}/members/{aisha}/role"), Some(role)).await;
    assert_eq!(partner.ok("GET", &hook, None).await["on"], false, "shown as it is");
    assert_eq!((sealed_copies().await, version(&cid).await), (0, v1 + 1));
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT details->>'reason' FROM audit_log WHERE company_id = $1::uuid AND action = 'einvoice.webhook_revoked' \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("owner_left"));
    assert_eq!(post(&url3, &ev5, &[("x-auth-token", token)]).await, StatusCode::NOT_FOUND);
    // The partner grants it again; removed from the company, the grant goes with them.
    let on = partner.ok("PUT", &hook, Some(json!({ "on": true, "secret": token }))).await;
    let url3 = path_of(&on).unwrap();
    partner.ok("PUT", &format!("{base}/members/{aisha}/role"), Some(json!({ "role": "owner", "password": pw }))).await;
    assert_eq!(ceo.call("DELETE", &format!("{base}/members/{mariam}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ceo.ok("GET", &hook, None).await["on"], false);
    assert_eq!(audited("einvoice.webhook_revoked").await, 5, "by hand twice, the provider, stepping down, leaving");
    assert_eq!(post(&url3, &ev5, &[("x-auth-token", token)]).await, StatusCode::NOT_FOUND);
    ceo.ok("PUT", &hook, Some(json!({ "on": true, "secret": token }))).await;
    let url3 = path_of(&ceo.ok("GET", &hook, None).await).unwrap();

    // --- A replaced PLUGIN_KEY revokes it at start-up --------------------------------------------------------
    sqlx::query("UPDATE einvoice_grants SET key_fp = '\\x00' WHERE company_id = $1::uuid")
        .bind(&cid)
        .execute(&db)
        .await
        .unwrap();
    assert!(fiscenvo::plugins::jobs::revoke_stale(&state).await.unwrap() >= 1);
    assert_eq!(ceo.ok("GET", &hook, None).await["on"], false);
    assert_eq!(post(&url3, &ev, &[("x-auth-token", token)]).await, StatusCode::NOT_FOUND);
}

fn app_for(state: AppState) -> axum::Router {
    app(state)
}

/// The hand-over at its edges, where a document could be sent twice, left out or lost: nothing goes without a provider
/// or before issue; a file an e-invoice embeds that is gone stops its XML instead of being left out of it; the bridge
/// looks a buyer up on Peppol; an outage skips the rest of a bulk send and of the automation run; a queued document
/// that is no e-invoice leaves the queue; a correction while the provider is down waits in the queue; a credit and
/// re-issue whose credit note is refused leaves the invoice as it was, so it can be re-issued once.
#[tokio::test]
async fn hand_over_edges_lose_nothing() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Arc::new(Mutex::new(Bridge::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = bridge(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("edges-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
    let customer = async |b: &mut Browser, body: Value| {
        b.ok("POST", &format!("{base}/customers"), Some(body)).await["id"].as_str().unwrap().to_string()
    };
    let address = json!({ "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" });
    let business = customer(
        &mut ceo,
        json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                "address": address }),
    )
    .await;
    let unreachable = customer(
        &mut ceo,
        json!({ "kind": "business", "name": "Gulf Build", "legal_name": "Gulf Build LLC", "trn": "100999999900003",
                "address": address }),
    )
    .await;
    let consumer = customer(
        &mut ceo,
        json!({ "kind": "individual", "name": "Mariam", "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } }),
    )
    .await;
    let draft = |customer: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-05", "currency": "AED",
        "payment_means": "30", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1",
        "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] })
    };
    let issue = async |b: &mut Browser, body: Value| {
        let id = b.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await
    };
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let einv = format!("{base}/einvoicing");
    let many = format!("{base}/einvoices/submit");
    let live =
        |auto: bool| json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "k", "auto_submit": auto });

    // --- No provider: a bulk send is refused as a whole; more than 100 at once never --------------------------------
    let first = id(&issue(&mut ceo, draft(&business)).await);
    let (status, err) = ceo.call("POST", &many, Some(json!({ "ids": [first] }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("conflict")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("No e-invoicing provider"), "{err}");
    let ids: Vec<String> = (0..101).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let (status, err) = ceo.call("POST", &many, Some(json!({ "ids": ids }))).await;
    assert_eq!((status, err["fields"]["ids"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_long")));
    ceo.ok("PUT", &einv, Some(live(false))).await;

    // --- A draft is no e-invoice yet --------------------------------------------------------------------------------
    let unissued = id(&ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&business))).await);
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{unissued}/submit"), None).await;
    assert_eq!(
        (status, err["message"].as_str()),
        (StatusCode::CONFLICT, Some("Issue the document before submitting it")),
        "{err}"
    );

    // --- A file embedded on issue (IBG-24) that is gone since: the XML is refused, never made without it ------------
    use base64::Engine as _;
    let pdf =
        format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4\n%%EOF"));
    let file = ceo.ok("POST", &format!("{base}/files"), Some(json!({ "filename": "note.pdf", "file": pdf }))).await;
    let mut with_file = draft(&business);
    with_file["attachments"] = json!([file["id"]]);
    let attached = id(&issue(&mut ceo, with_file).await);
    assert_eq!(ceo.call("GET", &format!("{base}/invoices/{attached}/xml"), None).await.0, StatusCode::OK);
    sqlx::query("DELETE FROM file_versions WHERE file_id = $1::uuid")
        .bind(file["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let (status, err) = ceo.call("GET", &format!("{base}/invoices/{attached}/xml"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("attachment_missing")), "{err}");

    // --- The bridge looks buyers up on Peppol; an answer that is no answer changes nothing ---------------------------
    let found = ceo.ok("POST", &format!("{base}/customers/{business}/peppol-check"), None).await;
    assert_eq!((found["registered"].as_bool(), found["einvoicing_status"].as_str()), (Some(true), Some("on_peppol")));
    let (status, err) = ceo.call("POST", &format!("{base}/customers/{unreachable}/peppol-check"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    let kept = ceo.ok("GET", &format!("{base}/customers/{unreachable}"), None).await;
    assert_ne!(kept["einvoicing_status"], "not_onboarded", "{kept}");

    // --- An outage: the first of a bulk send is queued, the rest skipped (sent later, never lost) -------------------
    let (a, b) = (id(&issue(&mut ceo, draft(&business)).await), id(&issue(&mut ceo, draft(&business)).await));
    fake.lock().unwrap().down = true;
    let out = ceo.ok("POST", &many, Some(json!({ "ids": [a, b] }))).await;
    let results = out["results"].as_array().unwrap();
    assert_eq!((results[0]["error"].as_str(), results[1]["error"].as_str()), (Some("asp_error"), Some("skipped")));
    assert_eq!(results[1]["message"], results[0]["message"], "{out}");
    let status_of = async |b: &mut Browser, i: &str| {
        b.ok("GET", &format!("{base}/invoices/{i}"), None).await["einvoice"]["status"].as_str().unwrap().to_string()
    };
    assert_eq!((status_of(&mut ceo, &a).await, status_of(&mut ceo, &b).await), ("queued".into(), "not_sent".into()));

    // --- The automation run: the first queued one fails, the next is not even tried while the provider is down -------
    ceo.ok("PUT", &einv, Some(live(true))).await;
    let (c, d) = (id(&issue(&mut ceo, draft(&business)).await), id(&issue(&mut ceo, draft(&business)).await));
    let due = "UPDATE invoices SET einvoice_next_at = now() - interval '1 second' WHERE id = ANY($1::uuid[])";
    sqlx::query(due).bind(vec![c.clone(), d.clone()]).execute(&db).await.unwrap();
    let automate =
        async |b: &mut Browser| b.ok("POST", &format!("{base}/automation/run"), None).await["einvoices"].clone();
    assert_eq!(automate(&mut ceo).await, json!({ "submitted": 0, "checked": 0, "failed": 1 }));
    let next_at = async |i: &str| -> bool {
        sqlx::query_scalar("SELECT einvoice_next_at <= now() FROM invoices WHERE id = $1::uuid")
            .bind(i)
            .fetch_one(&db)
            .await
            .unwrap_or(false)
    };
    assert!(!next_at(&c).await, "tried: it waits for its next turn");
    assert!(next_at(&d).await, "skipped: still due");
    // A consumer's invoice found in the queue (it is no e-invoice): it leaves the queue rather than block it.
    let b2c = id(&issue(&mut ceo, draft(&consumer)).await);
    sqlx::query("UPDATE invoices SET einvoice_status = 'queued', einvoice_next_at = now() WHERE id = $1::uuid")
        .bind(&b2c)
        .execute(&db)
        .await
        .unwrap();
    fake.lock().unwrap().down = false;
    assert_eq!(automate(&mut ceo).await, json!({ "submitted": 1, "checked": 0, "failed": 0 }));
    assert_eq!(status_of(&mut ceo, &d).await, "submitted");
    let left: Option<bool> =
        sqlx::query_scalar("SELECT einvoice_next_at IS NOT NULL FROM invoices WHERE id = $1::uuid")
            .bind(&b2c)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(left, Some(false), "out of the queue");

    // --- A refused document corrected while the provider is down: queued, not lost --------------------------------
    fake.lock().unwrap().refuse = true;
    let refused = issue(&mut ceo, draft(&business)).await;
    assert_eq!(refused["einvoice"]["status"], "rejected", "{refused}");
    let refused = id(&refused);
    fake.lock().unwrap().refuse = false;
    let correct = format!("{base}/invoices/{refused}/einvoice/correct");
    let (status, err) = ceo.call("POST", &correct, Some(json!({ "lines": [] }))).await;
    assert_eq!((status, err["fields"]["lines"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("as_issued")));
    fake.lock().unwrap().down = true;
    let fixed = ceo.ok("POST", &correct, Some(json!({}))).await;
    assert_eq!(fixed["einvoice"]["status"], "queued", "{fixed}");
    fake.lock().unwrap().down = false;

    // --- A gateway's 404 page while the bridge is away is not the bridge's refusal: queued, then sent once -----------
    fake.lock().unwrap().gateway = true;
    let away = issue(&mut ceo, draft(&business)).await;
    assert_eq!(away["einvoice"]["status"], "queued", "{away}");
    let (away, before) = (id(&away), fake.lock().unwrap().filed.len());
    let make_due = async |i: &str| {
        sqlx::query(due).bind(vec![i.to_string()]).execute(&db).await.unwrap();
    };
    // The bridge takes it, the answer is lost, then the gateway's page again: still one document in the end.
    (fake.lock().unwrap().gateway, fake.lock().unwrap().lose) = (false, true);
    make_due(&away).await;
    automate(&mut ceo).await;
    fake.lock().unwrap().gateway = true;
    make_due(&away).await;
    automate(&mut ceo).await;
    assert_eq!(status_of(&mut ceo, &away).await, "queued");
    fake.lock().unwrap().gateway = false;
    make_due(&away).await;
    automate(&mut ceo).await;
    assert_eq!(status_of(&mut ceo, &away).await, "submitted");
    assert_eq!(fake.lock().unwrap().filed.len(), before + 1, "one document at the bridge");

    // --- Refused after a lost answer: correcting asks the bridge about that version first; it holds it, so the number
    // is not filed again under another UUID ------------------------------------------------------------------------
    fake.lock().unwrap().lose = true;
    let unsure = id(&issue(&mut ceo, draft(&business)).await);
    assert_eq!(status_of(&mut ceo, &unsure).await, "queued");
    let before = fake.lock().unwrap().filed.len();
    fake.lock().unwrap().refuse = true;
    make_due(&unsure).await;
    automate(&mut ceo).await;
    assert_eq!(status_of(&mut ceo, &unsure).await, "rejected");
    fake.lock().unwrap().refuse = false;
    let correct = format!("{base}/invoices/{unsure}/einvoice/correct");
    let (status, err) = ceo.call("POST", &correct, Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_correctable")), "{err}");
    assert_eq!(status_of(&mut ceo, &unsure).await, "submitted");
    assert_eq!(fake.lock().unwrap().filed.len(), before, "nothing filed twice");

    // --- Credit and re-issue: a credit note refused leaves no mark and no copy; the invoice is re-issued once -------
    let drafts = async |b: &mut Browser| {
        let all = b.ok("GET", &format!("{base}/invoices"), None).await;
        all.as_array().unwrap().iter().filter(|i| i["status"] == "draft").count()
    };
    let before = drafts(&mut ceo).await;
    let reissue = format!("{base}/invoices/{d}/reissue");
    let (status, err) = ceo.call("POST", &reissue, Some(json!({ "reason_code": "NOT-A-CODE" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{d}"), None).await["reissued_as"], Value::Null);
    assert_eq!(drafts(&mut ceo).await, before, "the copy went to the trash");
    let out = ceo.ok("POST", &reissue, Some(json!({}))).await;
    assert_eq!(out["credit_note"]["status"], "issued", "{out}");
    assert_eq!(drafts(&mut ceo).await, before + 1);
}

/// A-Cube takes no idempotency key: a retry after a lost answer looks for the document among the issuer's documents.
/// When 50 pages of other documents of that day hide it, the retry refuses rather than risk filing the number twice;
/// a company A-Cube has no legal entity for gets "not found", and nothing to publish again.
#[tokio::test]
async fn acube_retry_that_cannot_check_files_nothing() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = acube(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pages-{run}@falcon.ae"), "correct horse battery staple").await;
    let company = async |b: &mut Browser, trn: &str| {
        let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
            "legal_id_authority": "DET", "vat_registered": true, "trn": trn,
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
            "bank": { "iban": "AE070331234567890123456" } });
        let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let base = format!("/api/companies/{cid}");
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
        b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
        b.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;
        let settings =
            json!({ "provider": "acube", "endpoint_url": fake_url, "account": "ops@falcon.ae", "api_key": "pw" });
        b.ok("PUT", &format!("{base}/einvoicing"), Some(settings)).await;
        base
    };
    // Another company of the account, under a TIN A-Cube has no legal entity for.
    let other = company(&mut ceo, "100765432100003").await;
    let reg = ceo.ok("GET", &format!("{other}/einvoicing/registration"), None).await;
    assert_eq!(reg["registration"], json!({ "found": false }), "{reg}");
    let (status, err) = ceo.call("POST", &format!("{other}/einvoicing/registration/sync"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("no legal entity"), "{err}");
    assert_eq!(fake.lock().unwrap().acube_syncs, 0);

    let base = company(&mut ceo, "100123456700003").await;
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
        "trn": "100765432100003", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer =
        ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].as_str().unwrap().to_string();
    let invoice = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-05", "currency": "AED",
        "payment_means": "30", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
        "unit_price": "100", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    fake.lock().unwrap().lose = true;
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY);
    // 5,000 documents of the same day filed since: the lost one is on page 51, past what a retry reads.
    {
        let mut f = fake.lock().unwrap();
        for n in 0..5000 {
            let other = json!({ "uuid": format!("other-{n}"), "status": "accepted", "invoiceNumber": format!("OTHER-{n}"),
                                "direction": "outgoing", "invoiceDate": "2027-01-05T00:00:00+00:00" });
            f.acube.insert(0, other);
        }
        f.acube_pages = 0;
    }
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("could not check that this number was not filed"), "{err}");
    let (posts, pages) = {
        let f = fake.lock().unwrap();
        (f.acube_posts, f.acube_pages)
    };
    assert_eq!((posts, pages), (1, 50), "filed once, 50 pages read");
    let queued = ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!(queued["einvoice"]["status"], "queued", "{queued}");
}
