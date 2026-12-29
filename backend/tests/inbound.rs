//! Inbound supplier e-invoices end to end: a PINT AE invoice issued by one company is uploaded and
//! delivered to another company's sealed inbox, checked, de-duplicated and turned into an expense.
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use sqlx::Row;
use tower::ServiceExt;

async fn company(b: &mut Browser, name: &str, trn: &str) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": trn,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    format!("/api/companies/{cid}")
}

/// The seller issues a standard-rated invoice to the buyer and returns its PINT AE XML.
async fn seller_invoice(b: &mut Browser, seller: &str, number_hint: &str) -> String {
    let customer = b
        .ok(
            "POST",
            &format!("{seller}/customers"),
            Some(json!({
                "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                "allow_duplicate": true,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" }
            })),
        )
        .await;
    let draft = b
        .ok(
            "POST",
            &format!("{seller}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-11-20", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": format!("Software subscription {number_hint}"), "item_type": "S", "quantity": "12",
                                     "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] })),
        )
        .await;
    let id = draft["id"].as_str().unwrap();
    b.ok("POST", &format!("{seller}/invoices/{id}/issue"), None).await;
    b.ok("GET", &format!("{seller}/invoices/{id}/xml"), None).await.as_str().unwrap().to_string()
}

async fn deliver(b: &mut Browser, url: &str, xml: &str) -> (StatusCode, Value) {
    let req = b.request("POST", url, xml, false);
    b.send(req).await
}

