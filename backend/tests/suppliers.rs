//! Suppliers end to end: profiles with bank details, the supplier portal (isolation, order acknowledgement,
//! invoices sent into the purchases inbox, revocation), supplier payment batches (maker-checker, ISO 20022
//! pain.001 and CSV files, remittance advice, reconciliation with the bank line and its undo), and credit card
//! accounts (OFX import, a liability ledger code, paying the card from the bank).
//! `DATABASE_URL_TEST=postgres://… cargo test --test suppliers` (skipped when unset).

mod common;

use axum::http::StatusCode;
use base64::Engine;
use common::{Browser, edit_sealed, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app, crypto};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

fn today() -> time::Date {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
}

fn day(offset: i64) -> String {
    (today() + Duration::days(offset)).to_string()
}

fn dec(v: &Value) -> Decimal {
    v.as_str().unwrap_or("0").parse().unwrap()
}

fn amount(lines: &Value, code: &str) -> Decimal {
    lines.as_array().unwrap().iter().find(|l| l["code"] == code).map(|l| dec(&l["amount"])).unwrap_or_default()
}

/// A supplier portal link as the supplier's browser holds it.
struct Link {
    id: String,
    key: [u8; 32],
    proof: String,
}

fn link(url: &str) -> Link {
    let (path, key) = url.trim_start_matches("https://books.test").split_once('#').unwrap();
    let key: [u8; 32] = crypto::b64u_decode(key).unwrap().try_into().unwrap();
    let proof = crypto::b64u(&crypto::sha256(&[b"fiscenvo-portal:".as_slice(), &key].concat()));
    Link { id: path.trim_start_matches("/sp/").to_string(), key, proof }
}

async fn public(
    app: &axum::Router,
    l: &Link,
    method: &str,
    path: &str,
    body: Option<Value>,
    proof: &str,
) -> (StatusCode, Value) {
    let mut visitor = Browser::new(app);
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = visitor.request(method, &format!("/api/supplier-portal/{}{path}", l.id), &body, false);
    req.headers_mut().insert("x-portal-proof", proof.parse().unwrap());
    visitor.send(req).await
}

/// The page as the supplier sees it (`None` with the status when refused).
async fn view(app: &axum::Router, l: &Link) -> (StatusCode, Option<Value>, Value) {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let (status, body) = public(app, l, "GET", "", None, &l.proof).await;
    if status != StatusCode::OK {
        return (status, None, body);
    }
    let nonce: [u8; 12] = crypto::b64u_decode(body["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
    let mut data = crypto::b64u_decode(body["data"].as_str().unwrap()).unwrap();
    let aad = format!("supplier-portal:{}", l.id);
    let plain = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &l.key).unwrap())
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut data)
        .expect("the link key opens it")
        .to_vec();
    (status, Some(serde_json::from_slice(&plain).unwrap()), body)
}

