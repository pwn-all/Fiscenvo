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
/// answers the next Flick status with a proxy's HTML page (200). `acube_logins` counts A-Cube sign-ins,
/// `acube_pages` the pages of its outgoing list read, `acube_body` keeps the last XML A-Cube received, `tdd`
/// makes A-Cube serve Tax Data Documents, `detail` is what Flick says about its documents from then on.
#[derive(Default)]
struct Fake {
    acube: Vec<Value>,
    acube_posts: usize,
    acube_logins: usize,
    acube_pages: usize,
    acube_body: String,
    tdd: bool,
    flick: Vec<Value>,
    flick_posts: usize,
    detail: Option<Value>,
    lose: bool,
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
    let (f0, f1, f2, f3, f4) = (fake.clone(), fake.clone(), fake.clone(), fake.clone(), fake);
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
                        f.acube_pages += 1;
                        f.acube.clone()
                    };
                    Json(Value::Array(all.into_iter().skip((page - 1) * per).take(per).collect()))
                }
            })
            .post(move |h: HeaderMap, body: String| {
                let fake = f2.clone();
                async move {
                    assert!(authed(&h) && xml_in(&h) && body.contains("<Invoice "));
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
            "/invoices/{id}/tdd",
            get(move |h: HeaderMap, Path(id): Path<String>| {
                let fake = f4.clone();
                async move {
                    assert!(authed(&h));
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
    }
    let sent = ceo.ok("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["einvoice"]["asp_ref"].as_str()),
        (Some("submitted"), Some("ac-1")),
        "{sent}"
    );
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
    fake.lock().unwrap().tdd = true;
    let now = ceo.ok("POST", &format!("{base}/invoices/{inv}/refresh"), None).await;
    assert_eq!(now["einvoice"]["reporting"]["status"], "reported", "{now}");
    let record = ceo.ok("GET", &format!("{base}/invoices/{inv}/einvoice"), None).await;
    let kinds: Vec<&str> = record.as_array().unwrap().iter().map(|r| r["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["sent", "status", "status", "status", "tdd"], "{record}");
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
    fake.lock().unwrap().detail = Some(json!({ "status": "completed",
        "exchange": { "status": "delivered", "settled": true, "ok": true },
        "reporting": { "status": "reported", "settled": true, "ok": true }, "references": { "reporting_reference": "R1" } }));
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
    let history = ceo.ok("GET", &format!("{base}/history/invoices/{refused_id}"), None).await;
    assert!(history.to_string().contains("1009998887"), "the refused version stays in the history: {history}");

    // Back to the sandbox: no secret is kept for it, and Flick's key is gone with it.
    let saved = ceo.ok("PUT", &einv, Some(json!({ "provider": "sandbox" }))).await;
    assert_eq!((saved["has_api_key"].as_bool(), &saved["account"]), (Some(false), &Value::Null));
}

/// The bridge protocol (docs/E-INVOICING.md "Bridge protocol"): each filing's Idempotency-Key and number (a key seen
/// before files nothing new); `down` answers 503 while the provider is out; `report` adds the delivery and
/// reporting fields to status answers, which older bridges leave out.
#[derive(Default)]
struct Bridge {
    filed: Vec<(String, String)>,
    down: bool,
    report: bool,
}

fn bridge(b: Arc<Mutex<Bridge>>) -> axum::Router {
    let b2 = b.clone();
    axum::Router::new()
        .route(
            "/documents",
            post(move |h: HeaderMap, body: String| {
                let b = b.clone();
                async move {
                    let mut f = b.lock().unwrap();
                    if f.down {
                        return (StatusCode::SERVICE_UNAVAILABLE, "<html>maintenance</html>").into_response();
                    }
                    let key = h.get("idempotency-key").unwrap().to_str().unwrap().to_string();
                    if !f.filed.iter().any(|(k, _)| *k == key) {
                        f.filed.push((key.clone(), number(&body)));
                    }
                    Json(json!({ "id": format!("B-{key}"), "status": "submitted" })).into_response()
                }
            }),
        )
        .route(
            "/documents/{id}",
            get(move |Path(id): Path<String>| {
                let b = b2.clone();
                async move {
                    let mut v = json!({ "id": id, "status": "accepted" });
                    if b.lock().unwrap().report {
                        v["exchange_status"] = json!("accepted");
                        v["reporting_status"] = json!("reported");
                        v["reporting_reference"] = json!("FTA-9");
                    }
                    Json(v)
                }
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    let outside = json!({ "kind": "business", "name": "Mission", "legal_name": "Mission LLC", "trn": "100765432100003",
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
    assert!(!checks(&mut ceo, "einvoice_not_reported").await.as_array().unwrap().contains(&json!(only)));
}