#[tokio::test]
async fn inbound_e_invoices() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@inbound.ae"), pw).await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let xml = seller_invoice(&mut ceo, &seller, "A").await;

    // Upload: parsed, arithmetic checked, treatment and category suggested.
    let first = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml, "filename": "inv.xml" }))).await;
    assert_eq!(first["status"], "ready", "{first}");
    assert_eq!(first["supplier_trn"], "100123456700003");
    assert_eq!(first["checks"], json!([]), "our own PINT AE output adds up");
    assert_eq!(first["total"], "1260.00");
    assert_eq!(first["suggestion"], json!({ "treatment": "standard", "category": "software" }));
    let first_id = first["id"].as_str().unwrap().to_string();

    // The same invoice again is flagged as a duplicate of the first.
    let again = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
    assert_eq!(again["duplicate_of"]["id"], first["id"]);
    let again_id = again["id"].as_str().unwrap().to_string();
    let junk = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": "<nope/>" }))).await;
    assert_eq!(junk["status"], "invalid");

    // Convert: an expense with the XML attached. Two tabs converting at once still make one.
    let path = format!("{buyer}/inbound/{first_id}/convert");
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &path, Some(json!({}))), tab.call("POST", &path, Some(json!({}))));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    let done = if a.0 == StatusCode::OK { a.1 } else { b.1 };
    assert_eq!(ceo.ok("GET", &format!("{buyer}/expenses"), None).await.as_array().unwrap().len(), 1);
    let expense = &done["expense"];
    assert_eq!((expense["net_amount"].as_str(), expense["vat_amount"].as_str()), (Some("1200.00"), Some("60.00")));
    assert_eq!((expense["treatment"].as_str(), expense["category"].as_str()), (Some("standard"), Some("software")));
    assert_eq!(expense["attachment_type"], "application/xml");
    let eid = expense["id"].as_str().unwrap();
    let attached = ceo.ok("GET", &format!("{buyer}/expenses/{eid}/attachment"), None).await;
    assert!(attached.as_str().unwrap().contains("urn:peppol:pint:billing-1@ae-1"));
    assert_eq!(
        ceo.call("POST", &format!("{buyer}/inbound/{first_id}/convert"), Some(json!({}))).await.0,
        StatusCode::CONFLICT,
        "converted once"
    );
    let (status, err) = ceo.call("POST", &format!("{buyer}/inbound/{again_id}/convert"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")));
    assert_eq!(ceo.call("POST", &format!("{buyer}/inbound/{again_id}/dismiss"), None).await.0, StatusCode::NO_CONTENT);

    // A supplier credit note becomes an expense that counts negative: input VAT and costs fall.
    let sold = ceo.ok("GET", &format!("{seller}/invoices"), None).await;
    let sold_id =
        sold.as_array().unwrap().iter().find(|i| i["status"] == "issued").unwrap()["id"].as_str().unwrap().to_string();
    let draft = ceo.ok("POST", &format!("{seller}/invoices/{sold_id}/credit-note"), None).await;
    let cn_id = draft["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{seller}/invoices/{cn_id}/issue"), None).await;
    let cn_xml = ceo.ok("GET", &format!("{seller}/invoices/{cn_id}/xml"), None).await.as_str().unwrap().to_string();
    let cn = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": cn_xml }))).await;
    assert_eq!((cn["status"].as_str(), cn["kind"].as_str()), (Some("ready"), Some("credit_note")), "{cn}");
    let done =
        ceo.ok("POST", &format!("{buyer}/inbound/{}/convert", cn["id"].as_str().unwrap()), Some(json!({}))).await;
    let credit = &done["expense"];
    assert_eq!(credit["credit_note"], true);
    assert_eq!(credit["net_amount"], "1200.00", "entered as printed");
    assert_eq!(
        (credit["totals"]["net_aed"].as_str(), credit["totals"]["recoverable_vat_aed"].as_str()),
        (Some("-1200.00"), Some("-60.00"))
    );

    // A credit note reduces the payable, but the supplier has not sent money.
    assert_eq!(credit["open_balance"], "1260.00");
    let tb = ceo.ok("GET", &format!("{buyer}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    assert!(!tb["rows"].as_array().unwrap().iter().any(|r| r["code"] == "1010" && r["debit"] != r["credit"]));
    let settled = ceo
        .ok("POST", &format!("{buyer}/expenses/{eid}/apply-credit"), Some(json!({"credit_note_id":credit["id"]})))
        .await;
    assert_eq!(settled["open_balance"], "0.00");
    let left = ceo.ok("GET", &format!("{buyer}/expenses/{}", credit["id"].as_str().unwrap()), None).await;
    assert_eq!(left["open_balance"], "0.00");

    // The sealed inbox: only admins manage it.
    let invite = ceo
        .ok(
            "POST",
            &format!("{buyer}/invitations"),
            Some(json!({ "email": format!("acc-{run}@inbound.ae"), "role": "accountant" })),
        )
        .await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &format!("acc-{run}@inbound.ae"), pw).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(acc.call("POST", &format!("{buyer}/inbox"), None).await.0, StatusCode::FORBIDDEN);
    let inbox = ceo.ok("POST", &format!("{buyer}/inbox"), None).await;
    let inbox_url = inbox["url"].as_str().unwrap().trim_start_matches("https://books.test").to_string();
    assert!(inbox_url.starts_with("/api/inbound/"));

    let mut provider = Browser::new(&app);
    let xml_b = seller_invoice(&mut ceo, &seller, "B").await;
    let (status, res) = deliver(&mut provider, &inbox_url, &xml_b).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{res}");
    assert_eq!(deliver(&mut provider, &inbox_url, "<x/>").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(deliver(&mut provider, "/api/inbound/not-a-token", &xml_b).await.0, StatusCode::NOT_FOUND);

    // At rest the delivery is sealed: no plaintext, no company-key copy yet.
    let row = sqlx::query("SELECT sealed, data FROM inbound_invoices WHERE id = $1::uuid")
        .bind(res["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    let sealed: Vec<u8> = row.get("sealed");
    assert!(row.get::<Option<Vec<u8>>, _>("data").is_none());
    assert!(!String::from_utf8_lossy(&sealed).contains("Software subscription"));

    // Rotation re-encrypts the inbox key, so pending deliveries stay readable.
    ceo.ok("POST", &format!("{buyer}/rotate-key"), None).await;
    // A new URL replaces the old one; the key pair (and pending deliveries) are kept.
    let new_url = ceo.ok("POST", &format!("{buyer}/inbox"), None).await["url"]
        .as_str()
        .unwrap()
        .trim_start_matches("https://books.test")
        .to_string();
    assert_eq!(deliver(&mut provider, &inbox_url, &xml_b).await.0, StatusCode::NOT_FOUND, "old URL is dead");
    let xml_c = seller_invoice(&mut ceo, &seller, "C").await;
    assert_eq!(deliver(&mut provider, &new_url, &xml_c).await.0, StatusCode::ACCEPTED);

    let list = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
    let from_inbox: Vec<&Value> = list.as_array().unwrap().iter().filter(|x| x["source"] == "inbox").collect();
    assert_eq!(from_inbox.len(), 2);
    assert!(from_inbox.iter().all(|x| x["status"] == "ready"), "{list}");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM inbound_invoices WHERE sealed IS NOT NULL")
            .fetch_one(&db)
            .await
            .unwrap(),
        0
    );
    let numbers: Vec<&str> = from_inbox.iter().map(|x| x["number"].as_str().unwrap()).collect();
    assert_ne!(numbers[0], numbers[1]);

    // The agent tool converts by invoice number.
    let tool_ctx_number = numbers[0].to_string();
    let viewer_list = acc.ok("GET", &format!("{buyer}/inbound"), None).await;
    assert_eq!(viewer_list.as_array().unwrap().len(), list.as_array().unwrap().len());
    let converted = acc
        .ok(
            "POST",
            &format!("{buyer}/inbound/{}/convert", from_inbox[0]["id"].as_str().unwrap()),
            Some(json!({ "category": "professional_fees" })),
        )
        .await;
    assert_eq!(converted["expense"]["category"], "professional_fees");
    assert_eq!(converted["expense"]["document_number"], tool_ctx_number);

    // Disabling the inbox first opens anything still sealed.
    let xml_d = seller_invoice(&mut ceo, &seller, "D").await;
    assert_eq!(deliver(&mut provider, &new_url, &xml_d).await.0, StatusCode::ACCEPTED);
    assert_eq!(ceo.call("DELETE", &format!("{buyer}/inbox"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(deliver(&mut provider, &new_url, &xml_d).await.0, StatusCode::NOT_FOUND);
    let after = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
    assert_eq!(after.as_array().unwrap().iter().filter(|x| x["source"] == "inbox").count(), 3);

    // A delivery racing the inbox's removal waits for it and is refused: nothing is ever sealed to a key
    // that is gone (which would break the inbox list for good).
    let url = ceo.ok("POST", &format!("{buyer}/inbox"), None).await["url"].as_str().unwrap()
        ["https://books.test".len()..]
        .to_string();
    let xml_e = seller_invoice(&mut ceo, &seller, "E").await;
    let mut removing = db.begin().await.unwrap();
    sqlx::query("DELETE FROM inboxes WHERE company_id = $1::uuid")
        .bind(&buyer["/api/companies/".len()..])
        .execute(&mut *removing)
        .await
        .unwrap();
    let mut late = provider.clone();
    let delivery = tokio::spawn(async move { deliver(&mut late, &url, &xml_e).await.0 });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    removing.commit().await.unwrap();
    assert_eq!(delivery.await.unwrap(), StatusCode::NOT_FOUND);
    ceo.ok("GET", &format!("{buyer}/inbound"), None).await;

    // A supplier's number that is no header value (a line break, Cyrillic) still downloads, under a safe name.
    let odd = xml.replacen("<cbc:ID>", "<cbc:ID>Ж&#10;", 1);
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": odd }))).await;
    let path = format!("{buyer}/inbound/{}/xml", up["id"].as_str().unwrap());
    let res = ceo.app.clone().oneshot(ceo.request("GET", &path, "", true)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let name = res.headers()["content-disposition"].to_str().unwrap();
    assert!(name.starts_with("attachment; filename=\"__INV-") && name.ends_with(".xml\""), "{name}");

    // A ready document an older version read (no parser mark, a line's classification missing) is read again on the
    // next list and kept so: later lists read it as stored, whatever its lines carry.
    let profile = json!({
        "legal_name": "Dune Traders LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100765432100003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let recovery = made["recovery_key"].as_str().unwrap().to_string();
    let third = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let doc = ceo.ok("POST", &format!("{third}/inbound"), Some(json!({ "xml": xml }))).await;
    let doc = doc["id"].as_str().unwrap().to_string();
    common::edit_sealed(&db, &third, &recovery, "inbound_invoices", &doc, |d| {
        d["parsed"].as_object_mut().unwrap().remove("parser");
        d["parsed"]["lines"][0]["item_type"] = Value::Null;
    })
    .await;
    ceo.ok("GET", &format!("{third}/inbound"), None).await;
    let mut kept = Value::Null;
    common::edit_sealed(&db, &third, &recovery, "inbound_invoices", &doc, |d| kept = d["parsed"].clone()).await;
    assert_eq!((kept["parser"].as_u64(), kept["lines"][0]["item_type"].as_str()), (Some(4), Some("S")), "{kept}");
}

/// What the fake providers hold for the buyer: A-Cube's incoming documents (its id and the XML), Flick's incoming
/// events, the bridge's inbox, and the feed positions each was asked for.
#[derive(Default)]
struct Received {
    acube: Vec<(String, String)>,
    acube_pages: Vec<usize>,
    downloads: usize,
    flick: Vec<(String, String)>,
    bridge: Vec<(String, String)>,
    asked: Vec<String>,
    /// Flick forgets the next stored position it is asked to acknowledge (400); the XML of `pending` documents is not
    /// ready yet (Flick 404, the bridge `null`) and Flick's with `broken` fails (500); the bridge's inbox with `bridge_down` is a proxy's page (503).
    forget: bool,
    pending: Vec<String>,
    broken: bool,
    /// A-Cube and Flick answer this status for the XML of this document alone.
    refused: Option<(String, u16)>,
    bridge_down: bool,
    bridge_limit: Option<usize>,
    receipt: Option<String>,
}
type Shared = Arc<Mutex<Received>>;
const PARTICIPANT: &str = "019fc2bd-5623-7e33-aeca-a95afb39541a";

fn refused(fake: &Shared, id: &str) -> Option<axum::response::Response> {
    let status = fake.lock().unwrap().refused.as_ref().filter(|(x, _)| x == id).map(|(_, code)| *code)?;
    Some((StatusCode::from_u16(status).unwrap(), "{\"error\":\"unavailable\"}").into_response())
}

/// A-Cube (`direction=incoming` lists and `/source`), Flick (the incoming event feed and `/xml`) and the bridge
/// (`/inbox`), each holding what `Received` says.
fn providers(fake: Shared) -> axum::Router {
    let (f1, f2, f3, f4, f5) = (fake.clone(), fake.clone(), fake.clone(), fake.clone(), fake);
    axum::Router::new()
        .route("/login", post(|| async { Json(json!({ "token": "jwt-1" })) }))
        .route(
            "/invoices",
            get(move |h: HeaderMap, Query(q): Query<HashMap<String, String>>| {
                let fake = f1.clone();
                async move {
                    assert!(h.get("authorization").is_some_and(|v| v == "Bearer jwt-1"));
                    assert_eq!((q["direction"].as_str(), q["tin"].as_str()), ("incoming", "1007654321"), "{q:?}");
                    let page: usize = q["page"].parse().unwrap();
                    fake.lock().unwrap().acube_pages.push(page);
                    let docs: Vec<Value> = fake.lock().unwrap().acube.iter().enumerate().skip((page - 1) * 100).take(100).map(|(i,(id, _))| {
                        json!({ "uuid": id, "direction": "incoming", "status": "received", "invoiceDate": if i<50 {"2027-01-20"} else {"2027-01-19"} })
                    }).collect();
                    Json(Value::Array(docs))
                }
            }),
        )
        .route("/credit-notes", get(|| async { Json(json!([])) }))
        .route(
            "/invoices/{id}/source",
            get(move |Path(id): Path<String>| {
                let fake = f2.clone();
                async move {
                    fake.lock().unwrap().downloads += 1;
                    if let Some(res) = refused(&fake, &id) {
                        return res;
                    }
                    let xml = fake.lock().unwrap().acube.iter().find(|(i, _)| *i == id).map(|(_, x)| x.clone());
                    match xml {
                        Some(x) => ([("content-type", "application/xml")], x).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1/participants/{pid}/events",
            get(move |h: HeaderMap, Path(pid): Path<String>, Query(q): Query<HashMap<String, String>>| {
                let fake = f3.clone();
                async move {
                    assert!(pid == PARTICIPANT && h.get("x-flick-auth-key").is_some_and(|v| v == "flick_key"));
                    assert_eq!(q["direction"], "incoming");
                    let mut f = fake.lock().unwrap();
                    let at = q.get("ack_cursor").or(q.get("cursor")).cloned().unwrap_or_default();
                    f.asked.push(format!("flick:{at}"));
                    if !at.is_empty() && std::mem::take(&mut f.forget) {
                        let body = json!({ "status": "error", "message": "Invalid cursor" });
                        return (StatusCode::BAD_REQUEST, Json(body)).into_response();
                    }
                    // Everything after the position asked for, oldest first; the cursor is the count read.
                    let from: usize = at.trim_start_matches('c').parse().unwrap_or(0);
                    let events: Vec<Value> = f.flick.iter().enumerate().skip(from).map(|(i, (id, _))| {
                        json!({ "id": format!("c{}", i + 1), "type": "document.received", "document_id": id,
                                "created_at": "2027-01-21T06:00:00Z", "status": "processing", "exchange": "received" })
                    }).collect();
                    let next = format!("c{}", f.flick.len().max(from));
                    Json(json!({ "status": "success", "data": { "direction": "incoming", "events": events,
                                 "pagination": { "next_cursor": next, "has_more": false, "limit": 100 } } }))
                    .into_response()
                }
            }),
        )
        .route(
            "/v1/participants/{pid}/documents/{id}/xml",
            get(move |Path((_, id)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>| {
                let fake = f4.clone();
                async move {
                    assert_eq!(q.get("raw").map(String::as_str), Some("true"));
                    let (pending, broken) = {
                        let f = fake.lock().unwrap();
                        (f.pending.contains(&id), f.broken)
                    };
                    if pending {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    if let Some(res) = refused(&fake, &id) {
                        return res;
                    }
                    if broken {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "<html>error</html>").into_response();
                    }
                    let xml = fake.lock().unwrap().flick.iter().find(|(i, _)| *i == id).map(|(_, x)| x.clone()).unwrap();
                    // The document as received: in its Standard Business Document envelope.
                    let body = xml.split_once("?>").map_or(xml.as_str(), |(_, b)| b).to_string();
                    let sbd = format!("<StandardBusinessDocument xmlns=\"http://www.unece.org/cefact/namespaces/StandardBusinessDocumentHeader\"><StandardBusinessDocumentHeader/>{body}</StandardBusinessDocument>");
                    ([("content-type", "application/xml")], sbd).into_response()
                }
            }),
        )
        .route(
            "/inbox",
            get(move |h: HeaderMap, Query(q): Query<HashMap<String, String>>| {
                let fake = f5.clone();
                async move {
                    assert!(h.get("authorization").is_some_and(|v| v == "Bearer bridge-key"));
                    let mut f = fake.lock().unwrap();
                    let after = q.get("after").cloned().unwrap_or_default();
                    f.asked.push(format!("bridge:{after}"));
                    if f.bridge_down {
                        return (StatusCode::SERVICE_UNAVAILABLE, "<html>maintenance</html>").into_response();
                    }
                    let from: usize = after.trim_start_matches('b').parse().unwrap_or(0);
                    let docs: Vec<Value> =
                        f.bridge.iter().skip(from).take(f.bridge_limit.unwrap_or(usize::MAX)).map(|(id, xml)| json!({ "id": id, "xml": (!f.pending.contains(id)).then_some(xml), "received_at": f.receipt })).collect();
                    Json(json!({ "documents": docs, "next": format!("b{}", from+docs.len()) })).into_response()
                }
            }),
        )
}

/// The seller's invoice of `lines` (description, net, category) to the customer with `trn`, dated `date`, as XML.
async fn sale(
    b: &mut Browser,
    seller: &str,
    trn: &str,
    date: &str,
    currency: &str,
    lines: &[(&str, &str, &str)],
) -> String {
    let customer = b
        .ok(
            "POST",
            &format!("{seller}/customers"),
            Some(json!({ "kind": "business", "name": format!("Buyer {trn}"), "legal_name": format!("Buyer {trn} LLC"), "trn": trn,
                         "allow_duplicate": true,
                         "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "DED",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let lines: Vec<Value> = lines
        .iter()
        .map(|(d, net, cat)| {
            let mut l = json!({ "description": d, "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": net, "tax_category": cat });
            if *cat == "AE" {
                (l["item_type"], l["hs_code"], l["rc_goods_type"], l["gtin"]) =
                    (json!("G"), json!("711319"), json!("DL8.48.3.1"), json!("12345678"));
            }
            l
        })
        .collect();
    let mut draft = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": currency,
                            "payment_means": "30", "transaction_flags": "00000000", "lines": lines });
    if currency != "AED" {
        draft["exchange_rate"] = json!("3.6725");
    }
    let id = b.ok("POST", &format!("{seller}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{seller}/invoices/{id}/issue"), None).await;
    b.ok("GET", &format!("{seller}/invoices/{id}/xml"), None).await.as_str().unwrap().to_string()
}

fn box_of(f: &Value, id: &str) -> (String, String) {
    let b = f["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == id).unwrap();
    (b["amount"].as_str().unwrap().to_string(), b["vat"].as_str().unwrap_or("").to_string())
}

#[tokio::test]
async fn received_from_the_provider_and_checked_before_booking() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = providers(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("rcv-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let ours = "100765432100003";
    let (a, b) = (
        sale(&mut ceo, &seller, ours, "2027-01-20", "AED", &[("Steel", "1000", "S")]).await,
        sale(&mut ceo, &seller, ours, "2027-01-21", "AED", &[("Copper", "500", "S")]).await,
    );
    let count = |rows: &Value, source: &str| rows.as_array().unwrap().iter().filter(|r| r["source"] == source).count();

    // --- A-Cube: two received documents become two rows; a second run adds none ----------------------------
    fake.lock().unwrap().acube = vec![("ac-in-1".into(), a.clone()), ("ac-in-2".into(), b.clone())];
    let einv = format!("{buyer}/einvoicing");
    let acube = json!({ "provider": "acube", "endpoint_url": fake_url, "account": "ops@oasis.ae", "api_key": "pw",
                        "fetch_inbound": true });
    assert_eq!(ceo.ok("PUT", &einv, Some(acube)).await["fetch_inbound"], true);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/automation/run"), None).await["einvoices_in"]["fetched"], 2);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/automation/run"), None).await["einvoices_in"]["fetched"], 0);
    // The same document (its UUID) under another reference is not stored twice.
    fake.lock().unwrap().acube.push(("ac-in-3".into(), a.clone()));
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 0);
    assert_eq!(fake.lock().unwrap().downloads, 3);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 0);
    let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
    assert_eq!(count(&rows, "asp"), 2, "{rows}");
    assert!(rows.as_array().unwrap().iter().all(|r| r["status"] == "ready" && r["blocking"] == json!([])), "{rows}");

    assert_eq!(fake.lock().unwrap().downloads, 3, "the alias is known too");
    // A received document larger than a fetch takes (10 MB: more than the 5 MB of files an e-invoice embeds) is
    // recorded as not brought in, with the provider's reference, and never holds up the documents after it; one of
    // 3 MB (a supplier's files embedded) is brought in.
    let big = format!("<Invoice>{}</Invoice>", " ".repeat(fiscenvo::asp::INBOX_XML_MAX));
    let e = sale(&mut ceo, &seller, ours, "2027-01-22", "AED", &[("Nickel", "400", "S")]).await;
    let e = match e.find("?>") {
        Some(at) => format!("{}<!--{}-->{}", &e[..at + 2], " ".repeat(3 * 1024 * 1024), &e[at + 2..]),
        None => format!("<!--{}-->{e}", " ".repeat(3 * 1024 * 1024)),
    };
    fake.lock().unwrap().acube.extend([("ac-big".to_string(), big.clone()), ("ac-in-4".to_string(), e)]);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 2);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 0);
    let not_taken = async |b: &mut Browser, asp_ref: &str| {
        let rows = b.ok("GET", &format!("{buyer}/inbound"), None).await;
        let mut found = Vec::new();
        for r in rows.as_array().unwrap().iter().filter(|r| r["source"] == "asp" && r["status"] == "invalid") {
            let d = b.ok("GET", &format!("{buyer}/inbound/{}", r["id"].as_str().unwrap()), None).await;
            if d["error"].as_str().is_some_and(|e| e.contains(&format!("(reference {asp_ref})"))) {
                found.push(d);
            }
        }
        found.len()
    };
    assert_eq!(not_taken(&mut ceo, "ac-big").await, 1);
    assert_eq!(not_taken(&mut ceo, "ac-in-4").await, 0, "3 MB is brought in");
    // --- Flick: the incoming feed, acknowledged only once what it gave is stored ----------------------------
    let c = sale(&mut ceo, &seller, ours, "2027-01-22", "AED", &[("Zinc", "300", "S")]).await;
    fake.lock().unwrap().flick = vec![(uuid::Uuid::new_v4().to_string(), c)];
    let flick = json!({ "provider": "flick", "endpoint_url": fake_url, "account": PARTICIPANT, "api_key": "flick_key",
                        "fetch_inbound": true });
    ceo.ok("PUT", &einv, Some(flick)).await;
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 1);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 0);
    assert_eq!(
        fake.lock().unwrap().asked,
        ["flick:", "flick:c1"],
        "the second fetch acknowledges the first's position"
    );
    // Flick's feed moves on past a document too large to bring in.
    let (big_id, f) = (
        uuid::Uuid::new_v4().to_string(),
        sale(&mut ceo, &seller, ours, "2027-01-22", "AED", &[("Iron", "250", "S")]).await,
    );
    fake.lock().unwrap().flick.extend([(big_id.clone(), big), (uuid::Uuid::new_v4().to_string(), f)]);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 2);
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 0);
    assert_eq!(fake.lock().unwrap().asked[2..], ["flick:c1", "flick:c3"].map(String::from));
    assert_eq!(not_taken(&mut ceo, &big_id).await, 1);

    // --- The bridge: GET /inbox?after= ------------------------------------------------------------------------
    let d = sale(&mut ceo, &seller, ours, "2027-01-23", "AED", &[("Tin", "200", "S")]).await;
    // One incomplete document holds up no other: the ones beside and after it come in, and it is asked for again.
    let long = sale(&mut ceo, &seller, ours, "2027-01-23", "AED", &[("Lead", "150", "S")]).await;
    let after = sale(&mut ceo, &seller, ours, "2027-01-23", "AED", &[("Brass", "120", "S")]).await;
    {
        let mut f = fake.lock().unwrap();
        f.bridge = vec![("ac-in-3".into(), d), ("x".repeat(1025), long), ("later".into(), after)];
        f.bridge_limit = Some(2);
    }
    let bridge =
        json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "bridge-key", "fetch_inbound": true });
    ceo.ok("PUT", &einv, Some(bridge)).await;
    let fetch = format!("{buyer}/inbound/fetch");
    let bell = format!("{buyer}/notifications?notices=true");
    let asp = async |b: &mut Browser| count(&b.ok("GET", &format!("{buyer}/inbound"), None).await, "asp");
    // A reference beyond the index limit: nothing to list it by, so it is counted.
    assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 2, "incomplete": 1 }));
    assert_eq!(asp(&mut ceo).await, 9);
    // Without its XML it is listed by its reference, once.
    {
        let mut f = fake.lock().unwrap();
        f.bridge[1].0 = "lead".into();
        f.pending = vec!["lead".into()];
    }
    for _ in 0..2 {
        assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 0, "incomplete": 1 }));
        assert_eq!((asp(&mut ceo).await, not_taken(&mut ceo, "lead").await), (10, 1));
    }
    let last = ceo.ok("GET", &fetch, None).await["problem"].clone();
    assert_eq!((last["incomplete"].as_u64(), last["at"].is_string()), (Some(1), true), "{last}");
    assert_eq!(ceo.ok("GET", &bell, None).await["einvoices_in"], last);
    // Its XML comes: the document takes the notice's place, and the feed moves on.
    fake.lock().unwrap().pending.clear();
    assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 1, "incomplete": 0 }));
    assert_eq!((asp(&mut ceo).await, not_taken(&mut ceo, "lead").await), (10, 0));
    assert_eq!(ceo.ok("GET", &fetch, None).await["problem"], Value::Null);
    assert_eq!(ceo.ok("GET", &bell, None).await["einvoices_in"], Value::Null);
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 0);
    // From the start while a document is missing, then from where the inbox ended.
    let asked = fake.lock().unwrap().asked[4..].to_vec();
    let round = ["bridge:", "bridge:b2", "bridge:b3"];
    assert_eq!(asked, [&round[..], &round, &round, &round, &["bridge:b3"]].concat());
    fake.lock().unwrap().bridge_down = true;
    assert_eq!(ceo.call("POST", &fetch, None).await.0, StatusCode::FAILED_DEPENDENCY);
    let last = ceo.ok("GET", &bell, None).await["einvoices_in"].clone();
    assert_eq!(last["error"], "asp_error", "the bell says it: {last}");
    fake.lock().unwrap().bridge_down = false;
    let sandbox = json!({ "provider": "sandbox", "fetch_inbound": true });
    assert_eq!(ceo.ok("PUT", &einv, Some(sandbox)).await["fetch_inbound"], false, "the sandbox receives nothing");
    assert_eq!(ceo.call("POST", &format!("{buyer}/inbound/fetch"), None).await.0, StatusCode::CONFLICT);

    // --- Another buyer's invoice: booked only on a person's confirmation with a reason ------------------------
    let theirs = sale(&mut ceo, &seller, "100999888700003", "2027-01-24", "AED", &[("Lead", "100", "S")]).await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": theirs }))).await;
    assert_eq!(up["blocking"], json!(["buyer_not_us"]), "{up}");
    let path = format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap());
    let (status, err) = ceo.call("POST", &path, Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("blocking_checks")), "{err}");
    let (status, err) = ceo.call("POST", &path, Some(json!({ "confirm": "  " }))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("blocking_checks")),
        "a blank is no reason"
    );
    let done =
        ceo.ok("POST", &path, Some(json!({ "confirm": "Bought for our branch under the head office's TRN" }))).await;
    assert!(done["expense"]["notes"].as_str().unwrap().contains("buyer_not_us"), "{done}");
    let audit = sqlx::query_scalar::<_, Value>(
        "SELECT details FROM audit_log WHERE action = 'inbound.converted' AND details->>'inbound_id' = $1",
    )
    .bind(up["id"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audit["overridden"], json!(["buyer_not_us"]));

    // --- Purchase lines that differ from the supplier's totals: booked as they are only with a reason ----------
    let zinc = sale(&mut ceo, &seller, ours, "2027-01-26", "AED", &[("Zinc", "100", "S")]).await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": zinc }))).await;
    let zinc = up["id"].as_str().unwrap().to_string();
    let read = ceo.ok("GET", &format!("{buyer}/inbound/{zinc}?treatment=exempt"), None).await;
    assert_eq!(read["totals_match"], false, "{read}");
    let path = format!("{buyer}/inbound/{zinc}/convert");
    let (status, err) = ceo.call("POST", &path, Some(json!({ "treatment": "exempt" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("totals_mismatch")), "{err}");
    let reason = "Residential rent, exempt: the supplier charged VAT in error and will credit it";
    let done = ceo.ok("POST", &path, Some(json!({ "treatment": "exempt", "confirm": reason }))).await;
    let notes = done["expense"]["notes"].as_str().unwrap();
    assert!(notes.contains("totals_mismatch") && notes.contains(reason), "{done}");
    let vat: rust_decimal::Decimal = done["expense"]["vat_amount"].as_str().unwrap().parse().unwrap();
    assert_eq!((vat.is_zero(), done["inbound"]["status"].as_str()), (true, Some("converted")), "{done}");
    let audit = sqlx::query_scalar::<_, Value>(
        "SELECT details FROM audit_log WHERE action = 'inbound.converted' AND details->>'inbound_id' = $1",
    )
    .bind(&zinc)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audit["overridden"], json!(["totals_mismatch"]));

    // --- An amount due that does not add up is not booked silently; a foreign-currency one that adds up is --
    let ours_xml = sale(&mut ceo, &seller, ours, "2027-01-25", "AED", &[("Iron", "100", "S")]).await;
    let bad = ours_xml.replacen(
        "<cbc:PayableAmount currencyID=\"AED\">105.00",
        "<cbc:PayableAmount currencyID=\"AED\">150.00",
        1,
    );
    assert_ne!(bad, ours_xml);
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": bad }))).await;
    assert_eq!(up["blocking"], json!(["payable"]), "{up}");
    let path = format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap());
    assert_eq!(ceo.call("POST", &path, Some(json!({}))).await.0, StatusCode::CONFLICT);
    let usd = sale(&mut ceo, &seller, ours, "2027-01-26", "USD", &[("Nickel", "1000", "S")]).await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": usd }))).await;
    assert_eq!(up["checks"], json!([]), "{up}");
    let done =
        ceo.ok("POST", &format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!(
        (done["expense"]["currency"].as_str(), done["expense"]["exchange_rate"].as_str()),
        (Some("USD"), Some("3.6725"))
    );

    // Rounding each line separately produces 3.68 VAT and 77.14 payable. Reconcile both AED totals.
    let pair = [("Nickel", "10", "S"), ("Zinc", "10", "S")];
    let usd = sale(&mut ceo, &seller, ours, "2027-01-27", "USD", &pair).await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": usd }))).await;
    let done =
        ceo.ok("POST", &format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap()), Some(json!({}))).await;
    let totals = &done["expense"]["totals"];
    assert_eq!(totals["vat_aed"], "3.67");
    assert_eq!(totals["recoverable_vat_aed"], "3.67");
    assert_eq!(totals["net_aed"], "73.45");
    assert_eq!(totals["total_aed"], "77.12");
    let stored = ceo.ok("GET", &format!("{buyer}/expenses/{}", done["expense"]["id"].as_str().unwrap()), None).await;
    assert_eq!(stored["totals"], *totals);
    let single = sale(&mut ceo, &seller, ours, "2027-01-27", "USD", &pair[..1]).await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({"xml":single}))).await;
    let done =
        ceo.ok("POST", &format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!(done["expense"]["totals"]["total_aed"], "38.56");
    assert_eq!(done["expense"]["totals"]["recoverable_vat_aed"], "1.84");
    for (from, to) in [
        (">3.67</cbc:TaxAmount>", ">3.68</cbc:TaxAmount>"),
        (">77.12</cbc:DocumentDescription>", ">77.14</cbc:DocumentDescription>"),
        ("aedtotal-incl-vat", "other"),
    ] {
        let usd = sale(&mut ceo, &seller, ours, "2027-01-28", "USD", &pair).await;
        let xml = usd.replacen(from, to, 1);
        assert_ne!(xml, usd);
        let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
        let path = format!("{buyer}/inbound/{}", up["id"].as_str().unwrap());
        assert_eq!(ceo.ok("GET", &path, None).await["totals_match"], false);
        let (status, err) = ceo.call("POST", &format!("{path}/convert"), Some(json!({}))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("totals_mismatch")));
    }
}