fn numbers(list: &Value) -> Vec<String> {
    let mut out: Vec<String> =
        list.as_array().unwrap().iter().map(|d| d["number"].as_str().unwrap_or("").to_string()).collect();
    out.sort();
    out
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[tokio::test]
async fn suppliers_portal_and_payments() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("ceo-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100765432100003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let adm_email = format!("adm-{run}@falcon.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": adm_email, "role": "admin" }))).await;
    let mut adm = Browser::new(&app);
    adm.register("Omar", &adm_email, pw).await;
    verify_email(&mut adm, &inbox, &adm_email).await;
    adm.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    // A supplier check ending within 30 days (FTA Decision 13/2026 Art. 5(1)): a bell notice and one email.
    let notices = format!("{base}/notifications?notices=true");
    let due =
        |v: &Value| v["notices"].as_array().unwrap().iter().filter(|n| n["code"] == "supplier_check_expiring").count();
    let check = |offset: i64, complete: bool| {
        json!({"performed_on":day(offset), "person":"legal", "incorporation":complete,
            "identity_document":true, "premises":"visit", "premises_fit":true})
    };
    let address = profile["address"].clone();
    let renewed =
        ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Renewed", "address":address}))).await;
    let renewed = format!("{base}/suppliers/{}/checks", renewed["id"].as_str().unwrap());
    // Expired, incomplete, or replaced by a later complete check (valid 64 more days): nothing to remind of.
    for (offset, complete) in [(-370, true), (-340, false), (-300, true), (-340, true)] {
        ceo.ok("POST", &renewed, Some(check(offset, complete))).await;
        assert_eq!(due(&adm.ok("GET", &notices, None).await), 0, "{offset} {complete}");
    }
    let s = ceo
        .ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Check Trading", "address":profile["address"]})))
        .await;
    let supplier = s["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/suppliers/{supplier}/checks"), Some(check(-340, true))).await;
    assert_eq!(due(&adm.ok("GET", &notices, None).await), 1);
    // The mail server refuses one of the two: the reminder is not done, and the next run writes to that one only.
    let (refusing, first) = common::smtp_rejecting(Some(adm_email.clone())).await;
    let mut cfg = test_config(std::env::var("DATABASE_URL_TEST").unwrap());
    cfg.smtp_url = Some(refusing);
    let mut early = ceo.clone();
    early.app = fiscenvo::app(AppState::new(db.clone(), cfg));
    assert_eq!(early.ok("POST", &format!("{base}/automation/run"), None).await["supplier_check_reminders"], 0);
    for count in [1, 0] {
        assert_eq!(ceo.ok("POST", &format!("{base}/automation/run"), None).await["supplier_check_reminders"], count);
    }
    inbox.lock().unwrap().extend(first.lock().unwrap().drain(..));
    assert_eq!(due(&ceo.ok("GET", &notices, None).await), 1);
    let supplier_link = format!("/c/{cid}/suppliers/{supplier}");
    for email in [&ceo_email, &adm_email] {
        let delivered = || {
            inbox
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m.contains(email) && common::decode_mail(m).contains(&supplier_link))
                .count()
        };
        for _ in 0..100 {
            if delivered() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(delivered(), 1);
    }
    // Refused for another admin, whose last day passes before the next run (the membership's row is still there): the
    // reminder is done without them.
    let gone_email = format!("gone-{run}@falcon.ae");
    let invite = json!({ "email": gone_email, "role": "admin" });
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(invite)).await;
    let mut gone = Browser::new(&app);
    gone.register("Huda", &gone_email, pw).await;
    verify_email(&mut gone, &inbox, &gone_email).await;
    gone.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (refusing, partly) = common::smtp_rejecting(Some(gone_email.clone())).await;
    let mut cfg = test_config(std::env::var("DATABASE_URL_TEST").unwrap());
    cfg.smtp_url = Some(refusing);
    early.app = fiscenvo::app(AppState::new(db.clone(), cfg));
    let s = ceo
        .ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Late Trading", "address":profile["address"]})))
        .await;
    let late = s["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/suppliers/{late}/checks"), Some(check(-340, true))).await;
    assert_eq!(early.ok("POST", &format!("{base}/automation/run"), None).await["supplier_check_reminders"], 0);
    let ended = "FROM users u WHERE u.id = m.user_id AND m.company_id = $1::uuid AND u.email = $2";
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE memberships m SET valid_until = now() - interval '1 second' {ended}"
    )))
    .bind(&cid)
    .bind(&gone_email)
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(ceo.ok("POST", &format!("{base}/automation/run"), None).await["supplier_check_reminders"], 1);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let named = |inbox: &common::Inbox, to: &str| {
        let about = format!("/suppliers/{late}");
        inbox.lock().unwrap().iter().filter(|m| m.contains(to) && common::decode_mail(m).contains(&about)).count()
    };
    assert_eq!((named(&partly, &ceo_email), named(&partly, &adm_email)), (1, 1));
    assert_eq!(named(&inbox, &gone_email), 0, "nothing to someone whose access has ended");
    sqlx::query(
        "DELETE FROM memberships m USING users u WHERE u.id = m.user_id AND m.company_id = $1::uuid AND u.email = $2",
    )
    .bind(&cid)
    .bind(&gone_email)
    .execute(&db)
    .await
    .unwrap();
    ceo.ok("DELETE", &format!("{base}/suppliers/{late}"), None).await;
    ceo.ok("DELETE", &format!("{base}/suppliers/{supplier}"), None).await;
    assert_eq!(due(&ceo.ok("GET", &notices, None).await), 0);
    // Automation rules hear of acknowledged orders and of approved or sent payment batches, each once.
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].clone();
    let mut rules = Vec::new();
    for (object, event) in
        [("purchase_order", "acknowledged"), ("payment_batch", "approved"), ("payment_batch", "sent")]
    {
        let rule = json!({ "name": event, "object": object, "event": event,
                           "actions": [{ "kind": "notify", "members": [me], "text": format!("{{number}} {event}") }] });
        rules.push(
            ceo.ok("POST", &format!("{base}/automation-rules"), Some(rule)).await["id"].as_str().unwrap().to_string(),
        );
    }

    // --- Supplier profiles --------------------------------------------------------------------------
    let sup = format!("{base}/suppliers");
    let (status, err) =
        ceo.call("POST", &sup, Some(json!({ "name": "Gulf Paper", "iban": "AE070331234567890123457" }))).await;
    assert_eq!((status, err["fields"]["iban"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_iban")));
    let gulf = json!({ "name": "Gulf Paper Trading LLC", "trn": "100123456700003", "email": format!("ap-{run}@gulfpaper.ae"),
                       "iban": "AE58 0260 0010 1533 3439 201", "bic": "ebiLAEAD" });
    let gulf = ceo.ok("POST", &sup, Some(gulf)).await;
    let gulf_id = gulf["id"].as_str().unwrap().to_string();
    assert_eq!((gulf["iban"].as_str(), gulf["bic"].as_str()), (Some("AE580260001015333439201"), Some("EBILAEAD")));
    let again = ceo.ok("POST", &sup, Some(json!({ "name": "GULF PAPER", "trn": "100123456700003" }))).await;
    assert_eq!(again["id"], gulf["id"], "one profile per supplier (same TRN)");
    let ink = ceo
        .ok("POST", &sup, Some(json!({ "name": "Desert Ink", "email": format!("ink-{run}@desertink.ae"),
            "address": {"street":"Office 1","city":"Sharjah","country":"AE","emirate":"SHJ"}, "iban": "AE580260001015333439201" })))
        .await;
    let ink_id = ink["id"].as_str().unwrap().to_string();
    let nobank = ceo.ok("POST", &sup, Some(json!({ "name": "No Bank Co" }))).await;
    // Replacing bank details already on file needs an admin; accountants could only add them.
    let mut changed = gulf.clone();
    changed["iban"] = json!("AE070331234567890123456");
    assert_eq!(ceo.ok("PUT", &format!("{sup}/{gulf_id}"), Some(changed)).await["iban"], "AE070331234567890123456");
    let mut back = gulf.clone();
    back["iban"] = json!("AE580260001015333439201");
    back["updated_at"] = Value::Null; // no version sent: the last save wins
    ceo.ok("PUT", &format!("{sup}/{gulf_id}"), Some(back)).await;

    // --- Purchase orders -----------------------------------------------------------------------------
    let po = |name: &str, trn: Option<&str>, price: &str| {
        json!({ "supplier": { "name": name, "trn": trn, "country": "AE" }, "issue_date": day(0), "currency": "AED",
                "lines": [{ "description": "A4 paper, box", "quantity": "100", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })
    };
    let pos = format!("{base}/purchase-orders");
    let po1 = ceo.ok("POST", &pos, Some(po("Gulf Paper Trading LLC", Some("100123456700003"), "10"))).await;
    let po1_id = po1["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{pos}/{po1_id}/mark-sent"), None).await;
    let po2 = ceo.ok("POST", &pos, Some(po("Gulf Paper Trading LLC", Some("100123456700003"), "12"))).await;
    let po2_id = po2["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{pos}/{po2_id}/mark-sent"), None).await;
    let draft = ceo.ok("POST", &pos, Some(po("Gulf Paper Trading LLC", Some("100123456700003"), "9"))).await;
    let ink_po = ceo.ok("POST", &pos, Some(po("Desert Ink", None, "3"))).await;
    let ink_po_id = ink_po["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{pos}/{ink_po_id}/mark-sent"), None).await;

    // --- Portal links: each supplier sees its own orders only ----------------------------------------
    let portal = format!("{sup}/{gulf_id}/portal");
    assert_eq!(ceo.ok("GET", &portal, None).await["portal"], Value::Null);
    let made = ceo.ok("POST", &portal, Some(json!({ "expires_days": 30 }))).await;
    let url = made["url"].as_str().unwrap().to_string();
    assert!(url.starts_with("https://books.test/sp/"), "{url}");
    let g = link(&url);
    let ink_link =
        link(ceo.ok("POST", &format!("{sup}/{ink_id}/portal"), Some(json!({}))).await["url"].as_str().unwrap());
    let (status, page, body) = view(&app, &g).await;
    assert_eq!(status, StatusCode::OK);
    let page = page.unwrap();
    assert_eq!(numbers(&page["orders"]), vec![po1["number"].as_str().unwrap(), po2["number"].as_str().unwrap()]);
    assert!(!page.to_string().contains(draft["number"].as_str().unwrap()), "drafts never reach a supplier");
    assert!(!page.to_string().contains("Desert Ink"), "another supplier's orders never reach this page");
    assert_eq!(page["buyer"]["name"], "Falcon Trading LLC");
    assert_eq!(body["answers"], json!([]));
    let (_, ink_page, _) = view(&app, &ink_link).await;
    assert_eq!(numbers(&ink_page.unwrap()["orders"]), vec![ink_po["number"].as_str().unwrap()]);
    // The id alone, or another link's proof, opens nothing (same answer as an unknown id).
    assert_eq!(public(&app, &g, "GET", "", None, &ink_link.proof).await.0, StatusCode::NOT_FOUND);
    assert_eq!(public(&app, &g, "GET", "", None, "").await.0, StatusCode::NOT_FOUND);

    // --- Order acknowledgement -----------------------------------------------------------------------
    let version = |p: &Value, id: &str| {
        p["orders"].as_array().unwrap().iter().find(|o| o["id"] == id).unwrap()["version"].as_str().unwrap().to_string()
    };
    let v1 = version(&page, &po1_id);
    let answer = |d: &str, v: &str| json!({ "decision": d, "version": v, "note": "Delivery on Thursday" });
    let (status, err) =
        public(&app, &g, "POST", &format!("/orders/{po1_id}"), Some(answer("accepted", "old")), &g.proof).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_changed")));
    let (status, _) =
        public(&app, &g, "POST", &format!("/orders/{po1_id}"), Some(answer("maybe", &v1)), &g.proof).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) =
        public(&app, &g, "POST", &format!("/orders/{po1_id}"), Some(answer("accepted", &v1)), &g.proof).await;
    assert_eq!(status, StatusCode::OK);
    let (status, err) =
        public(&app, &g, "POST", &format!("/orders/{po1_id}"), Some(answer("rejected", &v1)), &g.proof).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_closed")), "answered once");
    let (status, _) =
        public(&app, &g, "POST", &format!("/orders/{ink_po_id}"), Some(answer("accepted", "x")), &g.proof).await;
    assert_eq!(status, StatusCode::CONFLICT, "not this supplier's order");
    let read = ceo.ok("GET", &format!("{pos}/{po1_id}"), None).await;
    assert_eq!(
        (read["supplier_ack"]["decision"].as_str(), read["supplier_ack"]["note"].as_str()),
        (Some("accepted"), Some("Delivery on Thursday")),
        "the answer and its note are written into the order"
    );
    let (_, page, body) = view(&app, &g).await;
    assert_eq!(body["answers"][0]["decision"], "accepted");
    let _ = page;

    // --- Invoices sent against an order land in the purchases inbox ---------------------------------
    let xml = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/supplier-invoice.xml"))
        .unwrap()
        .replace("2026-12-10", &day(0))
        .replace("2027-01-09", &day(25))
        .into_bytes();
    let send = |po: &str, name: &str, file: String| json!({ "po_id": po, "filename": name, "file": file });
    let (status, sent) = public(
        &app,
        &g,
        "POST",
        "/invoices",
        Some(send(&po1_id, "GP-2026-0412.xml", data_url("text/xml", &xml))),
        &g.proof,
    )
    .await;
    assert_eq!((status, sent["status"].as_str()), (StatusCode::ACCEPTED, Some("received")));
    let pdf = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";
    let (status, _) = public(
        &app,
        &g,
        "POST",
        "/invoices",
        Some(send(&po2_id, "C:\\scans\\invoice.pdf", data_url("application/pdf", pdf))),
        &g.proof,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, err) = public(
        &app,
        &g,
        "POST",
        "/invoices",
        Some(send(&po1_id, "x.png", data_url("image/png", b"\x89PNG\r\n\x1a\nxxxx"))),
        &g.proof,
    )
    .await;
    assert_eq!((status, err["fields"]["file"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_type")));
    let (status, _) = public(
        &app,
        &g,
        "POST",
        "/invoices",
        Some(send(&ink_po_id, "i.pdf", data_url("application/pdf", pdf))),
        &g.proof,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "only its own open orders");
    let sealed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM supplier_uploads WHERE company_id = $1::uuid AND sealed IS NOT NULL")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(sealed, 2, "sealed until a member's request opens them");
    let inbound = ceo.ok("GET", &format!("{base}/inbound"), None).await;
    let item =
        inbound.as_array().unwrap().iter().find(|i| i["source"] == "supplier").expect("in the incoming e-invoices");
    assert_eq!((item["number"].as_str(), item["status"].as_str()), (Some("GP-2026-0412"), Some("ready")));
    let detail = ceo.ok("GET", &format!("{base}/inbound/{}", item["id"].as_str().unwrap()), None).await;
    assert_eq!(detail["purchase_order"]["id"], po1_id.as_str(), "the order the supplier named is offered for billing");
    let docs = ceo.ok("GET", &format!("{base}/documents"), None).await;
    let doc = docs.as_array().unwrap().iter().find(|d| d["filename"] == "invoice.pdf").expect("in the document inbox");
    assert_eq!(doc["uploaded_by"], "Gulf Paper Trading LLC (supplier portal)");
    // One store: the same inbox document in Files "From records", sealed like every upload, opened through it.
    let from = ceo.ok("GET", &format!("{base}/files/attachments"), None).await;
    let shown = from.as_array().unwrap().iter().find(|f| f["id"] == doc["id"]).expect("in Files, from records");
    assert_eq!(shown["source"], "inbox");
    let (status, body) = ceo.call("GET", shown["content"].as_str().unwrap(), None).await;
    assert!(status == StatusCode::OK && body.as_str().is_some_and(|b| b.starts_with("%PDF")), "{status}");
    let raw: Vec<u8> = sqlx::query_scalar("SELECT file_enc FROM documents WHERE id = $1::uuid")
        .bind(doc["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!raw.windows(8).any(|w| w == b"%PDF-1.4"), "sealed with the company key");
    let (_, _, body) = view(&app, &g).await;
    assert_eq!(body["uploads"].as_array().unwrap().iter().filter(|u| u["received"] == true).count(), 2);
    // Converting it is the usual inbox path: the expense waits for approval rules like any other.
    let converted = ceo
        .ok(
            "POST",
            &format!("{base}/inbound/{}/convert", item["id"].as_str().unwrap()),
            Some(json!({ "purchase_order_id": po1_id })),
        )
        .await;
    assert_eq!(converted["expense"]["supplier_name"], "Gulf Paper Trading LLC");
    assert_eq!(converted["expense"]["open_balance"], "1050.00");
    assert_eq!(converted["expense"]["due_date"], day(25));
    assert_eq!(converted["expense"]["supplier_id"], gulf_id.as_str(), "an incoming e-invoice links its profile");

    // --- Bills ---------------------------------------------------------------------------------------
    let exp = format!("{base}/expenses");
    let bill = |supplier: &str, trn: Option<&str>, number: &str, net: &str, vat: &str, paid_at: Option<String>| {
        json!({ "date": day(-3), "supplier_name": supplier, "supplier_trn": trn, "document_number": number, "description": "Supplies",
                "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
                "paid_at": paid_at, "payment_method": "bank_transfer" })
    };
    let b1 = ceo
        .ok(
            "POST",
            &exp,
            Some(bill("Gulf Paper Trading LLC", Some("100123456700003"), "GP-9", "1000", "50", Some(day(10)))),
        )
        .await;
    let b2 = ceo.ok("POST", &exp, Some(bill("Desert Ink", None, "DI-7", "200", "10", Some(day(5))))).await;
    let b3 = ceo.ok("POST", &exp, Some(bill("No Bank Co", None, "NB-1", "100", "5", Some(day(5))))).await;
    let paid = ceo.ok("POST", &exp, Some(bill("Desert Ink", None, "DI-6", "50", "2.5", None))).await;
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let (b1, b2, b3) = (id(&b1), id(&b2), id(&b3));
    // Each bill is linked to its supplier's profile when saved: by hand (a chosen profile must be that supplier's),
    // from a scanned document (here the PDF the supplier sent in its portal) or an import (an id in the file aside).
    let linked =
        async |ceo: &mut Browser, e: &str| ceo.ok("GET", &format!("{exp}/{e}"), None).await["supplier_id"].clone();
    assert_eq!(
        (linked(&mut ceo, &b1).await, linked(&mut ceo, &b2).await, linked(&mut ceo, &b3).await),
        (json!(gulf_id), json!(ink_id), nobank["id"].clone())
    );
    let mut chosen = bill("Desert Ink", None, "DI-8", "10", "0.5", Some(day(5)));
    chosen["supplier_id"] = json!(gulf_id);
    let (status, err) = ceo.call("POST", &exp, Some(chosen)).await;
    assert_eq!((status, err["fields"]["supplier_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let scanned = bill("Gulf Paper Trading LLC", Some("100123456700003"), "GP-PDF", "10", "0.5", Some(day(10)));
    let convert = format!("{base}/documents/{}/convert", doc["id"].as_str().unwrap());
    let from_pdf = ceo.ok("POST", &convert, Some(json!({ "expense": scanned }))).await["expense"].clone();
    assert_eq!(from_pdf["supplier_id"], gulf_id.as_str());
    let mut row = bill("Desert Ink", None, "DI-IMP", "10", "0.5", Some(day(5)));
    row["supplier_id"] = json!(gulf_id);
    ceo.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": [row] }))).await;
    let all = ceo.ok("GET", &exp, None).await;
    let imported = all.as_array().unwrap().iter().find(|e| e["document_number"] == "DI-IMP").unwrap().clone();
    assert_eq!(imported["supplier_id"], ink_id.as_str());
    for e in [id(&from_pdf), id(&imported)] {
        ceo.ok("DELETE", &format!("{exp}/{e}"), None).await;
    }

    // --- Settings: the owner sets the amount above which a second member approves --------------------
    let settings = format!("{base}/payment-batches/settings");
    let (status, _) = adm.call("PUT", &settings, Some(json!({ "approval_threshold_aed": "1000" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only the owner sets the approval amount");
    let mut csv = ceo.ok("GET", &settings, None).await["csv"].clone();
    csv["delimiter"] = json!(";");
    csv["columns"].as_array_mut().unwrap().push(json!({ "header": "Purpose", "field": "fixed", "value": "SUP" }));
    let (status, err) = adm.call("PUT", &settings, Some(json!({ "csv": { "delimiter": "x", "columns": [] } }))).await;
    assert_eq!((status, err["fields"]["csv.delimiter"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    adm.ok("PUT", &settings, Some(json!({ "csv": csv }))).await;
    let s = ceo.ok("PUT", &settings, Some(json!({ "approval_threshold_aed": "1000", "csv": csv }))).await;
    assert_eq!(s["approval_threshold_aed"], "1000");

    // --- Bank and card accounts ----------------------------------------------------------------------
    let bank = format!("{base}/bank");
    let main = ceo
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current", "iban": "AE950210000000693123456", "bic": "NBADAEAA", "opening_balance": "50000" })))
        .await;
    let main_id = id(&main);
    assert_eq!((main["kind"].as_str(), main["ledger_code"].as_str()), (Some("bank"), Some("1010")));
    let card =
        ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Visa Business", "kind": "card" }))).await;
    let card_id = id(&card);
    assert_eq!((card["kind"].as_str(), card["ledger_code"].as_str()), (Some("card"), Some("2020")));
    let (status, err) =
        ceo.call("PUT", &format!("{bank}/accounts/{card_id}"), Some(json!({ "name": "Visa", "kind": "bank" }))).await;
    assert_eq!((status, err["fields"]["kind"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("locked")));

    // --- Bills to pay, batches and maker-checker -----------------------------------------------------
    let due =
        ceo.ok("GET", &format!("{base}/payment-batches/bills?account_id={main_id}&due_by={}", day(30)), None).await;
    let row =
        |id: &str| due["bills"].as_array().unwrap().iter().find(|b| b["id"] == id).cloned().unwrap_or(Value::Null);
    assert_eq!(
        (row(&b1)["state"].as_str(), row(&b1)["ready"].as_bool(), row(&b1)["amount"].as_str()),
        (Some("unpaid"), Some(true), Some("1050.00"))
    );
    assert_eq!(row(&b3)["ready"], false, "no bank details on file");
    assert_eq!(row(&id(&paid)), Value::Null, "paid when bought");
    let (status, _) = ceo.call("GET", &format!("{base}/payment-batches/bills?account_id={card_id}"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "a credit card pays no suppliers by file");
    let batches = format!("{base}/payment-batches");
    let (status, err) = ceo
        .call(
            "POST",
            &batches,
            Some(json!({ "account_id": main_id, "expense_ids": [b1, b3], "execution_date": day(1) })),
        )
        .await;
    assert_eq!((status, err["fields"]["expense_ids.1"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("no_iban")));
    let batch = ceo
        .ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [b1, b2], "execution_date": day(1) })))
        .await;
    let batch_id = id(&batch);
    assert_eq!(
        (batch["number"].as_str(), batch["status"].as_str(), batch["total"].as_str()),
        (Some("PAY-00001"), Some("pending"), Some("1260.00"))
    );
    let (status, err) = ceo
        .call("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [b2], "execution_date": day(1) })))
        .await;
    assert_eq!((status, err["fields"]["expense_ids.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("in_batch")));
    let file = |format: &str| format!("{batches}/{batch_id}/file?format={format}");
    assert_eq!(ceo.call("GET", &file("pain001"), None).await.0, StatusCode::CONFLICT, "no file before the approval");
    let (status, err) = ceo.call("POST", &format!("{batches}/{batch_id}/approve"), None).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("own_batch")),
        "the maker is not the checker"
    );
    let approved = adm.ok("POST", &format!("{batches}/{batch_id}/approve"), None).await;
    assert_eq!((approved["status"].as_str(), approved["approved_by_name"].as_str()), (Some("approved"), Some("Omar")));
    // At or below the owner's amount a batch needs no second member.
    let mut nb = nobank.clone();
    nb["iban"] = json!("AE070331234567890123456");
    adm.ok("PUT", &format!("{sup}/{}", id(&nobank)), Some(nb)).await;
    let small = adm.ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [b3] }))).await;
    assert_eq!((small["status"].as_str(), small["total_aed"].as_str()), (Some("approved"), Some("105.00")));

    // --- Files ---------------------------------------------------------------------------------------
    // Its copy cannot be kept in the archive: no file leaves, and nothing records one downloaded.
    let fail = format!("fail_archive_{run}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION {fail}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.company_id = '{cid}' THEN RAISE EXCEPTION 'storage down'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER {fail} BEFORE INSERT ON files FOR EACH ROW EXECUTE FUNCTION {fail}();"
    )))
    .execute(&db)
    .await
    .unwrap();
    let status = ceo.call("GET", &file("pain001"), None).await.0;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP TRIGGER {fail} ON files; DROP FUNCTION {fail}();")))
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(ceo.ok("GET", &format!("{batches}/{batch_id}"), None).await["file_at"], Value::Null);
    let (status, xml) = ceo.call("GET", &file("pain001"), None).await;
    assert_eq!(status, StatusCode::OK);
    let xml = xml.as_str().unwrap().to_string();
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let text =
        |name: &str| doc.descendants().filter(|n| n.has_tag_name(name)).filter_map(|n| n.text()).collect::<Vec<_>>();
    assert_eq!(doc.root_element().tag_name().namespace(), Some("urn:iso:std:iso:20022:tech:xsd:pain.001.001.03"));
    assert_eq!(text("CtrlSum"), ["1260.00", "1260.00"]);
    assert_eq!(text("IBAN"), ["AE950210000000693123456", "AE580260001015333439201", "AE580260001015333439201"]);
    assert_eq!(text("TwnNm"), ["Dubai", "Sharjah"]);
    assert_eq!(text("BIC"), ["NBADAEAA", "EBILAEAD"]);
    assert_eq!(text("Ustrd"), ["GP-9", "DI-7"]);
    assert_eq!(text("EndToEndId"), ["PAY-00001-1", "PAY-00001-2"]);
    let (status, csv) = ceo.call("GET", &file("csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    let csv = csv.as_str().unwrap().to_string();
    assert!(
        csv.contains("\"Gulf Paper Trading LLC\";\"AE580260001015333439201\";\"EBILAEAD\";\"1050.00\";\"AED\""),
        "{csv}"
    );
    assert!(csv.trim_end().ends_with("\"SUP\""), "{csv}");

    // --- Sent: payment in progress, remittance advice, the supplier's page ---------------------------
    ceo.ok("POST", &format!("{batches}/{batch_id}/mark-sent"), None).await;
    for _ in 0..2 {
        ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    }
    let mut ran = Vec::new();
    for r in &rules {
        let runs = ceo.ok("GET", &format!("{base}/automation-rules/{r}"), None).await["runs"].clone();
        ran.push(runs.as_array().unwrap().iter().filter(|x| x["status"] == "ok").count());
    }
    assert_eq!(
        ran,
        [1, 2, 1],
        "PO acknowledged; the big batch approved by the checker, the small one when made; one sent"
    );
    let alerts = ceo.ok("GET", &format!("{base}/notifications"), None).await["alerts"].clone();
    assert!(alerts.as_array().unwrap().iter().any(|a| a["text"] == "PAY-00001 sent"), "{alerts}");
    let detail = ceo.ok("GET", &format!("{sup}/{gulf_id}"), None).await;
    let state =
        |d: &Value, id: &str| d["bills"].as_array().unwrap().iter().find(|b| b["id"] == id).unwrap()["state"].clone();
    assert_eq!(state(&detail, &b1), "in_progress");
    let r = ceo.ok("POST", &format!("{batches}/{batch_id}/email"), Some(json!({ "language": "en" }))).await;
    assert_eq!((r["sent"].as_u64(), r["skipped"].as_u64()), (Some(2), Some(0)));
    let mail = wait_mail(&inbox, "(reference PAY-00001-1)").await;
    assert!(mail.contains("GP-9") && !mail.contains("DI-7"), "each supplier its own bills: {mail}");
    let (_, page, _) = view(&app, &g).await;
    let page = page.unwrap();
    assert_eq!(page["remittances"][0]["amount"], "1050.00");
    assert_eq!(page["remittances"].as_array().unwrap().len(), 1, "only its own transfer");
    let gp9 = page["bills"].as_array().unwrap().iter().find(|b| b["number"] == "GP-9").unwrap();
    assert_eq!(gp9["state"], "in_progress");

    // --- The bank pays the batch as one debit: matching it pays each bill from that account ---------
    let statement = format!("Date,Description,Amount\n{},BULK PAYMENT PAY-00001,-1260.00\n", day(1));
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{main_id}/import"),
        Some(json!({ "content": statement, "filename": "s.csv" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={main_id}"), None).await;
    let line = lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == "-1260.00").unwrap();
    let line_id = id(line);
    let sugg = ceo.ok("GET", &format!("{bank}/transactions/{line_id}/suggestions"), None).await;
    assert_eq!(
        (sugg[0]["kind"].as_str(), sugg[0]["id"].as_str(), sugg[0]["confidence"].as_str()),
        (Some("batch"), Some(batch_id.as_str()), Some("high"))
    );
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{bank}/transactions/{line_id}/match"),
            Some(json!({ "links": [{ "kind": "expense", "id": b1 }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("bill_amount_mismatch"))
    );
    let matched = ceo
        .ok(
            "POST",
            &format!("{bank}/transactions/{line_id}/match"),
            Some(json!({ "links": [{ "kind": "batch", "id": batch_id }] })),
        )
        .await;
    assert_eq!(matched["links"].as_array().unwrap().len(), 2);
    let paid_batch = ceo.ok("GET", &format!("{batches}/{batch_id}"), None).await;
    assert_eq!(paid_batch["status"], "paid");
    let e1 = ceo.ok("GET", &format!("{exp}/{b1}"), None).await;
    assert_eq!((e1["paid_at"].as_str(), e1["paid_account"].as_str()), (Some(day(1).as_str()), Some("1010")));
    let bs = ceo.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of={}", day(2)), None).await;
    assert_eq!(
        amount(&bs["liabilities"], "2000"),
        Decimal::new(115500, 2),
        "the incoming invoice (1050) and the unpaid No Bank Co bill (105) are still owed"
    );
    assert_eq!(state(&ceo.ok("GET", &format!("{sup}/{gulf_id}"), None).await, &b1), "paid");
    ceo.ok("POST", &portal, Some(json!({}))).await;
    let paid_page = view(&app, &g).await.1.unwrap();
    let paid_gp9 = paid_page["bills"].as_array().unwrap().iter().find(|b| b["id"] == b1).unwrap();
    assert_eq!(paid_gp9["state"], "paid");
    assert_eq!(paid_gp9["original_amount"], "1050.00");
    assert_eq!(paid_gp9["outstanding"], "0.00");
    assert_eq!(paid_page["remittances"].as_array().unwrap().len(), 1);
    assert_eq!(paid_page["payments"], json!([]), "told once, by its remittance advice");
    assert_eq!(gp9["outstanding"], "1050.00");
    assert_eq!(ceo.call("POST", &format!("{batches}/{batch_id}/cancel"), None).await.0, StatusCode::CONFLICT);
    // Undoing the match takes each bill's payment back: owed again, due when planned; the batch is sent again.
    ceo.ok("POST", &format!("{bank}/transactions/{line_id}/reset"), None).await;
    let e1 = ceo.ok("GET", &format!("{exp}/{b1}"), None).await;
    assert_eq!((e1["paid_at"].as_str(), e1["paid_account"].as_str()), (None, None));
    assert_eq!((e1["due_date"].as_str(), e1["open_balance"].as_str()), (Some(day(10).as_str()), Some("1050.00")));
    assert_eq!(ceo.ok("GET", &format!("{batches}/{batch_id}"), None).await["status"], "sent");
    ceo.ok(
        "POST",
        &format!("{bank}/transactions/{line_id}/match"),
        Some(json!({ "links": [{ "kind": "batch", "id": batch_id }] })),
    )
    .await;
    assert_eq!(ceo.ok("GET", &format!("{batches}/{batch_id}"), None).await["status"], "paid");

    // --- Credit card: OFX import, purchases on the card's liability code, paid from the bank -------
    let ofx = format!(
        "OFXHEADER:100\nDATA:OFXSGML\n\n<OFX><CREDITCARDMSGSRSV1><CCSTMTTRNRS><CCSTMTRS><CURDEF>AED<BANKTRANLIST>\
         <STMTTRN><TRNTYPE>DEBIT<DTPOSTED>{d}<TRNAMT>-210.00<FITID>V1<NAME>ADNOC<MEMO>FUEL</STMTTRN>\
         <STMTTRN><TRNTYPE>CREDIT<DTPOSTED>{d}<TRNAMT>210.00<FITID>V2<NAME>PAYMENT THANK YOU</STMTTRN>\
         </BANKTRANLIST></CCSTMTRS></CCSTMTTRNRS></CREDITCARDMSGSRSV1></OFX>",
        d = day(0).replace('-', "")
    );
    let r = ceo
        .ok(
            "POST",
            &format!("{bank}/accounts/{card_id}/import"),
            Some(json!({ "content": ofx, "filename": "visa.ofx" })),
        )
        .await;
    assert_eq!(r["imported"], 2);
    let card_lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={card_id}"), None).await;
    let card_line =
        |amount: &str| id(card_lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == amount).unwrap());
    let fuel = ceo
        .ok(
            "POST",
            &format!("{bank}/transactions/{}/expense", card_line("-210.00")),
            Some(json!({ "date": day(0), "supplier_name": "ADNOC", "description": "Fuel", "category": "vehicles", "currency": "AED",
                         "net_amount": "200", "vat_amount": "10", "treatment": "standard" })),
        )
        .await;
    assert_eq!(fuel["expense"]["paid_account"], "2020", "bought on the card");
    // The card payment: money out of the bank to the card, money in on the card from the bank.
    let pay = format!("Date,Description,Amount\n{},VISA CARD PAYMENT,-210.00\n", day(0));
    ceo.ok("POST", &format!("{bank}/accounts/{main_id}/import"), Some(json!({ "content": pay, "filename": "s2.csv" })))
        .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={main_id}"), None).await;
    let out_line = id(lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == "-210.00").unwrap());
    ceo.ok("POST", &format!("{bank}/transactions/{out_line}/categorise"), Some(json!({ "account": "2020" }))).await;
    ceo.ok(
        "POST",
        &format!("{bank}/transactions/{}/categorise", card_line("210.00")),
        Some(json!({ "account": "1010" })),
    )
    .await;
    let bs = ceo.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of={}", day(40)), None).await;
    assert_eq!(amount(&bs["liabilities"], "2020"), Decimal::ZERO, "the card is paid off");
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={}", day(40)), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"]);
    let chart = ceo.ok("GET", &format!("{base}/ledger/accounts"), None).await;
    let visa = chart["accounts"]
        .as_array()
        .or(chart.as_array())
        .unwrap()
        .iter()
        .find(|a| a["code"] == "2020")
        .cloned()
        .unwrap();
    assert_eq!(visa["type"], "liability", "{visa}");

    // --- Access: a member without purchases reaches neither suppliers nor payment batches -----------
    let list = ceo.ok("GET", &format!("{base}/members"), None).await;
    let omar = list["members"].as_array().unwrap().iter().find(|m| m["name"] == "Omar").unwrap()["user_id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("PUT", &format!("{base}/members/{omar}/access"), Some(json!({ "access": { "purchases": "none" } }))).await;
    for path in [sup.clone(), batches.clone(), format!("{sup}/{gulf_id}/portal")] {
        let (status, err) = adm.call("GET", &path, None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")), "{path}");
    }
    ceo.ok("PUT", &format!("{base}/members/{omar}/access"), Some(json!({ "access": { "bank": "none" } }))).await;
    assert_eq!(adm.call("GET", &batches, None).await.0, StatusCode::FORBIDDEN, "payment batches show bank accounts");
    assert_eq!(adm.call("GET", &sup, None).await.0, StatusCode::OK);

    // --- Revocation and expiry ---------------------------------------------------------------------
    assert_eq!(ceo.call("DELETE", &portal, None).await.0, StatusCode::NO_CONTENT);
    let (status, err) = public(&app, &g, "GET", "", None, &g.proof).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::GONE, Some("portal_gone")));
    let (status, _) =
        public(&app, &g, "POST", "/invoices", Some(send(&po2_id, "a.pdf", data_url("application/pdf", pdf))), &g.proof)
            .await;
    assert_eq!(status, StatusCode::GONE, "a revoked link takes nothing");
    sqlx::query("UPDATE supplier_portals SET expires_at = now() - interval '1 minute' WHERE id = $1::uuid")
        .bind(&ink_link.id)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(public(&app, &ink_link, "GET", "", None, &ink_link.proof).await.0, StatusCode::GONE);
    let fresh = ceo.ok("POST", &format!("{sup}/{ink_id}/portal"), Some(json!({}))).await;
    assert_ne!(link(fresh["url"].as_str().unwrap()).id, ink_link.id, "a new link has a new address");

    // Audit entries name ids only.
    let actions: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, details::text FROM audit_log WHERE company_id = $1::uuid AND (action LIKE 'supplier%' OR action LIKE 'payment_batch%')",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    for needle in [
        "supplier_portal.order_answered",
        "supplier_portal.invoice_uploaded",
        "payment_batch.approved",
        "payment_batch.exported",
        "payment_batch.paid",
    ] {
        assert!(actions.iter().any(|(a, _)| a == needle), "{needle}");
    }
    let said = actions.iter().flat_map(|(_, d)| d.split('"')).filter(|x| x.parse::<uuid::Uuid>().is_err());
    let told: Vec<&str> = said.filter(|x| ["AE58", "1050", "Gulf"].iter().any(|t| x.contains(t))).collect();
    assert!(told.is_empty(), "{actions:?}");
}

async fn member(app: &axum::Router, owner: &mut Browser, base: &str, role: &str, run: &str) -> Browser {
    let email = format!("{role}-{run}@falcon.ae");
    let invite = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register(role, &email, "correct horse battery staple").await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    b
}

/// The ways around the anti-fraud and reconciliation guards of supplier payments, each refused: bank details
/// replaced by deleting a profile, the approval amount dodged with an account's rate, a batch exported or matched
/// after its bills changed, a cancel racing a bank match, card lines posted to the bank; plus the tab separator
/// and the supplier portal's stale lists.
#[tokio::test]
async fn supplier_payment_guards() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("guards-{run}@falcon.ae"), "correct horse battery staple").await;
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
    let mut adm = member(&app, &mut ceo, &base, "admin", &run).await;
    let mut acc = member(&app, &mut ceo, &base, "accountant", &run).await;
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let (gulf_name, gulf_trn) = ("Gulf Paper Trading LLC", "100123456700003");

    // --- Bank details on file stay an admin's decision, whatever the way round ----------------------
    let sup = format!("{base}/suppliers");
    let old = id(&acc.ok("POST", &sup, Some(json!({ "name": "Old Stationers" }))).await);
    let gulf = acc
        .ok(
            "POST",
            &sup,
            Some(json!({ "name": gulf_name, "trn": gulf_trn, "iban": "AE580260001015333439201", "bic": "EBILAEAD" })),
        )
        .await;
    let gulf_id = id(&gulf);
    let ink = acc.ok("POST", &sup, Some(json!({ "name": "Desert Ink", "iban": "AE070331234567890123456" }))).await;
    let ink_id = id(&ink);
    assert_eq!(
        acc.call("DELETE", &format!("{sup}/{gulf_id}"), None).await.0,
        StatusCode::FORBIDDEN,
        "delete, add again"
    );
    for (field, other) in [("trn", json!("100222333400003")), ("trn", Value::Null), ("name", json!("Gulf Paper Old"))] {
        let mut renamed = gulf.clone();
        renamed[field] = other; // its bills would no longer find it: a new profile would take them
        assert_eq!(
            acc.call("PUT", &format!("{sup}/{gulf_id}"), Some(renamed)).await.0,
            StatusCode::FORBIDDEN,
            "{field}"
        );
    }
    // A newer profile fitting the same bills (by TRN where the older one fits by name) is never chosen for them.
    let evil = json!({ "name": "Desert Ink Trading", "trn": "100333444500003", "iban": "AE750350000000123456789" });
    acc.ok("POST", &sup, Some(evil)).await;
    let mut ink_mail = ink.clone();
    ink_mail["email"] = json!("ap@desertink.ae");
    acc.ok("PUT", &format!("{sup}/{ink_id}"), Some(ink_mail)).await; // other fields stay an accountant's

    // --- Accounts, bills and the owner's approval amount ---------------------------------------------
    let bank = format!("{base}/bank");
    let account = |name: &str, currency: &str, iban: &str| {
        let rate = if currency == "AED" { Value::Null } else { json!("3.6725") };
        json!({ "name": name, "currency": currency, "exchange_rate": rate, "iban": iban })
    };
    let main_id = id(&ceo
        .ok("POST", &format!("{bank}/accounts"), Some(account("Current", "AED", "AE950210000000693123456")))
        .await);
    let usd_id =
        id(&ceo.ok("POST", &format!("{bank}/accounts"), Some(account("USD", "USD", "AE930440000000987654321"))).await);
    let card = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Visa", "kind": "card" }))).await;
    let card_id = id(&card);
    assert_eq!(card["ledger_code"], "2020");
    let settings = format!("{base}/payment-batches/settings");
    ceo.ok("PUT", &settings, Some(json!({ "approval_threshold_aed": "1000" }))).await;
    let exp = format!("{base}/expenses");
    let bill = |supplier: &str, trn: Option<&str>, number: &str, currency: &str, net: &str, vat: &str| {
        let rate = if currency == "AED" { Value::Null } else { json!("3.6725") };
        json!({ "date": day(-3), "supplier_name": supplier, "supplier_trn": trn, "document_number": number, "description": "Supplies",
                "category": "office", "currency": currency, "exchange_rate": rate, "net_amount": net, "vat_amount": vat,
                "treatment": "standard", "paid_at": day(10), "payment_method": "bank_transfer" })
    };
    let ink_bill =
        id(&ceo.ok("POST", &exp, Some(bill("Desert Ink", Some("100333444500003"), "DI-1", "AED", "10", "0.5"))).await);
    let due_row = async |ceo: &mut Browser, bill: &str| {
        let due = ceo.ok("GET", &format!("{base}/payment-batches/bills?account_id={main_id}"), None).await;
        due["bills"].as_array().unwrap().iter().find(|b| b["id"] == bill).unwrap().clone()
    };
    let row = due_row(&mut ceo, &ink_bill).await;
    assert_eq!((&row["supplier_id"], &row["ready"]), (&Value::Null, &json!(false)), "both fit: none is chosen: {row}");
    let relink = format!("{exp}/{ink_bill}/supplier");
    assert_eq!(acc.call("PUT", &relink, Some(json!({ "supplier_id": ink_id }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(adm.ok("PUT", &relink, Some(json!({ "supplier_id": ink_id }))).await["supplier_id"], ink_id.as_str());
    assert_eq!(due_row(&mut ceo, &ink_bill).await["iban"], "AE070331234567890123456", "an admin chose");
    // An older profile without bank details renamed to fit Gulf Paper's bill by name, then given an IBAN: the bill
    // stays linked to Gulf Paper's profile.
    let gp = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper LLC", Some(gulf_trn), "GP-0", "AED", "10", "0.5"))).await);
    acc.ok("PUT", &format!("{sup}/{old}"), Some(json!({ "name": "Gulf Paper LLC" }))).await;
    acc.ok(
        "PUT",
        &format!("{sup}/{old}"),
        Some(json!({ "name": "Gulf Paper LLC", "iban": "AE750350000000123456789" })),
    )
    .await;
    let due = ceo.ok("GET", &format!("{base}/payment-batches/bills?account_id={main_id}"), None).await;
    let row = due["bills"].as_array().unwrap().iter().find(|b| b["id"] == gp.as_str()).unwrap().clone();
    assert_eq!(
        (row["supplier_id"].as_str(), row["iban"].as_str()),
        (Some(gulf_id.as_str()), Some("AE580260001015333439201"))
    );
    ceo.ok("DELETE", &format!("{exp}/{gp}"), None).await;
    ceo.ok("DELETE", &format!("{sup}/{old}"), None).await;
    // One supplier's profiles: a bill is paid to the profile it was linked to when saved, whatever is done to the
    // profiles since and by whom: another TRN or name, a profile of its name with another TRN, a save racing
    // another (the supplier lease), a deletion (refused while it is open). Only an admin links it elsewhere.
    let alpha = |trn: &str, iban: Option<&str>| json!({ "name": "Alpha Paper", "trn": trn, "iban": iban });
    let (own, theirs) = ("AE070331234567890123456", "AE750350000000123456789");
    let first = id(&acc.ok("POST", &sup, Some(alpha("100444555600003", None))).await);
    let same = acc.ok("POST", &sup, Some(alpha("100444555600003", Some(theirs)))).await;
    assert_eq!((id(&same), &same["iban"]), (first.clone(), &Value::Null), "the same TRN is the same profile");
    let ap = id(&ceo.ok("POST", &exp, Some(bill("Alpha Paper", None, "AP-1", "AED", "10", "0.5"))).await);
    assert_eq!(ceo.ok("GET", &format!("{exp}/{ap}"), None).await["supplier_id"], first.as_str(), "linked when saved");
    let payee = async |ceo: &mut Browser| due_row(ceo, &ap).await["supplier_id"].as_str().map(str::to_string);
    let url = format!("{sup}/{first}");
    let newer = id(&acc.ok("POST", &sup, Some(alpha("100444555800003", Some(theirs)))).await);
    acc.ok("PUT", &url, Some(alpha("100444555900003", None))).await;
    acc.ok("PUT", &url, Some(json!({ "name": "Alpha Paper Mills", "trn": "100444555900003" }))).await;
    acc.ok("PUT", &url, Some(json!({ "name": "Alpha Paper Mills", "trn": Value::Null }))).await;
    assert_eq!(payee(&mut ceo).await.as_deref(), Some(first.as_str()), "renamed and re-identified: still its bill");
    // Saves race: two at once never both run (one is told to retry); the bill stays where it was either way.
    let (mut acc2, mut adm2) = (acc.clone(), adm.clone());
    let (a, b) = tokio::join!(
        acc2.call("POST", &sup, Some(alpha("100444555700003", Some(theirs)))),
        adm2.call("PUT", &url, Some(json!({ "name": "Alpha Paper", "trn": "100444555600003", "iban": own })))
    );
    assert!(a.0.is_success() || a.1["error"] == "conflict", "{a:?}");
    assert!(b.0.is_success() || b.1["error"] == "conflict", "{b:?}");
    let lease = format!("suppliers:{cid}");
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(&lease)
    .execute(&db)
    .await
    .unwrap();
    for (method, path, body) in [
        ("PUT", url.clone(), Some(alpha("100444555600003", Some(own)))),
        ("DELETE", url.clone(), None),
        ("POST", sup.clone(), Some(alpha("100444555500003", Some(theirs)))),
    ] {
        let r = adm.call(method, &path, body).await;
        assert_eq!(
            (r.0, r.1["error"].as_str()),
            (StatusCode::CONFLICT, Some("conflict")),
            "{method} waits for the save"
        );
    }
    sqlx::query("DELETE FROM job_leases WHERE key = $1").bind(&lease).execute(&db).await.unwrap();
    adm.ok("PUT", &url, Some(alpha("100444555600003", Some(own)))).await;
    assert_eq!(payee(&mut ceo).await.as_deref(), Some(first.as_str()));
    assert_eq!(due_row(&mut ceo, &ap).await["iban"], own);
    let refused = |r: (StatusCode, Value)| {
        assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("supplier_bills")), "{r:?}")
    };
    refused(ceo.call("DELETE", &url, None).await);
    // Another profile's identity is taken, also where the edited one is older and fits it by name.
    let taken = |r: (StatusCode, Value)| {
        assert_eq!((r.0, r.1["fields"]["name"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("taken")), "{r:?}")
    };
    taken(adm.call("PUT", &url, Some(alpha("100444555800003", Some(own)))).await);
    let plain = id(&acc.ok("POST", &sup, Some(json!({ "name": "Beta Paper" }))).await);
    acc.ok("POST", &sup, Some(json!({ "name": "Beta Trading", "trn": "100555666700003" }))).await;
    taken(
        acc.call("PUT", &format!("{sup}/{plain}"), Some(json!({ "name": "Beta Paper", "trn": "100555666700003" })))
            .await,
    );
    ceo.ok("DELETE", &format!("{sup}/{plain}"), None).await;
    // An admin moves the bill (audited with both profiles); then the profile can go.
    let relink = format!("{exp}/{ap}/supplier");
    let r = adm.call("PUT", &relink, Some(json!({ "supplier_id": uuid::Uuid::now_v7() }))).await;
    assert_eq!((r.0, r.1["fields"]["supplier_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    assert_eq!(acc.call("PUT", &relink, Some(json!({ "supplier_id": newer }))).await.0, StatusCode::FORBIDDEN);
    adm.ok("PUT", &relink, Some(json!({ "supplier_id": newer }))).await;
    assert_eq!(payee(&mut ceo).await.as_deref(), Some(newer.as_str()));
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let moved = audit.as_array().unwrap().iter().find(|a| a["action"] == "expense.supplier_changed").unwrap().clone();
    assert_eq!(
        (&moved["details"]["expense_id"], &moved["details"]["from"], &moved["details"]["to"]),
        (&json!(ap), &json!(first), &json!(newer))
    );
    ceo.ok("DELETE", &url, None).await;
    ceo.ok("DELETE", &format!("{exp}/{ap}"), None).await;
    ceo.ok("DELETE", &format!("{sup}/{newer}"), None).await;
    // A bill saved while its supplier had no profile, or before links: linked once, the first time it is needed (a
    // profile saved, the bills to pay), to the one profile that fits it then, and audited; later profiles of its
    // name, or a rename, leave it there.
    let zeta = |trn: &str| json!({ "name": "Zeta Supplies", "trn": trn });
    let zb = id(&ceo.ok("POST", &exp, Some(bill("Zeta Supplies", None, "Z-1", "AED", "10", "0.5"))).await);
    assert_eq!(ceo.ok("GET", &format!("{exp}/{zb}"), None).await["supplier_id"], Value::Null);
    let z1 = id(&acc.ok("POST", &sup, Some(zeta("100666777800003"))).await);
    acc.ok("POST", &sup, Some(zeta("100666777900003"))).await;
    acc.ok("PUT", &format!("{sup}/{z1}"), Some(json!({ "name": "Zeta Old", "trn": "100666777800003" }))).await;
    assert_eq!(due_row(&mut ceo, &zb).await["supplier_id"], z1.as_str());
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let linked = audit.as_array().unwrap().iter().find(|a| a["action"] == "expense.supplier_linked").unwrap().clone();
    assert_eq!((&linked["details"]["expense_id"], &linked["details"]["supplier_id"]), (&json!(zb), &json!(z1)));
    ceo.ok("DELETE", &format!("{exp}/{zb}"), None).await;

    // --- The approval amount is in AED at the bills' own rates, not the account's editable one ------
    let batches = format!("{base}/payment-batches");
    let usd_bill =
        id(&ceo.ok("POST", &exp, Some(bill(gulf_name, Some(gulf_trn), "GP-USD", "USD", "1000", "50"))).await);
    let mut cheap = account("USD", "USD", "AE930440000000987654321");
    cheap["exchange_rate"] = json!("0.000001");
    acc.ok("PUT", &format!("{bank}/accounts/{usd_id}"), Some(cheap)).await;
    let b = acc.ok("POST", &batches, Some(json!({ "account_id": usd_id, "expense_ids": [usd_bill] }))).await;
    assert_eq!(b["status"], "pending", "USD 1,050 is above AED 1,000 whatever the account's rate says: {b}");

    // --- Before the file: the bill's supplier and the profile's bank details are still the batch's ----
    let g1 = id(&ceo.ok("POST", &exp, Some(bill(gulf_name, Some(gulf_trn), "GP-1", "AED", "100", "5"))).await);
    let small = acc.ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [g1] }))).await;
    assert_eq!(small["status"], "approved");
    let small_id = id(&small);
    let file = format!("{batches}/{small_id}/file?format=pain001");
    // Moved to another supplier for the same amount: the file would pay Gulf Paper's account for it.
    ceo.ok("PUT", &format!("{exp}/{g1}"), Some(bill("Desert Ink", None, "GP-1", "AED", "100", "5"))).await;
    let (status, err) = acc.call("GET", &file, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("batch_changed")));
    let (status, _) = acc.call("POST", &format!("{batches}/{small_id}/mark-sent"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    ceo.ok("PUT", &format!("{exp}/{g1}"), Some(bill(gulf_name, Some(gulf_trn), "GP-1", "AED", "100", "5"))).await;
    assert_eq!(acc.call("GET", &file, None).await.0, StatusCode::OK);
    // New bank details on the profile (an admin's change): the batch made with the old ones is made again.
    let mut new_bank = gulf.clone();
    new_bank["iban"] = json!("AE110300000000555666777");
    adm.ok("PUT", &format!("{sup}/{gulf_id}"), Some(new_bank)).await;
    let (status, err) = acc.call("GET", &file, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("batch_changed")));
    acc.ok("POST", &format!("{batches}/{small_id}/cancel"), None).await;

    // --- The bank line pays what the batch froze: an edited or unapproved bill is not it ------------
    let g2 = id(&ceo.ok("POST", &exp, Some(bill(gulf_name, Some(gulf_trn), "GP-2", "AED", "200", "10"))).await);
    let paid_batch = acc.ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [g2] }))).await;
    let paid_id = id(&paid_batch);
    acc.ok("POST", &format!("{batches}/{paid_id}/mark-sent"), None).await;
    let statement =
        format!("Date,Description,Amount\n{},BULK {},-210.00\n", day(0), paid_batch["number"].as_str().unwrap());
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{main_id}/import"),
        Some(json!({ "content": statement, "filename": "s.csv" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={main_id}"), None).await;
    let line = id(&lines["items"][0]);
    let to_batch = json!({ "links": [{ "kind": "batch", "id": paid_id }] });
    let matching = format!("{bank}/transactions/{line}/match");
    acc.ok("PUT", &format!("{exp}/{g2}"), Some(bill(gulf_name, Some(gulf_trn), "GP-2", "AED", "300", "15"))).await;
    let (status, err) = acc.call("POST", &matching, Some(to_batch.clone())).await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bill_changed")));
    ceo.ok("PUT", &format!("{exp}/{g2}"), Some(bill(gulf_name, Some(gulf_trn), "GP-2", "AED", "200", "10"))).await;
    let saved = adm.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    let mut noted = bill(gulf_name, Some(gulf_trn), "GP-2", "AED", "200", "10");
    noted["notes"] = json!("Checked");
    assert_eq!(acc.ok("PUT", &format!("{exp}/{g2}"), Some(noted)).await["approval"], "pending");
    let (status, err) = acc.call("POST", &matching, Some(to_batch.clone())).await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bill_changed")));
    ceo.ok("POST", &format!("{exp}/{g2}/approve"), Some(json!({}))).await;
    adm.ok(
        "PUT",
        &format!("{base}/expense-approvals/settings"),
        Some(json!({ "enabled": false, "updated_at":saved["updated_at"] })),
    )
    .await;
    assert_eq!(acc.ok("POST", &matching, Some(to_batch)).await["status"], "matched");
    assert_eq!(ceo.ok("GET", &format!("{batches}/{paid_id}"), None).await["status"], "paid");

    // --- A cancel waits for a bank match of its bills in progress (the match's lease) ---------------
    let g3 = id(&ceo.ok("POST", &exp, Some(bill(gulf_name, Some(gulf_trn), "GP-3", "AED", "50", "2.5"))).await);
    let racing = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [g3] }))).await);
    let lease = format!("bank-doc:{g3}");
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(&lease)
    .execute(&db)
    .await
    .unwrap();
    let (status, err) = acc.call("POST", &format!("{batches}/{racing}/cancel"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")));
    sqlx::query("DELETE FROM job_leases WHERE key = $1").bind(&lease).execute(&db).await.unwrap();
    assert_eq!(acc.ok("POST", &format!("{batches}/{racing}/cancel"), None).await["status"], "cancelled");

    // --- Card lines: an expense matched to a purchase is paid from the card; money in is no customer's --
    let fuel = ceo
        .ok("POST", &exp, Some(json!({ "date": day(-1), "supplier_name": "ADNOC", "description": "Fuel", "category": "vehicles",
                                        "currency": "AED", "net_amount": "200", "vat_amount": "10", "treatment": "standard",
                                        "payment_method": "card" })))
        .await;
    let fuel_id = id(&fuel);
    let statement = format!("Date,Description,Amount\n{d},ADNOC FUEL,-210.00\n{d},REFUND,25.00\n", d = day(0));
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{card_id}/import"),
        Some(json!({ "content": statement, "filename": "v.csv" })),
    )
    .await;
    let card_lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={card_id}"), None).await;
    let card_line =
        |amount: &str| id(card_lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == amount).unwrap());
    let purchase = format!("{bank}/transactions/{}", card_line("-210.00"));
    acc.ok("POST", &format!("{purchase}/match"), Some(json!({ "links": [{ "kind": "expense", "id": fuel_id }] })))
        .await;
    assert_eq!(ceo.ok("GET", &format!("{exp}/{fuel_id}"), None).await["paid_account"], "2020");
    let bs = ceo.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of={}", day(1)), None).await;
    assert_eq!(amount(&bs["liabilities"], "2020"), Decimal::new(210, 0), "owed on the card, not paid from the bank");
    // Undoing it moves the expense's payment back to 1010 on its own date: not once that date's books are closed.
    let ledger_settings = format!("{base}/ledger/settings");
    ceo.ok("PUT", &ledger_settings, Some(json!({ "books_closed_until": day(-1) }))).await;
    let (status, err) = acc.call("POST", &format!("{purchase}/reset"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(ceo.ok("GET", &format!("{exp}/{fuel_id}"), None).await["paid_account"], "2020");
    let reopen = json!({ "books_closed_until": null, "reason": "Card statement matched by mistake" });
    ceo.ok("PUT", &ledger_settings, Some(reopen)).await;
    acc.ok("POST", &format!("{purchase}/reset"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{exp}/{fuel_id}"), None).await["paid_account"], Value::Null, "undone");
    let refund = format!("{bank}/transactions/{}", card_line("25.00"));
    let invoice = json!({ "links": [{ "kind": "invoice", "id": uuid::Uuid::now_v7() }] });
    let (status, err) = acc.call("POST", &format!("{refund}/match"), Some(invoice)).await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("card_money_in")));
    assert_eq!(acc.ok("GET", &format!("{refund}/suggestions"), None).await, json!([]));

    // --- A tab separator is kept (whitespace of the other texts is trimmed) ---------------------------
    let csv = json!({ "delimiter": "\t", "header": true, "columns": [
        { "header": "IBAN", "field": "creditor_iban" }, { "header": " Amount ", "field": "amount" }] });
    let saved = ceo.ok("PUT", &settings, Some(json!({ "approval_threshold_aed": "1000", "csv": csv }))).await;
    assert_eq!(
        (saved["csv"]["delimiter"].as_str(), saved["csv"]["columns"][1]["header"].as_str()),
        (Some("\t"), Some("Amount"))
    );
    assert_eq!(ceo.ok("GET", &settings, None).await["csv"]["delimiter"], "\t");
    let (_, body) = acc.call("GET", &format!("{batches}/{paid_id}/file?format=csv"), None).await;
    assert!(body.as_str().unwrap().starts_with("\"IBAN\"\t\"Amount\"\r\n"), "{body}");

    // --- Supplier portal: lists as of the last refresh are checked against the orders now ------------
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].clone();
    let rule = json!({ "name": "ack", "object": "purchase_order", "event": "acknowledged",
                       "actions": [{ "kind": "notify", "members": [me], "text": "{number} acknowledged" }] });
    let rule = id(&ceo.ok("POST", &format!("{base}/automation-rules"), Some(rule)).await);
    let pos = format!("{base}/purchase-orders");
    let mut po_ids = Vec::new();
    for _ in 0..3 {
        let po = json!({ "supplier": { "name": gulf_name, "trn": gulf_trn, "country": "AE" }, "issue_date": day(0), "currency": "AED",
                         "lines": [{ "description": "A4 paper, box", "quantity": "10", "unit_code": "C62", "unit_price": "10", "tax_category": "S" }] });
        let po = id(&ceo.ok("POST", &pos, Some(po)).await);
        ceo.ok("POST", &format!("{pos}/{po}/mark-sent"), None).await;
        po_ids.push(po);
    }
    let g = link(ceo.ok("POST", &format!("{sup}/{gulf_id}/portal"), Some(json!({}))).await["url"].as_str().unwrap());
    let (_, page, _) = view(&app, &g).await;
    let page = page.unwrap();
    let version = |po: &str| {
        page["orders"].as_array().unwrap().iter().find(|o| o["id"] == po).unwrap()["version"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let pdf = data_url("application/pdf", b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n");
    let upload = |po: &str| json!({ "po_id": po, "filename": "invoice.pdf", "file": pdf });
    ceo.ok("POST", &format!("{pos}/{}/cancel", po_ids[2]), None).await;
    let (status, err) = public(&app, &g, "POST", "/invoices", Some(upload(&po_ids[2])), &g.proof).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_closed")), "cancelled since");
    assert_eq!(ceo.call("DELETE", &format!("{pos}/{}", po_ids[2]), None).await.0, StatusCode::NO_CONTENT);
    let (status, err) = public(&app, &g, "POST", "/invoices", Some(upload(&po_ids[2])), &g.proof).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_closed")), "deleted since");
    // An answer is written once, however many requests apply it at once.
    let answer = |po: &str| json!({ "decision": "accepted", "version": version(po) });
    assert_eq!(
        public(&app, &g, "POST", &format!("/orders/{}", po_ids[0]), Some(answer(&po_ids[0])), &g.proof).await.0,
        StatusCode::OK
    );
    let (mut t1, mut t2, mut t3) = (ceo.clone(), ceo.clone(), ceo.clone());
    let _ = tokio::join!(
        t1.call("GET", &pos, None),
        t2.call("GET", &pos, None),
        t3.call("GET", &pos, None),
        ceo.call("GET", &pos, None)
    );
    for _ in 0..2 {
        ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    }
    let runs = ceo.ok("GET", &format!("{base}/automation-rules/{rule}"), None).await["runs"].clone();
    assert_eq!(runs.as_array().unwrap().iter().filter(|r| r["status"] == "ok").count(), 1, "{runs}");
    // Deleting the profile (an admin: it has bank details) keeps the answer not applied yet.
    assert_eq!(
        public(&app, &g, "POST", &format!("/orders/{}", po_ids[1]), Some(answer(&po_ids[1])), &g.proof).await.0,
        StatusCode::OK
    );
    // Not while open bills are paid to it.
    let r = adm.call("DELETE", &format!("{sup}/{gulf_id}"), None).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("supplier_bills")));
    acc.ok("POST", &format!("{batches}/{}/cancel", id(&b)), None).await;
    for bill in [&usd_bill, &g1, &g3] {
        ceo.ok("DELETE", &format!("{exp}/{bill}"), None).await;
    }
    assert_eq!(adm.call("DELETE", &format!("{sup}/{gulf_id}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ceo.ok("GET", &format!("{pos}/{}", po_ids[1]), None).await["supplier_ack"]["decision"], "accepted");
}

/// Bills saved before links (none on them) keep working: a payment batch made then still makes its file and is
/// still matched, paying the profile it froze, and they join their profile's history, paid ones too. An admin's
/// link survives an edit that only respells the name and goes only to a profile of the bill's supplier; a profile
/// deleted while a bill is being saved with it leaves the bill unlinked.
#[tokio::test]
async fn bills_from_before_links() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("prelink-{run}@falcon.ae"), "correct horse battery staple").await;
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
    let mut adm = member(&app, &mut ceo, &base, "admin", &run).await;
    let mut acc = member(&app, &mut ceo, &base, "accountant", &run).await;
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let (sup, exp, bank, batches) = (
        format!("{base}/suppliers"),
        format!("{base}/expenses"),
        format!("{base}/bank"),
        format!("{base}/payment-batches"),
    );
    let main = json!({ "name": "Current", "iban": "AE950210000000693123456" });
    let main_id = id(&ceo.ok("POST", &format!("{bank}/accounts"), Some(main)).await);
    // Two profiles of one name: a bill of that name without a TRN fits both, so none is chosen for it.
    let iota = |trn: &str, iban: &str| json!({ "name": "Iota Paper", "trn": trn, "iban": iban });
    let p1 = id(&acc.ok("POST", &sup, Some(iota("100777888900003", "AE070331234567890123456"))).await);
    let p2 = id(&acc.ok("POST", &sup, Some(iota("100777888800003", "AE750350000000123456789"))).await);
    let bill = |name: &str, number: &str| {
        json!({ "date": day(-3), "supplier_name": name, "document_number": number, "description": "Paper",
                "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard",
                "paid_at": day(10), "payment_method": "bank_transfer" })
    };
    let b1 = id(&ceo.ok("POST", &exp, Some(bill("Iota Paper", "IO-1"))).await);
    let relink = format!("{exp}/{b1}/supplier");
    // Not to another supplier's profile: the bill would be paid to someone else.
    let omega =
        id(&acc.ok("POST", &sup, Some(json!({ "name": "Omega Inks", "iban": "AE110300000000555666777" }))).await);
    let r = adm.call("PUT", &relink, Some(json!({ "supplier_id": omega }))).await;
    assert_eq!((r.0, r.1["fields"]["supplier_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    adm.ok("PUT", &relink, Some(json!({ "supplier_id": p1 }))).await;
    // Respelled (case, spaces, an invisible character): still the profile the admin chose.
    let respelled = ceo.ok("PUT", &format!("{exp}/{b1}"), Some(bill(" IOTA\u{200b}  paper", "IO-1"))).await;
    assert_eq!(respelled["supplier_id"], p1.as_str());
    let batch = acc.ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [b1] }))).await;
    let batch_id = id(&batch);
    // As if saved before links: no profile on the bill (renamed away and back, both profiles fit it again).
    let unlink = async |ceo: &mut Browser| {
        ceo.ok("PUT", &format!("{exp}/{b1}"), Some(bill("Iota Stationery", "IO-1"))).await;
        let back = ceo.ok("PUT", &format!("{exp}/{b1}"), Some(bill("Iota Paper", "IO-1"))).await;
        assert_eq!(back["supplier_id"], Value::Null);
    };
    unlink(&mut ceo).await;
    // Edited to fit both profiles before the file: the batch's profile is no longer the one it fits, so no file
    // pays it, and the batch (not sent) does not link it back to that profile on its own.
    let file = |b: &str| format!("{batches}/{b}/file?format=csv");
    let (status, err) = acc.call("GET", &file(&batch_id), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("batch_changed")));
    let due = acc.ok("GET", &format!("{batches}/bills?account_id={main_id}"), None).await;
    assert_eq!(
        due["bills"].as_array().unwrap().iter().find(|x| x["id"] == b1.as_str()).unwrap()["supplier_id"],
        Value::Null
    );
    adm.ok("PUT", &relink, Some(json!({ "supplier_id": p1 }))).await;
    // The batch froze its supplier and profile: the file pays that profile's account.
    let (status, csv) = acc.call("GET", &file(&batch_id), None).await;
    assert_eq!(status, StatusCode::OK, "{csv}");
    assert!(csv.as_str().unwrap().contains("AE070331234567890123456"), "{csv}");
    acc.ok("POST", &format!("{batches}/{batch_id}/mark-sent"), None).await;
    // Sent, the bank paid what the batch froze: matched by the supplier it recorded.
    unlink(&mut ceo).await;
    let pay = async |ceo: &mut Browser, acc: &mut Browser, batch: &Value| {
        let number = batch["number"].as_str().unwrap();
        let statement = format!("Date,Description,Amount\n{},BULK {number},-105.00\n", day(0));
        ceo.ok("POST", &format!("{bank}/accounts/{main_id}/import"), Some(json!({ "content": statement }))).await;
        let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={main_id}"), None).await;
        let line = lines["items"].as_array().unwrap().iter().find(|l| l["description"] == format!("BULK {number}"));
        let to_batch = json!({ "links": [{ "kind": "batch", "id": batch["id"] }] });
        let path = format!("{bank}/transactions/{}/match", id(line.unwrap()));
        assert_eq!(acc.ok("POST", &path, Some(to_batch)).await["status"], "matched");
        assert_eq!(ceo.ok("GET", &format!("{batches}/{}", id(batch)), None).await["status"], "paid");
    };
    pay(&mut ceo, &mut acc, &batch).await;
    // Paid, it is in the history of the profile the batch paid, not of the other one of its name.
    let bills_of = async |b: &mut Browser, p: &str| {
        let page = b.ok("GET", &format!("{sup}/{p}"), None).await;
        page["bills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| (id(x), x["state"].as_str().unwrap().to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(bills_of(&mut acc, &p1).await, [(b1.clone(), "paid".to_string())]);
    assert!(bills_of(&mut acc, &p2).await.is_empty());
    assert_eq!(ceo.ok("GET", &format!("{exp}/{b1}"), None).await["supplier_id"], p1.as_str());
    // A purchase paid in cash before its supplier had a profile joins the profile's history.
    let mut cash = bill("Kappa Stores", "K-1");
    cash["paid_at"] = json!(day(-3));
    cash["payment_method"] = json!("cash");
    let k1 = id(&ceo.ok("POST", &exp, Some(cash)).await);
    let kappa = id(&acc.ok("POST", &sup, Some(json!({ "name": "Kappa Stores" }))).await);
    assert_eq!(bills_of(&mut acc, &kappa).await, [(k1, "paid".to_string())]);

    // A bill from before links in a batch not sent yet, fitting only the batch's profile: the file pays it.
    let tau = |trn: &str, iban: Option<&str>| json!({ "name": "Tau Paper", "trn": trn, "iban": iban });
    let t1 = id(&acc.ok("POST", &sup, Some(tau("100777666500003", Some("AE070331234567890123456")))).await);
    let tb = id(&ceo.ok("POST", &exp, Some(bill("Tau Paper", "T-1"))).await);
    let tau_batch = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [tb] }))).await);
    let t2 = id(&acc.ok("POST", &sup, Some(tau("100777666400003", None))).await);
    ceo.ok("PUT", &format!("{exp}/{tb}"), Some(bill("Tau Stationery", "T-1"))).await;
    assert_eq!(ceo.ok("PUT", &format!("{exp}/{tb}"), Some(bill("Tau Paper", "T-1"))).await["supplier_id"], Value::Null);
    acc.ok("DELETE", &format!("{sup}/{t2}"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{exp}/{tb}"), None).await["supplier_id"], Value::Null);
    assert_eq!(acc.call("GET", &file(&tau_batch), None).await.0, StatusCode::OK);
    let _ = t1;

    // Paid by a batch to a profile deleted since (before links): its history waits for an admin rather than go to
    // another profile of that name (and its portal).
    let sigma = |trn: &str, iban: Option<&str>| json!({ "name": "Sigma Paper", "trn": trn, "iban": iban });
    let sa = id(&acc.ok("POST", &sup, Some(sigma("100777555400003", Some("AE070331234567890123456")))).await);
    let s1 = id(&ceo.ok("POST", &exp, Some(bill("Sigma Paper", "S-1"))).await);
    let sigma_batch = acc.ok("POST", &batches, Some(json!({ "account_id": main_id, "expense_ids": [s1] }))).await;
    acc.ok("POST", &format!("{batches}/{}/mark-sent", id(&sigma_batch)), None).await;
    let sb = id(&acc.ok("POST", &sup, Some(sigma("100777555300003", None))).await);
    ceo.ok("PUT", &format!("{exp}/{s1}"), Some(bill("Sigma Stationery", "S-1"))).await;
    assert_eq!(
        ceo.ok("PUT", &format!("{exp}/{s1}"), Some(bill("Sigma Paper", "S-1"))).await["supplier_id"],
        Value::Null
    );
    pay(&mut ceo, &mut acc, &sigma_batch).await;
    sqlx::query("DELETE FROM suppliers WHERE id = $1::uuid").bind(&sa).execute(&db).await.unwrap();
    assert!(bills_of(&mut acc, &sb).await.is_empty());
    assert_eq!(ceo.ok("GET", &format!("{exp}/{s1}"), None).await["supplier_id"], Value::Null);

    // Reopened (unpaid again) after its profile was deleted: the bill drops the link to a profile that is gone.
    let lambda = id(&acc.ok("POST", &sup, Some(json!({ "name": "Lambda Office" }))).await);
    let mut paid = bill("Lambda Office", "L-1");
    paid["paid_at"] = json!(day(-3));
    let l1 = id(&ceo.ok("POST", &exp, Some(paid)).await);
    acc.ok("DELETE", &format!("{sup}/{lambda}"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{exp}/{l1}"), None).await["supplier_id"], lambda.as_str(), "paid: kept");
    assert_eq!(
        ceo.ok("PUT", &format!("{exp}/{l1}"), Some(bill("Lambda Office", "L-1"))).await["supplier_id"],
        Value::Null
    );

    // A profile deleted while a bill is being saved with it: the save waits and leaves the bill unlinked.
    let rho = id(&acc.ok("POST", &sup, Some(json!({ "name": "Rho Office" }))).await);
    let mut deleting = db.begin().await.unwrap();
    sqlx::query("SELECT id FROM suppliers WHERE id = $1::uuid FOR UPDATE")
        .bind(&rho)
        .execute(&mut *deleting)
        .await
        .unwrap();
    let gone = rho.clone();
    let (saved, ()) = tokio::join!(ceo.call("POST", &exp, Some(bill("Rho Office", "R-1"))), async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        sqlx::query("DELETE FROM suppliers WHERE id = $1::uuid").bind(&gone).execute(&mut *deleting).await.unwrap();
        deleting.commit().await.unwrap();
    });
    assert_eq!((saved.0, &saved.1["supplier_id"]), (StatusCode::CREATED, &Value::Null), "{}", saved.1);
    // The same for a bulk import.
    let mu = id(&acc.ok("POST", &sup, Some(json!({ "name": "Mu Office" }))).await);
    let mut deleting = db.begin().await.unwrap();
    sqlx::query("SELECT id FROM suppliers WHERE id = $1::uuid FOR UPDATE")
        .bind(&mu)
        .execute(&mut *deleting)
        .await
        .unwrap();
    let rows = json!({ "rows": [bill("Mu Office", "MU-1"), bill("Rho Office", "R-2")] });
    let import = format!("{base}/import/expenses");
    let (imported, ()) = tokio::join!(ceo.call("POST", &import, Some(rows)), async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        sqlx::query("DELETE FROM suppliers WHERE id = $1::uuid").bind(&mu).execute(&mut *deleting).await.unwrap();
        deleting.commit().await.unwrap();
    });
    assert_eq!(imported.0, StatusCode::OK, "{}", imported.1);
    let all = ceo.ok("GET", &exp, None).await;
    let mu1 = all.as_array().unwrap().iter().find(|e| e["document_number"] == "MU-1").unwrap();
    assert_eq!(mu1["supplier_id"], Value::Null);
}

/// A supplier's open credit notes are set against its bills in a payment batch, oldest first, up to what is left to
/// pay (a larger one in part, the rest kept open: B010); the transfer and the bank file pay the rest. Transfers the
/// credit notes cover are settled when the batch is sent by credit applied on both sides (no money moves); their
/// bills are never matched to a bank line on their own (B009). Sending, cancelling and settling run in one
/// transaction under the batch's row lock, period lock included (B008).
#[tokio::test]
async fn batches_net_supplier_credit_notes() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("credits-{run}@falcon.ae"), "correct horse battery staple").await;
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
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let (sup, exp, bank, batches) = (
        format!("{base}/suppliers"),
        format!("{base}/expenses"),
        format!("{base}/bank"),
        format!("{base}/payment-batches"),
    );
    let main = json!({ "name": "Current", "iban": "AE950210000000693123456" });
    let main_id = id(&ceo.ok("POST", &format!("{bank}/accounts"), Some(main)).await);
    let profile = |name: &str, iban: &str| json!({ "name": name, "iban": iban });
    for (name, iban) in [
        ("Nu Paper", "AE070331234567890123456"),
        ("Xi Inks", "AE750350000000123456789"),
        ("Omicron Ltd", "AE110300000000555666777"),
        ("Pi Paper", "AE580260001015333439201"),
        ("Sigma Office", "AE930440000000987654321"),
    ] {
        ceo.ok("POST", &sup, Some(profile(name, iban))).await;
    }
    // Bills and credit notes to pay later (a credit note's money still to come back), due in ten days.
    let doc = |name: &str, number: &str, date: i64, net: &str, vat: &str, credit: bool, later: bool| {
        json!({ "date": day(date), "supplier_name": name, "document_number": number, "description": "Paper",
                "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
                "credit_note": credit, "paid_at": if later { Value::from(day(10)) } else { Value::Null },
                "payment_method": "bank_transfer" })
    };
    let add = async |ceo: &mut Browser, body: Value| id(&ceo.ok("POST", &exp, Some(body)).await);
    let b1 = add(&mut ceo, doc("Nu Paper", "NU-1", -10, "1000", "50", false, true)).await;
    let b2 = add(&mut ceo, doc("Nu Paper", "NU-2", -5, "500", "25", false, true)).await;
    let c1 = add(&mut ceo, doc("Nu Paper", "NU-C1", -20, "100", "5", true, true)).await;
    let c2 = add(&mut ceo, doc("Nu Paper", "NU-C2", -8, "200", "10", true, true)).await;
    let c3 = add(&mut ceo, doc("Nu Paper", "NU-C3", -6, "2000", "100", true, true)).await; // more than is left
    add(&mut ceo, doc("Nu Paper", "NU-C4", -7, "50", "2.5", true, false)).await; // refunded on its date already
    add(&mut ceo, doc("Xi Inks", "XI-C1", -9, "10", "0.5", true, true)).await; // another supplier's
    let sg = add(&mut ceo, doc("Sigma Office", "SG-1", -3, "500", "25", false, true)).await;
    let sg_c = add(&mut ceo, doc("Sigma Office", "SG-C1", -4, "100", "5", true, true)).await;
    let tb = async |ceo: &mut Browser, as_of: String| {
        let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
        let rows = tb["rows"].as_array().unwrap();
        let bal = |code: &str| {
            rows.iter().find(|r| r["code"] == code).map_or(Decimal::ZERO, |r| dec(&r["debit"]) - dec(&r["credit"]))
        };
        assert_eq!(rows.iter().map(|r| dec(&r["debit"]) - dec(&r["credit"])).sum::<Decimal>(), Decimal::ZERO, "{tb}");
        (bal("2000"), bal("1010"))
    };
    let state = async |ceo: &mut Browser, e: &str| {
        let e = ceo.ok("GET", &format!("{exp}/{e}"), None).await;
        (e["open_balance"].as_str().unwrap_or_default().to_string(), e["paid_at"].as_str().map(str::to_string))
    };
    let open = |amount: &str| (amount.to_string(), None);
    let settled = |on: i64| ("0.00".to_string(), Some(day(on)));
    // Open: bills 2,100 owed, credit notes 2,530.50 to come back; NU-C4 came back into the bank.
    let before = tb(&mut ceo, day(0)).await;
    assert_eq!(before, (Decimal::new(43050, 2), Decimal::new(5250, 2)));

    // The review step's preview works the batch out as it would be made, saving nothing: above an approval amount of
    // AED 1,000 the bills' 2,100 would need another member, the 420 left after the credit notes does not.
    let settings = format!("{batches}/settings");
    ceo.ok("PUT", &settings, Some(json!({ "approval_threshold_aed": "1000" }))).await;
    let asked = json!({ "account_id": main_id, "expense_ids": [b1, b2, sg] });
    let preview = ceo.ok("POST", &format!("{batches}?preview=true"), Some(asked.clone())).await;
    assert_eq!(
        (preview["status"].as_str(), preview["total"].as_str(), preview["credits"].as_str(), preview["bills"].as_u64()),
        (Some("approved"), Some("420.00"), Some("1680.00"), Some(3)),
        "{preview}"
    );
    assert_eq!(ceo.ok("GET", &batches, None).await["batches"], json!([]), "a preview saves nothing");
    ceo.ok("PUT", &settings, Some(json!({ "approval_threshold_aed": "400" }))).await;
    assert_eq!(ceo.ok("POST", &format!("{batches}?preview=true"), Some(asked)).await["status"], "pending");
    ceo.ok("PUT", &settings, Some(json!({ "approval_threshold_aed": null }))).await;

    // Made as reviewed only: a batch that works out to another total than the review showed (a bill paid in part or a
    // credit note added since) is refused, and nothing is saved.
    let reviewed = |total: &str| json!({ "account_id": main_id, "expense_ids": [b1, b2, sg], "total": total });
    let (status, err) = ceo.call("POST", &batches, Some(reviewed("2100.00"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("batch_changed")), "{err}");
    assert_eq!(ceo.ok("GET", &batches, None).await["batches"], json!([]));

    // NU-C1 and NU-C2 whole, then 1,260 of NU-C3's 2,100: Nu Paper's transfer is covered. Sigma pays 525 less 105.
    let batch = ceo.ok("POST", &batches, Some(reviewed("420.00"))).await;
    let batch_id = id(&batch);
    // A bill or credit note the batch holds takes no payment or credit beside it: the batch pays what it froze.
    let (status, err) =
        ceo.call("POST", &format!("{exp}/{sg}/payments"), Some(json!({ "date": day(0), "amount": "1" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("in_payment_batch")));
    let (status, err) =
        ceo.call("POST", &format!("{exp}/{sg}/apply-credit"), Some(json!({ "credit_note_id": sg_c }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("in_payment_batch")));
    let items: Vec<(String, String)> = batch["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["expense_id"].as_str().unwrap().to_string(), i["amount"].as_str().unwrap().to_string()))
        .collect();
    let item = |id: &str, amount: &str| (id.to_string(), amount.to_string());
    assert_eq!(
        items,
        [
            item(&b1, "1050.00"),
            item(&b2, "525.00"),
            item(&sg, "525.00"),
            item(&c1, "-105.00"),
            item(&c2, "-210.00"),
            item(&c3, "-1260.00"),
            item(&sg_c, "-105.00")
        ],
        "oldest first, the last credit in part"
    );
    assert_eq!(
        (batch["total"].as_str(), &batch["bills"], &batch["credit_notes"]),
        (Some("420.00"), &json!(3), &json!(4))
    );
    // The bank file pays Sigma's 420 only, as one transfer.
    let (_, csv) = ceo.call("GET", &format!("{batches}/{batch_id}/file?format=csv"), None).await;
    let csv = csv.as_str().unwrap().to_string();
    assert_eq!(csv.lines().count(), 2, "{csv}");
    assert!(csv.contains("\"420.00\"") && csv.contains("SG-1") && !csv.contains("NU-1"), "{csv}");
    let (_, xml) = ceo.call("GET", &format!("{batches}/{batch_id}/file?format=pain001"), None).await;
    assert!(xml.as_str().unwrap().contains("<NbOfTxs>1</NbOfTxs><CtrlSum>420.00</CtrlSum>"), "{xml}");
    // A credit note changed since is no longer what the batch sets off: no file until it is restored.
    ceo.ok("PUT", &format!("{exp}/{c1}"), Some(doc("Nu Paper", "NU-C1", -20, "90", "4.5", true, true))).await;
    let (status, err) = ceo.call("GET", &format!("{batches}/{batch_id}/file?format=csv"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("batch_changed")));
    ceo.ok("PUT", &format!("{exp}/{c1}"), Some(doc("Nu Paper", "NU-C1", -20, "100", "5", true, true))).await;

    // B009: before it is sent, a covered bill is not paid by a bank line of its own, nor suggested for one.
    let statement = format!("Date,Description,Amount\n{},NU PAPER NU-1,-1050.00\n", day(0));
    ceo.ok("POST", &format!("{bank}/accounts/{main_id}/import"), Some(json!({ "content": statement }))).await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={main_id}"), None).await;
    let lone = id(lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == "-1050.00").unwrap());
    let refused = async |ceo: &mut Browser, line: &str, links: Value, code: &str| {
        let (status, err) =
            ceo.call("POST", &format!("{bank}/transactions/{line}/match"), Some(json!({ "links": links }))).await;
        assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    };
    refused(&mut ceo, &lone, json!([{ "kind": "expense", "id": b1 }]), "batch_not_payable").await;
    let sugg = ceo.ok("GET", &format!("{bank}/transactions/{lone}/suggestions"), None).await;
    assert!(!sugg.as_array().unwrap().iter().any(|c| c["id"] == b1.as_str()), "{sugg}");

    // B008 (1): two tabs mark it sent at once: one wins, the other is told the batch changed; the set-off is once.
    let sent = format!("{batches}/{batch_id}/mark-sent");
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &sent, None), tab.call("POST", &sent, None));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    assert_eq!(ceo.ok("GET", &format!("{batches}/{batch_id}"), None).await["status"], "sent");
    for e in [&b1, &b2, &c1, &c2] {
        assert_eq!(state(&mut ceo, e).await, settled(0), "set off when sent");
    }
    assert_eq!(state(&mut ceo, &c3).await, open("840.00"), "the rest of NU-C3 stays to come back");
    assert_eq!(state(&mut ceo, &sg).await, open("525.00"), "Sigma waits for the bank");
    assert_eq!(tb(&mut ceo, day(0)).await, before, "credit applied moves no money");
    let forecast = ceo.ok("GET", &format!("{base}/ledger/reports/cash-forecast"), None).await;
    let payables: Vec<_> = forecast["flows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["source"] == "payable")
        .map(|f| dec(&f["amount"]))
        .collect();
    assert_eq!(payables, [Decimal::from(-420)], "{forecast}");
    // ...nor once it is sent.
    refused(&mut ceo, &lone, json!([{ "kind": "expense", "id": b1 }]), "batch_not_payable").await;

    // The bank pays Sigma's 420: the batch is paid; undone, Sigma's go back, the set-off stays.
    let number = batch["number"].as_str().unwrap();
    let statement = format!("Date,Description,Amount\n{},BULK {number},-420.00\n", day(0));
    ceo.ok("POST", &format!("{bank}/accounts/{main_id}/import"), Some(json!({ "content": statement }))).await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={main_id}"), None).await;
    let line = id(lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == "-420.00").unwrap());
    let to_batch = json!({ "links": [{ "kind": "batch", "id": batch_id }] });
    for round in 0..2 {
        let m = ceo.ok("POST", &format!("{bank}/transactions/{line}/match"), Some(to_batch.clone())).await;
        assert_eq!(m["status"], "matched", "round {round}");
        assert_eq!(ceo.ok("GET", &format!("{batches}/{batch_id}"), None).await["status"], "paid");
        assert_eq!((state(&mut ceo, &sg).await, state(&mut ceo, &sg_c).await), (settled(0), settled(0)));
        assert_eq!(tb(&mut ceo, day(0)).await, (before.0 + Decimal::from(420), before.1 - Decimal::from(420)));
        ceo.ok("POST", &format!("{bank}/transactions/{line}/reset"), None).await;
        assert_eq!(ceo.ok("GET", &format!("{batches}/{batch_id}"), None).await["status"], "sent");
        assert_eq!(state(&mut ceo, &sg).await, open("525.00"));
        assert_eq!(tb(&mut ceo, day(0)).await, before);
    }

    // B008 (5): cancelling takes the set-off back, so it needs the day it was made open.
    let ledger = format!("{base}/ledger/settings");
    ceo.ok("PUT", &ledger, Some(json!({ "books_closed_until": day(0) }))).await;
    let (status, err) = ceo.call("POST", &format!("{batches}/{batch_id}/cancel"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    assert_eq!(state(&mut ceo, &b1).await, settled(0), "nothing moved");
    ceo.ok("PUT", &ledger, Some(json!({ "books_closed_until": null, "reason": "Batch cancelled" }))).await;
    // Cancelled: every covered bill and credit note is owed again, the books as before.
    ceo.ok("POST", &format!("{batches}/{batch_id}/cancel"), None).await;
    for (e, amount) in [(&b1, "1050.00"), (&b2, "525.00"), (&c1, "105.00"), (&c2, "210.00"), (&c3, "2100.00")] {
        assert_eq!(state(&mut ceo, e).await, open(amount));
    }
    assert_eq!(tb(&mut ceo, day(0)).await, before);

    // B008 (2): sending and cancelling at once end sent with the set-off, or cancelled with nothing settled.
    let race = |ids: &[&String]| json!({ "account_id": main_id, "expense_ids": ids });
    for _ in 0..3 {
        let b = id(&ceo.ok("POST", &batches, Some(race(&[&b1, &b2, &sg]))).await);
        let mut tab = ceo.clone();
        let (send, cancel) = (format!("{batches}/{b}/mark-sent"), format!("{batches}/{b}/cancel"));
        let _ = tokio::join!(ceo.call("POST", &send, None), tab.call("POST", &cancel, None));
        let status = ceo.ok("GET", &format!("{batches}/{b}"), None).await["status"].as_str().unwrap().to_string();
        match status.as_str() {
            "sent" => {
                assert_eq!(state(&mut ceo, &b1).await, settled(0));
                ceo.ok("POST", &cancel, None).await;
            }
            "cancelled" => {}
            other => panic!("unexpected status {other}"),
        }
        assert_eq!(state(&mut ceo, &b1).await, open("1050.00"), "never cancelled with the bills paid");
        assert_eq!(tb(&mut ceo, day(0)).await, before);
    }

    // B008 (4): the bank pays Sigma's transfer before the batch is marked sent: it is paid, its covered transfer set
    // off then; the line reset and the batch cancelled, all is owed again.
    let b = id(&ceo.ok("POST", &batches, Some(race(&[&b1, &b2, &sg]))).await);
    let to_b = json!({ "links": [{ "kind": "batch", "id": b }] });
    ceo.ok("POST", &format!("{bank}/transactions/{line}/match"), Some(to_b)).await;
    assert_eq!(ceo.ok("GET", &format!("{batches}/{b}"), None).await["status"], "paid");
    assert_eq!((state(&mut ceo, &b1).await, state(&mut ceo, &sg).await), (settled(0), settled(0)));
    ceo.ok("POST", &format!("{bank}/transactions/{line}/reset"), None).await;
    ceo.ok("POST", &format!("{batches}/{b}/cancel"), None).await;
    for (e, amount) in [(&b1, "1050.00"), (&c3, "2100.00"), (&sg, "525.00")] {
        assert_eq!(state(&mut ceo, e).await, open(amount));
    }
    assert_eq!(tb(&mut ceo, day(0)).await, before);

    // B008 (3): a credit note gone between the batch and sending it: refused, nothing settled.
    let om = add(&mut ceo, doc("Omicron Ltd", "OM-1", -3, "100", "5", false, true)).await;
    let om_c = add(&mut ceo, doc("Omicron Ltd", "OM-C1", -4, "100", "5", true, true)).await;
    let zero = ceo.ok("POST", &batches, Some(race(&[&om]))).await;
    let zero_id = id(&zero);
    assert_eq!((zero["total"].as_str(), &zero["credit_notes"]), (Some("0.00"), &json!(1)));
    let (status, err) = ceo.call("GET", &format!("{batches}/{zero_id}/file?format=pain001"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("nothing_to_pay")));
    let books = tb(&mut ceo, day(0)).await;
    sqlx::query("UPDATE expenses SET deleted_at = now() WHERE id = $1::uuid").bind(&om_c).execute(&db).await.unwrap();
    let (status, err) = ceo.call("POST", &format!("{batches}/{zero_id}/mark-sent"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("batch_changed")), "{err}");
    assert_eq!(state(&mut ceo, &om).await, open("105.00"));
    sqlx::query("UPDATE expenses SET deleted_at = NULL WHERE id = $1::uuid").bind(&om_c).execute(&db).await.unwrap();
    assert_eq!(tb(&mut ceo, day(0)).await, books);
    // B009 for a batch its credit notes cover entirely: no line pays it, nor its bill or credit note alone, nor the
    // pair netting to zero instead of what the line paid; the suggestions for 105 do not offer the bill.
    let statement = format!("Date,Description,Amount\n{},OMICRON,-105.00\n{},UNRELATED,-77.00\n", day(0), day(0));
    ceo.ok("POST", &format!("{bank}/accounts/{main_id}/import"), Some(json!({ "content": statement }))).await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={main_id}"), None).await;
    let by = |d: &str| id(lines["items"].as_array().unwrap().iter().find(|l| l["description"] == d).unwrap());
    let (omicron, other) = (by("OMICRON"), by("UNRELATED"));
    refused(&mut ceo, &other, json!([{ "kind": "batch", "id": zero_id }]), "batch_not_payable").await;
    refused(&mut ceo, &omicron, json!([{ "kind": "expense", "id": om }]), "batch_not_payable").await;
    let pair =
        json!([{ "kind": "expense", "id": om, "amount": "105" }, { "kind": "expense", "id": om_c, "amount": "-105" }]);
    refused(&mut ceo, &other, pair, "batch_not_payable").await;
    let sugg = ceo.ok("GET", &format!("{bank}/transactions/{omicron}/suggestions"), None).await;
    assert!(!sugg.as_array().unwrap().iter().any(|c| c["id"] == om.as_str()), "{sugg}");
    // Its set-off is made today: not in closed books (a cancel could not take it back).
    ceo.ok("PUT", &ledger, Some(json!({ "books_closed_until": day(0) }))).await;
    let (status, err) = ceo.call("POST", &format!("{batches}/{zero_id}/mark-sent"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    ceo.ok("PUT", &ledger, Some(json!({ "books_closed_until": null, "reason": "Batch to send" }))).await;
    assert_eq!(ceo.ok("POST", &format!("{batches}/{zero_id}/mark-sent"), None).await["status"], "paid");
    assert_eq!((state(&mut ceo, &om).await, state(&mut ceo, &om_c).await), (settled(0), settled(0)));
    refused(&mut ceo, &omicron, json!([{ "kind": "expense", "id": om }]), "batch_not_payable").await;
    assert_eq!(tb(&mut ceo, day(0)).await, books, "no money moved");

    // B010: an AED 100 credit against AED 40 of the supplier's bills: 40 set off, 60 left; nothing in the file.
    let pi = add(&mut ceo, doc("Pi Paper", "PI-1", -3, "40", "0", false, true)).await;
    let pi_c = add(&mut ceo, doc("Pi Paper", "PI-C1", -5, "100", "0", true, true)).await;
    let small = ceo.ok("POST", &batches, Some(race(&[&pi]))).await;
    assert_eq!((small["total"].as_str(), small["items"][1]["amount"].as_str()), (Some("0.00"), Some("-40.00")));
    let (status, _) = ceo.call("GET", &format!("{batches}/{}/file?format=csv", id(&small)), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "the payment file pays nothing to that supplier");
    ceo.ok("POST", &format!("{batches}/{}/mark-sent", id(&small)), None).await;
    assert_eq!((state(&mut ceo, &pi).await, state(&mut ceo, &pi_c).await), (settled(0), open("60.00")));
    // A refund can also consume the remainder. Undo only that refund before using the credit again.
    let entry = json!({ "date": day(0), "description": "Pi Paper refund", "amount": "60" });
    let refund = ceo.ok("POST", &format!("{bank}/accounts/{main_id}/entries"), Some(entry)).await;
    let path = format!("{bank}/transactions/{}", id(&refund));
    let links = json!({ "links": [{ "kind": "expense", "id": pi_c }] });
    ceo.ok("POST", &format!("{path}/match"), Some(links)).await;
    assert_eq!(state(&mut ceo, &pi_c).await, settled(0));
    ceo.ok("POST", &format!("{path}/reset"), None).await;
    assert_eq!(state(&mut ceo, &pi_c).await, open("60.00"));
    let next = add(&mut ceo, doc("Pi Paper", "PI-2", -1, "60", "0", false, true)).await;
    let rest = ceo.ok("POST", &batches, Some(race(&[&next]))).await;
    assert_eq!(rest["total"], "0.00");
    assert_eq!(rest["items"][1]["expense_id"], pi_c);
    ceo.ok("POST", &format!("{batches}/{}/mark-sent", id(&rest)), None).await;
    assert_eq!(state(&mut ceo, &pi_c).await, settled(0));
}

/// A company for the bill tests, with a bank account, and its base path.
async fn bills_company(app: &axum::Router, tag: &str) -> (Browser, String, String) {
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(app);
    ceo.register("Aisha", &format!("{tag}-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100765432100003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE950210000000693123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let main = json!({ "name": "Current", "iban": "AE950210000000693123456" });
    let account =
        ceo.ok("POST", &format!("{base}/bank/accounts"), Some(main)).await["id"].as_str().unwrap().to_string();
    (ceo, base, account)
}

/// Debit less credit of `code` in the trial balance at `as_of` (`basis`: accrual unless given), which must balance.
async fn balance_of(ceo: &mut Browser, base: &str, code: &str, as_of: &str, basis: &str) -> Decimal {
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}&basis={basis}"), None).await;
    let rows = tb["rows"].as_array().unwrap();
    assert_eq!(rows.iter().map(|r| dec(&r["debit"]) - dec(&r["credit"])).sum::<Decimal>(), Decimal::ZERO, "{tb}");
    rows.iter().find(|r| r["code"] == code).map_or(Decimal::ZERO, |r| dec(&r["debit"]) - dec(&r["credit"]))
}

/// B006: a bill stays owed until payments recorded on it settle it (by hand, by bank lines in parts, by credit notes
/// or advances applied), past its due date too; the cash basis recognises each payment's share of every line.
#[tokio::test]
async fn bills_stay_open_until_paid() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, account) = bills_company(&app, "bills").await;
    let exp = format!("{base}/expenses");
    let bill = |number: &str, date: i64, net: &str, vat: &str, extra: Value| {
        let mut b = json!({ "date": day(date), "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100222333444003",
                            "document_number": number, "description": "Stock", "category": "office", "currency": "AED",
                            "net_amount": net, "vat_amount": vat, "treatment": "standard", "payment_method": "bank_transfer" });
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let bal = async |ceo: &mut Browser, code: &str| balance_of(ceo, &base, code, &day(0), "accrual").await;

    // (1) Unpaid and due ten days ago: still owed, no bank movement, overdue; a payment today clears it.
    let late = ceo.ok("POST", &exp, Some(bill("GS-1", -40, "10000", "500", json!({ "due_date": day(-10) })))).await;
    assert_eq!(
        (late["overdue"].as_bool(), late["open_balance"].as_str(), late["paid_at"].as_str()),
        (Some(true), Some("10500.00"), None)
    );
    assert_eq!((bal(&mut ceo, "2000").await, bal(&mut ceo, "1010").await), (dec(&json!("-10500")), Decimal::ZERO));
    let rows = ceo.ok("GET", &format!("{base}/payment-batches/bills?account_id={account}"), None).await;
    let row = rows["bills"].as_array().unwrap().iter().find(|b| b["id"] == id(&late).as_str()).unwrap().clone();
    assert_eq!((row["state"].as_str(), row["overdue"].as_bool()), (Some("unpaid"), Some(true)));
    let pay = |date: i64, amount: &str| json!({ "date": day(date), "amount": amount, "reference": "TT-1" });
    let paid = ceo.ok("POST", &format!("{exp}/{}/payments", id(&late)), Some(pay(0, "10500"))).await;
    assert_eq!(
        (paid["open_balance"].as_str(), paid["paid_at"].as_str(), paid["overdue"].as_bool()),
        (Some("0.00"), Some(day(0).as_str()), Some(false))
    );
    assert_eq!((bal(&mut ceo, "2000").await, bal(&mut ceo, "1010").await), (Decimal::ZERO, dec(&json!("-10500"))));
    let (status, err) = ceo.call("POST", &format!("{exp}/{}/payments", id(&late)), Some(pay(0, "0.01"))).await;
    assert_eq!(
        (status, err["fields"]["amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("amount_exceeds_due"))
    );

    // (2) AED 10,000: 4,000 and 5,000 in two periods, then 1,000 of a 1,500 credit note: settled; 500 left to come back.
    let ten = id(&ceo.ok("POST", &exp, Some(bill("GS-2", -60, "10000", "0", json!({ "due_date": day(-30) })))).await);
    ceo.ok("POST", &format!("{exp}/{ten}/payments"), Some(pay(-45, "4000"))).await;
    ceo.ok("POST", &format!("{exp}/{ten}/payments"), Some(pay(-5, "5000"))).await;
    let credit = bill("GS-C1", -4, "1500", "0", json!({ "credit_note": true, "pay_later": true }));
    let credit = id(&ceo.ok("POST", &exp, Some(credit)).await);
    let applied = ceo
        .ok("POST", &format!("{exp}/{ten}/apply-credit"), Some(json!({ "credit_note_id": credit, "amount": "1000" })))
        .await;
    assert_eq!((applied["open_balance"].as_str(), applied["paid_at"].as_str()), (Some("0.00"), Some(day(0).as_str())));
    let c = ceo.ok("GET", &format!("{exp}/{credit}"), None).await;
    assert_eq!(c["open_balance"].as_str(), Some("500.00"), "the unapplied rest stays available");
    // Its payments are amounts in its currency: it keeps it.
    let mut usd = ceo.ok("GET", &format!("{exp}/{ten}"), None).await;
    (usd["currency"], usd["exchange_rate"]) = (json!("USD"), json!("3.6725"));
    let (status, err) = ceo.call("PUT", &format!("{exp}/{ten}"), Some(usd)).await;
    assert_eq!((status, err["fields"]["currency"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("has_payments")));
    // It stays a bill with a due date (its payments, retention released among them, count from it).
    let mut undated = ceo.ok("GET", &format!("{exp}/{ten}"), None).await;
    undated["due_date"] = Value::Null;
    let (status, err) = ceo.call("PUT", &format!("{exp}/{ten}"), Some(undated)).await;
    assert_eq!((status, err["fields"]["due_date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("has_payments")));
    let (status, _) =
        ceo.call("POST", &format!("{exp}/{ten}/apply-credit"), Some(json!({ "credit_note_id": credit }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "nothing left to apply it to");
    // Each payment in its own period; the bill owed in between.
    let owed = async |ceo: &mut Browser, on: i64| balance_of(ceo, &base, "2000", &day(on), "accrual").await;
    assert_eq!(owed(&mut ceo, -50).await, dec(&json!("-10000")));
    assert_eq!(owed(&mut ceo, -10).await, dec(&json!("-16500")), "6,000 left of it, and GS-1 owed then");
    // Credit applied sits on both documents: removed from either, both owe again; a payment a bank line recorded is
    // undone there, and a bill with payments is neither reversed nor deleted.
    let pid =
        applied["payments"].as_array().unwrap().iter().find(|p| p["method"] == "credit_note").unwrap()["id"].clone();
    ceo.ok("DELETE", &format!("{exp}/{credit}/payments/{}", pid.as_str().unwrap()), None).await;
    let (b, c) =
        (ceo.ok("GET", &format!("{exp}/{ten}"), None).await, ceo.ok("GET", &format!("{exp}/{credit}"), None).await);
    assert_eq!((b["open_balance"].as_str(), c["open_balance"].as_str()), (Some("1000.00"), Some("1500.00")));
    let (status, err) = ceo.call("DELETE", &format!("{exp}/{ten}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bill_has_payments")));
    let (status, err) = ceo.call("POST", &format!("{exp}/{ten}/reverse"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bill_has_payments")));
    // A purchase paid when bought is no bill to pay.
    let cash = id(&ceo.ok("POST", &exp, Some(bill("GS-3", -1, "100", "5", json!({ "payment_method": "cash" })))).await);
    let (status, err) = ceo.call("POST", &format!("{exp}/{cash}/payments"), Some(pay(0, "10"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_a_bill")));

    // (3) An imported bill of AED 1,000: a bank line of 400 leaves 600; a second of 600 settles it; 1,001 is refused.
    let imported = id(&ceo.ok("POST", &exp, Some(bill("OLD-1", -90, "1000", "0", json!({})))).await);
    sqlx::query("UPDATE expenses SET imported_cutover = $2::date WHERE id = $1::uuid")
        .bind(&imported)
        .bind(day(-80))
        .execute(&db)
        .await
        .unwrap();
    let statement = format!(
        "Date,Description,Amount\n{},GULF A,-400.00\n{},GULF B,-600.00\n{},GULF C,-1001.00\n",
        day(-3),
        day(-2),
        day(-1)
    );
    ceo.ok("POST", &format!("{base}/bank/accounts/{account}/import"), Some(json!({ "content": statement }))).await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={account}"), None).await;
    let line = |d: &str| id(lines["items"].as_array().unwrap().iter().find(|l| l["description"] == d).unwrap());
    let to = |e: &str| json!({ "links": [{ "kind": "expense", "id": e }] });
    let matching = |l: &str| format!("{base}/bank/transactions/{l}/match");
    let (status, err) = ceo.call("POST", &matching(&line("GULF C")), Some(to(&imported))).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("bill_amount_mismatch"))
    );
    ceo.ok("POST", &matching(&line("GULF A")), Some(to(&imported))).await;
    let e = ceo.ok("GET", &format!("{exp}/{imported}"), None).await;
    assert_eq!((e["open_balance"].as_str(), e["paid_at"].as_str()), (Some("600.00"), None));
    let sugg = ceo.ok("GET", &format!("{base}/bank/transactions/{}/suggestions", line("GULF B")), None).await;
    let offered = sugg.as_array().unwrap().iter().find(|c| c["id"] == imported.as_str()).unwrap().clone();
    assert_eq!(offered["amount"].as_str(), Some("600.00"), "suggested for what is left");
    ceo.ok("POST", &matching(&line("GULF B")), Some(to(&imported))).await;
    let e = ceo.ok("GET", &format!("{exp}/{imported}"), None).await;
    assert_eq!((e["open_balance"].as_str(), e["paid_at"].as_str()), (Some("0.00"), Some(day(-2).as_str())));
    let recorded = e["payments"][0]["id"].as_str().unwrap().to_string();
    let (status, err) = ceo.call("DELETE", &format!("{exp}/{imported}/payments/{recorded}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("payment_linked")));
    ceo.ok("POST", &format!("{base}/bank/transactions/{}/reset", line("GULF A")), None).await;
    assert_eq!(ceo.ok("GET", &format!("{exp}/{imported}"), None).await["open_balance"].as_str(), Some("400.00"));

    // One transfer for two bills, matched to both without amounts: each takes what is left of it.
    let g4 = id(&ceo.ok("POST", &exp, Some(bill("GS-4", -6, "300", "0", json!({ "pay_later": true })))).await);
    let g5 = id(&ceo.ok("POST", &exp, Some(bill("GS-5", -6, "200", "0", json!({ "pay_later": true })))).await);
    let statement = format!("Date,Description,Amount\n{},GULF TWO BILLS,-500.00\n", day(-1));
    ceo.ok("POST", &format!("{base}/bank/accounts/{account}/import"), Some(json!({ "content": statement }))).await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={account}"), None).await;
    let both = id(lines["items"].as_array().unwrap().iter().find(|l| l["description"] == "GULF TWO BILLS").unwrap());
    let pair = json!({ "links": [{ "kind": "expense", "id": g4 }, { "kind": "expense", "id": g5 }] });
    ceo.ok("POST", &matching(&both), Some(pair)).await;
    for g in [&g4, &g5] {
        assert_eq!(ceo.ok("GET", &format!("{exp}/{g}"), None).await["open_balance"].as_str(), Some("0.00"));
    }

    // (4) An advance of AED 5,000 (held in 1450; on the cash basis a cost in 7900, MD 114/2023 Art. 1) applied to a later
    // bill of AED 8,000: 1450 and 7900 back to 0, 3,000 left; the cash basis has 5,000 of the bill's cost.
    let advance = json!({ "date": day(-20), "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100222333444003",
                          "description": "Advance for the March order", "category": "supplier_advance", "currency": "AED",
                          "net_amount": "5000", "vat_amount": "0", "treatment": "out_of_scope", "payment_method": "bank_transfer" });
    let advance = id(&ceo.ok("POST", &exp, Some(advance)).await);
    assert_eq!(bal(&mut ceo, "1450").await, dec(&json!("5000")));
    let cash = async |ceo: &mut Browser, code: &str, on: &str| balance_of(ceo, &base, code, on, "cash").await;
    let costs = async |ceo: &mut Browser, on: &str| -> Decimal {
        let pl = format!("{base}/ledger/reports/profit-and-loss?from=2026-01-01&to={on}&basis=cash");
        let pl = ceo.ok("GET", &pl, None).await;
        dec(&pl["cost_of_sales"]) + dec(&pl["operating_expenses"])
    };
    let before = (costs(&mut ceo, &day(-21)).await, costs(&mut ceo, &day(-20)).await);
    assert_eq!(
        (cash(&mut ceo, "7900", &day(-20)).await, before.1 - before.0),
        (dec(&json!("5000")), dec(&json!("5000")))
    );
    assert_eq!(cash(&mut ceo, "1450", &day(-20)).await, Decimal::ZERO);
    let spent = costs(&mut ceo, &day(0)).await;
    let order = id(&ceo.ok("POST", &exp, Some(bill("GS-8", -2, "8000", "0", json!({ "pay_later": true })))).await);
    let left = ceo.ok("POST", &format!("{exp}/{order}/apply-credit"), Some(json!({ "credit_note_id": advance }))).await;
    assert_eq!(left["open_balance"].as_str(), Some("3000.00"));
    assert_eq!(costs(&mut ceo, &day(0)).await, spent, "a cost once: the bill took it over");
    assert_eq!(cash(&mut ceo, "7900", &day(0)).await, Decimal::ZERO);
    assert_eq!(cash(&mut ceo, "1450", &day(0)).await, Decimal::ZERO);
    assert_eq!(bal(&mut ceo, "1450").await, Decimal::ZERO);
    let a = ceo.ok("GET", &format!("{exp}/{advance}"), None).await;
    assert_eq!(a["open_balance"].as_str(), Some("0.00"), "the advance is used up");
    // Only the original advance proves a payment. Its application creates no second voucher.
    let pv = ceo.ok("GET", &format!("{exp}/{advance}/voucher?format=json"), None).await;
    assert_eq!(dec(&pv["amount"]), dec(&json!("5000")));
    assert_eq!(ceo.call("GET", &format!("{exp}/{order}/voucher?format=json"), None).await.0, StatusCode::CONFLICT);
    // An advance is not a purchase: no VAT, no cost.
    let (status, err) =
        ceo.call("POST", &exp, Some(bill("ADV-X", -1, "100", "5", json!({ "category": "supplier_advance" })))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
}

/// B006 with B001 on the cash basis: a bill with two lines (rent 1,000 + VAT 50 on 6100, insurance 500 exempt on a
/// custom 6450) paid 1,000 then 550: each payment posts the same share of every line, the last one the rest.
#[tokio::test]
async fn cash_basis_recognises_each_payment_line_by_line() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut ceo, base, _) = bills_company(&app, "cashbills").await;
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "basis": "cash" }))).await;
    let custom = json!({ "code": "6450", "name": "Insurance", "type": "expense" });
    ceo.ok("POST", &format!("{base}/ledger/accounts"), Some(custom)).await;
    let bill = json!({ "date": "2027-01-20", "supplier_name": "Tower Properties LLC", "supplier_trn": "100222333444003",
        "document_number": "TP-1", "description": "Rent and insurance", "currency": "AED", "due_date": "2027-02-28",
        "lines": [
            { "description": "Rent", "category": "rent", "net_amount": "1000.00", "vat_amount": "50.00", "treatment": "standard" },
            { "description": "Insurance", "category": "other", "account": "6450", "net_amount": "500.00", "vat_amount": "0", "treatment": "exempt" }
        ] });
    let b = ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let id = b["id"].as_str().unwrap();
    assert_eq!((b["open_balance"].as_str(), b["lines"].as_array().unwrap().len()), (Some("1550.00"), 2));
    for (date, amount) in [("2027-02-10", "1000.00"), ("2027-03-10", "550.00")] {
        let p = json!({ "date": date, "amount": amount });
        ceo.ok("POST", &format!("{base}/expenses/{id}/payments"), Some(p)).await;
    }
    let at = async |ceo: &mut Browser, code: &str, as_of: &str| balance_of(ceo, &base, code, as_of, "cash").await;
    let feb = (
        at(&mut ceo, "6100", "2027-02-28").await,
        at(&mut ceo, "1300", "2027-02-28").await,
        at(&mut ceo, "6450", "2027-02-28").await,
    );
    assert_eq!(feb, (dec(&json!("645.16")), dec(&json!("32.26")), dec(&json!("322.58"))));
    let mar = (
        at(&mut ceo, "6100", "2027-03-31").await,
        at(&mut ceo, "1300", "2027-03-31").await,
        at(&mut ceo, "6450", "2027-03-31").await,
    );
    assert_eq!(mar, (dec(&json!("1000")), dec(&json!("50")), dec(&json!("500"))));
    // A custom account must be an expense account of the chart.
    let mut wrong = ceo.ok("GET", &format!("{base}/expenses/{id}"), None).await;
    wrong["lines"][1]["account"] = json!("6451");
    let (status, err) = ceo.call("PUT", &format!("{base}/expenses/{id}"), Some(wrong)).await;
    assert_eq!(
        (status, err["fields"]["lines.1.account"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
}

/// B007: payment terms per customer and per supplier set due dates: an invoice's when issued (else the company's
/// terms), a bill's to pay later; end of month plus days counts from the month's last day.
#[tokio::test]
async fn payment_terms_set_due_dates() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut ceo, base, _) = bills_company(&app, "terms").await;
    let customer = |name: &str, terms: Value| {
        json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": "100765432100003",
                "allow_duplicate": true,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
                "payment_terms": terms })
    };
    let mut due_of = async |terms: Value| {
        let c = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Oasis", terms))).await;
        let doc = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": day(0), "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000",
                          "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                      "unit_price": "500", "tax_category": "S" }] });
        let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(doc)).await;
        let issued = ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
        issued["due_date"].as_str().unwrap().to_string()
    };
    let t = today();
    let month_end = time::Date::from_calendar_date(t.year(), t.month(), t.month().length(t.year())).unwrap();
    assert_eq!(due_of(json!({ "days": 7 })).await, day(7));
    assert_eq!(due_of(Value::Null).await, day(30), "the company's 30 days");
    assert_eq!(due_of(json!({ "days": 30, "end_of_month": true })).await, (month_end + Duration::days(30)).to_string());
    // A recurring schedule without days of its own takes the customer's terms.
    let c = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Mirage", json!({ "days": 7 })))).await;
    let template = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": day(0), "currency": "AED",
                           "payment_means": "30", "transaction_flags": "00000000",
                           "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                       "unit_price": "500", "tax_category": "S" }] });
    let schedule = json!({ "template": template, "frequency": "monthly", "start_date": day(0) });
    let rid = ceo.ok("POST", &format!("{base}/recurring"), Some(schedule)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let run = ceo.ok("GET", &format!("{base}/recurring/{rid}"), None).await;
    let draft = run["history"][0]["invoice_id"].as_str().unwrap().to_string();
    assert_eq!(
        ceo.ok("GET", &format!("{base}/invoices/{draft}"), None).await["due_date"].as_str(),
        Some(day(7).as_str())
    );
    let (status, err) =
        ceo.call("POST", &format!("{base}/customers"), Some(customer("X", json!({ "days": 400 })))).await;
    assert_eq!(
        (status, err["fields"]["payment_terms.days"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    // A supplier on 45 days: a bill to pay later is due 45 days after its date; one without terms on its date.
    let s = json!({ "name": "Gulf Supplies LLC", "trn": "100222333444003", "payment_terms": { "days": 45 } });
    ceo.ok("POST", &format!("{base}/suppliers"), Some(s)).await;
    let bill = |supplier: &str, trn: Option<&str>| {
        json!({ "date": day(-1), "supplier_name": supplier, "supplier_trn": trn, "description": "Stock", "category": "office",
                "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard", "pay_later": true })
    };
    let b = ceo.ok("POST", &format!("{base}/expenses"), Some(bill("Gulf Supplies LLC", Some("100222333444003")))).await;
    assert_eq!(b["due_date"].as_str(), Some(day(44).as_str()));
    let b = ceo.ok("POST", &format!("{base}/expenses"), Some(bill("Corner Shop", None))).await;
    assert_eq!(b["due_date"].as_str(), Some(day(-1).as_str()), "due on receipt");
}

/// B044: a supplier's address (in the UAE with its emirate), the offices it deals from (each purchase keeps a copy of the
/// address it was dealt with, so two offices stay apart after the profile changes), its licence and representative, and
/// the sealed history of its profile: a new IBAN keeps the old and the new one and alerts the owners and admins.
#[tokio::test]
async fn supplier_addresses_offices_and_history() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, _) = bills_company(&app, "offices").await;
    let address = |street: &str, city: &str, emirate: &str| json!({ "street": street, "city": city, "emirate": emirate, "country": "AE" });
    let missing = json!({ "name": "Gulf Paper LLC", "address": { "street": "SZR", "city": "Dubai" } });
    let (status, err) = ceo.call("POST", &format!("{base}/suppliers"), Some(missing)).await;
    assert_eq!(
        (status, err["fields"]["address.emirate"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "a UAE supplier's address names its emirate"
    );
    let profile = json!({
        "name": "Gulf Paper LLC", "trn": "100222333444003", "address": address("Sheikh Zayed Road", "Dubai", "DXB"),
        "offices": [{ "label": "Jebel Ali", "address": address("Street 5, JAFZA", "Dubai", "DXB") },
                    { "label": "Musaffah", "address": address("M-26", "Abu Dhabi", "AUH") }],
        "licence": { "number": "CN-123456", "authority": "DET", "activities": "Paper trading" },
        "representative": { "name": "Omar Haddad", "id_type": "emirates_id", "id_number": "784-1985-1234567-1" },
        "expected_annual_aed": "120000"
    });
    let s = ceo.ok("POST", &format!("{base}/suppliers"), Some(profile.clone())).await;
    let sid = s["id"].as_str().unwrap().to_string();
    assert_eq!(
        (s["offices"][1]["address"]["emirate"].as_str(), s["representative"]["id_number"].as_str()),
        (Some("AUH"), Some("784198512345671"))
    );
    let mut twice = profile.clone();
    twice["offices"][1]["label"] = json!(" jebel ali ");
    let (status, err) = ceo.call("PUT", &format!("{base}/suppliers/{sid}"), Some(twice)).await;
    assert_eq!((status, err["fields"]["offices.1.label"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("taken")));

    let bill = |office: Option<&str>, doc: &str| {
        json!({ "date": day(-3), "supplier_name": "Gulf Paper LLC", "supplier_trn": "100222333444003", "document_number": doc,
                "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5",
                "treatment": "standard", "supplier_office": office.map(|l| json!({ "label": l })) })
    };
    let jafza = ceo.ok("POST", &format!("{base}/expenses"), Some(bill(Some("jebel ali"), "GP-1"))).await;
    let musaffah = ceo.ok("POST", &format!("{base}/expenses"), Some(bill(Some("Musaffah"), "GP-2"))).await;
    let registered = ceo.ok("POST", &format!("{base}/expenses"), Some(bill(None, "GP-3"))).await;
    assert_eq!(
        (jafza["supplier_office"]["label"].as_str(), jafza["supplier_office"]["address"]["street"].as_str()),
        (Some("Jebel Ali"), Some("Street 5, JAFZA"))
    );
    assert_eq!(musaffah["supplier_office"]["address"]["emirate"], "AUH");
    assert_eq!(registered["supplier_office"]["address"]["street"], "Sheikh Zayed Road", "its registered address");
    let (status, err) = ceo.call("POST", &format!("{base}/expenses"), Some(bill(Some("Sharjah"), "GP-4"))).await;
    assert_eq!(
        (status, err["fields"]["supplier_office"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );

    // The supplier moves: its purchases keep the addresses they were dealt with, an edit of one too.
    let mut moved = profile.clone();
    moved["offices"][0]["address"]["street"] = json!("Plot 9, Dubai South");
    moved["address"] = address("Al Quoz 3", "Dubai", "DXB");
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(moved.clone())).await;
    let path = |e: &Value| format!("{base}/expenses/{}", e["id"].as_str().unwrap());
    let mut edit = bill(Some("Jebel Ali"), "GP-1");
    edit["description"] = json!("Paper reams");
    let edited = ceo.ok("PUT", &path(&jafza), Some(edit)).await;
    assert_eq!(edited["supplier_office"]["address"]["street"], "Street 5, JAFZA", "{edited}");
    assert_eq!(ceo.ok("GET", &path(&musaffah), None).await["supplier_office"]["address"]["city"], "Abu Dhabi");
    assert_eq!(
        ceo.ok("GET", &path(&registered), None).await["supplier_office"]["address"]["street"],
        "Sheikh Zayed Road"
    );
    // Another office named on an edit is copied as the profile has it now.
    let switched = ceo.ok("PUT", &path(&jafza), Some(bill(Some("Jebel Ali "), "GP-1"))).await;
    assert_eq!(switched["supplier_office"]["address"]["street"], "Street 5, JAFZA", "the same office: kept");
    let switched = ceo.ok("PUT", &path(&registered), Some(bill(None, "GP-3"))).await;
    assert_eq!(switched["supplier_office"]["address"]["street"], "Sheikh Zayed Road", "the registered one: kept");
    let unnamed = ceo.ok("PUT", &path(&jafza), Some(bill(None, "GP-1"))).await;
    assert_eq!(unnamed["supplier_office"]["label"], "Jebel Ali", "an edit naming no office keeps it");
    let other = ceo.ok("PUT", &path(&musaffah), Some(bill(Some("Jebel Ali"), "GP-2"))).await;
    assert_eq!(other["supplier_office"]["address"]["street"], "Plot 9, Dubai South", "another office: copied now");

    // Bank details added, then replaced: each change keeps the old and new values, sealed, and alerts.
    let mut bank = moved.clone();
    bank["iban"] = json!("AE070331234567890123456");
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(bank.clone())).await;
    bank["iban"] = json!("AE950210000000693123456");
    ceo.ok("PUT", &format!("{base}/suppliers/{sid}"), Some(bank)).await;
    let history = ceo.ok("GET", &format!("{base}/history/suppliers/{sid}"), None).await;
    let change = |i: usize, field: &str| {
        history[i]["changes"].as_array().unwrap().iter().find(|c| c["field"] == field).cloned().unwrap_or_default()
    };
    assert_eq!(
        (change(0, "iban")["old"].as_str(), change(0, "iban")["new"].as_str()),
        (Some("AE070331234567890123456"), Some("AE950210000000693123456"))
    );
    assert_eq!(change(2, "address.street")["new"], "Al Quoz 3", "{history}");
    assert_eq!(change(2, "offices.0.address.street")["old"], "Street 5, JAFZA");
    let sealed: Vec<Vec<u8>> = sqlx::query_scalar("SELECT data FROM revisions WHERE record_id = $1::uuid")
        .bind(&sid)
        .fetch_all(&db)
        .await
        .unwrap();
    assert!(sealed.len() == 3 && sealed.iter().all(|d| !String::from_utf8_lossy(d).contains("AE0703312345")), "sealed");
    // Not `alert_pending`: another test's `alerts::deliver_pending` (shared_state) may already have sent and cleared it.
    let alerts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'supplier.bank_details_changed' AND details->>'supplier_id' = $1",
    )
    .bind(&sid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(alerts, 2, "owners and admins are emailed about each change of bank details");
    let alert = fiscenvo::alerts::find("supplier.bank_details_changed").map(|a| a.to);
    assert_eq!(alert, Some(fiscenvo::alerts::To::Admins), "an audited change is an alert to owners and admins");
}

/// B045 (FTA Decision 13/2026): which purchases need checks (Art. 6 exceptions at AED 10,000 and 100,000, the enhanced
/// checks above AED 375,000), a supplier check's 12 months, the supply checks of Art. 4, the risk indicators counted
/// from the profile's history, who records checks, the register with its evidence, and the VAT return's warning
/// listing the input tax at risk on purchases from 1 October 2026 only.
#[tokio::test]
async fn supplier_checks_before_input_tax() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db.clone(), test_config(url))));
    let (mut ceo, base, _) = bills_company(&app, "verify").await;
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let supplier = async |ceo: &mut Browser, name: &str, trn: &str| {
        let s = json!({ "name": name, "trn": trn, "address": dubai });
        ceo.ok("POST", &format!("{base}/suppliers"), Some(s)).await["id"].as_str().unwrap().to_string()
    };
    let a = supplier(&mut ceo, "Alpha Trading", "100000000001003").await;
    let b = supplier(&mut ceo, "Bravo Trading", "100000000002003").await;
    supplier(&mut ceo, "Charlie Trading", "100000000003003").await;
    let d = supplier(&mut ceo, "Delta Trading", "100000000004003").await;
    let e = supplier(&mut ceo, "Echo Trading", "100000000005003").await;
    let purchase = |name: &str, trn: &str, date: &str, net: &str| {
        let vat = (net.parse::<Decimal>().unwrap() * Decimal::new(5, 2)).round_dp(2).to_string();
        json!({ "date": date, "supplier_name": name, "supplier_trn": trn, "description": "Goods", "category": "cost_of_sales",
                "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard" })
    };
    let buy = async |ceo: &mut Browser, name: &str, trn: &str, date: &str, net: &str| {
        ceo.ok("POST", &format!("{base}/expenses"), Some(purchase(name, trn, date, net))).await["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let checked = |v: &Value| (v["need"].as_str().unwrap().to_string(), v["reason"].as_str().unwrap().to_string());
    // Art. 6: AED 50,000 in the previous 12 months, then 9,999.99 and 10,000.00 excluding VAT.
    buy(&mut ceo, "Alpha Trading", "100000000001003", "2026-05-01", "50000").await;
    let small = buy(&mut ceo, "Alpha Trading", "100000000001003", "2026-10-05", "9999.99").await;
    let ten = buy(&mut ceo, "Alpha Trading", "100000000001003", "2026-10-06", "10000.00").await;
    // AED 100,000.00 over the previous 12 months keeps the exception; 100,000.01 loses it.
    buy(&mut ceo, "Bravo Trading", "100000000002003", "2025-10-05", "100000.00").await;
    let at_limit = buy(&mut ceo, "Bravo Trading", "100000000002003", "2026-10-05", "500").await;
    buy(&mut ceo, "Charlie Trading", "100000000003003", "2025-10-05", "100000.01").await;
    let over_limit = buy(&mut ceo, "Charlie Trading", "100000000003003", "2026-10-05", "500").await;
    // Above AED 375,000: enhanced checks.
    buy(&mut ceo, "Delta Trading", "100000000004003", "2026-06-01", "375000.01").await;
    let enhanced = buy(&mut ceo, "Delta Trading", "100000000004003", "2026-10-05", "500").await;
    // Net 12,000.00, VAT 600.00: flagged from 1 October 2026, never the day before.
    let before = buy(&mut ceo, "Echo Trading", "100000000005003", "2026-09-30", "12000").await;
    let after = buy(&mut ceo, "Echo Trading", "100000000005003", "2026-10-05", "12000").await;
    let state =
        async |ceo: &mut Browser, id: &str| ceo.ok("GET", &format!("{base}/expenses/{id}/verification"), None).await;
    assert_eq!(checked(&state(&mut ceo, &small).await), ("none".into(), "small_supply".into()));
    assert_eq!(checked(&state(&mut ceo, &ten).await), ("standard".into(), "checks_needed".into()));
    assert_eq!(checked(&state(&mut ceo, &at_limit).await), ("none".into(), "small_supply".into()));
    assert_eq!(checked(&state(&mut ceo, &over_limit).await), ("standard".into(), "checks_needed".into()));
    let v = state(&mut ceo, &enhanced).await;
    assert_eq!((checked(&v), v["previous"].as_str()), (("enhanced".into(), "checks_needed".into()), Some("375000.01")));
    assert_eq!(checked(&state(&mut ceo, &before).await), ("none".into(), "before_in_force".into()));
    let v = state(&mut ceo, &after).await;
    assert_eq!((v["at_risk"].as_bool(), v["vat"].as_str()), (Some(true), Some("600.00")), "{v}");

    // The return lists what is at risk, with its input tax.
    let q4 = format!("{base}/filings/vat/2026-10-01");
    let flagged = |ret: &Value| -> Vec<String> {
        let check = ret["checks"].as_array().unwrap().iter().find(|c| c["code"] == "input_tax_supplier_unverified");
        let mut ids: Vec<String> = check
            .map(|c| c["refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect())
            .unwrap_or_default();
        ids.sort();
        ids
    };
    let ret = ceo.ok("GET", &q4, None).await;
    let mut expected = vec![ten.clone(), over_limit.clone(), enhanced.clone(), after.clone()];
    expected.sort();
    assert_eq!(flagged(&ret), expected, "{}", ret["checks"]);
    // 500 + 25 + 25 + 25 + 600 of VAT: 10,000.00, 500, 500 and 12,000 at 5%.
    assert_eq!(ret["unverified_input_tax"], "1150.00", "{ret}");
    assert!(ret["vat"].get("unverified_input_tax").is_none(), "a warning, never a figure of the return");
    let q3 = ceo.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert!(flagged(&q3).is_empty(), "nothing dated before 1 October 2026");
    // Approved as it is: the checks recorded below change no figure of the approved return.
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q4}/confirm"), Some(json!({ "item": item, "confirmed": true }))).await;
    }
    assert_eq!(ceo.ok("POST", &format!("{q4}/approve"), None).await["status"], "approved");

    // Only accountants and above record checks; a check needs the supplier's address.
    let viewer = &mut member(&app, &mut ceo, &base, "viewer", &run).await;
    let complete = json!({ "performed_on": "2026-10-01", "person": "legal", "incorporation": true, "identity_document": true,
                           "premises": "visit", "premises_fit": true });
    let (status, _) = viewer.call("POST", &format!("{base}/suppliers/{e}/checks"), Some(complete.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let accountant = &mut member(&app, &mut ceo, &base, "accountant", &run).await;
    let bare = ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": "No Address LLC" }))).await;
    let (status, err) = accountant
        .call("POST", &format!("{base}/suppliers/{}/checks", bare["id"].as_str().unwrap()), Some(complete.clone()))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("supplier_address_missing")));
    let check = accountant.ok("POST", &format!("{base}/suppliers/{e}/checks"), Some(complete.clone())).await;
    assert_eq!((check["level"].as_str(), check["valid_until"].as_str()), (Some("standard"), Some("2027-09-30")));
    assert_eq!(check["supplier_name"], "Echo Trading");
    // The supplier is checked; the supply is not yet: still listed.
    let v = state(&mut ceo, &after).await;
    assert_eq!(
        (v["supplier_ok"].as_bool(), v["supply_ok"].as_bool(), v["at_risk"].as_bool()),
        (Some(true), Some(false), Some(true))
    );
    let supply = json!({ "commercial_reason": "Our regular wholesaler", "market_price": true, "licensed_activity": true,
                         "goods_origin": true });
    let v = accountant.ok("PUT", &format!("{base}/expenses/{after}/verification"), Some(supply.clone())).await;
    assert_eq!((v["supply_ok"].as_bool(), v["at_risk"].as_bool()), (Some(true), Some(false)), "{v}");
    assert_eq!(v["supply_check"]["by_name"], "accountant", "who recorded it");
    let history = ceo.ok("GET", &format!("{base}/history/expenses/{after}"), None).await;
    assert!(history[0]["changes"].as_array().unwrap().iter().any(|c| c["field"] == "supply_check.commercial_reason"));
    let (status, _) = viewer.call("PUT", &format!("{base}/expenses/{after}/verification"), Some(supply.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A note added later is no new check: complete before and after, it keeps when and by whom it was completed (the
    // day the deferral of its input tax reads).
    let mut noted = supply.clone();
    noted["notes"] = json!("Price list of 2026 attached");
    let w = ceo.ok("PUT", &format!("{base}/expenses/{after}/verification"), Some(noted)).await;
    assert_eq!(
        (&w["supply_check"]["at"], &w["supply_check"]["by_name"], &w["supply_check"]["notes"]),
        (&v["supply_check"]["at"], &json!("accountant"), &json!("Price list of 2026 attached"))
    );
    // A standard check does not cover a supplier above AED 375,000; one with the bank's confirmation does.
    ceo.ok("POST", &format!("{base}/suppliers/{d}/checks"), Some(complete.clone())).await;
    ceo.ok("PUT", &format!("{base}/expenses/{enhanced}/verification"), Some(supply.clone())).await;
    assert_eq!(state(&mut ceo, &enhanced).await["supplier_ok"], false, "an enhanced check is needed");
    let mut full = complete.clone();
    (full["bank_confirmation"], full["public_review"]) = (json!(true), json!(true));
    let delta = ceo.ok("POST", &format!("{base}/suppliers/{d}/checks"), Some(full)).await;
    assert_eq!(delta["level"], "enhanced");
    assert_eq!(state(&mut ceo, &enhanced).await["at_risk"], false);
    let ret = ceo.ok("GET", &q4, None).await;
    let mut expected = vec![ten.clone(), over_limit.clone()];
    expected.sort();
    assert_eq!(flagged(&ret), expected, "{}", ret["checks"]);
    assert_eq!(ret["unverified_input_tax"], "525.00");
    assert_eq!(ret["changed_since_approval"], false, "recording checks is no change to the books");
    let filed = json!({ "reference": "VAT-2026-Q4", "filed_at": "2027-01-01" });
    assert_eq!(ceo.ok("POST", &format!("{q4}/mark-filed"), Some(filed)).await["status"], "filed");
    // A check of 1 October 2026 covers purchases up to 30 September 2027, then the supplier needs another.
    let last_day = buy(&mut ceo, "Echo Trading", "100000000005003", "2027-09-30", "12000").await;
    let next_day = buy(&mut ceo, "Echo Trading", "100000000005003", "2027-10-01", "12000").await;
    assert_eq!(state(&mut ceo, &last_day).await["supplier_ok"], true);
    assert_eq!(state(&mut ceo, &next_day).await["supplier_ok"], false, "expired");

    // Three address changes in 12 months are a risk indicator: a check then needs its explanation.
    for street in ["Street 1", "Street 2", "Street 3"] {
        let s = json!({ "name": "Bravo Trading", "trn": "100000000002003",
                        "address": { "street": street, "city": "Dubai", "emirate": "DXB", "country": "AE" } });
        ceo.ok("PUT", &format!("{base}/suppliers/{b}"), Some(s)).await;
    }
    let today = today().to_string();
    let listed = ceo.ok("GET", &format!("{base}/suppliers/{b}/checks"), None).await;
    assert_eq!((listed["changes"]["address"].as_i64(), listed["changes"]["staff"].as_i64()), (Some(3), Some(0)));
    let mut now = complete.clone();
    now["performed_on"] = json!(today);
    let risky = ceo.ok("POST", &format!("{base}/suppliers/{b}/checks"), Some(now.clone())).await;
    assert_eq!((risky["risk_address"].as_bool(), risky["level"].as_str()), (Some(true), Some("none")), "unexplained");
    now["risk_explanation"] = json!("Moved twice while its new warehouse was built");
    let explained =
        ceo.ok("PUT", &format!("{base}/suppliers/{b}/checks/{}", risky["id"].as_str().unwrap()), Some(now)).await;
    assert_eq!(explained["level"], "standard");
    let check_history =
        ceo.ok("GET", &format!("{base}/history/supplier_checks/{}", risky["id"].as_str().unwrap()), None).await;
    assert_eq!(check_history.as_array().unwrap().len(), 1, "the correction keeps the first answers");
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/suppliers/{a}/checks"),
            Some(json!({ "performed_on": "2099-01-01", "person": "legal" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "not in the future");

    // The register lists each check with its evidence files, the policy first.
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].clone();
    let policy = json!({ "implementer": me, "reviewer": me, "supervisor": me, "responsibilities": "The CFO approves new suppliers",
                         "adopted_on": "2026-10-01" });
    let saved = ceo.ok("PUT", &format!("{base}/tax-settings/verification"), Some(policy)).await;
    assert_eq!((saved["complete"].as_bool(), saved["names"]["implementer"].as_str()), (Some(true), Some("Aisha")));
    let (status, err) = ceo
        .call("PUT", &format!("{base}/tax-settings/verification"), Some(json!({ "implementer": uuid::Uuid::now_v7() })))
        .await;
    assert_eq!((status, err["fields"]["implementer"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let (status, _) = accountant.call("PUT", &format!("{base}/tax-settings/verification"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "owners and admins set the policy");
    let evidence = json!({ "filename": "bank-letter.csv", "file": data_url("text/csv", b"bank,account\nADCB,yes\n"),
                           "links": [{ "kind": "supplier_check", "id": delta["id"] }] });
    ceo.ok("POST", &format!("{base}/files"), Some(evidence)).await;
    let (status, csv) = ceo.call("GET", &format!("{base}/suppliers/checks/export?format=csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    let csv = csv.as_str().unwrap_or_default().to_string();
    let rows: Vec<&str> = csv.lines().filter(|l| l.contains("Delta Trading")).collect();
    assert_eq!(rows.len(), 2, "{csv}");
    assert!(rows.iter().any(|r| r.contains("bank-letter.csv") && r.contains("enhanced")), "{csv}");
    assert!(csv.trim_end().lines().last().is_some_and(|l| l.contains("signature")), "sealed");
    let (status, pdf) = ceo.call("GET", &format!("{base}/suppliers/checks/export?format=pdf"), None).await;
    assert!(status == StatusCode::OK && pdf.as_str().is_some_and(|b| b.starts_with("%PDF")), "{status}");
    let path = format!("{base}/expenses/{last_day}");
    ceo.ok("PUT", &format!("{path}/verification"), Some(supply.clone())).await;
    assert_eq!(state(&mut ceo, &last_day).await["supply_ok"], true);
    let mut edited = ceo.ok("GET", &path, None).await;
    edited["notes"] = json!("Office copy");
    let mut edited = ceo.ok("PUT", &path, Some(edited)).await;
    assert_eq!(state(&mut ceo, &last_day).await["supply_ok"], true);
    edited["description"] = json!("Different services");
    ceo.ok("PUT", &path, Some(edited)).await;
    assert!(ceo.ok("GET", &format!("{path}/verification"), None).await["supply_check"].is_null());
    ceo.ok("PUT", &format!("{path}/verification"), Some(supply)).await;
    let mut edited = ceo.ok("GET", &path, None).await;
    edited["supplier_name"] = json!("Delta Trading");
    edited["supplier_trn"] = json!("100000000004003");
    ceo.ok("PUT", &path, Some(edited)).await;
    assert!(ceo.ok("GET", &format!("{path}/verification"), None).await["supply_check"].is_null());

    // The policy names members (Art. 5(4)): one who left the company leaves it incomplete.
    let them = accountant.ok("GET", "/api/me", None).await["user"]["id"].clone();
    let policy = json!({ "implementer": them, "reviewer": me, "supervisor": me, "responsibilities": "The CFO approves new suppliers" });
    assert_eq!(ceo.ok("PUT", &format!("{base}/tax-settings/verification"), Some(policy)).await["complete"], true);
    let (status, _) = ceo.call("DELETE", &format!("{base}/members/{}", them.as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left = ceo.ok("GET", &format!("{base}/tax-settings/verification"), None).await;
    assert_eq!((left["complete"].as_bool(), left["names"]["implementer"].as_str()), (Some(false), None), "{left}");
}

#[tokio::test]
async fn historical_match_does_not_pay_new_batch() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, main_id) = bills_company(&app, "partial-batch").await;
    ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Pi Paper","iban":"AE580260001015333439201"})))
        .await;
    let bank = format!("{base}/bank");
    let batches = format!("{base}/payment-batches");
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    // A previous line paid only part of one bill and belongs to neither of these batches.
    let make_bill = async |ceo: &mut Browser, number: &str, amount: &str| {
        id(&ceo.ok("POST",&format!("{base}/expenses"),Some(json!({"date":day(-4),"supplier_name":"Pi Paper","document_number":number,"description":"Paper","category":"office","currency":"AED","net_amount":amount,"vat_amount":"0","treatment":"standard","due_date":day(1)}))).await)
    };
    let first = make_bill(&mut ceo, "PI-A", "100").await;
    let second = make_bill(&mut ceo, "PI-B", "25").await;
    let pay_line = async |ceo: &mut Browser, bill: &str, amount: &str| {
        let entry = ceo
            .ok(
                "POST",
                &format!("{bank}/accounts/{main_id}/entries"),
                Some(json!({"date":day(0),"description":"Pi Paper","amount":amount})),
            )
            .await;
        let path = format!("{bank}/transactions/{}", id(&entry));
        ceo.ok("POST", &format!("{path}/match"), Some(json!({"links":[{"kind":"expense","id":bill}]}))).await;
    };
    pay_line(&mut ceo, &first, "-40").await;
    let make = || Some(json!({"account_id":main_id,"expense_ids":[first,second]}));
    let cancellable = id(&ceo.ok("POST", &batches, make()).await);
    ceo.ok("POST", &format!("{batches}/{cancellable}/cancel"), None).await;
    let partial = id(&ceo.ok("POST", &batches, make()).await);
    ceo.ok("POST", &format!("{batches}/{partial}/mark-sent"), None).await;
    pay_line(&mut ceo, &second, "-25").await;
    assert_eq!(ceo.ok("GET", &format!("{batches}/{partial}"), None).await["status"], "sent");
    assert_eq!(ceo.ok("GET", &format!("{base}/expenses/{first}"), None).await["open_balance"], "60.00");
    pay_line(&mut ceo, &first, "-60").await;
    assert_eq!(ceo.ok("GET", &format!("{batches}/{partial}"), None).await["status"], "paid");
}

/// A batch whose first bill a line paid under the public release (before bills had payments: the link has no payment
/// id, the bill is paid by its date) is paid once its other bill is matched now.
#[tokio::test]
async fn batch_matched_partly_before_bill_payments_is_paid_by_the_rest() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut ceo = Browser::new(&app);
    let run = crypto::hex(&crypto::random_bytes::<4>());
    ceo.register("Aisha", &format!("legacy-batch-{run}@falcon.ae"), "correct horse battery staple").await;
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": {
        "legal_name": "Falcon Legacy LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100765432100003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } } }))).await;
    let (cid, recovery) = (made["company"]["id"].as_str().unwrap(), made["recovery_key"].as_str().unwrap().to_string());
    let base = format!("/api/companies/{cid}");
    let main = json!({ "name": "Current", "iban": "AE950210000000693123456" });
    let main_id =
        ceo.ok("POST", &format!("{base}/bank/accounts"), Some(main)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Pi Paper","iban":"AE580260001015333439201"})))
        .await;
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let mut bills = Vec::new();
    for (number, amount) in [("PI-A", "100"), ("PI-B", "25")] {
        let bill = json!({"date":day(-4),"supplier_name":"Pi Paper","document_number":number,"description":"Paper",
            "category":"office","currency":"AED","net_amount":amount,"vat_amount":"0","treatment":"standard","due_date":day(1)});
        bills.push(id(&ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await));
    }
    let batches = format!("{base}/payment-batches");
    let batch = id(&ceo.ok("POST", &batches, Some(json!({"account_id":main_id,"expense_ids":bills}))).await);
    ceo.ok("POST", &format!("{batches}/{batch}/mark-sent"), None).await;
    let bank = format!("{base}/bank");
    let pay_line = async |ceo: &mut Browser, bill: &str, amount: &str| {
        let entry = ceo
            .ok(
                "POST",
                &format!("{bank}/accounts/{main_id}/entries"),
                Some(json!({"date":day(0),"description":"Pi Paper","amount":amount})),
            )
            .await;
        ceo.ok(
            "POST",
            &format!("{bank}/transactions/{}/match", id(&entry)),
            Some(json!({"links":[{"kind":"expense","id":bill}]})),
        )
        .await;
        id(&entry)
    };
    let first = pay_line(&mut ceo, &bills[0], "-100").await;
    // As the public release stored them: the link without a payment id, the bill paid by its date.
    edit_sealed(&db, &base, &recovery, "bank_transactions", &first, |d| d["links"][0]["payment_id"] = Value::Null)
        .await;
    let code = ceo.ok("GET", &format!("{bank}/accounts"), None).await["accounts"][0]["ledger_code"].clone();
    edit_sealed(&db, &base, &recovery, "expenses", &bills[0], |d| {
        let o = d.as_object_mut().unwrap();
        o.remove("payments");
        o.remove("due_date");
        o.insert("paid_at".into(), json!(day(0)));
        o.insert("payment_method".into(), json!("bank_transfer"));
        o.insert("paid_account".into(), code);
    })
    .await;
    assert_eq!(ceo.ok("GET", &format!("{batches}/{batch}"), None).await["status"], "sent");
    pay_line(&mut ceo, &bills[1], "-25").await;
    assert_eq!(ceo.ok("GET", &format!("{batches}/{batch}"), None).await["status"], "paid");
}

#[tokio::test]
async fn bill_payment_and_batch_compete_under_the_bill_lock() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut owner, base, account) = bills_company(&app, "batch-race").await;
    let profile = owner
        .ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Paper Mill","iban":"AE070331234567890123456"})))
        .await;
    let bill = owner.ok("POST",&format!("{base}/expenses"),Some(json!({"date":day(-1),"supplier_name":"Paper Mill",
        "supplier_id":profile["id"],"description":"Paper","document_number":"PM-50","category":"office","currency":"AED",
        "net_amount":"100","vat_amount":"0","treatment":"standard","due_date":day(1)}))).await;
    let id = bill["id"].as_str().unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT id FROM expenses WHERE id=$1::uuid FOR UPDATE").bind(id).execute(&mut *tx).await.unwrap();
    let mut other = owner.clone();
    let payment = format!("{base}/expenses/{id}/payments");
    let batches = format!("{base}/payment-batches");
    let pay = owner.call("POST", &payment, Some(json!({"date":day(0),"amount":"100"})));
    let reserve = async {
        common::wait_blocked(&db, 1, "FROM expenses").await;
        other.call("POST", &batches, Some(json!({"account_id":account,"expense_ids":[id]}))).await
    };
    tokio::pin!(reserve);
    let release = async {
        let early = tokio::select! {
            result=&mut reserve=>Some(result),
            ()=common::wait_blocked(&db,2,"FROM expenses")=>None,
        };
        tx.commit().await.unwrap();
        match early {
            Some(r) => r,
            None => reserve.await,
        }
    };
    let (paid, batched) = tokio::join!(pay, release);
    assert!(paid.0.is_success(), "{paid:?}");
    assert_eq!(batched.0, StatusCode::CONFLICT, "{batched:?}");
}

/// FTA Decision 13/2026 Art. 4(2)(a): a payment to an account outside the supplier's country of incorporation needs a
/// reasonable commercial explanation. A batch pays such a purchase by transfer only once its supply check records one;
/// purchases the decision does not cover (under AED 10,000, dated before 1 October 2026) are paid as before.
#[tokio::test]
async fn batch_to_an_account_abroad_needs_the_explanation() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, account) = bills_company(&app, "abroad").await;
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    // Incorporated in the UAE, paid into a London account.
    let steel = json!({ "name": "Gulf Steel LLC", "trn": "100000000007003", "address": dubai, "iban": "GB82WEST12345698765432" });
    ceo.ok("POST", &format!("{base}/suppliers"), Some(steel)).await;
    let bill = async |ceo: &mut Browser, date: &str, net: &str, number: &str| {
        let vat = (net.parse::<Decimal>().unwrap() * Decimal::new(5, 2)).round_dp(2).to_string();
        let b = json!({ "date": date, "supplier_name": "Gulf Steel LLC", "supplier_trn": "100000000007003",
                        "document_number": number, "description": "Steel", "category": "cost_of_sales", "currency": "AED",
                        "net_amount": net, "vat_amount": vat, "treatment": "standard", "pay_later": true });
        ceo.ok("POST", &format!("{base}/expenses"), Some(b)).await["id"].as_str().unwrap().to_string()
    };
    let covered = bill(&mut ceo, "2026-10-05", "12000", "GS-1").await;
    let small = bill(&mut ceo, "2026-10-06", "9999.99", "GS-2").await;
    let earlier = bill(&mut ceo, "2026-09-30", "12000", "GS-3").await;
    let batches = format!("{base}/payment-batches");
    let pay = |ids: &[&str]| json!({ "account_id": account, "expense_ids": ids });
    let (status, err) = ceo.call("POST", &batches, Some(pay(&[&small, &covered]))).await;
    assert_eq!(
        (status, err["fields"]["expense_ids.1"].as_str(), err["fields"]["expense_ids.0"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("foreign_account"), None),
        "{err}"
    );
    ceo.ok("POST", &batches, Some(pay(&[&small, &earlier]))).await;
    // By cheque nothing goes to that account.
    let cheques = json!({ "account_id": account, "expense_ids": [covered], "method": "cheque" });
    let by_cheque = ceo.ok("POST", &batches, Some(cheques)).await;
    ceo.ok("POST", &format!("{batches}/{}/cancel", by_cheque["id"].as_str().unwrap()), None).await;
    let supply = json!({ "commercial_reason": "Our steel supplier", "market_price": true, "licensed_activity": true,
                         "goods_origin": true, "unusual_payment": true,
                         "payment_explanation": "Paid to its parent's treasury account in London under the group's agreement" });
    ceo.ok("PUT", &format!("{base}/expenses/{covered}/verification"), Some(supply)).await;
    ceo.ok("POST", &batches, Some(pay(&[&covered]))).await;
}

/// Undoing the bank line that paid a batch takes the batch's bills back in the write that takes their payment off:
/// a batch made meanwhile finds the bill still paid, never free for a second payment instruction.
#[tokio::test]
async fn undone_batch_line_keeps_its_bills_from_another_batch() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut owner, base, account) = bills_company(&app, "batch-undo").await;
    let profile = owner
        .ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Paper Mill","iban":"AE070331234567890123456"})))
        .await;
    let bill = owner.ok("POST",&format!("{base}/expenses"),Some(json!({"date":day(-1),"supplier_name":"Paper Mill",
        "supplier_id":profile["id"],"description":"Paper","document_number":"PM-51","category":"office","currency":"AED",
        "net_amount":"100","vat_amount":"0","treatment":"standard","due_date":day(1)}))).await;
    let bill_id = bill["id"].as_str().unwrap().to_string();
    let batches = format!("{base}/payment-batches");
    let make = json!({"account_id":account,"expense_ids":[bill_id]});
    let first = owner.ok("POST", &batches, Some(make.clone())).await["id"].as_str().unwrap().to_string();
    owner.ok("POST", &format!("{batches}/{first}/mark-sent"), None).await;
    let bank = format!("{base}/bank");
    let entry = json!({"date":day(0),"description":"Paper Mill","amount":"-100"});
    let line = owner.ok("POST", &format!("{bank}/accounts/{account}/entries"), Some(entry)).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let to_batch = json!({ "links": [{ "kind": "batch", "id": first }] });
    owner.ok("POST", &format!("{bank}/transactions/{line}/match"), Some(to_batch)).await;
    assert_eq!(owner.ok("GET", &format!("{batches}/{first}"), None).await["status"], "paid");

    // The undo waits on the paid batch; another batch is asked for the bill meanwhile.
    let mut gate = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM payment_batches WHERE id = $1::uuid FOR UPDATE")
        .bind(&first)
        .execute(&mut *gate)
        .await
        .unwrap();
    let mut tab = owner.clone();
    let reset = format!("{bank}/transactions/{line}/reset");
    let (undone, second) = tokio::join!(tab.call("POST", &reset, None), async {
        common::wait_blocked(&db, 1, "FROM payment_batches").await;
        let second = owner.call("POST", &batches, Some(make.clone())).await;
        gate.commit().await.unwrap();
        second
    });
    assert_eq!(undone.0, StatusCode::OK, "{undone:?}");
    assert!(!second.0.is_success(), "the bill is paid or reserved: {second:?}");
    assert_eq!(owner.ok("GET", &format!("{batches}/{first}"), None).await["status"], "sent");
    let (status, err) = owner.call("POST", &batches, Some(make)).await;
    assert_eq!((status, err["fields"]["expense_ids.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("in_batch")));
}

/// Two bills of a sent batch, each paid by its own bank line: the second line's match settles the batch while the first
/// line's match is being undone. The batch is read under its lock, so it is paid only once both bills are: the first
/// bill stays in the batch, never released for a second payment instruction.
#[tokio::test]
async fn a_batch_settled_while_one_of_its_lines_is_undone_stays_sent() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut owner, base, account) = bills_company(&app, "batch-race").await;
    let profile = owner
        .ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Paper Mill","iban":"AE070331234567890123456"})))
        .await;
    let mut bill = async |number: &str, net: &str| {
        let bill = json!({"date":day(-1),"supplier_name":"Paper Mill","supplier_id":profile["id"],"description":"Paper",
            "document_number":number,"category":"office","currency":"AED","net_amount":net,"vat_amount":"0",
            "treatment":"standard","due_date":day(1)});
        owner.ok("POST", &format!("{base}/expenses"), Some(bill)).await["id"].as_str().unwrap().to_string()
    };
    let (first, second) = (bill("PM-61", "100").await, bill("PM-62", "200").await);
    let batches = format!("{base}/payment-batches");
    let make = json!({"account_id":account,"expense_ids":[first, second]});
    let batch = owner.ok("POST", &batches, Some(make)).await["id"].as_str().unwrap().to_string();
    owner.ok("POST", &format!("{batches}/{batch}/mark-sent"), None).await;
    let bank = format!("{base}/bank");
    let mut line = async |amount: &str| {
        let entry = json!({"date":day(0),"description":"Paper Mill","amount":amount});
        owner.ok("POST", &format!("{bank}/accounts/{account}/entries"), Some(entry)).await["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (line1, line2) = (line("-100").await, line("-200").await);
    let pays = |bill: &str| json!({ "links": [{ "kind": "expense", "id": bill }] });
    owner.ok("POST", &format!("{bank}/transactions/{line1}/match"), Some(pays(&first))).await;
    assert_eq!(owner.ok("GET", &format!("{batches}/{batch}"), None).await["status"], "sent");

    // The undo of the first line waits on the batch, its bill's payment taken off but not committed; the second line's
    // match waits on it too. What a batch marked paid releases (its bills) is held a little longer.
    let mut row = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *row).await.unwrap();
    sqlx::query("SELECT 1 FROM payment_batches WHERE id = $1::uuid FOR UPDATE")
        .bind(&batch)
        .execute(&mut *row)
        .await
        .unwrap();
    let mut items = db.begin().await.unwrap();
    common::lock_table(&mut items, "LOCK TABLE payment_batch_items IN SHARE MODE").await;
    let (mut tab, reset) = (owner.clone(), format!("{bank}/transactions/{line1}/reset"));
    let resetting = tokio::spawn(async move { tab.call("POST", &reset, None).await });
    common::wait_behind(&db, holder, 1).await;
    let (mut tab, matched) = (owner.clone(), format!("{bank}/transactions/{line2}/match"));
    let matching = tokio::spawn(async move { tab.call("POST", &matched, Some(pays(&second))).await });
    common::wait_behind(&db, holder, 2).await;
    row.commit().await.unwrap();
    let (status, body) = resetting.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    items.commit().await.unwrap();
    let (status, body) = matching.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        owner.ok("GET", &format!("{batches}/{batch}"), None).await["status"],
        "sent",
        "the first bill is unpaid"
    );
    let again = json!({"account_id":account,"expense_ids":[first]});
    let (status, err) = owner.call("POST", &batches, Some(again)).await;
    assert_eq!((status, err["fields"]["expense_ids.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("in_batch")));
}

/// Two members on one profile: the second save, made from the version the first one replaced, is refused and the first
/// one's bank details stay. Without a version the last save wins, and a version that is no time is a field error.
#[tokio::test]
async fn a_supplier_changed_meanwhile_is_not_overwritten() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut ceo, base, _) = bills_company(&app, "versions").await;
    let made = ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": "New supplier" }))).await;
    let same = ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": "New supplier" }))).await;
    assert_eq!(same["id"], made["id"], "the name is known: the same profile");
    let path = format!("{base}/suppliers/{}", made["id"].as_str().unwrap());
    let save = |name: &str, iban: Option<&str>, seen: &Value| json!({ "name": name, "iban": iban, "updated_at": seen });
    let abc = save("ABC Trading", Some("AE070331234567890123456"), &made["updated_at"]);
    let abc = ceo.ok("PUT", &path, Some(abc)).await;
    let (status, err) = ceo.call("PUT", &path, Some(save("XYZ LLC", None, &same["updated_at"]))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("supplier_changed")), "{err}");
    let kept = ceo.ok("GET", &path, None).await["supplier"].clone();
    assert_eq!((kept["name"].as_str(), kept["iban"].as_str()), (Some("ABC Trading"), Some("AE070331234567890123456")));
    // From the version saved last it goes through, and so does a save that names none.
    let renamed = ceo.ok("PUT", &path, Some(save("ABC General", abc["iban"].as_str(), &abc["updated_at"]))).await;
    assert_eq!(renamed["name"], "ABC General");
    let last = ceo.ok("PUT", &path, Some(json!({ "name": "ABC", "iban": abc["iban"] }))).await;
    assert_eq!(last["name"], "ABC");
    let (status, err) = ceo.call("PUT", &path, Some(save("ABC", abc["iban"].as_str(), &json!("yesterday")))).await;
    assert_eq!((status, err["fields"]["updated_at"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
}

/// Bills of 1,260 and 735, an open credit note of 210 and an advance of 100: the supplier's page says what our statement of
/// the supplier does, 1,685, and lists what is not used yet. Applied to a bill, the credit note is off the list.
#[tokio::test]
async fn the_supplier_page_says_what_the_statement_does() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url)));
    let (mut ceo, base, _) = bills_company(&app, "owed").await;
    let sup = format!("{base}/suppliers");
    let gulf = ceo.ok("POST", &sup, Some(json!({ "name": "Gulf Paper", "trn": "100123456700003" }))).await;
    let one = format!("{sup}/{}", gulf["id"].as_str().unwrap());
    let page = link(ceo.ok("POST", &format!("{one}/portal"), Some(json!({}))).await["url"].as_str().unwrap());
    let purchase = |number: &str, net: &str, vat: &str, more: Value| {
        let mut e = json!({ "date": day(-20), "due_date": day(10), "supplier_id": gulf["id"], "supplier_name": "Gulf Paper",
            "supplier_trn": "100123456700003", "document_number": number, "description": "Paper", "category": "office",
            "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard" });
        e.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        e.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        e
    };
    let mut ids = Vec::new();
    for e in [
        purchase("B-1", "1200", "60", json!({})),
        purchase("B-2", "700", "35", json!({})),
        purchase("CN-1", "200", "10", json!({ "credit_note": true, "original_document": "B-1" })),
        purchase(
            "ADV",
            "100",
            "0",
            json!({ "category": "supplier_advance", "treatment": "out_of_scope", "due_date": null }),
        ),
    ] {
        ids.push(ceo.ok("POST", &format!("{base}/expenses"), Some(e)).await["id"].as_str().unwrap().to_string());
    }
    let shown = async |ceo: &mut Browser| {
        ceo.ok("POST", &format!("{base}/automation/run"), None).await;
        let p = view(&app, &page).await.1.unwrap();
        let statement = ceo.ok("GET", &format!("{one}/statement?from={}&to={}", day(-30), day(0)), None).await;
        assert_eq!(p["balances"][0]["amount"], statement["accounts"][0]["closing"], "{p} {statement}");
        (dec(&p["balances"][0]["amount"]), numbers(&p["credits"]))
    };
    let names = |list: &[&str]| list.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(shown(&mut ceo).await, (Decimal::from(1685), names(&["ADV", "CN-1"])));
    let apply = json!({ "credit_note_id": ids[2] });
    ceo.ok("POST", &format!("{base}/expenses/{}/apply-credit", ids[0]), Some(apply)).await;
    assert_eq!(shown(&mut ceo).await, (Decimal::from(1685), names(&["ADV"])));
}

#[tokio::test]
async fn an_order_shows_in_the_portal_of_one_supplier() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url)));
    let (mut ceo, base, _) = bills_company(&app, "namesakes").await;
    let (sup, pos) = (format!("{base}/suppliers"), format!("{base}/purchase-orders"));
    let mut ids = Vec::new();
    let mut links = Vec::new();
    for trn in ["100123456700003", "100123456800003"] {
        let s = ceo.ok("POST", &sup, Some(json!({ "name": "Al Noor", "trn": trn }))).await;
        let id = s["id"].as_str().unwrap().to_string();
        let made = ceo.ok("POST", &format!("{sup}/{id}/portal"), Some(json!({}))).await;
        links.push(link(made["url"].as_str().unwrap()));
        ids.push(id);
    }
    let po = |trn: Option<&str>, supplier: Option<&str>| {
        json!({ "supplier": { "name": "AL NOOR", "trn": trn, "country": "AE" }, "supplier_id": supplier,
                "issue_date": day(0), "currency": "AED",
                "lines": [{ "description": "Paper", "quantity": "1", "unit_code": "C62", "unit_price": "10", "tax_category": "S" }] })
    };
    let refresh = format!("{base}/automation/run");
    let shown = async |ceo: &mut Browser| {
        ceo.ok("POST", &refresh, None).await;
        let mut out = Vec::new();
        for l in &links {
            out.push(numbers(&view(&app, l).await.1.unwrap()["orders"]));
        }
        (out.remove(0), out.remove(0))
    };
    // No TRN and two suppliers of that name: neither sees its prices, nor may answer it.
    let open = ceo.ok("POST", &pos, Some(po(None, None))).await;
    assert_eq!(open["supplier_id"], Value::Null);
    let (open_id, open_no) = (open["id"].as_str().unwrap(), open["number"].as_str().unwrap().to_string());
    ceo.ok("POST", &format!("{pos}/{open_id}/mark-sent"), None).await;
    assert_eq!(shown(&mut ceo).await, (vec![], vec![]));
    let answer = json!({ "decision": "accepted", "version": "x" });
    for l in &links {
        let (status, err) =
            public(&app, l, "POST", &format!("/orders/{open_id}"), Some(answer.clone()), &l.proof).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_closed")));
    }
    // Chosen: that one's only. A supplier it cannot be is refused.
    let other = ceo.ok("POST", &sup, Some(json!({ "name": "Desert Ink" }))).await;
    let pick = format!("{pos}/{open_id}/supplier");
    let (status, err) = ceo.call("PUT", &pick, Some(json!({ "supplier_id": other["id"] }))).await;
    assert_eq!((status, err["fields"]["supplier_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    ceo.ok("PUT", &pick, Some(json!({ "supplier_id": ids[1] }))).await;
    assert_eq!(shown(&mut ceo).await, (vec![], vec![open_no.clone()]));
    // Accepted by that supplier, it stays with it: while the answer waits and once it is in the order.
    let page = view(&app, &links[1]).await.1.unwrap();
    let accepted = json!({ "decision": "accepted", "version": page["orders"][0]["version"] });
    let (status, body) =
        public(&app, &links[1], "POST", &format!("/orders/{open_id}"), Some(accepted), &links[1].proof).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for step in ["waiting", "written"] {
        let (status, err) = ceo.call("PUT", &pick, Some(json!({ "supplier_id": ids[0] }))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_answered")), "{step}: {err}");
        let order = ceo.ok("GET", &format!("{pos}/{open_id}"), None).await;
        assert_eq!((&order["supplier_id"], &order["supplier_ack"]["decision"]), (&json!(ids[1]), &json!("accepted")));
    }
    ceo.ok("PUT", &pick, Some(json!({ "supplier_id": ids[1] }))).await;
    // By its TRN, and by the supplier chosen on the order itself.
    let by_trn = ceo.ok("POST", &pos, Some(po(Some("100123456700003"), None))).await;
    assert_eq!(by_trn["supplier_id"], json!(ids[0]));
    let by_choice = ceo.ok("POST", &pos, Some(po(None, Some(&ids[0])))).await;
    for o in [&by_trn, &by_choice] {
        ceo.ok("POST", &format!("{pos}/{}/mark-sent", o["id"].as_str().unwrap()), None).await;
    }
    let mut first = vec![by_trn["number"].as_str().unwrap().to_string(), by_choice["number"].as_str().unwrap().into()];
    first.sort();
    assert_eq!(shown(&mut ceo).await, (first, vec![open_no]));
}

/// Paid without a payment batch: the supplier's page shows the payment and says of a bill paid in part that it is.
#[tokio::test]
async fn a_payment_recorded_by_hand_shows_in_the_portal() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url)));
    let (mut ceo, base, account) = bills_company(&app, "by-hand").await;
    let (sup, exp) = (format!("{base}/suppliers"), format!("{base}/expenses"));
    let supplier =
        ceo.ok("POST", &sup, Some(json!({ "name": "Gulf Supplies LLC", "trn": "100222333444003" }))).await["id"]
            .clone();
    let bill = |number: &str, net: &str, vat: &str, extra: Value| {
        let mut b = json!({ "date": day(-9), "supplier_id": supplier, "supplier_name": "Gulf Supplies LLC",
                            "supplier_trn": "100222333444003", "document_number": number, "description": "Stock",
                            "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat,
                            "treatment": "standard", "payment_method": "bank_transfer" });
        b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        b
    };
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    // 2,100 of which 600 is paid by hand; 300 paid by a bank line; 105 in cash when bought; 1,000 with 400 credited.
    let part = id(&ceo.ok("POST", &exp, Some(bill("GS-1", "2000", "100", json!({ "due_date": day(20) })))).await);
    let by_hand = json!({ "date": day(-5), "amount": "600", "reference": "ask Omar before paying more" });
    ceo.ok("POST", &format!("{exp}/{part}/payments"), Some(by_hand)).await;
    let line = id(&ceo.ok("POST", &exp, Some(bill("GS-2", "300", "0", json!({ "pay_later": true })))).await);
    ceo.ok("POST", &exp, Some(bill("GS-3", "100", "5", json!({ "payment_method": "cash" })))).await;
    let credited = id(&ceo.ok("POST", &exp, Some(bill("GS-4", "1000", "0", json!({ "pay_later": true })))).await);
    let credit = bill("GS-C1", "400", "0", json!({ "credit_note": true, "pay_later": true }));
    let credit = id(&ceo.ok("POST", &exp, Some(credit)).await);
    let apply = json!({ "credit_note_id": credit });
    ceo.ok("POST", &format!("{exp}/{credited}/apply-credit"), Some(apply)).await;
    let statement = format!("Date,Description,Amount\n{},GULF,-300.00\n", day(-3));
    ceo.ok("POST", &format!("{base}/bank/accounts/{account}/import"), Some(json!({ "content": statement }))).await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={account}"), None).await;
    let matching = format!("{base}/bank/transactions/{}/match", lines["items"][0]["id"].as_str().unwrap());
    ceo.ok("POST", &matching, Some(json!({ "links": [{ "kind": "expense", "id": line }] }))).await;

    let made = ceo.ok("POST", &format!("{sup}/{}/portal", supplier.as_str().unwrap()), Some(json!({}))).await;
    let page = view(&app, &link(made["url"].as_str().unwrap())).await.1.unwrap();
    let bill = |number: &str| {
        let b = page["bills"].as_array().unwrap().iter().find(|b| b["number"] == number).unwrap();
        (b["state"].as_str().unwrap().to_string(), b["outstanding"].as_str().unwrap().to_string())
    };
    assert_eq!(bill("GS-1"), ("partly_paid".into(), "1500.00".into()));
    assert_eq!(bill("GS-2"), ("paid".into(), "0.00".into()));
    assert_eq!(bill("GS-4"), ("unpaid".into(), "600.00".into()), "a credit note is no payment");
    let paid: Vec<(String, String, Decimal)> = page["payments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["date"].as_str().unwrap().into(), p["number"].as_str().unwrap().into(), dec(&p["amount"])))
        .collect();
    assert_eq!(
        paid,
        [
            (day(-3), "GS-2".to_string(), Decimal::from(300)),
            (day(-5), "GS-1".to_string(), Decimal::from(600)),
            (day(-9), "GS-3".to_string(), Decimal::from(105)),
        ]
    );
    assert_eq!(page["remittances"], json!([]));
    assert!(!page.to_string().contains("ask Omar"), "the buyer's own reference stays with it");
}

/// A bill of AED 1,000 paid by a batch's cheque, of which the bank paid 400: the remittance says 1,000, the payments
/// say -1,000 and +400. Together 400 is paid and 600 owed.
#[tokio::test]
async fn a_cheque_paid_in_part_leaves_the_rest_owed_in_the_portal() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url)));
    let (mut ceo, base, account) = bills_company(&app, "part-cheque").await;
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let supplier = json!({ "name": "Gulf Supplies LLC", "trn": "100222333444003" });
    let supplier = id(&ceo.ok("POST", &format!("{base}/suppliers"), Some(supplier)).await);
    let bill = json!({ "date": day(-9), "supplier_id": supplier, "supplier_name": "Gulf Supplies LLC",
                       "supplier_trn": "100222333444003", "document_number": "GS-1", "description": "Stock",
                       "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "0",
                       "treatment": "exempt", "pay_later": true });
    let bill = id(&ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await);
    let batches = format!("{base}/payment-batches");
    let batch = json!({ "account_id": account, "expense_ids": [bill], "method": "cheque" });
    let batch = id(&ceo.ok("POST", &batches, Some(batch)).await);
    let sent = ceo.ok("POST", &format!("{batches}/{batch}/mark-sent"), Some(json!({}))).await;
    let cheque = sent["cheques"][0].as_str().unwrap().to_string();
    let made = ceo.ok("POST", &format!("{base}/suppliers/{supplier}/portal"), Some(json!({}))).await;
    let link = link(made["url"].as_str().unwrap());
    let page = view(&app, &link).await.1.unwrap();
    assert_eq!((dec(&page["remittances"][0]["amount"]), &page["payments"]), (Decimal::from(1000), &json!([])));

    let part = json!({ "date": day(0), "amount": "400" });
    ceo.ok("POST", &format!("{base}/cheques/{cheque}/partial"), Some(part)).await;
    let page = view(&app, &link).await.1.unwrap();
    let mut paid: Vec<Decimal> = page["payments"].as_array().unwrap().iter().map(|p| dec(&p["amount"])).collect();
    paid.sort();
    assert_eq!(paid, [Decimal::from(-1000), Decimal::from(400)]);
    let told: Decimal = page["remittances"].as_array().unwrap().iter().map(|r| dec(&r["amount"])).sum();
    assert_eq!(told + paid.iter().sum::<Decimal>(), Decimal::from(400));
    let b = &page["bills"][0];
    assert_eq!((dec(&b["outstanding"]), b["state"].as_str()), (Decimal::from(600), Some("partly_paid")), "{b}");
}
