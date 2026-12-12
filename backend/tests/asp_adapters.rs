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

const TIN: &str = "1001234567";
const PARTICIPANT: &str = "019fc2bd-5623-7e33-aeca-a95afb39541a";

/// What the fake providers hold. `lose` makes the next filing succeed while its answer is an error; `garble`
/// answers the next Flick status with a proxy's HTML page (200).
#[derive(Default)]
struct Fake {
    acube: Vec<Value>,
    acube_posts: usize,
    flick: Vec<Value>,
    flick_posts: usize,
    lose: bool,
    garble: bool,
}
type Shared = Arc<Mutex<Fake>>;

fn number(xml: &str) -> String {
    xml.split_once("<cbc:ID>").and_then(|(_, r)| r.split_once('<')).unwrap().0.to_string()
}

fn xml_in(h: &HeaderMap) -> bool {
    h.get("content-type").is_some_and(|v| v == "application/xml")
}

/// A-Cube (docs.acubeapi.com/openapi/gov-ae-api.json): JWT sign-in, then bearer calls on the API host.
fn acube(fake: Shared) -> axum::Router {
    let authed = |h: &HeaderMap| h.get("authorization").is_some_and(|v| v == "Bearer jwt-1");
    let (f1, f2, f3) = (fake.clone(), fake.clone(), fake);
    axum::Router::new()
        .route(
            "/login",
            post(|Json(b): Json<Value>| async move {
                let ok = b == json!({ "email": "ops@falcon.ae", "password": "pw", "environment": "sandbox" });
                if ok {
                    Json(json!({ "token": "jwt-1" })).into_response()
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "code": 401, "message": "Invalid credentials." })))
                        .into_response()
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
                    Json(Value::Array(fake.lock().unwrap().acube.clone()))
                }
            })
            .post(move |h: HeaderMap, body: String| {
                let fake = f2.clone();
                async move {
                    assert!(authed(&h) && xml_in(&h) && body.contains("<Invoice "));
                    let mut f = fake.lock().unwrap();
                    f.acube_posts += 1;
                    let doc = json!({ "uuid": format!("ac-{}", f.acube_posts), "status": "processed",
                                      "invoiceNumber": number(&body), "direction": "outgoing" });
                    f.acube.insert(0, doc.clone());
                    if std::mem::take(&mut f.lose) {
                        return (StatusCode::BAD_GATEWAY, "<html>proxy timeout</html>").into_response();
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
                    match fake.lock().unwrap().acube.iter().find(|d| d["uuid"] == id.as_str()) {
                        Some(d) => Json(json!({ "uuid": d["uuid"], "status": "accepted" })).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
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
        .route("/legal-entities", get(|| async { Json(json!([{ "uuid": "le-1", "tin": TIN, "status": "Active" }])) }))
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
                    let data = json!({ "id": id, "status": "failed",
                        "reporting": { "status": "failed", "settled": true, "ok": false },
                        "exchange": { "status": "processing", "settled": false, "ok": null },
                        "errors": [{ "type": "reporting", "code": "REPORTING_FAILED", "message": "The FTA refused the tax data document." }] });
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = acube(fake.clone()).merge(flick(fake.clone()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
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

    // --- A-Cube: the answer to the filing is lost; the retry finds the document instead of filing it again
    let inv = issue(&mut ceo).await;
    fake.lock().unwrap().lose = true;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await["einvoice"]["status"], "not_sent");
    let sent = ceo.ok("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["einvoice"]["asp_ref"].as_str()),
        (Some("submitted"), Some("ac-1")),
        "{sent}"
    );
    assert_eq!(fake.lock().unwrap().acube_posts, 1, "filed once");
    let now = ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(
        (now["einvoice"]["status"].as_str(), now["einvoice"]["message"].as_str()),
        (Some("accepted"), Some("A-Cube: accepted"))
    );
    // A credit note A-Cube's Schematron refuses is rejected, with its reason.
    let cn =
        ceo.ok("POST", &format!("{base}/invoices/{inv}/credit-note"), None).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{cn}/issue"), None).await;
    let refused = ceo.ok("POST", &format!("{base}/invoices/{cn}/submit"), None).await;
    assert_eq!(refused["einvoice"]["status"], "rejected", "{refused}");
    assert!(refused["einvoice"]["message"].as_str().unwrap().contains("[ibr-cl-03]"), "{refused}");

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
    // A 200 without Flick's answer in it (a proxy's page) changes nothing: the invoice stays failed.
    fake.lock().unwrap().garble = true;
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY);
    let kept = ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!(kept["einvoice"]["status"], "failed", "{kept}");
    // The credit note A-Cube rejected goes again, to Flick, whose Schematron refuses it too (warnings left out).
    let refused = ceo.ok("POST", &format!("{base}/invoices/{cn}/submit"), None).await;
    assert_eq!(
        (refused["einvoice"]["status"].as_str(), refused["einvoice"]["message"].as_str()),
        (Some("rejected"), Some("Flick: ibr-cl-03: Credit note reason code is not valid")),
        "{refused}"
    );

    // Back to the sandbox: no secret is kept for it, and Flick's key is gone with it.
    let saved = ceo.ok("PUT", &einv, Some(json!({ "provider": "sandbox" }))).await;
    assert_eq!((saved["has_api_key"].as_bool(), &saved["account"]), (Some(false), &Value::Null));
}