/// An invoice of 30 March reaches the bridge on 31 March; its XML comes later, without the day. It counts as received on
/// 31 March, when it was first listed, so its input tax stays in March. Listed on the tenth page of a fetch it is asked for
/// again by the next one: ten pages are counted from its own, and only then the feed moves on without it.
#[tokio::test]
async fn a_late_xml_keeps_the_day_it_was_received_and_its_ten_pages() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = providers(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("late-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let steel = sale(&mut ceo, &seller, "100765432100003", "2026-03-30", "AED", &[("Steel", "1000", "S")]).await;
    let small = |n: usize| (format!("small-{n}"), format!("<Invoice>{n}</Invoice>"));
    {
        let mut f = fake.lock().unwrap();
        f.bridge = (0..9).map(small).chain([("steel".into(), steel), small(10)]).collect();
        f.bridge_limit = Some(1);
        f.pending = vec!["steel".into()];
        f.receipt = Some("2026-03-31T12:00:00Z".into());
    }
    let bridge =
        json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "bridge-key", "fetch_inbound": true });
    ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(bridge)).await;
    let fetch = format!("{buyer}/inbound/fetch");
    // What a fetch brings, and the positions it asks for.
    let fetched = async |b: &mut Browser| {
        fake.lock().unwrap().asked.clear();
        let got = b.ok("POST", &fetch, None).await;
        (got["fetched"].as_u64().unwrap(), got["incomplete"].as_u64().unwrap(), fake.lock().unwrap().asked.clone())
    };
    let (new, missing, asked) = fetched(&mut ceo).await;
    assert_eq!((new, missing, asked.len()), (9, 1, 10), "{asked:?}");
    {
        let mut f = fake.lock().unwrap();
        (f.pending, f.receipt) = (Vec::new(), None);
    }
    let (new, missing, asked) = fetched(&mut ceo).await;
    assert_eq!((new, missing, asked[0].as_str()), (2, 0, "bridge:b9"), "{asked:?}");
    let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
    let doc = rows.as_array().unwrap().iter().find(|r| r["status"] == "ready").unwrap().clone();
    assert!(doc["received_at"].as_str().unwrap().starts_with("2026-03-31T12:00:00"), "{doc}");
    let convert = format!("{buyer}/inbound/{}/convert", doc["id"].as_str().unwrap());
    let booked = ceo.ok("POST", &convert, Some(json!({}))).await["expense"].clone();
    assert_eq!((booked["date"].as_str(), booked["received_on"].as_str()), (Some("2026-03-30"), Some("2026-03-31")));

    // One that never comes: read ten pages from its own on, then the feed goes on after them. Its notice says that it is
    // no longer asked for, and the bell keeps it.
    let late = sale(&mut ceo, &seller, "100765432100003", "2026-03-30", "AED", &[("Copper", "500", "S")]).await;
    {
        let mut f = fake.lock().unwrap();
        f.bridge.extend([("late".to_string(), late.clone())].into_iter().chain((12..22).map(small)));
        f.pending = vec!["late".into()];
        f.receipt = Some("2026-03-31T15:00:00Z".into());
    }
    let left = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{buyer}/notifications?notices=true"), None).await;
        let all = r["notices"].as_array().unwrap().clone();
        all.into_iter().find(|n| n["code"] == "einvoice_in_left")
    };
    assert_eq!(left(&mut ceo).await, None);
    let (new, missing, asked) = fetched(&mut ceo).await;
    assert_eq!((new, missing, asked[0].as_str(), asked.len()), (9, 0, "bridge:b11", 10), "{asked:?}");
    let (new, missing, asked) = fetched(&mut ceo).await;
    assert_eq!((new, missing, asked[0].as_str()), (1, 0, "bridge:b21"), "{asked:?}");
    let bell = left(&mut ceo).await.expect("kept once the position has moved");
    assert_eq!(bell["n"], 1, "{bell}");
    let notice = bell["href"].as_str().unwrap().split_once("open=").unwrap().1.to_string();
    let shown = ceo.ok("GET", &format!("{buyer}/inbound/{notice}"), None).await;
    assert_eq!((shown["error_code"].as_str(), shown["filename"].as_str()), (Some("left"), Some("late")), "{shown}");

    // Its XML uploaded from the notice takes its place, received when the provider got it; anything unreadable does not.
    let upload = |xml: &str| json!({ "xml": xml, "filename": "late.xml", "notice": notice });
    let bad = ceo.ok("POST", &format!("{buyer}/inbound"), Some(upload("<nothing/>"))).await;
    assert_eq!(bad["status"], "invalid");
    assert!(left(&mut ceo).await.is_some());
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(upload(&late))).await;
    assert_eq!(up["status"], "ready", "{up}");
    assert!(up["received_at"].as_str().unwrap().starts_with("2026-03-31T15:00:00"), "{up}");
    assert_eq!(left(&mut ceo).await, None);
    assert_eq!(ceo.call("GET", &format!("{buyer}/inbound/{notice}"), None).await.0, StatusCode::NOT_FOUND);
    let (status, e) = ceo.call("POST", &format!("{buyer}/inbound"), Some(upload(&late))).await;
    assert_eq!((status, e["fields"]["notice"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "{e}");
}

/// Four received documents, of which the provider answers an error for the third at every fetch: the others come in, and
/// its notice names it and the answer. It takes its place once it is given. A session that ended still fails the fetch.
#[tokio::test]
async fn one_documents_error_holds_up_no_other() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = providers(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("one-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let fetch = format!("{buyer}/inbound/fetch");
    for (n, provider) in ["acube", "flick"].into_iter().enumerate() {
        let mut docs = Vec::new();
        for item in ["Steel", "Copper", "Zinc", "Tin"] {
            let line = (item, if n == 0 { "1000" } else { "700" }, "S");
            let xml = sale(&mut ceo, &seller, "100765432100003", "2027-01-20", "AED", &[line]).await;
            docs.push((uuid::Uuid::new_v4().to_string(), xml));
        }
        let third = docs[2].0.clone();
        {
            let mut f = fake.lock().unwrap();
            (f.acube, f.flick) = if n == 0 { (docs, Vec::new()) } else { (Vec::new(), docs) };
            f.refused = Some((third.clone(), 500));
        }
        let account = if n == 0 { "ops@oasis.ae" } else { PARTICIPANT };
        let settings = json!({ "provider": provider, "endpoint_url": fake_url, "account": account,
                               "api_key": if n == 0 { "pw" } else { "flick_key" }, "fetch_inbound": true });
        ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(settings)).await;
        assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 3, "incomplete": 1 }), "{provider}");
        // Another answer the next time: the notice says the latest.
        fake.lock().unwrap().refused = Some((third.clone(), 403));
        assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 0, "incomplete": 1 }), "{provider}");
        let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
        let notices: Vec<&Value> = rows.as_array().unwrap().iter().filter(|r| r["status"] == "invalid").collect();
        assert_eq!((notices.len(), notices[0]["filename"].as_str()), (1, Some(third.as_str())), "{rows}");
        assert_eq!(notices[0]["error_code"], "http_error");
        assert!(notices[0]["error"].as_str().unwrap().contains("HTTP 403"), "{rows}");
        fake.lock().unwrap().refused = Some((third.clone(), 429));
        assert_eq!(
            ceo.call("POST", &fetch, None).await.0,
            StatusCode::FAILED_DEPENDENCY,
            "{provider}: too many requests"
        );
        fake.lock().unwrap().refused = None;
        assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 1, "incomplete": 0 }), "{provider}");
        let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
        let ready = rows.as_array().unwrap().iter().filter(|r| r["status"] == "ready").count();
        assert_eq!((rows.as_array().unwrap().len(), ready), (4 * (n + 1), 4 * (n + 1)), "{rows}");
    }

    // One still asked for when the company changes its provider: nothing asks the old one again, and its notice says so.
    let lost = uuid::Uuid::new_v4().to_string();
    {
        let mut f = fake.lock().unwrap();
        f.flick.push((lost.clone(), "<Invoice/>".into()));
        f.refused = Some((lost.clone(), 500));
    }
    assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 0, "incomplete": 1 }));
    let bridge =
        json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "bridge-key", "fetch_inbound": true });
    ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(bridge)).await;
    assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 0, "incomplete": 0 }));
    let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
    let notice = rows.as_array().unwrap().iter().find(|r| r["filename"] == lost.as_str()).unwrap();
    assert_eq!(notice["error_code"], "left", "{notice}");
    // Dismissed, it leaves the bell.
    let bell = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{buyer}/notifications?notices=true"), None).await;
        r["notices"].as_array().unwrap().iter().filter(|n| n["code"] == "einvoice_in_left").count()
    };
    assert_eq!(bell(&mut ceo).await, 1);
    ceo.call("POST", &format!("{buyer}/inbound/{}/dismiss", notice["id"].as_str().unwrap()), None).await;
    assert_eq!(bell(&mut ceo).await, 0);
}

