//! Inbound supplier e-invoices end to end: a PINT AE invoice issued by one company is uploaded and
//! delivered to another company's sealed inbox, checked, de-duplicated and turned into an expense.
mod common;

use axum::http::StatusCode;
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
}