/// Two documents listed without their XML. The one the provider lists no more is said to be over, the other is asked for on.
/// Another XML uploaded for it stands in for it only until it is dismissed or the provider gives the real one, which
/// comes in beside it on the day it was first received.
#[tokio::test]
async fn a_document_is_over_only_when_the_provider_or_a_member_says_so() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = providers(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("over-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    fake.lock().unwrap().receipt = Some("2026-03-31T12:00:00Z".into());
    // The third time the provider lists the document that was uploaded in error by itself, before the one it stood in for.
    for (provider, by_itself) in [("acube", false), ("http", false), ("http", true)] {
        let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
        let fetch = format!("{buyer}/inbound/fetch");
        let xml = sale(&mut ceo, &seller, "100765432100003", "2026-03-30", "AED", &[("Steel", "1000", "S")]).await;
        let other = sale(&mut ceo, &seller, "100765432100003", "2026-03-30", "AED", &[("Copper", "700", "S")]).await;
        let (a, b) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let give = |docs: Vec<(String, String)>| {
            let mut f = fake.lock().unwrap();
            if provider == "acube" { f.acube = docs } else { f.bridge = docs }
        };
        give(vec![(a.clone(), String::new()), (b.clone(), String::new())]);
        let settings = json!({ "provider": provider, "endpoint_url": fake_url, "account": (provider == "acube").then_some("ops@oasis.ae"),
                               "api_key": if provider == "acube" { "pw" } else { "bridge-key" }, "fetch_inbound": true });
        ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(settings)).await;
        let count = |fetched: u32, incomplete: u32| json!({ "fetched": fetched, "incomplete": incomplete });
        assert_eq!(ceo.ok("POST", &fetch, None).await, count(0, 2), "{provider}");
        // What the documents say now, by the provider's reference.
        let says = async |ceo: &mut Browser, reference: &str| {
            let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
            let row = rows.as_array().unwrap().iter().find(|r| r["filename"] == *reference).cloned();
            row.map(|r| (r["error_code"].as_str().unwrap().to_string(), r["id"].as_str().unwrap().to_string()))
        };
        // The second is listed no more, the first at every fetch.
        give(vec![(a.clone(), String::new())]);
        for _ in 0..2 {
            assert_eq!(ceo.ok("POST", &fetch, None).await, count(0, 1), "{provider}");
            assert_eq!(says(&mut ceo, &a).await.unwrap().0, "no_xml", "{provider}");
            assert_eq!(says(&mut ceo, &b).await.unwrap().0, "left", "{provider}");
        }
        let bell = ceo.ok("GET", &format!("{buyer}/notifications?notices=true"), None).await;
        let rung = bell["notices"].as_array().unwrap().iter().find(|n| n["code"] == "einvoice_in_left").unwrap();
        assert_eq!(rung["n"], 1, "{provider}");

        // Another invoice uploaded as the first: nothing is missing, until it is dismissed.
        let notice = says(&mut ceo, &a).await.unwrap().1;
        let wrong = json!({ "xml": other, "filename": "wrong.xml", "notice": notice });
        let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(wrong.clone())).await;
        assert_eq!((up["status"].as_str(), says(&mut ceo, &a).await), (Some("ready"), None), "{provider}");
        assert_eq!(ceo.ok("POST", &fetch, None).await, count(0, 0), "{provider}");
        let dismiss = format!("{buyer}/inbound/{}/dismiss", up["id"].as_str().unwrap());
        assert_eq!(ceo.call("POST", &dismiss, None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(says(&mut ceo, &a).await.unwrap(), ("no_xml".to_string(), notice), "{provider}: it is back");
        assert_eq!(ceo.ok("POST", &fetch, None).await, count(0, 1), "{provider}");
        // Uploaded again, and then the provider gives its own: that is the document, and the upload one of its day.
        let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(wrong)).await;
        let itself = by_itself.then(|| (uuid::Uuid::new_v4().to_string(), other.clone()));
        if let Some(listed) = &itself {
            give(vec![listed.clone()]);
            assert_eq!(ceo.ok("POST", &fetch, None).await, count(0, 0), "it is here");
        }
        give(itself.into_iter().chain([(a.clone(), xml.clone())]).collect());
        assert_eq!(ceo.ok("POST", &fetch, None).await, count(1, 0), "{provider}");
        let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
        let ready: Vec<&Value> = rows.as_array().unwrap().iter().filter(|r| r["status"] == "ready").collect();
        let steel = ready.iter().find(|r| r["total"] == "1050.00").unwrap();
        let copper = ready.iter().find(|r| r["id"] == up["id"]).unwrap();
        if provider == "http" {
            assert!(steel["received_at"].as_str().unwrap().starts_with("2026-03-31T12:00:00"), "{steel}");
            assert!(up["received_at"].as_str().unwrap().starts_with("2026-03-31T12:00:00"), "{up}");
        }
        assert_eq!(copper["received_at"].as_str().unwrap().starts_with("2026-03-31"), by_itself, "{copper}");
        for id in [steel["id"].clone(), copper["id"].clone(), json!(says(&mut ceo, &b).await.unwrap().1)] {
            ceo.call("POST", &format!("{buyer}/inbound/{}/dismiss", id.as_str().unwrap()), None).await;
        }
    }
}

#[tokio::test]
async fn received_invoices_convert_line_by_line_on_their_received_date() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("lines-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let calendar = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{buyer}/tax-settings"), Some(calendar.clone())).await;
    let ours = "100765432100003";
    let received = async |id: &str, at: &str| {
        sqlx::query("UPDATE inbound_invoices SET received_at = $2::timestamptz WHERE id = $1::uuid")
            .bind(id)
            .bind(at)
            .execute(&db)
            .await
            .unwrap();
    };

    let service = sale(&mut ceo, &seller, ours, "2027-04-01", "AED", &[("Services", "10000", "O")]).await;
    let doc = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({"xml":service}))).await;
    let path = format!("{buyer}/inbound/{}", doc["id"].as_str().unwrap());
    let shown = ceo.ok("GET", &format!("{path}?treatment=reverse_charge&category=rent"), None).await;
    assert_eq!(shown["preview"][0]["category"], "rent");
    let recorded =
        ceo.ok("POST", &format!("{path}/convert"), Some(json!({"treatment":"reverse_charge","category":"rent"}))).await;
    assert_eq!(shown["preview"][0]["vat_amount"], "500.00");
    assert_eq!(shown["preview"][0]["vat_amount"], recorded["expense"]["vat_amount"]);
    let usd = sale(&mut ceo, &seller, ours, "2027-05-01", "USD", &[("Services", "100.09", "O")]).await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({"xml":usd}))).await;
    received(up["id"].as_str().unwrap(), "2027-05-01T10:00:00+04:00").await;
    ceo.ok(
        "POST",
        &format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap()),
        Some(json!({"treatment":"reverse_charge"})),
    )
    .await;
    let may = ceo.ok("GET", &format!("{buyer}/filings/vat/2027-05-01"), None).await;
    for id in ["3", "10"] {
        assert_eq!(box_of(&may, id), ("367.58".into(), "18.38".into()));
    }
    // A documented advance settles only its own share. Applying it does not pay it a second time.
    let advance = json!({
        "date":"2026-10-02", "supplier_name":"Falcon Trading LLC", "supplier_trn":"100123456700003",
        "description":"Advance", "category":"supplier_advance", "currency":"AED", "net_amount":"200",
        "vat_amount":"0", "treatment":"out_of_scope", "payment_method":"bank_transfer"
    });
    let advance = ceo.ok("POST", &format!("{buyer}/expenses"), Some(advance)).await;
    let partial = sale(&mut ceo, &seller, ours, "2026-11-30", "AED", &[("Goods", "1000", "S")]).await.replace(
        r#"<cbc:PayableAmount currencyID="AED">1050.00"#,
        r#"<cbc:PrepaidAmount currencyID="AED">200.00</cbc:PrepaidAmount><cbc:PayableAmount currencyID="AED">850.00"#,
    );
    let doc = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({"xml":partial}))).await;
    received(doc["id"].as_str().unwrap(), "2026-11-30T10:00:00+04:00").await;
    let path = format!("{buyer}/inbound/{}/convert", doc["id"].as_str().unwrap());
    assert_eq!(doc["advances"][0]["id"], advance["id"]);
    let booked = ceo.ok("POST", &path, Some(json!({"advance_id":advance["id"]}))).await;
    assert_eq!(booked["expense"]["open_balance"], "850.00");
    assert_eq!(booked["expense"]["payments"][0]["method"], "advance");
    // A fully prepaid invoice uses the same advance workflow, with no second bank payment.
    let advance = ceo
        .ok(
            "POST",
            &format!("{buyer}/expenses"),
            Some(json!({
                "date":"2026-10-04", "supplier_name":"Falcon Trading LLC", "supplier_trn":"100123456700003",
                "description":"Full advance", "category":"supplier_advance", "currency":"AED", "net_amount":"1050",
                "vat_amount":"0", "treatment":"out_of_scope", "payment_method":"bank_transfer"
            })),
        )
        .await;
    let full = sale(&mut ceo, &seller, ours, "2026-12-01", "AED", &[("Goods", "1000", "S")]).await.replace(
        r#"<cbc:PayableAmount currencyID="AED">1050.00"#,
        r#"<cbc:PrepaidAmount currencyID="AED">1050.00</cbc:PrepaidAmount><cbc:PayableAmount currencyID="AED">0.00"#,
    );
    let doc = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({"xml":full}))).await;
    received(doc["id"].as_str().unwrap(), "2026-12-01T10:00:00+04:00").await;
    let path = format!("{buyer}/inbound/{}/convert", doc["id"].as_str().unwrap());
    assert_eq!(doc["advances"][0]["id"], advance["id"]);
    let (status, err) = ceo.call("POST", &path, Some(json!({}))).await;
    assert_eq!((status, err["fields"]["advance_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let booked = ceo.ok("POST", &path, Some(json!({"advance_id":advance["id"]}))).await;
    assert_eq!(booked["expense"]["open_balance"], "0.00");
    assert_eq!(booked["expense"]["payments"][0]["method"], "advance");
    let used = ceo.ok("GET", &format!("{buyer}/expenses/{}", advance["id"].as_str().unwrap()), None).await;
    assert_eq!(used["open_balance"], "0.00");
    let tb = ceo.ok("GET", &format!("{buyer}/ledger/reports/trial-balance?as_of=2027-01-31"), None).await;
    let bank = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "1010").unwrap();
    assert_eq!(bank["credit"], "1250.00", "two supplier advances only");

    // The seller issues its domestic reverse-charge supply without the buyer's declarations on file (warned only).
    let mut settings = calendar.clone();
    settings["rc_declarations"] = json!("warn");
    ceo.ok("PUT", &format!("{seller}/tax-settings"), Some(settings)).await;
    // S 1,000 and AE 2,000 on one e-invoice dated 20 January, received 5 March: two lines, recovered in March.
    let xml =
        sale(&mut ceo, &seller, ours, "2027-01-20", "AED", &[("Fittings", "1000", "S"), ("Gold bars", "2000", "AE")])
            .await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
    assert_eq!(up["checks"], json!([]), "{up}");
    let preview: Vec<&str> =
        up["preview"].as_array().unwrap().iter().map(|l| l["treatment"].as_str().unwrap()).collect();
    assert_eq!(preview, ["standard", "reverse_charge"]);
    let id = up["id"].as_str().unwrap();
    received(id, "2027-03-05T09:00:00+04:00").await;
    let done = ceo.ok("POST", &format!("{buyer}/inbound/{id}/convert"), Some(json!({}))).await;
    let e = &done["expense"];
    assert_eq!((e["date"].as_str(), e["received_on"].as_str()), (Some("2027-01-20"), Some("2027-03-05")), "{e}");
    assert_eq!(e["lines"].as_array().map(Vec::len), Some(2), "{e}");
    assert_eq!(e["totals"]["total_aed"], "3050.00", "the payable: 3,000 and the supplier's 50 of VAT");
    let jan = ceo.ok("GET", &format!("{buyer}/filings/vat/2027-01-01"), None).await;
    // The gold is self-assessed on supply in January. Neither input can be recovered until receipt.
    assert_eq!(box_of(&jan, "3"), ("2000.00".into(), "100.00".into()));
    assert_eq!(box_of(&jan, "9"), ("0.00".into(), "0.00".into()));
    assert_eq!(box_of(&jan, "10"), ("0.00".into(), "0.00".into()));
    let march = ceo.ok("GET", &format!("{buyer}/filings/vat/2027-03-01"), None).await;
    assert_eq!(box_of(&march, "9"), ("1000.00".into(), "50.00".into()));
    assert_eq!(box_of(&march, "3"), ("0.00".into(), "0.00".into()));
    assert_eq!(box_of(&march, "10"), ("2000.00".into(), "100.00".into()));
    // Each line appears once, with its original number and the supplier's date.
    let number = format!(",{},", e["document_number"].as_str().unwrap());
    for (month, line, figures) in [("01", ",2,", ",2000.00,100.00,RC,"), ("03", ",1,", ",1000.00,50.00,SR,")] {
        let path = format!("{buyer}/faf?from=2027-{month}-01&to=2027-{month}-31");
        let faf = ceo.ok("GET", &path, None).await;
        assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
        assert_eq!(faf["summary"]["vat_accounts"]["ok"], true, "{}", faf["summary"]);
        let content = faf["content"].as_str().unwrap().split("PurcDataEnd").next().unwrap();
        let rows: Vec<_> = content.lines().filter(|l| l.contains(&number)).collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains(",20-01-2027,") && rows[0].contains(line) && rows[0].contains(figures), "{rows:?}");
    }

    // A supplier credit note dated 31 October 2026, received 2 November, after October was filed: it keeps its date
    // and reduces November's input tax.
    let inv = sale(&mut ceo, &seller, ours, "2026-10-10", "AED", &[("Shelving", "2000", "S")]).await;
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": inv }))).await;
    received(up["id"].as_str().unwrap(), "2026-10-12T10:00:00+04:00").await;
    ceo.ok("POST", &format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap()), Some(json!({}))).await;
    let oct = format!("{buyer}/filings/vat/2026-10-01");
    assert_eq!(box_of(&ceo.ok("GET", &oct, None).await, "9"), ("2000.00".into(), "100.00".into()));
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{oct}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{oct}/approve"), None).await;
    ceo.ok("POST", &format!("{oct}/mark-filed"), Some(json!({ "reference": "FTA-OCT", "filed_at": "2026-11-20" })))
        .await;
    let sold = ceo.ok("GET", &format!("{seller}/invoices"), None).await;
    let sold_id = sold.as_array().unwrap().iter().find(|i| i["issue_date"] == "2026-10-10").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut draft = ceo.ok("POST", &format!("{seller}/invoices/{sold_id}/credit-note"), None).await;
    draft["issue_date"] = json!("2026-10-31");
    let cn_id = draft["id"].as_str().unwrap().to_string();
    ceo.ok("PUT", &format!("{seller}/invoices/{cn_id}"), Some(draft)).await;
    ceo.ok("POST", &format!("{seller}/invoices/{cn_id}/issue"), None).await;
    let cn_xml = ceo.ok("GET", &format!("{seller}/invoices/{cn_id}/xml"), None).await.as_str().unwrap().to_string();
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": cn_xml }))).await;
    received(up["id"].as_str().unwrap(), "2026-12-02T08:00:00+04:00").await;
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = providers(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let config = json!({"provider":"http","endpoint_url":url,"api_key":"bridge-key","fetch_inbound":true});
    ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(config)).await;
    fake.lock().unwrap().bridge.push(("credit".into(), cn_xml.clone()));
    fake.lock().unwrap().receipt = Some("2026-11-02T08:00:00+04:00".into());
    assert_eq!(ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await["fetched"], 0);
    let done =
        ceo.ok("POST", &format!("{buyer}/inbound/{}/convert", up["id"].as_str().unwrap()), Some(json!({}))).await;
    let credit = &done["expense"];
    assert_eq!(
        (credit["date"].as_str(), credit["received_on"].as_str()),
        (Some("2026-10-31"), Some("2026-11-02")),
        "{credit}"
    );
    assert_eq!(box_of(&ceo.ok("GET", &oct, None).await, "9"), ("2000.00".into(), "100.00".into()), "filed: unchanged");
    let nov = ceo.ok("GET", &format!("{buyer}/filings/vat/2026-11-01"), None).await;
    assert_eq!(box_of(&nov, "9"), ("-2000.00".into(), "-100.00".into()));
    fake.lock().unwrap().bridge.push(("earlier-credit".into(), cn_xml));
    fake.lock().unwrap().receipt = Some("2026-10-31T21:00:00+04:00".into());
    ceo.ok("POST", &format!("{buyer}/inbound/fetch"), None).await;
    let detail = ceo.ok("GET", &format!("{buyer}/inbound/{}", up["id"].as_str().unwrap()), None).await;
    assert!(detail["checks"].as_array().unwrap().contains(&json!("earlier_receipt")));
    assert_eq!(box_of(&ceo.ok("GET", &oct, None).await, "9"), ("2000.00".into(), "100.00".into()));

    // A reverse-charge purchase converted before the recipient's VAT was computed (VAT 0) is listed for correction.
    let old = json!({ "date": "2027-03-10", "supplier_name": "Gulf Metals", "supplier_trn": "100111222333003",
                      "description": "Gold bars", "category": "cost_of_sales", "net_amount": "1000", "vat_amount": "0",
                      "treatment": "reverse_charge", "payment_method": "bank_transfer" });
    let rc = ceo.ok("POST", &format!("{buyer}/expenses"), Some(old)).await;
    let march = ceo.ok("GET", &format!("{buyer}/filings/vat/2027-03-01"), None).await;
    let flagged =
        march["checks"].as_array().unwrap().iter().find(|c| c["code"] == "expense_reverse_charge_no_vat").cloned();
    assert_eq!(flagged.map(|c| c["refs"].clone()), Some(json!([rc["id"]])), "{march}");
}

/// A provider misbehaving loses no received document and stores none twice: Flick's XML not ready yet is read from
/// the same event next time; an error answer fails the fetch (the automation run goes on and says why); a stored
/// position Flick no longer knows restarts its feed, which skips what is stored already; a bridge that gives no list
/// is an error, never an empty inbox.
/// Goods imported on a received invoice bear the recipient's VAT on their value for customs; the supplier is owed what it
/// invoiced. A document that leaves its currency open waits for a person to say it. The preview counts the rate typed.
#[tokio::test]
async fn imported_goods_and_open_currencies_are_booked_as_the_person_says() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("goods-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let calendar = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{buyer}/tax-settings"), Some(calendar)).await;
    let ours = "100765432100003";
    let upload = async |b: &mut Browser, xml: &str| {
        let up = b.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
        (format!("{buyer}/inbound/{}", up["id"].as_str().unwrap()), up)
    };

    // AED 10,000 out of scope, 60% recovered: 500 due in box 6, 300 back in box 10, 10,000 to pay.
    let goods = sale(&mut ceo, &seller, ours, "2027-04-01", "AED", &[("Machines", "10000", "O")]).await;
    let (path, _) = upload(&mut ceo, &goods).await;
    let shown = ceo.ok("GET", &format!("{path}?treatment=import_goods"), None).await;
    assert_eq!((shown["preview"][0]["vat_amount"].as_str(), &shown["totals_match"]), (Some("500.00"), &json!(true)));
    // VAT paid at customs is no amount of the supplier's invoice.
    let at_customs = json!({ "treatment": "import_goods", "customs": "paid_at_customs" });
    let (status, err) = ceo.call("POST", &format!("{path}/convert"), Some(at_customs)).await;
    assert_eq!((status, err["fields"]["customs"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let choices = json!({ "treatment": "import_goods", "recoverable_percent": "60" });
    let booked = ceo.ok("POST", &format!("{path}/convert"), Some(choices)).await["expense"].clone();
    assert_eq!((booked["vat_amount"].as_str(), booked["open_balance"].as_str()), (Some("500.00"), Some("10000.00")));
    let april = ceo.ok("GET", &format!("{buyer}/filings/vat/2027-04-01"), None).await;
    assert_eq!((box_of(&april, "6").1, box_of(&april, "10").1), ("500.00".into(), "300.00".into()), "{april}");
    // A value for customs of 12,000, freight and duty in it: VAT of 600, on two lines by what they cost.
    let lines = [("Machines", "7500", "O"), ("Spare parts", "2500", "O")];
    let goods = sale(&mut ceo, &seller, ours, "2027-05-01", "AED", &lines).await;
    let (path, _) = upload(&mut ceo, &goods).await;
    let choices = json!({ "treatment": "import_goods", "import_value": "12000" });
    let booked = ceo.ok("POST", &format!("{path}/convert"), Some(choices)).await["expense"].clone();
    let vat: Vec<&str> =
        booked["lines"].as_array().unwrap().iter().map(|l| l["vat_amount"].as_str().unwrap()).collect();
    assert_eq!((vat, booked["open_balance"].as_str()), (vec!["450.00", "150.00"], Some("10000.00")), "{booked}");

    // USD 100 and 5 of VAT at 3.6725 are AED 385.61. At the rate 3.68 they would be 386.40: said before it is booked.
    let usd = sale(&mut ceo, &seller, ours, "2027-06-01", "USD", &[("Services", "100", "S")]).await;
    let (path, _) = upload(&mut ceo, &usd).await;
    for (rate, matches) in [("3.6725", true), ("3.68", false)] {
        let shown = ceo.ok("GET", &format!("{path}?exchange_rate={rate}"), None).await;
        assert_eq!(shown["totals_match"], matches, "{rate}: {shown}");
    }

    // USD 1,000 without its currency, then with AED named over amounts in USD: AED 3,672.50 once the person says USD.
    let header = "<cbc:DocumentCurrencyCode>USD</cbc:DocumentCurrencyCode>";
    let aed = "<cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode>";
    for (date, named, check) in [("2027-06-02", "", "currency_missing"), ("2027-06-03", aed, "currency_conflict")] {
        let xml = sale(&mut ceo, &seller, ours, date, "USD", &[("Services", "1000", "O")]).await;
        assert!(xml.contains(header));
        let (path, up) = upload(&mut ceo, &xml.replace(header, named)).await;
        assert!(up["blocking"].as_array().unwrap().contains(&json!(check)), "{up}");
        // Neither a reason nor silence books it.
        for body in [json!({}), json!({ "confirm": "Looks right" })] {
            let (status, err) = ceo.call("POST", &format!("{path}/convert"), Some(body)).await;
            assert_eq!(
                (status, err["fields"]["currency"].as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
                "{check}: {err}"
            );
        }
        let shown = ceo.ok("GET", &format!("{path}?currency=USD&exchange_rate=3.6725"), None).await;
        assert_eq!((shown["parsed"]["currency"].as_str(), &shown["blocking"]), (Some("USD"), &json!([])), "{shown}");
        let choices = json!({ "currency": "USD", "exchange_rate": "3.6725" });
        let done = ceo.ok("POST", &format!("{path}/convert"), Some(choices)).await;
        assert_eq!(done["expense"]["totals"]["total_aed"], "3672.50", "{done}");
        assert_eq!(done["inbound"]["currency"], "USD");
    }
}

/// A yearly subscription of AED 36,500 expected for 2026: its e-invoice of January, booked in its place, takes over the
/// period and the tags. January bears 36,500 × 31 / 365 = 3,100; 33,400 stay prepaid.
#[tokio::test]
async fn an_e_invoice_takes_over_what_was_confirmed_about_the_expected_bill() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("kept-{run}@inbound.ae"), "correct horse battery staple").await;
    let buyer = company(&mut ceo, "Falcon Trading LLC", "100765432100003").await;
    let schedule = json!({ "frequency": "yearly", "interval": 1, "start_date": "2026-01-01", "max_runs": 1,
        "bill": { "supplier_name": "Gulf Paper Trading LLC", "supplier_trn": "100123456700003",
                  "description": "Subscription for the year", "category": "software", "currency": "AED",
                  "net_amount": "36500", "vat_amount": "1825", "treatment": "standard", "private_percent": "10",
                  "deductibility": "staff_entertainment" } });
    ceo.ok("POST", &format!("{buyer}/recurring-bills"), Some(schedule)).await;
    ceo.ok("POST", &format!("{buyer}/automation/run"), None).await;
    let xml = include_str!("fixtures/supplier-invoice.xml")
        .replace(">1000.00<", ">36500.00<")
        .replace(">1050.00<", ">38325.00<")
        .replace(">50.00<", ">1825.00<")
        .replace("2026-12-10", "2026-01-01")
        .replace("2027-01-09", "2026-01-31");
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
    let id = up["id"].as_str().unwrap();
    sqlx::query("UPDATE inbound_invoices SET received_at = '2026-01-01T10:00:00+04:00' WHERE id = $1::uuid")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let path = format!("{buyer}/inbound/{id}");
    // Shown first.
    let expected = ceo.ok("GET", &path, None).await["expected_bill"].clone();
    let kept = &expected["kept"];
    assert_eq!(
        (kept["service_start"].as_str(), kept["service_end"].as_str()),
        (Some("2026-01-01"), Some("2026-12-31"))
    );
    assert_eq!(kept["lines"][0]["deductibility"], "staff_entertainment", "{expected}");
    // A line too many fits no line of the invoice.
    let mut odd = kept.clone();
    odd["lines"] = json!([kept["lines"][0], kept["lines"][0]]);
    let version = &expected["updated_at"];
    let body = json!({ "replaces": expected["id"], "replaces_updated_at": version, "kept": odd });
    let (status, err) = ceo.call("POST", &format!("{path}/convert"), Some(body)).await;
    assert_eq!((status, err["fields"]["kept.lines"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    // And changeable: the private share does not fit this invoice.
    let mut changed = kept.clone();
    changed["private_percent"] = json!("0");
    let body = json!({ "replaces": expected["id"], "replaces_updated_at": version, "kept": changed });
    let e = ceo.ok("POST", &format!("{path}/convert"), Some(body)).await["expense"].clone();
    assert_eq!(
        (e["service_start"].as_str(), e["service_end"].as_str()),
        (Some("2026-01-01"), Some("2026-12-31")),
        "{e}"
    );
    assert_eq!((e["deductibility"].as_str(), e["category"].as_str()), (Some("staff_entertainment"), Some("software")));
    assert_eq!(e["private_percent"].as_str().map(|p| p.parse::<f64>().unwrap()), Some(0.0));
    let tb = ceo.ok("GET", &format!("{buyer}/ledger/reports/trial-balance?as_of=2026-01-31"), None).await;
    let debit =
        |code: &str| tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).unwrap()["debit"].clone();
    assert_eq!((debit("6800"), debit("1400")), (json!("3100.00"), json!("33400.00")), "{tb}");
}

/// Oasis and Palm are members of one VAT group (one TRN), each with a profile. An order of AED 1,000 and an expected bill,
/// its VAT not recovered, are Oasis's: Palm's invoice of 1,000 and 50 of VAT touches neither and recovers 50. One under a
/// third name offers both to choose, taking over the bill as it is now: 40% of 50 is 20, once a colleague's change was seen.
#[tokio::test]
async fn a_received_invoice_matches_what_is_of_its_own_supplier() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("members-{run}@inbound.ae"), "correct horse battery staple").await;
    let buyer = company(&mut ceo, "Falcon Trading LLC", "100765432100003").await;
    let trn = "100123456700003";
    for name in ["Oasis Paper LLC", "Palm Paper LLC"] {
        let member = json!({ "name": name, "trn": trn, "allow_duplicate": true });
        ceo.ok("POST", &format!("{buyer}/suppliers"), Some(member)).await;
    }
    let order = json!({ "supplier": { "name": "Oasis Paper LLC", "trn": trn, "country": "AE" }, "issue_date": "2026-12-01",
        "currency": "AED", "lines": [{ "description": "A4 paper, box", "quantity": "100", "unit_code": "C62",
        "unit_price": "10", "tax_category": "S" }] });
    let order = ceo.ok("POST", &format!("{buyer}/purchase-orders"), Some(order)).await["id"].clone();
    let order_url = format!("{buyer}/purchase-orders/{}", order.as_str().unwrap());
    ceo.ok("POST", &format!("{order_url}/mark-sent"), None).await;
    let schedule = json!({ "frequency": "monthly", "start_date": "2026-12-01", "max_runs": 1,
        "bill": { "supplier_name": "Oasis Paper LLC", "supplier_trn": trn, "description": "Paper", "category": "office",
                  "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard",
                  "recoverable_percent": "0" } });
    ceo.ok("POST", &format!("{buyer}/recurring-bills"), Some(schedule)).await;
    ceo.ok("POST", &format!("{buyer}/automation/run"), None).await;
    let bills = ceo.ok("GET", &format!("{buyer}/expenses"), None).await;
    let expected = bills.as_array().unwrap().iter().find(|e| e["approval"] == "expected").unwrap().clone();
    let expected_url = format!("{buyer}/expenses/{}", expected["id"].as_str().unwrap());
    let upload = async |b: &mut Browser, number: &str, name: &str| {
        let xml = include_str!("fixtures/supplier-invoice.xml")
            .replace("GP-2026-0412", number)
            .replace("Gulf Paper Trading LLC", name);
        let up = b.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
        format!("{buyer}/inbound/{}", up["id"].as_str().unwrap())
    };

    let path = upload(&mut ceo, "PALM-1", "Palm Paper LLC").await;
    let shown = ceo.ok("GET", &path, None).await;
    assert_eq!(
        (&shown["purchase_order"], &shown["order_choices"], &shown["expected_bill"]),
        (&Value::Null, &json!([]), &Value::Null),
        "{shown}"
    );
    for (field, id) in [("purchase_order_id", &order), ("replaces", &expected["id"])] {
        let (status, err) = ceo.call("POST", &format!("{path}/convert"), Some(json!({ field: id }))).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    }
    let booked = ceo.ok("POST", &format!("{path}/convert"), Some(json!({}))).await["expense"].clone();
    assert_eq!(booked["totals"]["recoverable_vat_aed"], "50.00", "{booked}");
    assert_eq!(ceo.ok("GET", &order_url, None).await["status"], "sent");
    assert_eq!(ceo.ok("GET", &expected_url, None).await["approval"], "expected");

    let path = upload(&mut ceo, "GROUP-1", "The Paper Group").await;
    let shown = ceo.ok("GET", &path, None).await;
    assert_eq!((&shown["purchase_order"], &shown["order_choices"][0]["id"]), (&Value::Null, &order), "{shown}");
    let bill = shown["expected_bill"].clone();
    assert_eq!((&bill["id"], &bill["unsure"]), (&expected["id"], &json!(true)));
    // A colleague corrects the expected bill while the invoice is looked at.
    let mut corrected = ceo.ok("GET", &expected_url, None).await;
    corrected["recoverable_percent"] = json!("40");
    ceo.ok("PUT", &expected_url, Some(corrected)).await;
    let convert = |bill: &Value, version: Value| json!({ "purchase_order_id": order, "replaces": bill["id"], "replaces_updated_at": version, "kept": bill["kept"] });
    let (status, err) = ceo.call("POST", &format!("{path}/convert"), Some(convert(&bill, Value::Null))).await;
    assert_eq!(
        (status, err["fields"]["replaces_updated_at"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let stale = convert(&bill, bill["updated_at"].clone());
    let (status, err) = ceo.call("POST", &format!("{path}/convert"), Some(stale)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("expense_changed")), "{err}");
    let bill = ceo.ok("GET", &path, None).await["expected_bill"].clone();
    let fresh = convert(&bill, bill["updated_at"].clone());
    let booked = ceo.ok("POST", &format!("{path}/convert"), Some(fresh)).await["expense"].clone();
    assert_eq!(booked["totals"]["recoverable_vat_aed"], "20.00", "{booked}");
    assert_ne!(ceo.ok("GET", &order_url, None).await["status"], "sent", "billed");
}

/// An invoice that names AED over amounts in USD, 1,050 of which 100 is prepaid: once the person says USD, the USD advance
/// of that supplier is there to choose, and not the one of the other member of its VAT group. 950 stay to pay.
#[tokio::test]
async fn a_corrected_currency_finds_its_advance() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("prepaid-{run}@inbound.ae"), "correct horse battery staple").await;
    let buyer = company(&mut ceo, "Falcon Trading LLC", "100765432100003").await;
    let trn = "100123456700003";
    let mut advances = Vec::new();
    for name in ["Oasis Paper LLC", "Palm Paper LLC"] {
        let member = json!({ "name": name, "trn": trn, "allow_duplicate": true });
        ceo.ok("POST", &format!("{buyer}/suppliers"), Some(member)).await;
        let advance = json!({ "date": "2026-12-02", "supplier_name": name, "supplier_trn": trn, "description": "Advance",
            "category": "supplier_advance", "currency": "USD", "exchange_rate": "3.6725", "net_amount": "100",
            "vat_amount": "0", "treatment": "out_of_scope", "payment_method": "bank_transfer" });
        advances.push(ceo.ok("POST", &format!("{buyer}/expenses"), Some(advance)).await["id"].clone());
    }
    let xml = include_str!("fixtures/supplier-invoice.xml")
        .replace("Gulf Paper Trading LLC", "Palm Paper LLC")
        .replace(r#"currencyID="AED""#, r#"currencyID="USD""#)
        .replace(
            r#"<cbc:PayableAmount currencyID="USD">1050.00"#,
            r#"<cbc:PrepaidAmount currencyID="USD">100.00</cbc:PrepaidAmount><cbc:PayableAmount currencyID="USD">950.00"#,
        );
    let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
    let path = format!("{buyer}/inbound/{}", up["id"].as_str().unwrap());
    assert_eq!(ceo.ok("GET", &path, None).await["advances"], json!([]));
    let shown = ceo.ok("GET", &format!("{path}?currency=USD&exchange_rate=3.6725"), None).await;
    let offered: Vec<&Value> = shown["advances"].as_array().unwrap().iter().map(|a| &a["id"]).collect();
    assert_eq!(offered, [&advances[1]], "{shown}");
    let body =
        json!({ "currency": "USD", "exchange_rate": "3.6725", "advance_id": advances[1], "confirm": "As agreed" });
    let booked = ceo.ok("POST", &format!("{path}/convert"), Some(body)).await["expense"].clone();
    assert_eq!(
        (booked["currency"].as_str(), booked["open_balance"].as_str()),
        (Some("USD"), Some("950.00")),
        "{booked}"
    );
}

#[tokio::test]
async fn a_misbehaving_feed_loses_and_doubles_nothing() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fake = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = providers(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("feed-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let ours = "100765432100003";
    let mut xml = Vec::new();
    for (item, net) in [("Steel", "1000"), ("Copper", "500"), ("Zinc", "300")] {
        xml.push(sale(&mut ceo, &seller, ours, "2027-01-20", "AED", &[(item, net, "S")]).await);
    }
    let ids: Vec<String> = (0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    {
        let mut f = fake.lock().unwrap();
        f.flick = vec![(ids[0].clone(), xml[0].clone()), (ids[1].clone(), xml[1].clone())];
        f.pending = vec![ids[1].clone()];
    }
    let flick = json!({ "provider": "flick", "endpoint_url": fake_url, "account": PARTICIPANT, "api_key": "flick_key",
                        "fetch_inbound": true });
    ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(flick)).await;
    let fetch = format!("{buyer}/inbound/fetch");
    assert_eq!(
        ceo.ok("POST", &fetch, None).await,
        json!({ "fetched": 1, "incomplete": 1 }),
        "the second's XML is not ready yet"
    );
    fake.lock().unwrap().pending.clear();
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 1, "read again from its own event");
    assert_eq!(fake.lock().unwrap().asked, ["flick:", "flick:c1"]);

    // Flick fails on the third: it is listed as not brought in, and the automation run goes on.
    {
        let mut f = fake.lock().unwrap();
        f.flick.push((ids[2].clone(), xml[2].clone()));
        f.broken = true;
    }
    assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 0, "incomplete": 1 }));
    let auto = ceo.ok("POST", &format!("{buyer}/automation/run"), None).await;
    assert_eq!(auto["einvoices_in"], json!({ "fetched": 0, "incomplete": 1 }), "{auto}");
    fake.lock().unwrap().broken = false;

    // Flick forgot the stored position: the feed starts over, and only the third is new.
    fake.lock().unwrap().forget = true;
    assert_eq!(ceo.ok("POST", &fetch, None).await, json!({ "fetched": 0, "restarted": true }));
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 1);
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 0);
    let asked = fake.lock().unwrap().asked.clone();
    assert_eq!(asked[asked.len() - 3..], ["flick:c2", "flick:", "flick:c3"].map(String::from), "{asked:?}");
    let rows = ceo.ok("GET", &format!("{buyer}/inbound"), None).await;
    assert_eq!(rows.as_array().unwrap().iter().filter(|r| r["source"] == "asp").count(), 3, "{rows}");

    // A bridge answering with a proxy's page: an error, not an empty inbox.
    let bridge =
        json!({ "provider": "http", "endpoint_url": fake_url, "api_key": "bridge-key", "fetch_inbound": true });
    ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(bridge)).await;
    fake.lock().unwrap().bridge_down = true;
    let (status, err) = ceo.call("POST", &fetch, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("no list of received documents"), "{err}");

    // The assistant's tools: what was received is listed, one document booked by its number, never twice.
    ceo.ok("PUT", &format!("{buyer}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let scope = json!({ "name": "Agent", "scope": "write", "expires_days": 30 });
    let token = ceo.ok("POST", &format!("{buyer}/tokens"), Some(scope)).await["token"].as_str().unwrap().to_string();
    let mut api = Browser::new(&ceo.app);
    let mut tool = async |name: &str, args: Value| {
        let rpc =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
        let mut req = api.request("POST", "/mcp", &rpc.to_string(), false);
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (status, v) = api.send(req).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["result"].clone()
    };
    let listed = tool("list_inbound_invoices", json!({ "status": "ready" })).await;
    let ready = listed["structuredContent"]["inbound_invoices"].as_array().cloned().unwrap_or_default();
    assert_eq!(ready.len(), 3, "{listed}");
    let number = ready[0]["number"].as_str().unwrap().to_string();
    let booked = tool("import_inbound_invoice", json!({ "invoice": number, "category": "office" })).await;
    assert_eq!(booked["isError"], false, "{booked}");
    let expense = booked["structuredContent"]["expense_id"].as_str().unwrap().to_string();
    assert_eq!(ceo.ok("GET", &format!("{buyer}/expenses/{expense}"), None).await["category"], "office");
    assert_eq!(tool("import_inbound_invoice", json!({ "invoice": number })).await["isError"], true, "booked once");
    // Two suppliers number their invoices 47: neither is booked until the user says whose.
    let paper = include_str!("fixtures/supplier-invoice.xml").replace("GP-2026-0412", "47");
    let mut ids = Vec::new();
    for (trn, name) in [("100222333444003", "Desert Paper LLC"), ("100333444555003", "Marina Paper LLC")] {
        let xml = paper.replace("100123456700003", trn).replace("Gulf Paper Trading LLC", name);
        let up = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
        ids.push(up["id"].as_str().unwrap().to_string());
    }
    let asked = tool("import_inbound_invoice", json!({ "invoice": "47" })).await["structuredContent"].clone();
    assert_eq!((asked["error"].as_str(), asked["matches"].as_array().map(Vec::len)), (Some("ambiguous"), Some(2)));
    for id in &ids {
        assert_eq!(ceo.ok("GET", &format!("{buyer}/inbound/{id}"), None).await["status"], "ready");
        ceo.ok("POST", &format!("{buyer}/inbound/{id}/dismiss"), None).await;
    }

    // A full first page sorted by date is not the whole inbox. Resume on the second page even when
    // every reference on the first is known, then look for new deliveries from the start.
    let acube = json!({ "provider":"acube","endpoint_url":fake_url,"account":"ops@oasis.ae","api_key":"pw","fetch_inbound":true });
    ceo.ok("PUT", &format!("{buyer}/einvoicing"), Some(acube)).await;
    let source = seller_invoice(&mut ceo, &seller, "dated").await;
    let uuid = source.split("<cbc:UUID>").nth(1).unwrap().split('<').next().unwrap();
    fake.lock().unwrap().acube =
        (0..101).map(|i| (format!("p-{i}"), source.replace(uuid, &uuid::Uuid::new_v4().to_string()))).collect();
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 100);
    fake.lock().unwrap().acube_pages.clear();
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 1);
    assert_eq!(fake.lock().unwrap().acube_pages.first(), Some(&2));
    fake.lock().unwrap().acube.insert(0, ("later".into(), source));
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 1);
    assert_eq!(ceo.ok("POST", &fetch, None).await["fetched"], 0);
}

/// The purchase booked from a received e-invoice was deleted: the invoice can be booked again, once, also after the deleted
/// one left the trash for good; and a deleted one comes back only while no other has the invoice.
#[tokio::test]
async fn a_received_invoice_whose_purchase_was_deleted_is_booked_again() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("again-{run}@inbound.ae"), "correct horse battery staple").await;
    let seller = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let buyer = company(&mut ceo, "Oasis Retail LLC", "100765432100003").await;
    let xml = seller_invoice(&mut ceo, &seller, "A").await;
    let doc = ceo.ok("POST", &format!("{buyer}/inbound"), Some(json!({ "xml": xml }))).await;
    let path = format!("{buyer}/inbound/{}", doc["id"].as_str().unwrap());
    let status = async |b: &mut Browser| b.ok("GET", &path, None).await["status"].as_str().unwrap().to_string();
    let first = ceo.ok("POST", &format!("{path}/convert"), Some(json!({}))).await["expense"]["id"].clone();
    assert_eq!(status(&mut ceo).await, "converted");
    ceo.ok("DELETE", &format!("{buyer}/expenses/{}", first.as_str().unwrap()), None).await;
    assert_eq!(status(&mut ceo).await, "ready");
    let second = ceo.ok("POST", &format!("{path}/convert"), Some(json!({}))).await["expense"]["id"].clone();
    assert_ne!(first, second);
    assert_eq!(ceo.call("POST", &format!("{path}/convert"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    let restore = |id: &Value| format!("{buyer}/trash/expense/{}/restore", id.as_str().unwrap());
    let sure = json!({ "allow_duplicate": true });
    let (code, e) = ceo.call("POST", &restore(&first), Some(sure.clone())).await;
    assert_eq!((code, e["error"].as_str()), (StatusCode::CONFLICT, Some("document_used")), "{e}");

    // The second one is purged, as one that never reached the books is after 30 days.
    ceo.ok("DELETE", &format!("{buyer}/expenses/{}", second.as_str().unwrap()), None).await;
    sqlx::query("DELETE FROM expenses WHERE id = $1::uuid").bind(second.as_str().unwrap()).execute(&db).await.unwrap();
    assert_eq!(status(&mut ceo).await, "ready");
    let third = ceo.ok("POST", &format!("{path}/convert"), Some(json!({}))).await["expense"]["id"].clone();
    ceo.ok("DELETE", &format!("{buyer}/expenses/{}", third.as_str().unwrap()), None).await;
    ceo.ok("POST", &restore(&first), Some(sure.clone())).await;
    assert_eq!(ceo.ok("GET", &path, None).await["expense_id"], first, "it is the first one's again");
    let (code, e) = ceo.call("POST", &restore(&third), Some(sure)).await;
    assert_eq!((code, e["error"].as_str()), (StatusCode::CONFLICT, Some("document_used")), "{e}");
}
