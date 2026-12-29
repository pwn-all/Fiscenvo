//! End-to-end test of the sales track: quotes, share links, customer email, recurring invoices and
//! payment reminders. `DATABASE_URL_TEST=postgres://… cargo test --test sales` (skipped when unset).

mod common;
#[path = "scenarios/support.rs"]
mod support;

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

fn today() -> time::Date {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
}

/// Decoded text parts and attachment file names of a raw (possibly multipart) message.
fn parse_mail(raw: &str) -> (String, Vec<String>) {
    use base64::Engine;
    let decode = |headers: &str, body: &str| -> String {
        let h = headers.to_ascii_lowercase();
        if h.contains("content-transfer-encoding: base64") {
            let clean: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(clean).unwrap_or_default())
                .into_owned()
        } else if h.contains("quoted-printable") {
            let joined = body.replace("=\n", "");
            let mut out = Vec::new();
            let b = joined.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'=' && i + 2 < b.len() {
                    if let Ok(x) = u8::from_str_radix(&joined[i + 1..i + 3], 16) {
                        out.push(x);
                        i += 3;
                        continue;
                    }
                }
                out.push(b[i]);
                i += 1;
            }
            String::from_utf8_lossy(&out).into_owned()
        } else {
            body.to_string()
        }
    };
    let boundary = raw.split("boundary=\"").nth(1).and_then(|r| r.split('"').next());
    let chunks: Vec<&str> = match boundary {
        Some(b) => raw.split(&format!("--{b}")).skip(1).collect(),
        None => vec![raw],
    };
    let (mut text, mut files) = (String::new(), Vec::new());
    for chunk in chunks {
        let (headers, body) = chunk.trim_start_matches('\n').split_once("\n\n").unwrap_or((chunk, ""));
        if let Some(name) = headers.split("filename=\"").nth(1).and_then(|r| r.split('"').next()) {
            files.push(name.to_string());
        } else if headers.to_ascii_lowercase().contains("text/plain") {
            text += &decode(headers, body);
        }
    }
    (text, files)
}

async fn wait_mail(inbox: &Arc<Mutex<Vec<String>>>, needle: &str) -> (String, Vec<String>) {
    for _ in 0..60 {
        if let Some(m) = inbox.lock().unwrap().iter().map(|m| parse_mail(m)).find(|m| m.0.contains(needle)) {
            return m;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no email containing {needle:?}");
}

fn count_mail(inbox: &Arc<Mutex<Vec<String>>>, needle: &str) -> usize {
    inbox.lock().unwrap().iter().filter(|m| parse_mail(m).0.contains(needle)).count()
}

/// Puts `snap` behind a link as an earlier version did: the whole document (`opens`: under the link's key).
async fn whole_snapshot(db: &sqlx::PgPool, link: &Value, snap: &Value, opens: bool) {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let (id, url) = (link["id"].as_str().unwrap(), link["url"].as_str().unwrap());
    let key = crypto::b64u_decode(url.split_once('#').unwrap().1).unwrap();
    let nonce = crypto::random_bytes::<12>();
    let mut blob = snap.to_string().into_bytes();
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap())
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(format!("share:{id}").as_bytes()),
            &mut blob,
        )
        .unwrap();
    if !opens {
        blob[0] ^= 1;
    }
    sqlx::query("UPDATE shares SET nonce = $2, blob = $3, trim_snapshot = true WHERE id = $1::uuid")
        .bind(id)
        .bind(nonce.as_slice())
        .bind(blob)
        .execute(db)
        .await
        .unwrap();
}

/// Opens a share link the way the customer's browser does: fetch the ciphertext, decrypt with the
/// key from the URL fragment (AES-256-GCM, AAD `share:{id}`).
async fn open_link(app: &axum::Router, url: &str) -> (StatusCode, Option<Value>) {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let (path, key) = url.trim_start_matches("https://books.test").split_once('#').unwrap();
    let id = path.trim_start_matches("/s/");
    let mut visitor = Browser::new(app);
    let (status, body) = visitor.send(visitor.request("GET", &format!("/api/share/{id}"), "", false)).await;
    if status != StatusCode::OK {
        return (status, None);
    }
    let key: [u8; 32] = crypto::b64u_decode(key).unwrap().try_into().unwrap();
    let nonce: [u8; 12] = crypto::b64u_decode(body["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
    let mut data = crypto::b64u_decode(body["data"].as_str().unwrap()).unwrap();
    let plain = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap())
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(format!("share:{id}").as_bytes()), &mut data)
        .expect("the link key opens the snapshot")
        .to_vec();
    (status, Some(serde_json::from_slice(&plain).unwrap()))
}

fn link_in(text: &str) -> String {
    let start = text.find("https://books.test/s/").expect("share link in email");
    text[start..].split_whitespace().next().unwrap().to_string()
}

#[tokio::test]
async fn quotes_sharing_email_recurring_and_reminders() {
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
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), pw).await;
    verify_email(&mut ceo, &inbox, &format!("ceo-{run}@falcon.ae")).await; // required when SMTP is on
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer_email = format!("ap-{run}@oasis.ae");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({
                "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003", "email": customer_email,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
                "notes": "Slow payer, call the CFO"
            })),
        )
        .await;
    let cust_id = customer["id"].as_str().unwrap().to_string();
    let lines = json!([{ "description": "Consulting", "item_type": "S", "quantity": "2", "unit_code": "C62", "unit_price": "500", "tax_category": "S" }]);
    let doc = |issue: String, due: Option<String>| {
        json!({ "kind": "invoice", "customer_id": cust_id, "issue_date": issue, "due_date": due, "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000", "lines": lines })
    };
    let dash_before = ceo.ok("GET", &format!("{base}/dashboard"), None).await;

    // --- Quotes ------------------------------------------------------------------------------------
    let q = ceo
        .ok(
            "POST",
            &format!("{base}/quotes"),
            Some(doc(today().to_string(), Some((today() + Duration::days(30)).to_string()))),
        )
        .await;
    let qid = q["id"].as_str().unwrap().to_string();
    assert_eq!(
        (q["number"].as_str(), q["status"].as_str(), q["kind"].as_str()),
        (Some("QUO-00001"), Some("draft"), Some("quote"))
    );
    assert_eq!(q["totals"]["tax_inclusive"], "1050.00");
    let (status, err) = ceo.call("POST", &format!("{base}/quotes/{qid}/share"), None).await;
    assert_eq!(status, StatusCode::OK, "quotes can be shared before they are sent: {err}");
    let sent = ceo.ok("POST", &format!("{base}/quotes/{qid}/email"), Some(json!({ "message": "As discussed" }))).await;
    assert_eq!((sent["ok"].as_bool(), sent["to"][0].as_str()), (Some(true), Some(customer_email.as_str())));
    let (text, files) = wait_mail(&inbox, "quotation QUO-00001").await;
    assert!(text.contains("As discussed") && files == ["QUO-00001.pdf"], "quotes carry a PDF, no e-invoice XML");
    let (status, pdf) = ceo.call("GET", &format!("{base}/quotes/{qid}/pdf"), None).await;
    assert!(status == StatusCode::OK && pdf.as_str().is_some_and(|b| b.starts_with("%PDF-")));
    let (status, snap) = open_link(&app, &link_in(&text)).await;
    assert_eq!(status, StatusCode::OK);
    let snap = snap.unwrap();
    assert_eq!((snap["kind"].as_str(), snap["doc"]["number"].as_str()), (Some("quote"), Some("QUO-00001")));
    assert_eq!(snap["doc"]["customer"]["name"], "Oasis");
    assert!(!snap.to_string().contains("Slow payer"), "the contact's notes stay inside: {snap}");
    // Its proforma invoice (B157) has a link of its own: the quote's link stays the quote.
    let plain = ceo.ok("POST", &format!("{base}/quotes/{qid}/share"), None).await;
    let pf = ceo.ok("POST", &format!("{base}/quotes/{qid}/share?proforma=1"), None).await;
    assert_ne!(pf["id"], plain["id"]);
    let card = ceo.ok("GET", &format!("{base}/quotes/{qid}/sales"), None).await;
    assert_eq!((&card["share"]["id"], &card["proforma_share"]["id"]), (&plain["id"], &pf["id"]), "{card}");
    let (_, pf_snap) = open_link(&app, pf["url"].as_str().unwrap()).await;
    let (_, quote_snap) = open_link(&app, plain["url"].as_str().unwrap()).await;
    assert_eq!(
        (pf_snap.unwrap()["proforma"].as_bool(), quote_snap.unwrap()["proforma"].as_bool()),
        (Some(true), Some(false))
    );
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{qid}/share?proforma=1"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "only a quote or an order is a proforma: {err}");
    assert_eq!(ceo.ok("GET", &format!("{base}/quotes/{qid}"), None).await["status"], "sent");
    assert_eq!(
        ceo.ok("POST", &format!("{base}/quotes/{qid}/status"), Some(json!({ "status": "accepted" }))).await["status"],
        "accepted"
    );
    let (status, _) = ceo.call("PUT", &format!("{base}/quotes/{qid}"), Some(doc(today().to_string(), None))).await;
    assert_eq!(status, StatusCode::CONFLICT, "accepted quotes are locked");
    let converted = ceo.ok("POST", &format!("{base}/quotes/{qid}/convert"), None).await;
    let inv_id = converted["invoice_id"].as_str().unwrap().to_string();
    assert_eq!(converted["quote"]["status"], "converted");
    let (status, _) = ceo.call("POST", &format!("{base}/quotes/{qid}/convert"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "a quote converts once");
    // An edit read before a conversion committed never undoes it.
    let raced = ceo.ok("POST", &format!("{base}/quotes"), Some(doc(today().to_string(), None))).await;
    let raced = raced["id"].as_str().unwrap().to_string();
    let mut converting = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM quotes WHERE id = $1::uuid FOR UPDATE")
        .bind(&raced)
        .execute(&mut *converting)
        .await
        .unwrap();
    let (mut tab, path, body) = (ceo.clone(), format!("{base}/quotes/{raced}"), doc(today().to_string(), None));
    let editing = tokio::spawn(async move { tab.call("PUT", &path, Some(body)).await });
    for _ in 0..100 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'UPDATE quotes SET%'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    sqlx::query("UPDATE quotes SET status = 'converted', updated_at = clock_timestamp() WHERE id = $1::uuid")
        .bind(&raced)
        .execute(&mut *converting)
        .await
        .unwrap();
    converting.commit().await.unwrap();
    let (status, err) = editing.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("quote_changed")), "{err}");
    assert_eq!(ceo.ok("GET", &format!("{base}/quotes/{raced}"), None).await["status"], "converted");
    let draft = ceo.ok("GET", &format!("{base}/invoices/{inv_id}"), None).await;
    assert_eq!(
        (draft["status"].as_str(), draft["lines"][0]["description"].as_str()),
        (Some("draft"), Some("Consulting"))
    );
    let card = ceo.ok("GET", &format!("{base}/invoices/{inv_id}/sales"), None).await;
    assert_eq!(card["origin"]["quote"]["number"], "QUO-00001");
    let dash_after = ceo.ok("GET", &format!("{base}/dashboard"), None).await;
    for k in ["receivable", "revenue_month", "vat_month", "revenue_year"] {
        assert_eq!(dash_before[k], dash_after[k], "quotes never count as revenue ({k})");
    }
    let from = (today() - Duration::days(400)).to_string();
    let vat = ceo.ok("GET", &format!("{base}/reports/vat?from={from}&to={}", today()), None).await;
    assert_eq!(vat["totals"]["taxable_aed"], "0.00", "nothing issued yet: quotes are not in VAT");

    // --- Emailing an invoice, share link ----------------------------------------------------------
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv_id}/email"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_issued")));
    let issued = ceo.ok("POST", &format!("{base}/invoices/{inv_id}/issue"), None).await;
    let number = issued["number"].as_str().unwrap().to_string();
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{inv_id}/email"), Some(json!({ "to": ["not-an-email"] }))).await;
    assert_eq!((status, err["fields"]["to.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_email")));
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv_id}/email"),
        Some(json!({ "cc": [format!("cfo-{run}@oasis.ae")], "language": "en" })),
    )
    .await;
    let (text, files) = wait_mail(&inbox, &format!("invoice {number}")).await;
    assert_eq!(files, [format!("{number}.pdf"), format!("{number}.xml")], "the PDF and the PINT AE XML are attached");
    let res =
        tower::ServiceExt::oneshot(app.clone(), ceo.request("GET", &format!("{base}/invoices/{inv_id}/pdf"), "", true))
            .await
            .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "application/pdf");
    assert_eq!(
        res.headers()["content-disposition"],
        format!("attachment; filename=\"{number}.pdf\"; filename*=UTF-8''{number}.pdf").as_str()
    );
    assert!(!text.contains("أرسلت"), "language en only");
    let url = link_in(&text);
    let (_, snap) = open_link(&app, &url).await;
    let snap = snap.unwrap();
    assert_eq!(snap["doc"]["number"], number.as_str());
    assert!(!snap.to_string().contains("Slow payer"), "the contact's notes stay inside: {snap}");
    assert_eq!(snap["doc"]["einvoice"].as_object().map(|e| e.len()), Some(1), "its status only: {snap}");
    assert_eq!(snap["seller"]["legal_name"], "Falcon Trading LLC");
    let share_id = url.split("/s/").nth(1).unwrap().split('#').next().unwrap().to_string();
    let key_b64 = url.split('#').nth(1).unwrap();
    let (blob, key_enc): (Vec<u8>, Vec<u8>) = sqlx::query_as("SELECT blob, key_enc FROM shares WHERE id = $1")
        .bind(share_id.parse::<uuid::Uuid>().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    let key = crypto::b64u_decode(key_b64).unwrap();
    assert!(!String::from_utf8_lossy(&blob).contains(&number), "the snapshot is stored encrypted");
    assert!(!key_enc.windows(key.len()).any(|w| w == key.as_slice()), "the link key is never stored in clear");
    let card = ceo.ok("GET", &format!("{base}/invoices/{inv_id}/sales"), None).await;
    assert_eq!(card["share"]["id"], share_id.as_str());
    assert_eq!(card["share"]["url"], url.as_str(), "members can copy the same link again");
    assert!(card["share"]["views"].as_i64().unwrap() >= 1);
    assert_eq!(card["emails"][0]["attachments"], json!([format!("{number}.pdf"), format!("{number}.xml")]));
    assert_eq!(card["emails"][0]["origin"], "manual");

    // Revocation and expiry.
    ceo.ok("DELETE", &format!("{base}/shares/{share_id}"), None).await;
    assert_eq!(open_link(&app, &url).await.0, StatusCode::GONE);
    let fresh = ceo.ok("POST", &format!("{base}/invoices/{inv_id}/share"), None).await;
    assert_ne!(fresh["id"], share_id.as_str(), "a revoked link is never reused");
    sqlx::query("UPDATE shares SET expires_at = now() - interval '1 day' WHERE id = $1")
        .bind(fresh["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(open_link(&app, fresh["url"].as_str().unwrap()).await.0, StatusCode::GONE);
    let (status, _) = Browser::new(&app).call("GET", &format!("/api/share/{}", uuid::Uuid::new_v4()), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // --- Recurring invoices ------------------------------------------------------------------------
    let start = today() - Duration::days(62); // about two months ago
    let monthly = ceo
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": doc(today().to_string(), None), "frequency": "monthly", "start_date": start.to_string() })),
        )
        .await;
    let rid = monthly["id"].as_str().unwrap().to_string();
    assert_eq!(monthly["next_run"], start.to_string());
    assert_eq!(monthly["name"], "Oasis", "the customer name by default");
    let expected = monthly["upcoming"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d.as_str().unwrap() <= today().to_string().as_str())
        .count();
    assert!(expected >= 2, "the schedule started in the past");
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["recurring"]["created"], expected, "every missed run is caught up: {ran}");
    let detail = ceo.ok("GET", &format!("{base}/recurring/{rid}"), None).await;
    assert_eq!(detail["history"].as_array().unwrap().len(), expected);
    assert!(detail["next_run"].as_str().unwrap() > today().to_string().as_str());
    assert_eq!(detail["history"][0]["status"], "draft", "drafts unless auto_issue");
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["recurring"]["created"], 0, "idempotent");

    // Concurrent callers (two sessions of the same member) never create a run twice.
    let weekly = ceo
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": doc(today().to_string(), None), "frequency": "weekly",
                         "start_date": (today() - Duration::weeks(3)).to_string(), "name": "Weekly support" })),
        )
        .await;
    let wid = weekly["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap();
    let mut second = Browser::new(&app);
    let (status, _) = second.login_mfa(&format!("ceo-{run}@falcon.ae"), pw).await;
    assert_eq!(status, StatusCode::OK);
    let path = format!("{base}/automation/run");
    let (a, b) = tokio::join!(ceo.ok("POST", &path, None), second.ok("POST", &path, None));
    let total =
        a["sales"]["recurring"]["created"].as_i64().unwrap() + b["sales"]["recurring"]["created"].as_i64().unwrap();
    assert_eq!(total, 4, "4 weekly runs (3 weeks ago … today) across both callers: {a} {b}");
    let runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM recurring_runs WHERE recurring_id = $1 AND invoice_id IS NOT NULL")
            .bind(wid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(runs, 4);

    // A run cut off at any point (the tab closes mid-request) never leaves a date claimed without its
    // invoice, so no date is skipped.
    let cut = ceo
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": doc(today().to_string(), None), "frequency": "weekly",
                         "start_date": (today() - Duration::weeks(6)).to_string(), "name": "Interrupted" })),
        )
        .await;
    let cut_id = cut["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap();
    let runs_of = |invoiced: bool| {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM recurring_runs WHERE recurring_id = $1 AND (invoice_id IS NOT NULL) = $2",
        )
        .bind(cut_id)
        .bind(invoiced)
        .fetch_one(&db)
    };
    for ms in [1, 2, 4, 8, 16, 32] {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(ms), ceo.call("POST", &path, None)).await;
        assert_eq!(runs_of(false).await.unwrap(), 0, "no claimed date without its invoice after {ms} ms");
    }
    // A cut-off request rolls back when its connection is dropped, which can take a while on a busy machine; until
    // then the run skips the template it still holds (SKIP LOCKED). Run again until every date has its invoice.
    for _ in 0..50 {
        ceo.ok("POST", &path, None).await;
        assert_eq!(runs_of(false).await.unwrap(), 0, "no claimed date without its invoice");
        if runs_of(true).await.unwrap() == 7 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(runs_of(true).await.unwrap(), 7, "every weekly date of the last 6 weeks has its invoice");

    // Auto-issue and auto-send.
    let auto = ceo
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": doc(today().to_string(), None), "frequency": "yearly", "start_date": today().to_string(),
                         "auto_issue": true, "auto_send": true, "message": "Annual retainer" })),
        )
        .await;
    let (status, err) = ceo
        .call("POST", &format!("{base}/recurring"), Some(json!({ "template": doc(today().to_string(), None), "start_date": today().to_string(), "auto_send": true })))
        .await;
    assert_eq!(
        (status, err["fields"]["auto_send"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("requires_auto_issue"))
    );
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(
        (ran["sales"]["recurring"]["issued"].as_i64(), ran["sales"]["recurring"]["sent"].as_i64()),
        (Some(1), Some(1)),
        "{ran}"
    );
    let detail = ceo.ok("GET", &format!("{base}/recurring/{}", auto["id"].as_str().unwrap()), None).await;
    let auto_number = detail["history"][0]["number"].as_str().unwrap().to_string();
    let (text, files) = wait_mail(&inbox, "Annual retainer").await;
    assert!(text.contains(&auto_number) && files == [format!("{auto_number}.pdf"), format!("{auto_number}.xml")]);
    let auto_inv = detail["history"][0]["invoice_id"].as_str().unwrap();
    assert_eq!(
        ceo.ok("GET", &format!("{base}/invoices/{auto_inv}/sales"), None).await["origin"]["recurring"]["id"],
        auto["id"]
    );
    let paused = ceo.ok("POST", &format!("{base}/recurring/{rid}/pause"), Some(json!({ "paused": true }))).await;
    assert_eq!(paused["paused"], true);

    // --- Payment reminders --------------------------------------------------------------------------
    let settings = ceo
        .ok(
            "PUT",
            &format!("{base}/sales/settings"),
            Some(json!({ "reminders": { "enabled": true, "offsets": [14, 3, 3] } })),
        )
        .await;
    assert_eq!(settings["reminders"]["offsets"], json!([3, 14]));
    let late = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(doc((today() - Duration::days(20)).to_string(), Some((today() - Duration::days(17)).to_string()))),
        )
        .await;
    let late_id = late["id"].as_str().unwrap().to_string();
    let late_number =
        ceo.ok("POST", &format!("{base}/invoices/{late_id}/issue"), None).await["number"].as_str().unwrap().to_string();
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["reminders"]["sent"], 1, "only the latest stage (14 days), once: {ran}");
    let (text, files) = wait_mail(&inbox, &format!("invoice {late_number} for AED 1,050.00 was due")).await;
    assert!(text.contains("17 days ago") && files == [format!("{late_number}.pdf")], "reminders carry the PDF copy");
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["reminders"]["sent"], 0, "a stage is never sent twice");
    assert_eq!(count_mail(&inbox, &format!("invoice {late_number} for AED 1,050.00 was due")), 1);
    let card = ceo.ok("GET", &format!("{base}/invoices/{late_id}/sales"), None).await;
    assert_eq!(
        (card["emails"][0]["stage"].as_str(), card["emails"][0]["ok"].as_bool()),
        (Some("overdue_14"), Some(true))
    );

    // --- Viewers read, never send; key rotation keeps everything readable -----------------------------
    let tools = ceo.ok("GET", &format!("{base}/quotes"), None).await;
    assert_eq!(tools.as_array().unwrap().len(), 2);
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let card = ceo.ok("GET", &format!("{base}/invoices/{late_id}/sales"), None).await;
    let (status, snap) = open_link(&app, card["share"]["url"].as_str().unwrap()).await;
    assert_eq!(
        (status, snap.unwrap()["doc"]["number"].as_str().map(str::to_string)),
        (StatusCode::OK, Some(late_number.clone()))
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/quotes/{qid}"), None).await["status"], "converted");
    assert_eq!(ceo.ok("GET", &format!("{base}/sales/settings"), None).await["reminders"]["enabled"], true);
    assert_eq!(ceo.ok("GET", &format!("{base}/recurring/{rid}"), None).await["paused"], true);
}

// ---------------------------------------------------------------------------------------------------------------
// Receivables follow-up: statements, ageing, credit control, dunning, opening items, WhatsApp
// ---------------------------------------------------------------------------------------------------------------

fn dec(v: &Value) -> rust_decimal::Decimal {
    v.as_str().map(|s| s.parse().unwrap()).unwrap_or_else(|| v.to_string().parse().unwrap_or_default())
}

fn day(offset: i64) -> String {
    (today() + Duration::days(offset)).to_string()
}

/// A VAT-registered company with mail, its owner signed in.
async fn company(
    label: &str,
) -> Option<(axum::Router, sqlx::PgPool, Arc<Mutex<Vec<String>>>, Browser, String, String)> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let email = format!("{label}-{run}@falcon.ae");
    ceo.register("Aisha", &email, "correct horse battery staple").await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": format!("Falcon {label} LLC"), "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    Some((app, db, inbox, ceo, format!("/api/companies/{cid}"), run))
}

async fn customer(ceo: &mut Browser, base: &str, name: &str, email: Option<&str>, trn: &str) -> String {
    let c = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn, "email": email,
                         "phone": "+971501234567", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    c["id"].as_str().unwrap().to_string()
}

/// Issues an invoice of `price` + 5% VAT (USD at 3.6725 with `usd`); returns its id and number.
async fn invoice(
    ceo: &mut Browser,
    base: &str,
    cust: &str,
    issue: &str,
    due: &str,
    price: &str,
    usd: bool,
) -> (String, String) {
    let (currency, rate) = if usd { ("USD", json!("3.6725")) } else { ("AED", Value::Null) };
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": cust, "issue_date": issue, "due_date": due, "currency": currency,
                         "exchange_rate": rate, "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })),
        )
        .await;
    let id = draft["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    (id, issued["number"].as_str().unwrap().to_string())
}

async fn control(ceo: &mut Browser, base: &str, code: &str, as_of: &str) -> rust_decimal::Decimal {
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}&basis=accrual"), None).await;
    let rows = tb["rows"].as_array().unwrap();
    rows.iter()
        .find(|r| r["code"] == code)
        .map_or(rust_decimal::Decimal::ZERO, |r| dec(&r["debit"]) - dec(&r["credit"]))
}

/// A yearly schedule from `body` whose first run stops right after its draft is saved, as with a server that dies: the
/// company's next invoice number is held until then. Left paused; returns its path and the draft's id.
async fn cut_off(ceo: &mut Browser, db: &sqlx::PgPool, base: &str, body: Value) -> (String, String) {
    let cid: uuid::Uuid = base.strip_prefix("/api/companies/").unwrap().parse().unwrap();
    let made = ceo.ok("POST", &format!("{base}/recurring"), Some(body)).await;
    let id = made["id"].as_str().unwrap().to_string();
    let path = format!("{base}/recurring/{id}");
    let mut number = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR SHARE").bind(cid).execute(&mut *number).await.unwrap();
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    let name = format!("cut-{}", &id[24..]);
    let doomed = common::named_pool(&url, &name).await;
    let (mut tab, run) =
        (ceo.at(&app(AppState::new(doomed.clone(), test_config(url)))), format!("{base}/automation/run"));
    let visit = tokio::spawn(async move { tab.call("POST", &run, None).await.0 });
    let planned =
        "SELECT EXISTS (SELECT 1 FROM recurring_runs WHERE recurring_id = $1::text::uuid AND plan_enc IS NOT NULL)";
    for n in 0.. {
        if sqlx::query_scalar::<_, bool>(planned).bind(&id).fetch_one(db).await.unwrap() {
            break;
        }
        assert!(n < 1000, "the draft never came");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // From here on it reaches no database any more: it ends there, or at the lock when it was past that.
    let closed = doomed.close();
    for n in 0.. {
        if visit.is_finished() {
            break;
        }
        assert!(n < 1000, "the visit never ended");
        common::end_blocked(db, &name).await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    closed.await;
    assert!(!visit.await.unwrap().is_success(), "the visit was cut off");
    number.rollback().await.unwrap();
    // The lease of a dead server runs out.
    sqlx::query("DELETE FROM job_leases WHERE key = 'recurring:' || $1").bind(&id).execute(db).await.unwrap();
    ceo.ok("POST", &format!("{path}/pause"), Some(json!({ "paused": true }))).await;
    let detail = ceo.ok("GET", &path, None).await;
    assert_eq!(detail["history"][0]["status"], "draft", "{detail}");
    (path, detail["history"][0]["invoice_id"].as_str().unwrap().to_string())
}

/// A run for one customer is cut off with its draft made; the schedule then goes to another customer and address. The next
/// visit issues the draft and sends it to the first one alone. With sending switched off meanwhile, or the draft's own run
/// issued already, nothing goes out by itself and the schedule says what to check.
#[tokio::test]
async fn an_interrupted_run_sends_to_the_customer_it_billed() {
    let Some((_, db, inbox, mut ceo, base, _)) = company("cutsend").await else { return };
    let first = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let second = customer(&mut ceo, &base, "Harbour", None, "100765432200003").await;
    let schedule = |buyer: &str, to: &str, message: &str, send: bool| {
        json!({ "template": { "kind": "invoice", "customer_id": buyer, "issue_date": day(0), "currency": "AED",
                              "payment_means": "30", "transaction_flags": "00000000",
                              "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                          "unit_price": "1000", "tax_category": "S" }] },
                "frequency": "yearly", "start_date": day(0), "auto_issue": true, "auto_send": send, "send_to": [to],
                "message": message })
    };
    let run = format!("{base}/automation/run");
    let resume = json!({ "paused": false });

    let (path, inv) = cut_off(&mut ceo, &db, &base, schedule(&first, "books@oasis.ae", "For Oasis only", true)).await;
    ceo.ok("PUT", &path, Some(schedule(&second, "books@harbour.ae", "For Harbour only", true))).await;
    ceo.ok("POST", &format!("{path}/pause"), Some(resume.clone())).await;
    let ran = ceo.ok("POST", &run, None).await;
    let r = &ran["sales"]["recurring"];
    assert_eq!((&r["issued"], &r["sent"], &r["failed"]), (&json!(1), &json!(1), &json!(0)), "{ran}");
    wait_mail(&inbox, "For Oasis only").await;
    let card = ceo.ok("GET", &format!("{base}/invoices/{inv}/sales"), None).await;
    assert_eq!(card["emails"][0]["to"], json!(["books@oasis.ae"]), "{card}");
    assert_eq!(count_mail(&inbox, "For Harbour only"), 0);
    let kept = "SELECT count(*) FROM recurring_runs WHERE recurring_id = $1::text::uuid AND plan_enc IS NOT NULL";
    let rid = path.rsplit('/').next().unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(kept).bind(rid).fetch_one(&db).await.unwrap(),
        0,
        "kept until it was tried"
    );

    let told = async |ceo: &mut Browser, path: &str, wanted: &str| {
        ceo.ok("POST", &format!("{path}/pause"), Some(json!({ "paused": false }))).await;
        let ran = ceo.ok("POST", &run, None).await;
        let r = &ran["sales"]["recurring"];
        assert_eq!((&r["issued"], &r["sent"]), (&json!(0), &json!(0)), "{ran}");
        let detail = ceo.ok("GET", path, None).await;
        assert!(detail["last_error"].as_str().is_some_and(|e| e.contains(wanted)), "{detail}");
        detail["history"][0]["status"].as_str().unwrap().to_string()
    };
    let (path, _) = cut_off(&mut ceo, &db, &base, schedule(&first, "books@oasis.ae", "Never sent", true)).await;
    ceo.ok("PUT", &path, Some(schedule(&first, "books@oasis.ae", "Never sent", false))).await;
    assert_eq!(told(&mut ceo, &path, "Check the draft").await, "draft");
    let (path, inv) = cut_off(&mut ceo, &db, &base, schedule(&first, "books@oasis.ae", "Never sent", true)).await;
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    assert_eq!(told(&mut ceo, &path, "Check whether the customer got it").await, "issued");
    assert_eq!(count_mail(&inbox, "Never sent"), 0);
}

/// A visit that stopped between making a run's draft and issuing it: the next one issues it, once. A draft a person
/// changed since, one with an approval request and one of a paused schedule stay as they are.
#[tokio::test]
async fn a_run_cut_off_before_issuing_is_finished_by_the_next_visit() {
    let Some((_, db, _, mut ceo, base, _)) = company("cutoff").await else { return };
    let buyer = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let template = |price: &str| {
        json!({ "kind": "invoice", "customer_id": buyer, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000",
                "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })
    };
    let schedule =
        json!({ "template": template("1000"), "frequency": "yearly", "start_date": day(0), "auto_issue": true });
    let run = format!("{base}/automation/run");
    let (mut paths, mut drafts) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        let (path, draft) = cut_off(&mut ceo, &db, &base, schedule.clone()).await;
        paths.push(path);
        drafts.push(draft);
    }
    let [_, edited, waiting, paused] = [0, 1, 2, 3];
    ceo.ok("PUT", &format!("{base}/invoices/{}", drafts[edited]), Some(template("900"))).await;
    sqlx::query(
        "INSERT INTO approval_requests (id, company_id, kind, record_id, data) \
         SELECT gen_random_uuid(), company_id, 'invoice', id, '\\x00' FROM invoices WHERE id = $1::text::uuid",
    )
    .bind(&drafts[waiting])
    .execute(&db)
    .await
    .unwrap();
    for path in &paths[..paused] {
        ceo.ok("POST", &format!("{path}/pause"), Some(json!({ "paused": false }))).await;
    }
    for (step, issued, want) in [
        ("the next visit", 1, ["issued", "draft", "draft", "draft"]),
        ("once", 0, ["issued", "draft", "draft", "draft"]),
        ("resumed", 1, ["issued", "draft", "draft", "issued"]),
    ] {
        if step == "resumed" {
            ceo.ok("POST", &format!("{}/pause", paths[paused]), Some(json!({ "paused": false }))).await;
        }
        let ran = ceo.ok("POST", &run, None).await;
        let r = &ran["sales"]["recurring"];
        assert_eq!(
            (&r["created"], &r["issued"], &r["failed"]),
            (&json!(0), &json!(issued), &json!(0)),
            "{step}: {ran}"
        );
        let mut found = Vec::new();
        for path in &paths {
            found.push(ceo.ok("GET", path, None).await["history"][0]["status"].as_str().unwrap().to_string());
        }
        assert_eq!(found, want, "{step}");
        let told = ceo.ok("GET", &paths[edited], None).await;
        assert!(told["last_error"].as_str().is_some_and(|e| e.contains("Check the draft")), "{step}: {told}");
    }
}

/// A bill dated some days ahead takes the money that comes from the day it was issued, not before; one dated in the next VAT
/// period does not: its VAT is due in the period it is paid in.
#[tokio::test]
async fn an_invoice_dated_ahead_is_paid_from_the_day_it_was_issued() {
    let Some((_, _, _, mut ceo, base, _)) = company("ahead").await else { return };
    let buyer = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let issue = async |ceo: &mut Browser, day: time::Date| {
        let line = json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                           "unit_price": "1000", "tax_category": "S" });
        let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": day.to_string(), "currency": "AED",
                            "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
        let id = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
        ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        format!("{base}/invoices/{id}/payments")
    };
    let day = fiscenvo::invoices::today();
    let pay = |on: time::Date| json!({ "date": on.to_string(), "amount": "1050", "method": "30" });
    let early = async |ceo: &mut Browser, path: &str, on: time::Date| {
        let (status, err) = ceo.call("POST", path, Some(pay(on))).await;
        assert_eq!(status.as_u16(), 422, "{err}");
        err["fields"]["date"].as_str().unwrap().to_string()
    };
    let ahead = issue(&mut ceo, day.next_day().unwrap()).await;
    assert_eq!(early(&mut ceo, &ahead, day.previous_day().unwrap()).await, "advance_required");
    let paid = ceo.ok("POST", &ahead, Some(pay(day))).await;
    assert_eq!(paid["totals"]["due"], "0.00", "{paid}");
    let months = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(months)).await;
    let last = time::util::days_in_month(day.month(), day.year());
    let next = day.replace_day(last).unwrap().next_day().unwrap();
    let ahead = issue(&mut ceo, next).await;
    assert_eq!(early(&mut ceo, &ahead, day).await, "dated_later");
    // This month's return says that it holds none of it.
    let month = format!("{base}/filings/vat/{}", day.replace_day(1).unwrap());
    let told = async |ceo: &mut Browser, path: &str| {
        let checks = ceo.ok("GET", &month, None).await["checks"].as_array().unwrap().clone();
        let id = path.trim_end_matches("/payments").rsplit('/').next().unwrap();
        let ahead = checks.iter().find(|c| c["code"] == "invoice_dated_ahead");
        ahead.is_some_and(|c| c["refs"].as_array().unwrap().contains(&json!(id)))
    };
    assert!(told(&mut ceo, &ahead).await);
    ceo.ok("POST", &ahead, Some(pay(next))).await;
    // Another, credited and issued again with today's date as the check asks: it asks no more.
    let ahead = issue(&mut ceo, next).await;
    assert!(told(&mut ceo, &ahead).await);
    let pair = ceo.ok("POST", &ahead.replace("/payments", "/reissue"), Some(json!({}))).await;
    let copy = format!("{base}/invoices/{}/issue", pair["draft"]["id"].as_str().unwrap());
    assert_eq!(ceo.ok("POST", &copy, None).await["issue_date"], day.to_string());
    assert!(!told(&mut ceo, &ahead).await);
}

#[tokio::test]
async fn pre_issue_receipts_are_customer_credits() {
    let Some((_, _, _, mut ceo, base, _)) = company("early").await else { return };
    let buyer = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    // Supplied on 30 March, paid on 31 March, invoiced on 2 April. A receipt before the supply itself is an advance with
    // a tax point of its own (Decree-Law Arts. 25-26), recorded as one.
    let line = json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                       "unit_price": "1000", "tax_category": "S" });
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-04-02", "supply_date": "2026-03-30",
                        "due_date": "2026-05-01", "currency": "AED", "payment_means": "30",
                        "transaction_flags": "00000000", "lines": [line] });
    let id = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let path = format!("{base}/invoices/{id}");
    ceo.ok("POST", &format!("{path}/issue"), None).await;
    let (status, err) = ceo
        .call("POST", &format!("{path}/payments"), Some(json!({"date":"2026-03-29","amount":"1050","method":"30"})))
        .await;
    assert_eq!((status.as_u16(), err["fields"]["date"].as_str()), (422, Some("advance_required")), "{err}");
    ceo.ok("POST", &format!("{path}/payments"), Some(json!({"date":"2026-03-31","amount":"1050","method":"30"}))).await;
    let statement = |to: &str| format!("{base}/customers/{buyer}/statement?from=2026-03-01&to={to}");
    // Booked on its date of supply, as 1100 holds it: paid the next day, nothing is open on 31 March either. (A receipt
    // recorded before an older invoice was booked shows as an advance: `statements` unit tests.)
    let march = ceo.ok("GET", &statement("2026-03-31"), None).await;
    let a = &march["accounts"][0];
    assert_eq!((a["closing"].as_str(), &a["items"]), (Some("0.00"), &json!([])), "{march}");
    // Counted on 30 March, shown under the date printed on it, 2 April; the payment of 31 March follows it.
    let lines: Vec<_> =
        a["lines"].as_array().unwrap().iter().map(|l| (&l["kind"], &l["date"], &l["doc_date"])).collect();
    assert_eq!(
        lines,
        [
            (&json!("invoice"), &json!("2026-03-30"), &json!("2026-04-02")),
            (&json!("payment"), &json!("2026-03-31"), &Value::Null)
        ],
        "{march}"
    );
    assert_eq!(a["aging"].as_array().unwrap().iter().map(dec).sum::<rust_decimal::Decimal>(), dec(&a["closing"]));
    let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables?as_of=2026-03-31"), None).await;
    assert_eq!(dec(&aged["reconciliation"]["difference"]), rust_decimal::Decimal::ZERO);
    let april = ceo.ok("GET", &statement("2026-04-02"), None).await;
    assert_eq!(april["accounts"][0]["items"], json!([]));
    assert_eq!(april["accounts"][0]["closing"], "0.00");
}

/// B071, B072, B076: statements (activity and open items, PDF, XLSX, CSV, email, bulk and monthly runs), ageing tied to
/// 1100 and 2000 with its drill-down, supplier statements, and WhatsApp sends.
#[tokio::test]
async fn statements_ageing_and_whatsapp() {
    let Some((app, db, inbox, mut ceo, base, run)) = company("stmt").await else { return };
    let oasis = customer(&mut ceo, &base, "Oasis", Some(&format!("ap-{run}@oasis.ae")), "100765432100003").await;
    let dune = customer(&mut ceo, &base, "Dune", Some(&format!("ap-{run}@dune.ae")), "100765432200003").await;
    let coral = customer(&mut ceo, &base, "Coral", Some(&format!("ap-{run}@coral.ae")), "100765432300003").await;
    let (a, a_no) = invoice(&mut ceo, &base, &oasis, &day(-60), &day(-45), "1000", false).await;
    let pay = |date: String, amount: &str| json!({ "date": date, "amount": amount, "method": "30" });
    ceo.ok("POST", &format!("{base}/invoices/{a}/payments"), Some(pay(day(-40), "300"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{a}/payments"), Some(pay(day(-10), "100"))).await;
    let (b, _) = invoice(&mut ceo, &base, &oasis, &day(-30), &day(-20), "200", false).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{b}/credit-note"), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    let mut cn_doc = ceo.ok("GET", &format!("{base}/invoices/{cn_id}"), None).await;
    cn_doc["issue_date"] = json!(day(-30));
    ceo.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn_doc)).await;
    ceo.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    let (_usd, usd_no) = invoice(&mut ceo, &base, &dune, &day(-10), &day(20), "100", true).await;
    let (d, _) = invoice(&mut ceo, &base, &coral, &day(-100), &day(-95), "100", false).await;
    ceo.ok("POST", &format!("{base}/invoices/{d}/payments"), Some(pay(day(-90), "105"))).await;

    // (B071-1, 3) Activity and open items; payments after the last day stay out.
    let st =
        ceo.ok("GET", &format!("{base}/customers/{oasis}/statement?from={}&to={}", day(-50), day(-15)), None).await;
    let acc = &st["accounts"][0];
    assert_eq!(
        (acc["currency"].as_str(), dec(&acc["opening"]), dec(&acc["closing"])),
        (Some("AED"), dec(&json!("1050")), dec(&json!("750")))
    );
    let kinds: Vec<(&str, String)> = acc["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["kind"].as_str().unwrap(), l["amount"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(
        kinds,
        [("payment", "-300.00".into()), ("invoice", "210.00".into()), ("credit_note", "-210.00".into())],
        "{st}"
    );
    let items = acc["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "only the unpaid invoice, with what is left: {items:?}");
    assert_eq!(
        (items[0]["number"].as_str(), dec(&items[0]["open"]), items[0]["bucket"].as_u64()),
        (Some(a_no.as_str()), dec(&json!("750")), Some(1))
    );
    // (B072-2) The sum of every customer's closing balance is 1100 on that day, and so is the ageing.
    let mut total = rust_decimal::Decimal::ZERO;
    for c in [&oasis, &dune, &coral] {
        let s = ceo.ok("GET", &format!("{base}/customers/{c}/statement?to={}", day(0)), None).await;
        total += s["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["currency"] == "AED")
            .map(|a| dec(&a["closing"]))
            .sum::<rust_decimal::Decimal>();
    }
    let usd_aed = dec(&json!("385.61")); // 105 USD at 3.6725, its own rate
    assert_eq!(total + usd_aed, control(&mut ceo, &base, "1100", &day(0)).await);
    let past = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables?as_of={}", day(-15)), None).await;
    assert_eq!(
        (dec(&past["total"]), dec(&past["reconciliation"]["difference"])),
        (dec(&json!("750")), rust_decimal::Decimal::ZERO),
        "{past}"
    );
    let now = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables?as_of={}", day(0)), None).await;
    assert_eq!(dec(&now["reconciliation"]["ledger"]), dec(&now["total"]), "ties to 1100: {}", now["reconciliation"]);
    let oasis_row = now["rows"].as_array().unwrap().iter().find(|r| r["party"] == "Oasis").unwrap();
    assert_eq!(
        dec(&oasis_row["amounts"][2]),
        dec(&json!("650")),
        "due 45 days ago: 31-60 days, later payments counted"
    );
    // A cell's drill-down: exactly its documents.
    let cell: Vec<&Value> =
        now["items"].as_array().unwrap().iter().filter(|i| i["party"] == "Oasis" && i["bucket"] == 2).collect();
    assert_eq!(
        (cell.len(), cell.iter().map(|i| dec(&i["aed"])).sum::<rust_decimal::Decimal>()),
        (1, dec(&json!("650")))
    );
    let dune_row = now["rows"].as_array().unwrap().iter().find(|r| r["party"] == "Dune").unwrap();
    assert_eq!(
        (dune_row["currency"].as_str(), dec(&dune_row["total"]), dec(&dune_row["total_aed"])),
        (Some("USD"), dec(&json!("105")), usd_aed)
    );
    let by_date = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables?by=date&buckets=15,45"), None).await;
    assert_eq!(by_date["labels"].as_array().unwrap().len(), 4);
    let (status, err) = ceo.call("GET", &format!("{base}/ledger/reports/aged-receivables?buckets=60,30"), None).await;
    assert_eq!((status, err["fields"]["buckets"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    for (format, magic) in [("pdf", "%PDF-"), ("xlsx", "PK"), ("csv", "\u{feff}")] {
        let res = tower::ServiceExt::oneshot(
            app.clone(),
            ceo.request("GET", &format!("{base}/customers/{oasis}/statement?type=open&format={format}"), "", true),
        )
        .await
        .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{format}");
        let body = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).starts_with(magic), "{format}");
        let res = tower::ServiceExt::oneshot(
            app.clone(),
            ceo.request("GET", &format!("{base}/ledger/reports/aged-payables?format={format}"), "", true),
        )
        .await
        .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "ageing {format}");
    }

    // Emailed with its PDF, to one customer, then to the overdue ones in a run.
    let sent = ceo
        .ok(
            "POST",
            &format!("{base}/customers/{oasis}/statement/email"),
            Some(json!({ "type": "open", "until": day(0), "language": "en" })),
        )
        .await;
    assert_eq!((sent["ok"].as_bool(), sent["origin"].as_str()), (Some(true), Some("statement")));
    let (text, files) = wait_mail(&inbox, "the documents open on your account").await;
    assert!(
        text.contains("AED 650.00") && files.len() == 1 && files[0].starts_with("Statement-Oasis"),
        "{text} {files:?}"
    );
    let ran = ceo
        .ok("POST", &format!("{base}/statements/email"), Some(json!({ "filter": "overdue", "until": day(0) })))
        .await;
    assert_eq!(
        (ran["sent"].as_i64(), ran["results"][0]["customer_id"].as_str()),
        (Some(1), Some(oasis.as_str())),
        "{ran}"
    );
    let (status, _) =
        ceo.call("POST", &format!("{base}/statements/email"), Some(json!({ "filter": "everyone" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // (B071-4) Monthly: each customer with a balance at the end of last month gets last month's statement once, however
    // many automation runs overlap.
    ceo.ok(
        "PUT",
        &format!("{base}/sales/settings"),
        Some(json!({ "statements": { "enabled": true, "day": 1, "filter": "balance" } })),
    )
    .await;
    let end = today().replace_day(1).unwrap() - Duration::days(1);
    let mut due = 0;
    for c in [&oasis, &dune, &coral] {
        let s = ceo.ok("GET", &format!("{base}/customers/{c}/statement?to={end}"), None).await;
        due += i64::from(
            s["accounts"].as_array().unwrap().iter().any(|a| dec(&a["closing"]) != rust_decimal::Decimal::ZERO),
        );
    }
    let mut second = Browser::new(&app);
    second.login_mfa(&format!("stmt-{run}@falcon.ae"), "correct horse battery staple").await;
    let path = format!("{base}/automation/run");
    let (x, y) = tokio::join!(ceo.ok("POST", &path, None), second.ok("POST", &path, None));
    let n = |v: &Value| v["sales"]["statements"]["sent"].as_i64().unwrap_or(0);
    assert_eq!(n(&x) + n(&y), due, "{x} {y}");
    assert!(due >= 1);
    assert_eq!(n(&ceo.ok("POST", &path, None).await), 0, "once per month");
    let claims: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sales_emails WHERE stage = $1 AND company_id = $2::uuid")
            .bind(format!("statement:{}", &end.to_string()[..7]))
            .bind(base.trim_start_matches("/api/companies/"))
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(claims, due);

    // (B071-5) A supplier's statement: its bills less what was paid, as its open linked bills; AP ageing ties to 2000.
    let sup = ceo
        .ok(
            "POST",
            &format!("{base}/suppliers"),
            Some(json!({ "name": "Gulf Paper", "trn": "100222333444003", "country": "AE" })),
        )
        .await;
    let sup = sup["id"].as_str().unwrap().to_string();
    let bill = |number: &str, date: i64, due: i64, net: &str| {
        json!({ "date": day(date), "supplier_name": "Gulf Paper", "supplier_trn": "100222333444003", "document_number": number,
                "description": "Paper", "category": "office", "currency": "AED", "net_amount": net, "vat_amount": "0",
                "treatment": "out_of_scope", "payment_method": "bank_transfer", "due_date": day(due) })
    };
    let b1 = ceo.ok("POST", &format!("{base}/expenses"), Some(bill("GP-1", -30, -5, "1050"))).await;
    ceo.ok("POST", &format!("{base}/expenses"), Some(bill("GP-2", -20, 10, "525"))).await;
    ceo.ok(
        "POST",
        &format!("{base}/expenses/{}/payments", b1["id"].as_str().unwrap()),
        Some(json!({ "date": day(-2), "amount": "500" })),
    )
    .await;
    let ss = ceo.ok("GET", &format!("{base}/suppliers/{sup}/statement?from={}", day(-40)), None).await;
    assert_eq!(dec(&ss["accounts"][0]["closing"]), dec(&json!("1075")), "{ss}");
    let ap = ceo.ok("GET", &format!("{base}/ledger/reports/aged-payables"), None).await;
    let rec = &ap["reconciliation"];
    assert_eq!(
        (dec(&ap["total"]), dec(&rec["difference"])),
        (dec(&json!("1075")), rust_decimal::Decimal::ZERO),
        "{rec}"
    );
    assert_eq!(-control(&mut ceo, &base, "2000", &day(0)).await, dec(&ap["total"]) + dec(&rec["received_not_billed"]));

    // B076: WhatsApp: the link and the phone; logged with the emails and on the timeline; drafts and other companies' no.
    let wa = ceo.ok("POST", &format!("{base}/invoices/{a}/whatsapp"), None).await;
    assert_eq!((wa["phone"].as_str(), dec(&wa["amount"])), (Some("+971501234567"), dec(&json!("650"))), "{wa}");
    let card = ceo.ok("GET", &format!("{base}/invoices/{a}/sales"), None).await;
    assert_eq!(card["emails"][0]["origin"], "whatsapp");
    let timeline = ceo.ok("GET", &format!("{base}/customers/{oasis}/timeline"), None).await;
    let types: Vec<&str> = timeline.as_array().unwrap().iter().filter_map(|e| e["type"].as_str()).collect();
    assert!(types.contains(&"sent_whatsapp") && types.contains(&"sent_statement"), "{types:?}");
    let unissued = draft(&mut ceo, &base, &oasis, "10").await;
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{unissued}/whatsapp"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "drafts are never sent");
    let Some((_, _, _, mut other, other_base, _)) = company("stmt2").await else { return };
    let (status, _) = other.call("POST", &format!("{other_base}/invoices/{a}/whatsapp"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another company's invoice");
    let (status, _) = other.call("GET", &format!("{base}/customers/{oasis}/statement"), None).await;
    assert!(status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN);
    let share = wa["url"].as_str().unwrap().to_string();
    let share_id = share.split("/s/").nth(1).unwrap().split('#').next().unwrap();
    ceo.ok("DELETE", &format!("{base}/shares/{share_id}"), None).await;
    assert_eq!(open_link(&app, &share).await.0, StatusCode::GONE, "a revoked link answers 410");
    let portal = ceo.ok("POST", &format!("{base}/customers/{dune}/portal/whatsapp"), None).await;
    assert!(portal["url"].as_str().unwrap().contains("/p/"));

    // A customer renamed since its invoices is one row, under its name of today.
    set_customer(&mut ceo, &base, &oasis, json!({ "name": "Oasis Retail" })).await;
    // A revaluation run restates the USD invoice at 3.70 on its day (105 × 3.70 − 385.61): shown apart, so the ageing
    // at the documents' own rates still ties to 1100.
    ceo.ok(
        "POST",
        &format!("{base}/ledger/fx-revaluations"),
        Some(json!({ "date": day(0), "rates": { "USD": "3.70" } })),
    )
    .await;
    let now = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables?as_of={}", day(0)), None).await;
    let rec = &now["reconciliation"];
    assert_eq!(
        (dec(&rec["revaluation"]), dec(&rec["difference"])),
        (dec(&json!("2.89")), rust_decimal::Decimal::ZERO),
        "{rec}"
    );
    let parties: Vec<&str> = now["rows"].as_array().unwrap().iter().filter_map(|r| r["party"].as_str()).collect();
    assert!(parties.contains(&"Oasis Retail") && !parties.contains(&"Oasis"), "{parties:?}");

    // A customer purged from the trash takes what was sent to it along: a backup's rows refer only to its own records.
    ceo.ok("POST", &format!("{base}/customers/{coral}/statement/email"), Some(json!({ "language": "en" }))).await;
    let sent_to = |db: sqlx::PgPool, id: String| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sales_emails WHERE doc_id = $1::uuid")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    assert_eq!(sent_to(db.clone(), coral.clone()).await, 1);
    assert_eq!(ceo.call("DELETE", &format!("{base}/customers/{coral}"), None).await.0, StatusCode::NO_CONTENT);
    sqlx::query("UPDATE customers SET deleted_at = now() - interval '31 days' WHERE id = $1::uuid")
        .bind(&coral)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    assert_eq!(sent_to(db.clone(), coral.clone()).await, 0);
    let _ = (usd_no,);
}

/// A member of the company with `role`, signed in.
async fn member(
    app: &axum::Router,
    inbox: &Arc<Mutex<Vec<String>>>,
    ceo: &mut Browser,
    base: &str,
    role: &str,
    run: &str,
) -> Browser {
    let email = format!("{role}-{run}@falcon.ae");
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register(role, &email, "correct horse battery staple").await;
    verify_email(&mut b, inbox, &email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    b
}

async fn set_customer(ceo: &mut Browser, base: &str, id: &str, patch: Value) {
    let mut c = ceo.ok("GET", &format!("{base}/customers/{id}"), None).await;
    for (k, v) in patch.as_object().unwrap() {
        c[k] = v.clone();
    }
    ceo.ok("PUT", &format!("{base}/customers/{id}"), Some(c)).await;
}

async fn draft(ceo: &mut Browser, base: &str, cust: &str, price: &str) -> String {
    let d = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": cust, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                         "transaction_flags": "00000000",
                         "lines": [{ "description": "Goods", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })),
        )
        .await;
    d["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn future_collections_do_not_free_credit_today() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("dated").await else { return };
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({"credit":{"mode":"block"}}))).await;
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    set_customer(&mut ceo, &base, &c, json!({"credit_limit":"1050"})).await;
    let (inv, _) = invoice(&mut ceo, &base, &c, &day(0), &day(30), "1000", false).await;
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv}/payments"),
        Some(json!({"date":day(1),"amount":"1050","method":"30"})),
    )
    .await;
    let next = draft(&mut ceo, &base, &c, "0.01").await;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{next}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_limit_exceeded")));
    assert_eq!(ceo.ok("GET", &format!("{base}/customers/{c}"), None).await["credit"]["owed"], "1050.00");
}

/// An issued invoice is owed from the start: one dated ahead uses the credit today, so a second one is refused.
#[tokio::test]
async fn future_dated_invoices_use_credit_today() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("ahead").await else { return };
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({"credit":{"mode":"block"}}))).await;
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    set_customer(&mut ceo, &base, &c, json!({"credit_limit":"1050"})).await;
    invoice(&mut ceo, &base, &c, &day(1), &day(31), "1000", false).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/customers/{c}"), None).await["credit"]["owed"], "1050.00");
    let next = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": c, "issue_date": day(1), "currency": "AED", "payment_means": "30",
                         "transaction_flags": "00000000",
                         "lines": [{ "description": "Goods", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })),
        )
        .await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{}/issue", next["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_limit_exceeded")));
}

#[tokio::test]
async fn reopening_checks_only_the_unbilled_order_commitment() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("reopen").await else { return };
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({"credit":{"mode":"block", "include_orders":true}})))
        .await;
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    set_customer(&mut ceo, &base, &c, json!({"credit_limit":"1050"})).await;
    let confirm = async |u: &mut Browser, price: &str| {
        let o = u.ok("POST",&format!("{base}/sales-orders"),Some(json!({"customer_id":c,"issue_date":day(0),"currency":"AED","payment_means":"30","transaction_flags":"00000000",
        "lines":[{"description":"Works","item_type":"S","quantity":"1","unit_code":"C62","unit_price":price,"tax_category":"S"}]}))).await;
        let path = format!("{base}/sales-orders/{}", o["id"].as_str().unwrap());
        u.ok("POST", &format!("{path}/status"), Some(json!({"status":"confirmed"}))).await;
        path
    };
    let first = confirm(&mut ceo, "800").await;
    let inv = ceo.ok("POST", &format!("{first}/invoice"), Some(json!({"percent":"50"}))).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", inv["invoice_id"].as_str().unwrap()), None).await;
    let path = format!("{first}/status");
    let close = json!({"status":"closed"});
    ceo.ok("POST", &path, Some(close.clone())).await;
    confirm(&mut ceo, "600").await;
    let reopen = json!({"status":"confirmed"});
    let (status, err) = ceo.call("POST", &path, Some(reopen.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_limit_exceeded")));
    // 420 invoiced + 630 second order + 420 first order still open.
    set_customer(&mut ceo, &base, &c, json!({"credit_limit":"1470"})).await;
    ceo.ok("POST", &path, Some(reopen.clone())).await;
    ceo.ok("POST", &path, Some(close)).await;
    set_customer(&mut ceo, &base, &c, json!({"credit_hold":true})).await;
    assert_eq!(ceo.call("POST", &path, Some(reopen)).await.1["error"], "credit_hold");
    let over =
        ceo.ok("POST", &path, Some(json!({"status":"confirmed","credit_override_reason":"Bank guarantee"}))).await;
    assert_eq!(over["credit_check"]["outcome"], "overridden");
}

/// A confirmed order raised by a variation or an edit goes through the credit limit like a confirmation: 80 + 4 VAT is
/// within 100, twice that is 168. What lowers the order is never refused.
#[tokio::test]
async fn a_raised_order_is_within_the_credit_limit() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("raised").await else { return };
    let mode = |m: &str| Some(json!({"credit":{"mode":m, "include_orders":true}}));
    ceo.ok("PUT", &format!("{base}/sales/settings"), mode("block")).await;
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    set_customer(&mut ceo, &base, &c, json!({"credit_limit":"100"})).await;
    let line = |price: &str| json!({"description":"Works","item_type":"S","quantity":"1","unit_code":"C62","unit_price":price,"tax_category":"S"});
    let order = |price: &str| {
        json!({"customer_id":c,"issue_date":day(0),"currency":"AED","payment_means":"30","transaction_flags":"00000000",
        "lines":[line(price)]})
    };
    let o = ceo.ok("POST", &format!("{base}/sales-orders"), Some(order("80"))).await;
    let path = format!("{base}/sales-orders/{}", o["id"].as_str().unwrap());
    let variation = format!("{path}/variation");
    ceo.ok("POST", &format!("{path}/status"), Some(json!({"status":"confirmed"}))).await;
    for (method, url, body) in [
        ("POST", &variation, json!({"lines":[line("80")]})),
        ("PUT", &path, order("95.25")),
        ("PUT", &path, order("160")),
    ] {
        let (status, err) = ceo.call(method, url, Some(body)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_limit_exceeded")), "{err}");
    }
    let kept = ceo.ok("GET", &path, None).await;
    assert_eq!(
        (kept["lines"].as_array().unwrap().len(), dec(&kept["totals"]["tax_inclusive"])),
        (1, dec(&json!("84")))
    );
    // 95.24 + 4.76 is 100, the limit itself; back to 80.
    ceo.ok("PUT", &path, Some(order("95.24"))).await;
    ceo.ok("PUT", &path, Some(order("80"))).await;
    // An owner goes ahead with a reason, kept on the order.
    let over = json!({"lines":[line("80")], "credit_override_reason":"Bank guarantee"});
    let varied = ceo.ok("POST", &variation, Some(over)).await;
    assert_eq!(
        (varied["credit_check"]["outcome"].as_str(), dec(&varied["credit_check"]["exposure"])),
        (Some("overridden"), dec(&json!("168")))
    );
    // Lowered to 157.50, still past the limit: nothing more is asked for.
    ceo.ok("PUT", &path, Some(order("150"))).await;
    let mut edit = order("160");
    edit["credit_override_reason"] = json!("Second guarantee");
    let edited = ceo.ok("PUT", &path, Some(edit)).await;
    assert_eq!(edited["credit_check"]["reason"], "Second guarantee");
    ceo.ok("PUT", &format!("{base}/sales/settings"), mode("warn")).await;
    let warned = ceo.ok("PUT", &path, Some(order("170"))).await;
    assert_eq!(
        (warned["credit_check"]["outcome"].as_str(), dec(&warned["credit_check"]["exposure"])),
        (Some("warned"), dec(&json!("178.50")))
    );
}

/// An order invoiced in full holds no credit any more; work credited is billed again, so it is on order until the order is
/// closed.
#[tokio::test]
async fn a_credited_order_is_not_on_order_again() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("returned").await else { return };
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({"credit":{"mode":"block", "include_orders":true}})))
        .await;
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    set_customer(&mut ceo, &base, &c, json!({"credit_limit":"5000"})).await;
    let o = ceo.ok("POST",&format!("{base}/sales-orders"),Some(json!({"customer_id":c,"issue_date":day(0),"currency":"AED","payment_means":"30","transaction_flags":"00000000",
        "lines":[{"description":"Works","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"4000","tax_category":"S"}]}))).await;
    let order = format!("{base}/sales-orders/{}", o["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{order}/status"), Some(json!({"status":"confirmed"}))).await;
    let credit = async |u: &mut Browser| u.ok("GET", &format!("{base}/customers/{c}"), None).await["credit"].clone();
    assert_eq!(dec(&credit(&mut ceo).await["orders"]), dec(&json!("4200")));
    let inv = ceo.ok("POST", &format!("{order}/invoice"), Some(json!({"percent":"100"}))).await;
    let inv = format!("{base}/invoices/{}", inv["invoice_id"].as_str().unwrap());
    ceo.ok("POST", &format!("{inv}/issue"), None).await;
    assert_eq!(dec(&credit(&mut ceo).await["orders"]), dec(&json!("0")));
    let note = ceo.ok("POST", &format!("{inv}/credit-note"), None).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", note["id"].as_str().unwrap()), None).await;
    let now = credit(&mut ceo).await;
    assert_eq!((dec(&now["owed"]), dec(&now["orders"])), (dec(&json!("0")), dec(&json!("4200"))), "{now}");
    ceo.ok("POST", &format!("{order}/status"), Some(json!({"status":"closed"}))).await;
    assert_eq!(dec(&credit(&mut ceo).await["orders"]), dec(&json!("0")));
    // 1,050 against 5,000.
    invoice(&mut ceo, &base, &c, &day(0), &day(30), "1000", false).await;
}

/// Ten zero-rated units at 100 and works of 1,000: 2,050 on order. Six units delivered, four of them and 600 of the works
/// billed: 1,030. Two units come back with 200 of the works credited (200 + 210), then one unit is credited for its price
/// (100). 520 is owed; what is on order is 2,050 less 1,030, and the 210 and the 100 again: 1,330.
#[tokio::test]
async fn what_a_credit_note_gives_back_is_on_order_with_its_own_vat() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("mixedvat").await else { return };
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({"credit":{"mode":"block", "include_orders":true}})))
        .await;
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    set_customer(&mut ceo, &base, &c, json!({ "credit_limit": "5000" })).await;
    let line = |name: &str, kind: &str, quantity: &str, price: &str, category: &str| {
        json!({ "description": name, "item_type": kind, "quantity": quantity, "unit_code": "C62", "unit_price": price,
                "tax_category": category })
    };
    let body = json!({ "customer_id": c, "issue_date": day(0), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000",
        "lines": [line("Unit", "G", "10", "100", "Z"), line("Works", "S", "1", "1000", "S")] });
    let order = ceo.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
    let order = format!("{base}/sales-orders/{}", order["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let six = json!({ "deliver": true, "lines": [{ "line": 0, "quantity": "6" }] });
    ceo.ok("POST", &format!("{order}/deliver"), Some(six)).await;
    let some = json!({ "lines": [{ "line": 0, "quantity": "4" }, { "line": 1, "percent": "60" }] });
    let sale = ceo.ok("POST", &format!("{order}/invoice"), Some(some)).await["invoice_id"].clone();
    let sale = format!("{base}/invoices/{}", sale.as_str().unwrap());
    let billed = ceo.ok("POST", &format!("{sale}/issue"), None).await;
    let d = |s: &str| dec(&json!(s));
    assert_eq!(dec(&billed["totals"]["tax_inclusive"]), d("1030"));
    for (reason, quantities, total) in [("DL8.61.1.D", vec!["2", "0.2"], "410"), ("DL8.61.1.C", vec!["1"], "100")] {
        let mut note = ceo.ok("POST", &format!("{sale}/credit-note"), None).await;
        note["credit_note"]["reason_code"] = json!(reason);
        let lines = note["lines"].as_array_mut().unwrap();
        lines.truncate(quantities.len());
        lines.iter_mut().zip(quantities).for_each(|(l, q)| l["quantity"] = json!(q));
        let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
        ceo.ok("PUT", &path, Some(note)).await;
        let note = ceo.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!(dec(&note["totals"]["tax_inclusive"]), d(total), "{note}");
    }
    let now = ceo.ok("GET", &format!("{base}/customers/{c}"), None).await["credit"].clone();
    assert_eq!((dec(&now["owed"]), dec(&now["orders"])), (d("520"), d("1330")), "{now}");
}

/// A customer's link shows the document and none of what the company keeps about the customer or about itself; a link made
/// before that opens again once it is cleaned, under the same key. A credit note is announced as one: nothing to pay.
#[tokio::test]
async fn customer_links_and_messages_say_only_what_the_customer_may_read() {
    let Some((app, db, inbox, mut ceo, base, run)) = company("links").await else { return };
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({"credit":{"mode":"block"}}))).await;
    let c = customer(&mut ceo, &base, "Oasis", Some(&format!("ap-{run}@oasis.ae")), "100765432100003").await;
    set_customer(
        &mut ceo,
        &base,
        &c,
        json!({ "credit_limit": "1000", "dunning_pause": { "until": day(30), "reason": "Disputed delivery" } }),
    )
    .await;
    let inv = draft(&mut ceo, &base, &c, "1000").await;
    let path = format!("{base}/invoices/{inv}");
    let reason = json!({ "credit_override_reason": "Close to insolvency" });
    let issued = ceo.ok("POST", &format!("{path}/issue"), Some(reason)).await;
    assert_eq!(issued["credit_check"]["outcome"], "overridden");
    let link = ceo.ok("POST", &format!("{path}/share"), None).await;
    let url = link["url"].as_str().unwrap().to_string();
    let clean = |snap: &Value| {
        let text = snap.to_string();
        for leak in ["credit_check", "credit_limit", "insolvency", "Disputed", "dunning_pause"] {
            assert!(!text.contains(leak), "{leak}: {text}");
        }
        for private in ["legal_id", "legal_id_type", "legal_id_authority", "legal_form", "invoice_prefix"] {
            assert!(snap["seller"].get(private).is_none(), "{private}: {}", snap["seller"]);
        }
        assert_eq!(snap["seller"]["bank"]["iban"], "AE070331234567890123456", "how to pay is on the page");
        assert_eq!(snap["doc"]["customer"]["legal_name"], "Oasis LLC");
        assert_eq!(snap["doc"]["totals"]["tax_inclusive"], "1050.00");
    };
    let mut snap = open_link(&app, &url).await.1.unwrap();
    clean(&snap);

    // As an earlier version made it: the whole document in the snapshot.
    snap["doc"]["credit_check"] = issued["credit_check"].clone();
    snap["doc"]["customer"]["credit_limit"] = json!("1000");
    snap["seller"]["legal_id"] = json!("P1234567");
    // Nobody gets it before it is cleaned: not at once, nor after a run that could not open it, only then.
    for opens in [false, true] {
        whole_snapshot(&db, &link, &snap, opens).await;
        assert_eq!(open_link(&app, &url).await.0, StatusCode::SERVICE_UNAVAILABLE);
        ceo.ok("POST", &format!("{base}/automation/run"), None).await;
        let after = if opens { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
        assert_eq!(open_link(&app, &url).await.0, after);
    }
    clean(&open_link(&app, &url).await.1.unwrap());
    // A link that does not open leaves the others to be cleaned, in whichever order they come.
    let other = draft(&mut ceo, &base, &c, "10").await;
    let reason = json!({ "credit_override_reason": "Small" });
    ceo.ok("POST", &format!("{base}/invoices/{other}/issue"), Some(reason)).await;
    let other = ceo.ok("POST", &format!("{base}/invoices/{other}/share"), None).await;
    let urls = [url.as_str(), other["url"].as_str().unwrap()];
    for broken in 0..2 {
        for (i, l) in [&link, &other].into_iter().enumerate() {
            let blob = if i == broken { "set_byte(blob, 0, get_byte(blob, 0) # 1)" } else { "blob" };
            let sql = format!("UPDATE shares SET trim_snapshot = true, blob = {blob} WHERE id = $1::uuid");
            sqlx::query(sqlx::AssertSqlSafe(sql)).bind(l["id"].as_str().unwrap()).execute(&db).await.unwrap();
        }
        ceo.ok("POST", &format!("{base}/automation/run"), None).await;
        assert_eq!(open_link(&app, urls[broken]).await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(open_link(&app, urls[1 - broken]).await.0, StatusCode::OK);
        // Mended for the next round.
        sqlx::query("UPDATE shares SET blob = set_byte(blob, 0, get_byte(blob, 0) # 1) WHERE id = $1::uuid")
            .bind([&link, &other][broken]["id"].as_str().unwrap())
            .execute(&db)
            .await
            .unwrap();
    }

    // The link of a quote which went to another customer before links could follow their document ends.
    let quote = json!({ "kind": "quote", "customer_id": c, "issue_date": day(0), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
        "unit_price": "10", "tax_category": "S" }] });
    let q = ceo.ok("POST", &format!("{base}/quotes"), Some(quote)).await;
    for (first, left) in [(c.clone(), StatusCode::OK), (uuid::Uuid::new_v4().to_string(), StatusCode::GONE)] {
        let link = ceo.ok("POST", &format!("{base}/quotes/{}/share", q["id"].as_str().unwrap()), None).await;
        let url = link["url"].as_str().unwrap().to_string();
        let mut old = open_link(&app, &url).await.1.unwrap();
        old["doc"]["customer_id"] = json!(first);
        whole_snapshot(&db, &link, &old, true).await;
        ceo.ok("POST", &format!("{base}/automation/run"), None).await;
        assert_eq!(open_link(&app, &url).await.0, left);
    }

    ceo.ok("POST", &format!("{path}/payments"), Some(json!({ "date": day(0), "amount": "1050", "method": "30" })))
        .await;
    let note = ceo.ok("POST", &format!("{path}/credit-note"), None).await;
    let note = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
    let number = ceo.ok("POST", &format!("{note}/issue"), None).await["number"].as_str().unwrap().to_string();
    let sent = ceo.ok("POST", &format!("{note}/email"), Some(json!({ "language": "en" }))).await;
    assert!(sent["subject"].as_str().unwrap().starts_with(&format!("Credit note {number} from")), "{sent}");
    let (text, _) = wait_mail(&inbox, &format!("credit note {number} for AED 1,050.00")).await;
    assert!(!text.contains("sent you invoice") && !text.contains("due on") && !text.contains("Balance due"), "{text}");
    let wa = ceo.ok("POST", &format!("{note}/whatsapp"), None).await;
    assert_eq!((wa["kind"].as_str(), wa["amount"].as_str()), (Some("credit_note"), Some("1050.00")));
    let wa = ceo.ok("POST", &format!("{path}/whatsapp"), None).await;
    assert_eq!((wa["kind"].as_str(), wa["amount"].as_str()), (Some("invoice"), Some("0.00")));
}

/// Retention released a year after an invoice that was paid on time is due on the day of the release: not late in the
/// ageing, no reminder and no credit hold.
#[tokio::test]
async fn released_retention_is_not_late_on_its_release() {
    let Some((_app, _db, inbox, mut ceo, base, run)) = company("release").await else { return };
    let c = customer(&mut ceo, &base, "Oasis", Some(&format!("ap-{run}@oasis.ae")), "100765432100003").await;
    let body = json!({ "kind": "invoice", "customer_id": c, "issue_date": day(-365), "due_date": day(-335), "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "upfront" },
        "lines": [{ "description": "Works", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100000", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
    let path = format!("{base}/invoices/{inv}");
    ceo.ok("POST", &format!("{path}/issue"), None).await;
    let pay = json!({ "date": day(-339), "amount": "95000", "method": "30" });
    ceo.ok("POST", &format!("{path}/payments"), Some(pay)).await;
    let levels = json!([{ "days": 7 }, { "days": 30, "hold": true }]);
    ceo.ok(
        "PUT",
        &format!("{base}/sales/settings"),
        Some(json!({ "reminders": { "enabled": true, "levels": levels } })),
    )
    .await;
    let released = ceo.ok("POST", &format!("{path}/retention/release"), None).await;
    assert_eq!(released["totals"]["due"], "10000.00");
    let list = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    assert_eq!((list[0]["due"].as_str(), list[0]["overdue"].as_bool()), (Some("10000.00"), Some(false)), "{list}");
    let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables"), None).await;
    let totals: Vec<_> = aged["totals"].as_array().unwrap().iter().map(dec).collect();
    assert_eq!(totals, ["10000", "0", "0", "0", "0"].map(|x| dec(&json!(x))), "{aged}");
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["reminders"]["sent"], 0, "{ran}");
    assert_ne!(ceo.ok("GET", &format!("{base}/customers/{c}"), None).await["credit_hold"], true);
    // What a member sends says the same: 10,000 due today, not a year ago.
    assert_eq!((list[0]["due_date"].as_str(), released["due_date"].as_str()), (Some(&*day(0)), Some(&*day(-335))));
    let wa = ceo.ok("POST", &format!("{path}/whatsapp"), None).await;
    assert_eq!((wa["amount"].as_str(), wa["date"].as_str()), (Some("10000.00"), Some(&*day(0))));
    ceo.ok("POST", &format!("{path}/email"), Some(json!({}))).await;
    let (text, _) = wait_mail(&inbox, "Balance due: AED 10,000.00.").await;
    let format = time::macros::format_description!("[day padding:none] [month repr:short] [year]");
    let due = today().format(format).unwrap();
    assert!(text.contains(&format!("It is due on {due}.")), "{text}");
    assert!(
        text.contains(&format!("تاريخ الاستحقاق: {due}.")) && text.contains("الرصيد المستحق: AED 10,000.00."),
        "{text}"
    );
}

/// Two releases of 5,000, one eight days ago and one in five months: today's letter, list and ageing ask for the first
/// only; the second can still be taken back.
#[tokio::test]
async fn a_release_dated_later_is_not_asked_for_yet() {
    let Some((_app, _db, inbox, mut ceo, base, run)) = company("later").await else { return };
    let c = customer(&mut ceo, &base, "Oasis", Some(&format!("ap-{run}@oasis.ae")), "100765432100003").await;
    let body = json!({ "kind": "invoice", "customer_id": c, "issue_date": day(-365), "due_date": day(-335), "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "upfront" },
        "lines": [{ "description": "Works", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100000", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
    let path = format!("{base}/invoices/{inv}");
    ceo.ok("POST", &format!("{path}/issue"), None).await;
    let pay = |on: i64, amount: &str| json!({ "date": day(on), "amount": amount, "method": "30" });
    ceo.ok("POST", &format!("{path}/payments"), Some(pay(-339, "95000"))).await;
    let mut last = Value::Null;
    for on in [-8, 150] {
        let release = json!({ "amount": "5000", "date": day(on) });
        last = ceo.ok("POST", &format!("{path}/retention/release"), Some(release)).await;
    }
    assert_eq!(
        (last["totals"]["due"].as_str(), last["totals"]["retention_held"].as_str()),
        (Some("5000.00"), Some("5000.00"))
    );
    let row = ceo.ok("GET", &format!("{base}/invoices"), None).await[0].clone();
    assert_eq!(
        (row["due"].as_str(), row["due_date"].as_str(), row["overdue"].as_bool()),
        (Some("5000.00"), Some(&*day(-8)), Some(true)),
        "{row}"
    );
    let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables"), None).await;
    let open: rust_decimal::Decimal = aged["totals"].as_array().unwrap().iter().map(dec).sum();
    assert_eq!(open, dec(&json!("5000")), "{aged}");
    let levels = json!([{ "days": 7 }]);
    let settings = json!({ "reminders": { "enabled": true, "levels": levels } });
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(settings)).await;
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["reminders"]["sent"], 1, "{ran}");
    let (text, _) = wait_mail(&inbox, "AED 5,000.00").await;
    assert!(!text.contains("AED 10,000.00"), "{text}");
    // Paid, nothing is due until the second release, and that one is not settled yet.
    ceo.ok("POST", &format!("{path}/payments"), Some(pay(0, "5000"))).await;
    let paid = ceo.ok("GET", &path, None).await;
    assert_eq!((paid["totals"]["due"].as_str(), paid["payment_status"].as_str()), (Some("0.00"), Some("paid")));
    let events = last["retention_events"].as_array().unwrap();
    let later = events.iter().find(|e| e["date"] == day(150)).unwrap()["id"].as_str().unwrap();
    // Money dated on the day of the release settles it; dated the day before, it is more than is due.
    assert_eq!(paid["due_later"], json!({ day(150): "5000.00" }));
    let payments = format!("{path}/payments");
    let (status, err) = ceo.call("POST", &payments, Some(pay(149, "5000"))).await;
    assert_eq!(
        (status, err["fields"]["amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("amount_exceeds_due")),
        "{err}"
    );
    let ahead = ceo.ok("POST", &payments, Some(pay(150, "5000"))).await;
    assert_eq!(ahead["due_later"], json!({ day(150): "0.00" }));
    let (status, err) = ceo.call("DELETE", &format!("{path}/retention/{later}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("retention_paid")), "{err}");
    let pid = ahead["payments"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap();
    ceo.ok("DELETE", &format!("{payments}/{pid}"), None).await;
    ceo.ok("DELETE", &format!("{path}/retention/{later}"), None).await;
}

/// The approval rules look at what issuing comes to. Two units at 25.05 have VAT 2.51: the first unit's credit note takes
/// 1.25 and the last 1.26, so 26.31 and not the draft's 26.30.
#[tokio::test]
async fn approvals_look_at_the_amount_issuing_comes_to() {
    let Some((app, db, inbox, mut ceo, first, run)) = company("limits").await else { return };
    // A company whose recovery key the test has, to store a draft as an earlier version did.
    let mut profile = ceo.ok("GET", &first, None).await["profile"].clone();
    profile["legal_name"] = json!("Falcon Limits LLC");
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let mut admin = member(&app, &inbox, &mut ceo, &base, "admin", &run).await;
    let mut acct = member(&app, &inbox, &mut ceo, &base, "accountant", &run).await;
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let rules = async |ceo: &mut Browser, kind: &str, threshold: &str| {
        let mut r = ceo.ok("GET", &format!("{base}/approvals"), None).await["settings"].clone();
        r[kind] = json!({ "enabled": true, "threshold_aed": threshold });
        ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(r)).await;
    };
    // A sale of two units and a draft credit note for each.
    let sold = async |ceo: &mut Browser| {
        let body = json!({ "kind": "invoice", "customer_id": c, "issue_date": day(0), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "lines": [{ "description": "Lamp", "item_type": "S", "quantity": "2",
            "unit_code": "C62", "unit_price": "25.05", "tax_category": "S" }] });
        let sale = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
        ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
        let mut notes = Vec::new();
        for _ in 0..2 {
            let mut note = ceo.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await;
            let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
            note["lines"][0]["quantity"] = json!("1");
            ceo.ok("PUT", &path, Some(note)).await;
            notes.push(path);
        }
        notes
    };
    for (threshold, status) in [("26.30", StatusCode::ACCEPTED), ("26.31", StatusCode::OK)] {
        rules(&mut ceo, "credit_notes", threshold).await;
        let notes = sold(&mut ceo).await;
        assert_eq!(
            admin.call("POST", &format!("{}/issue", notes[0]), None).await.0,
            StatusCode::OK,
            "26.30 is not above"
        );
        let (got, out) = admin.call("POST", &format!("{}/issue", notes[1]), None).await;
        assert_eq!(got, status, "above {threshold}: {out}");
        assert_eq!(out["totals"]["tax_inclusive"], "26.31");
        if status == StatusCode::ACCEPTED {
            assert_eq!(out["approval"]["amount_aed"], "26.31");
        }
    }
    // Both submitted while neither was issued, each for 26.30: once the first is, the second comes to a fils more than the
    // approver was asked about, and is submitted again.
    let notes = sold(&mut ceo).await;
    for n in &notes {
        let (status, out) = acct.call("POST", &format!("{n}/issue"), None).await;
        assert_eq!((status, out["approval"]["amount_aed"].as_str()), (StatusCode::ACCEPTED, Some("26.30")));
    }
    ceo.ok("POST", &format!("{}/approve", notes[0]), Some(json!({}))).await;
    let approve = format!("{}/approve", notes[1]);
    let (status, err) = ceo.call("POST", &approve, Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("amount_changed")), "{err}");
    let (status, out) = acct.call("POST", &format!("{}/issue", notes[1]), None).await;
    assert_eq!((status, out["approval"]["amount_aed"].as_str()), (StatusCode::ACCEPTED, Some("26.31")));
    ceo.ok("POST", &approve, Some(json!({}))).await;
    assert_eq!(ceo.ok("GET", &notes[1], None).await["totals"]["tax_total"], "1.26");

    // A 5% charge on work of 100,000 less 10,000 of retention, saved when it was of the 90,000: 94,500 + 4,725 = 99,225.
    // Issuing charges 5% of the work: 95,000 + 4,750 = 99,750.
    rules(&mut ceo, "invoices", "99225").await;
    let body = json!({ "kind": "invoice", "customer_id": c, "issue_date": day(0), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "on_release" },
        "adjustments": [{ "charge": true, "percent": "5", "reason": "Site costs", "tax_category": "S" }],
        "lines": [{ "description": "Works", "item_type": "S", "quantity": "1", "unit_code": "LS", "unit_price": "100000", "tax_category": "S" }] });
    let id = admin.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
    common::edit_sealed(&db, &base, made["recovery_key"].as_str().unwrap(), "invoices", &id, |doc| {
        assert!(doc["adjustments"][0].as_object_mut().unwrap().remove("before_retention").is_some());
    })
    .await;
    let path = format!("{base}/invoices/{id}");
    assert_eq!(admin.ok("GET", &path, None).await["totals"]["tax_inclusive"], "99225.00");
    let (status, out) = admin.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!((status, out["approval"]["amount_aed"].as_str()), (StatusCode::ACCEPTED, Some("99750.00")), "{out}");
}

/// A monthly schedule of summary tax invoices: each covers the calendar month of its run (Executive Regulation Art.
/// 59(6)), whatever period the template was saved with.
#[tokio::test]
async fn a_recurring_summary_invoice_covers_the_month_of_each_run() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("summary").await else { return };
    let c = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let start = today() - Duration::days(40); // this run and the next month's are due, a third is not
    let template = json!({ "kind": "invoice", "customer_id": c, "issue_date": day(0), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00010000", "period_start": day(-40), "period_end": day(-40),
        "lines": [{ "description": "Deliveries of the month", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] });
    let schedule =
        json!({ "template": template, "frequency": "monthly", "start_date": start.to_string(), "auto_issue": true });
    let id = ceo.ok("POST", &format!("{base}/recurring"), Some(schedule)).await["id"].as_str().unwrap().to_string();
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["recurring"]["issued"], 2, "{ran}");
    let detail = ceo.ok("GET", &format!("{base}/recurring/{id}"), None).await;
    assert_eq!((detail["paused"].as_bool(), &detail["last_error"]), (Some(false), &Value::Null));
    let history = detail["history"].as_array().unwrap();
    assert_eq!(history.len(), 2);
    for run in history {
        let day = fiscenvo::validate::parse_date(run["run_date"].as_str().unwrap()).unwrap();
        let (first, last) = fiscenvo::payroll::month_bounds(day);
        let inv = ceo.ok("GET", &format!("{base}/invoices/{}", run["invoice_id"].as_str().unwrap()), None).await;
        assert_eq!(
            (inv["status"].as_str(), inv["period_start"].as_str(), inv["period_end"].as_str()),
            (Some("issued"), Some(first.to_string().as_str()), Some(last.to_string().as_str()))
        );
    }
    // Of a continuous supply too, each invoice states the period its run bills: one calendar month, or the schedule is
    // refused at once instead of stopping at the end of a month.
    let mut both = detail["template"].clone();
    both["transaction_flags"] = json!("00011000");
    let both = |frequency: &str, start: &str| json!({ "template": both, "frequency": frequency, "start_date": start });
    let res = ceo.call("POST", &format!("{base}/recurring"), Some(both("weekly", "2090-01-01"))).await;
    assert_eq!(
        (res.0, res.1["fields"]["frequency"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_same_month"))
    );
    let monthly = ceo.ok("POST", &format!("{base}/recurring"), Some(both("monthly", "2090-01-01"))).await;
    assert_eq!(monthly["template"]["period_end"], "2090-01-31");
}

/// B073 and B074: credit limits and holds on invoices and sales orders (warn, block, override, two at once), the
/// recurring invoice they hold back; dunning levels before and after the due date, one letter per customer with the
/// statement, pauses, escalation to a hold, overlapping runs.
#[tokio::test]
async fn credit_control_and_dunning() {
    let Some((app, _db, inbox, mut ceo, base, run)) = company("credit").await else { return };
    let mut acc = member(&app, &inbox, &mut ceo, &base, "accountant", &run).await;
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({ "credit": { "mode": "block" } }))).await;
    let falcon =
        customer(&mut ceo, &base, "Falcon Retail", Some(&format!("ap-{run}@retail.ae")), "100765432100003").await;
    set_customer(&mut ceo, &base, &falcon, json!({ "credit_limit": "1050" })).await;
    let (first, _) = invoice(&mut ceo, &base, &falcon, &day(0), &day(30), "1000", false).await;
    let issue = |id: &str| format!("{base}/invoices/{id}/issue");
    // AED 1,050.00 against 1,050 is within; 1,050.01 is not.
    let cent = draft(&mut ceo, &base, &falcon, "0.01").await;
    let (status, err) = ceo.call("POST", &issue(&cent), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_limit_exceeded")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("AED 1,050.01"));
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({ "credit": { "mode": "warn" } }))).await;
    let warned = ceo.ok("POST", &issue(&cent), None).await;
    assert_eq!(
        (warned["credit_check"]["outcome"].as_str(), dec(&warned["credit_check"]["exposure"])),
        (Some("warned"), dec(&json!("1050.01")))
    );
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(json!({ "credit": { "mode": "block" } }))).await;
    let more = draft(&mut ceo, &base, &falcon, "100").await;
    let (status, _) =
        acc.call("POST", &issue(&more), Some(json!({ "credit_override_reason": "Paid by cheque" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only an owner or admin goes past the limit");
    let (status, err) = ceo.call("POST", &issue(&more), Some(json!({ "credit_override_reason": "x" }))).await;
    assert_eq!(
        (status, err["fields"]["credit_override_reason"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("too_short"))
    );
    let over = ceo.ok("POST", &issue(&more), Some(json!({ "credit_override_reason": "Cheque in hand" }))).await;
    assert_eq!(
        (over["credit_check"]["outcome"].as_str(), over["credit_check"]["reason"].as_str()),
        (Some("overridden"), Some("Cheque in hand"))
    );
    let audit = ceo.ok("GET", &format!("{base}/audit?action=customer.credit_override"), None).await;
    assert_eq!(audit[0]["details"]["doc_id"], over["id"], "{audit}");
    assert!(!audit.to_string().contains("Cheque in hand"), "the reason stays in the sealed document");
    // Payments lower the exposure.
    let owed = |c: &Value| dec(&c["credit"]["owed"]);
    let before = owed(&ceo.ok("GET", &format!("{base}/customers/{falcon}"), None).await);
    assert_eq!(before, dec(&json!("1155.01")));
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{first}/payments"),
        Some(json!({ "date": day(0), "amount": "1050", "method": "30" })),
    )
    .await;
    assert_eq!(owed(&ceo.ok("GET", &format!("{base}/customers/{falcon}"), None).await), dec(&json!("105.01")));
    // A hold refuses any new invoice.
    set_customer(&mut ceo, &base, &falcon, json!({ "credit_hold": true })).await;
    let small = draft(&mut ceo, &base, &falcon, "1").await;
    let (status, err) = ceo.call("POST", &issue(&small), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_hold")));
    // The limit and the hold are an owner's or admin's: an accountant's edit of the customer keeps them.
    let mut c = acc.ok("GET", &format!("{base}/customers/{falcon}"), None).await;
    (c["credit_hold"], c["credit_limit"], c["phone"]) = (json!(false), json!("99999"), json!("+971501110000"));
    let kept = acc.ok("PUT", &format!("{base}/customers/{falcon}"), Some(c)).await;
    assert_eq!(
        (kept["credit_hold"].as_bool(), dec(&kept["credit_limit"]), kept["phone"].as_str()),
        (Some(true), dec(&json!("1050")), Some("+971501110000")),
        "{kept}"
    );
    // A recurring invoice held back by it: the owner hears of it.
    let template = json!({ "kind": "invoice", "customer_id": falcon, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                           "transaction_flags": "00000000",
                           "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "10", "tax_category": "S" }] });
    ceo.ok("POST", &format!("{base}/recurring"), Some(json!({ "template": template, "frequency": "monthly", "start_date": day(0), "auto_issue": true, "name": "Retail retainer" }))).await;
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(ran["sales"]["recurring"]["failed"], 1, "{ran}");
    let (text, _) = wait_mail(&inbox, "Retail retainer").await;
    assert!(text.contains("credit limit"), "{text}");

    // Sales orders count when the company says so; two at once never both use the room left.
    ceo.ok(
        "PUT",
        &format!("{base}/sales/settings"),
        Some(json!({ "credit": { "mode": "block", "include_orders": true } })),
    )
    .await;
    let big = customer(&mut ceo, &base, "Big Buyer", None, "100765432200003").await;
    set_customer(&mut ceo, &base, &big, json!({ "credit_limit": "100000" })).await;
    invoice(&mut ceo, &base, &big, &day(0), &day(30), "85714.29", false).await; // AED 90,000.00
    let order = |price: &str| {
        json!({ "kind": "invoice", "customer_id": big, "issue_date": day(0), "due_date": day(7), "currency": "AED",
                                       "payment_means": "30", "transaction_flags": "00000000",
                                       "lines": [{ "description": "Goods", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })
    };
    let o15 = ceo.ok("POST", &format!("{base}/sales-orders"), Some(order("14285.71"))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let confirm = |id: &str, reason: Option<&str>| {
        (format!("{base}/sales-orders/{id}/status"), json!({ "status": "confirmed", "credit_override_reason": reason }))
    };
    let (path, body) = confirm(&o15, None);
    let (status, err) = ceo.call("POST", &path, Some(body)).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("credit_limit_exceeded")),
        "AED 105,000 > 100,000"
    );
    let (path, body) = confirm(&o15, Some("Bank guarantee received"));
    // Going past the limit is a person's decision: an API token without the full scope cannot, whatever the path.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Shop", "scope": "write", "expires_days": 30 })))
        .await;
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(&path)
        .header("authorization", format!("Bearer {}", token["token"].as_str().unwrap()))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
    let err: Value =
        serde_json::from_slice(&http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes())
            .unwrap_or_default();
    assert_eq!(err["error"], "insufficient_scope", "{err}");
    assert_eq!(ceo.ok("POST", &path, Some(body)).await["status"], "confirmed");
    let twin = customer(&mut ceo, &base, "Twin Buyer", None, "100765432300003").await;
    set_customer(&mut ceo, &base, &twin, json!({ "credit_limit": "100000" })).await;
    invoice(&mut ceo, &base, &twin, &day(0), &day(30), "85714.29", false).await;
    let mut o6 = Vec::new();
    for _ in 0..2 {
        let mut o = order("5714.29"); // AED 6,000.00
        o["customer_id"] = json!(twin);
        o6.push(ceo.ok("POST", &format!("{base}/sales-orders"), Some(o)).await["id"].as_str().unwrap().to_string());
    }
    let mut tab = Browser::new(&app);
    tab.login_mfa(&format!("credit-{run}@falcon.ae"), "correct horse battery staple").await;
    let ((p1, b1), (p2, b2)) = (confirm(&o6[0], None), confirm(&o6[1], None));
    let (r1, r2) = tokio::join!(ceo.call("POST", &p1, Some(b1)), tab.call("POST", &p2, Some(b2)));
    let mut got = [r1.0, r2.0];
    got.sort();
    assert_eq!(got, [StatusCode::OK, StatusCode::CONFLICT], "{} {}", r1.1, r2.1);

    // B074: dunning levels.
    let levels = json!([
        { "days": -3 },
        { "days": 7 },
        { "days": 30, "attach_statement": true, "hold": true, "message_en": "Please settle now", "message_ar": "يرجى السداد الآن" }
    ]);
    let s = ceo
        .ok(
            "PUT",
            &format!("{base}/sales/settings"),
            Some(json!({ "reminders": { "enabled": true, "levels": levels }, "credit": { "mode": "block" } })),
        )
        .await;
    assert_eq!(s["reminders"]["offsets"], json!([7, 30]));
    let (status, err) = ceo
        .call("PUT", &format!("{base}/sales/settings"), Some(json!({ "reminders": { "levels": [{ "days": -31 }] } })))
        .await;
    assert_eq!(
        (status, err["fields"]["reminders.levels.0.days"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let mail = |n: &str| format!("ap-{run}@{n}.ae");
    let mirage = customer(&mut ceo, &base, "Mirage", Some(&mail("mirage")), "100765432400003").await;
    let lagoon = customer(&mut ceo, &base, "Lagoon", Some(&mail("lagoon")), "100765432500003").await;
    let reef = customer(&mut ceo, &base, "Reef", Some(&mail("reef")), "100765432600003").await;
    let pearl = customer(&mut ceo, &base, "Pearl", Some(&mail("pearl")), "100765432700003").await;
    let (_, m10) = invoice(&mut ceo, &base, &mirage, &day(-40), &day(-10), "100", false).await;
    let (_, m35) = invoice(&mut ceo, &base, &mirage, &day(-65), &day(-35), "200", false).await;
    let (_, l3) = invoice(&mut ceo, &base, &lagoon, &day(-27), &day(3), "300", false).await;
    let (_, r8) = invoice(&mut ceo, &base, &reef, &day(-38), &day(-8), "400", false).await;
    let (p9, p9_no) = invoice(&mut ceo, &base, &pearl, &day(-39), &day(-9), "500", false).await;
    set_customer(
        &mut ceo,
        &base,
        &reef,
        json!({ "dunning_pause": { "until": day(30), "reason": "Promised to pay on the 1st" } }),
    )
    .await;
    let paused = ceo
        .ok(
            "PUT",
            &format!("{base}/invoices/{p9}/reminders"),
            Some(json!({ "pause": { "reason": "Disputed delivery" } })),
        )
        .await;
    assert_eq!(paused["dunning_pause"]["reason"], "Disputed delivery");
    let mut tab2 = Browser::new(&app);
    tab2.login_mfa(&format!("credit-{run}@falcon.ae"), "correct horse battery staple").await;
    let path = format!("{base}/automation/run");
    let (x, y) = tokio::join!(ceo.ok("POST", &path, None), tab2.ok("POST", &path, None));
    let sent = |v: &Value| v["sales"]["reminders"]["sent"].as_i64().unwrap_or(0);
    assert_eq!(sent(&x) + sent(&y), 2, "Mirage and Lagoon, once each: {x} {y}");
    let (text, files) = wait_mail(&inbox, "Please settle now").await;
    assert!(
        text.contains(&m10) && text.contains(&m35) && text.contains("about 2 invoices"),
        "one letter, both invoices: {text}"
    );
    assert!(
        files.contains(&format!("{m10}.pdf"))
            && files.contains(&format!("{m35}.pdf"))
            && files.iter().any(|f| f.starts_with("Statement-")),
        "{files:?}"
    );
    assert_eq!(count_mail(&inbox, "Please settle now"), 1);
    let (text, _) = wait_mail(&inbox, &format!("invoice {l3} for AED 315.00 is due on")).await;
    assert!(text.contains("(in 3 days)"));
    for n in [&r8, &p9_no] {
        assert_eq!(count_mail(&inbox, n), 0, "{n}: paused");
    }
    assert_eq!(
        ceo.ok("GET", &format!("{base}/customers/{mirage}"), None).await["credit_hold"],
        true,
        "the 30-day level escalates"
    );
    assert_eq!(sent(&ceo.ok("POST", &path, None).await), 0, "a level once per invoice");
    let timeline = ceo.ok("GET", &format!("{base}/customers/{mirage}/timeline"), None).await;
    assert!(timeline.as_array().unwrap().iter().any(|e| e["type"] == "sent_dunning" && e["ok"] == true), "{timeline}");
    // Lifting the invoice's pause lets it through the next time.
    ceo.ok("PUT", &format!("{base}/invoices/{p9}/reminders"), Some(json!({ "pause": null }))).await;
    assert_eq!(sent(&ceo.ok("POST", &path, None).await), 1);
    let _ = lagoon;
}

/// B075: open invoices and bills at a cut-over from a spreadsheet: posted nothing, out of VAT, in statements and ageing,
/// paid afterwards through 1100; the opening journal checked; reruns add nothing; numbering continues; safeguards.
#[tokio::test]
async fn opening_items_at_cutover() {
    let Some((app, _db, inbox, mut ceo, base, run)) = company("open").await else { return };
    let cut = day(-40);
    let rows = json!([
        { "number": "INV-00042", "date": day(-70), "due_date": day(-50), "contact": "Sahara Trading", "trn": "100765432100003", "open": "1000" },
        { "number": "OLD-2", "date": day(-60), "due_date": day(-30), "contact": "Sahara Trading", "trn": "100765432100003", "total": "800", "open": "500" },
        { "number": "OLD-3", "date": day(-45), "due_date": day(-15), "contact": "Nile Imports", "currency": "USD", "rate": "3.6725", "open": "100" }
    ]);
    let body = |kind: &str, rows: &Value, cutover: &str| json!({ "cutover": cutover, "kind": kind, "vat": "none", "rows": rows });
    let (status, err) =
        ceo.call("POST", &format!("{base}/opening-items/preview"), Some(body("invoices", &rows, &cut))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("no_opening_journal")));
    let line =
        |account: &str, debit: &str, credit: &str| json!({ "account": account, "debit": debit, "credit": credit });
    ceo.ok(
        "POST",
        &format!("{base}/ledger/journals"),
        Some(json!({ "date": cut, "memo": "Opening balances", "lines": [line("1100", "1867.25", "0"), line("2000", "0", "700"), line("3000", "0", "1167.25")] })),
    )
    .await;
    let preview = ceo.ok("POST", &format!("{base}/opening-items/preview"), Some(body("invoices", &rows, &cut))).await;
    assert_eq!(
        (preview["new"].as_i64(), preview["customers_new"].as_i64(), preview["checks"]["matches"].as_bool()),
        (Some(3), Some(2), Some(true)),
        "{preview}"
    );
    let two = json!([rows[0], rows[1]]);
    let short = ceo.ok("POST", &format!("{base}/opening-items/preview"), Some(body("invoices", &two, &cut))).await;
    assert_eq!(
        (dec(&short["checks"]["difference"]), short["checks"]["matches"].as_bool()),
        (dec(&json!("367.25")), Some(false)),
        "a difference shows"
    );
    let mut bad = rows.clone();
    bad[0]["date"] = json!(day(-39));
    let (status, err) =
        ceo.call("POST", &format!("{base}/opening-items/preview"), Some(body("invoices", &bad, &cut))).await;
    assert_eq!(
        (status, err["fields"]["rows.0.date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("after_cutover"))
    );
    // Owners and admins in a session only.
    let mut acc = member(&app, &inbox, &mut ceo, &base, "accountant", &run).await;
    let (status, _) =
        acc.call("POST", &format!("{base}/opening-items/import"), Some(body("invoices", &rows, &cut))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Sync", "scope": "full", "expires_days": 30 })))
        .await;
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("{base}/opening-items/import"))
        .header("authorization", format!("Bearer {}", token["token"].as_str().unwrap()))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body("invoices", &rows, &cut).to_string()))
        .unwrap();
    assert_eq!(
        tower::ServiceExt::oneshot(app.clone(), req).await.unwrap().status(),
        StatusCode::FORBIDDEN,
        "never an API token"
    );

    let done = ceo.ok("POST", &format!("{base}/opening-items/import"), Some(body("invoices", &rows, &cut))).await;
    assert_eq!(done["new"], 3);
    let again = ceo.ok("POST", &format!("{base}/opening-items/import"), Some(body("invoices", &rows, &cut))).await;
    assert_eq!(
        (again["new"].as_i64(), again["already"].as_i64(), again["checks"]["matches"].as_bool()),
        (Some(0), Some(3), Some(true)),
        "{again}"
    );
    let bills =
        json!([{ "number": "GP-77", "date": day(-50), "due_date": day(-20), "contact": "Gulf Paper", "open": "700" }]);
    let mut a = bills[0].clone();
    a["trn"] = json!("100111222333003");
    let mut alias = a.clone();
    alias["contact"] = json!("Gulf Paper LLC");
    for action in ["preview", "import"] {
        let rows = json!([a, alias]);
        let (status, err) =
            ceo.call("POST", &format!("{base}/opening-items/{action}"), Some(body("bills", &rows, &cut))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        assert_eq!(err["fields"]["rows.1.number"], "duplicate");
    }
    // Two different registered suppliers can have both the same name and bill number.
    let mut another = a.clone();
    another["trn"] = json!("100222333444003");
    let rows_bills = json!([a, another]);
    let p = ceo.ok("POST", &format!("{base}/opening-items/preview"), Some(body("bills", &rows_bills, &cut))).await;
    assert_eq!(p["new"], 2);
    // Both rows resolve to one supplier, even though only one includes a TRN.
    ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({"name":"Gulf Paper","trn":a["trn"]}))).await;
    let rows_bills = json!([bills[0], alias]);
    let (status, err) =
        ceo.call("POST", &format!("{base}/opening-items/preview"), Some(body("bills", &rows_bills, &cut))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"]["rows.1.number"], "duplicate");
    let mut cn = bills[0].clone();
    cn["credit"] = json!(true);
    let p = ceo
        .ok("POST", &format!("{base}/opening-items/preview"), Some(body("bills", &json!([bills[0], cn]), &cut)))
        .await;
    assert_eq!(p["new"], 2, "separate bill and credit numbering");
    let b = ceo.ok("POST", &format!("{base}/opening-items/import"), Some(body("bills", &bills, &cut))).await;
    assert_eq!((b["new"].as_i64(), b["checks"]["matches"].as_bool()), (Some(1), Some(true)), "{b}");
    let (status, err) =
        ceo.call("POST", &format!("{base}/opening-items/preview"), Some(body("bills", &bills, &day(-41)))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cutover_fixed")));
    // Paid in part after the cut-over, the bill still counts what was open at the cut-over (700).
    let list = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let gp = list.as_array().unwrap().iter().find(|x| x["document_number"] == "GP-77").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let part = json!({ "date": day(-30), "amount": "400", "method": "cash" });
    ceo.ok("POST", &format!("{base}/expenses/{gp}/payments"), Some(part)).await;
    // Two suppliers may use one number: the bill already here counts once, the other one is new.
    let more = json!([bills[0], { "number": "GP-77", "date": day(-50), "contact": "Desert Supplies", "open": "300" }]);
    let p = ceo.ok("POST", &format!("{base}/opening-items/preview"), Some(body("bills", &more, &cut))).await;
    assert_eq!(
        (p["new"].as_i64(), p["already"].as_i64(), dec(&p["checks"]["documents"])),
        (Some(1), Some(1), dec(&json!("1000"))),
        "{p}"
    );

    // Nothing posts, nothing in VAT; statements and ageing show them; a later payment clears 1100.
    assert_eq!(control(&mut ceo, &base, "1100", &day(0)).await, dec(&json!("1867.25")));
    assert_eq!(control(&mut ceo, &base, "4000", &day(0)).await, rust_decimal::Decimal::ZERO);
    let vat = ceo.ok("GET", &format!("{base}/reports/vat?from={}&to={}", day(-100), day(0)), None).await;
    assert_eq!(vat["totals"]["taxable_aed"], "0.00");
    let customers = ceo.ok("GET", &format!("{base}/customers"), None).await;
    let sahara = customers.as_array().unwrap().iter().find(|c| c["name"] == "Sahara Trading").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let st = ceo.ok("GET", &format!("{base}/customers/{sahara}/statement?from={}", day(-100)), None).await;
    let a = &st["accounts"][0];
    assert_eq!(dec(&a["closing"]), dec(&json!("1500")), "{st}");
    assert_eq!(
        a["items"].as_array().unwrap().iter().map(|i| dec(&i["open"])).collect::<Vec<_>>(),
        [dec(&json!("1000")), dec(&json!("500"))]
    );
    let ar = ceo.ok("GET", &format!("{base}/ledger/reports/aged-receivables"), None).await;
    assert_eq!(
        (dec(&ar["total"]), dec(&ar["reconciliation"]["difference"])),
        (dec(&json!("1867.25")), rust_decimal::Decimal::ZERO),
        "{}",
        ar["reconciliation"]
    );
    let ap = ceo.ok("GET", &format!("{base}/ledger/reports/aged-payables"), None).await;
    assert_eq!(
        (dec(&ap["total"]), dec(&ap["reconciliation"]["difference"])),
        (dec(&json!("300")), rust_decimal::Decimal::ZERO),
        "700 less the 400 paid"
    );
    let list = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    let first = list.as_array().unwrap().iter().find(|i| i["number"] == "INV-00042").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{first}/payments"),
        Some(json!({ "date": day(-30), "amount": "1000", "method": "30" })),
    )
    .await;
    assert_eq!(control(&mut ceo, &base, "1100", &day(0)).await, dec(&json!("867.25")), "Dr bank, Cr 1100");
    assert_eq!(control(&mut ceo, &base, "1010", &day(0)).await, dec(&json!("1000")));
    // Our numbering continues after the imported numbers.
    let (_, number) = invoice(&mut ceo, &base, &sahara, &day(0), &day(30), "10", false).await;
    assert_eq!(number, "INV-00043");
    // Once the company has documents of its own on or before the cut-over, no more open items.
    invoice(&mut ceo, &base, &sahara, &day(-41), &day(-11), "10", false).await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/opening-items/preview"), Some(body("bills", &bills, &cut))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("documents_before_cutover")));
}

/// Receipt and payment vouchers (B087, docs/SALES.md "Vouchers"): numbered once when first printed, in gapless RV and PV
/// series; one bank line or cheque that paid two invoices is one receipt; the balance left on each document; cheque
/// details; a credit note's refund and a bill's payment are payment vouchers; viewers download, other companies do not.
#[tokio::test]
async fn receipt_and_payment_vouchers() {
    use support::{Co, d, dec, id, profile};
    let Some(mut co) =
        Co::start("Mona Haddad", profile("Voucher Trading LLC", "شركة القسائم للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = id(&co.owner.post(&p("customers"), customer).await);
    let mut invoices = Vec::new();
    for price in ["1000", "2000"] {
        let body = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-11-01", "currency": "AED", "payment_means": "30",
                           "transaction_flags": "00000000", "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1",
                           "unit_code": "C62", "unit_price": price, "tax_category": "S", "hs_code": "940360" }] });
        let draft = id(&co.owner.post(&p("invoices"), body).await);
        invoices.push(id(&co.owner.post(&p(&format!("invoices/{draft}/issue")), json!({})).await));
    }
    let u = &mut co.owner;
    // A part payment of the first invoice: RV-00001, kept when printed again.
    let paid = u
        .post(
            &p(&format!("invoices/{}/payments", invoices[0])),
            json!({ "date": "2026-11-05", "amount": "400", "method": "10" }),
        )
        .await;
    let first = paid["payments"][0]["id"].as_str().unwrap().to_string();
    let voucher = |inv: &str, pid: &str| p(&format!("invoices/{inv}/payments/{pid}/voucher?format=json"));
    let v = u.get(&voucher(&invoices[0], &first)).await;
    assert_eq!((v["number"].as_str(), v["kind"].as_str()), (Some("RV-00001"), Some("receipt")));
    assert_eq!((d(&v["amount"]), d(&v["documents"][0]["balance"])), (dec("400"), dec("650")), "1,050 less 400: {v}");
    assert_eq!(v["method"][0], "Cash");
    assert_eq!(u.get(&voucher(&invoices[0], &first)).await["number"], "RV-00001", "numbered once");
    let (status, _) = u.b.call("GET", &p(&format!("invoices/{}/payments/{first}/voucher", invoices[0])), None).await;
    assert_eq!(status, StatusCode::OK, "the PDF");
    // A deleted payment's number is never given again.
    let second = u
        .post(
            &p(&format!("invoices/{}/payments", invoices[0])),
            json!({ "date": "2026-11-06", "amount": "50", "method": "10" }),
        )
        .await;
    let second = second["payments"][1]["id"].as_str().unwrap().to_string();
    assert_eq!(u.get(&voucher(&invoices[0], &second)).await["number"], "RV-00002");
    u.ok("DELETE", &p(&format!("invoices/{}/payments/{second}", invoices[0])), None).await;
    // One cheque for the rest of both invoices: one receipt, both documents, the cheque's details.
    let cheque = json!({ "direction": "in", "number": "004711", "bank": "Emirates NBD", "contact_id": customer, "amount": "2700",
                         "date": "2026-11-10", "cheque_date": "2026-12-10",
                         "links": [{ "id": invoices[0], "amount": "600" }, { "id": invoices[1], "amount": "2100" }] });
    u.post(&p("cheques"), cheque).await;
    let inv = u.get(&p(&format!("invoices/{}", invoices[1]))).await;
    let by_cheque = inv["payments"][0]["id"].as_str().unwrap().to_string();
    let v = u.get(&voucher(&invoices[1], &by_cheque)).await;
    assert_eq!((v["number"].as_str(), d(&v["amount"])), (Some("RV-00003"), dec("2700")), "{v}");
    assert_eq!(v["documents"].as_array().unwrap().len(), 2, "{v}");
    assert!(v["details"].to_string().contains("004711") && v["details"].to_string().contains("Emirates NBD"), "{v}");
    assert_eq!(v["method"][0], "Cheque");
    let other = u.get(&p(&format!("invoices/{}", invoices[0]))).await;
    assert!(
        other["payments"].as_array().unwrap().iter().any(|x| x["voucher"] == "RV-00003"),
        "the same number on both: {other}"
    );
    // A credit note's refund is a payment voucher.
    let mut draft = u.post(&p(&format!("invoices/{}/credit-note", invoices[1])), json!({})).await;
    draft["lines"][0]["unit_price"] = json!("100");
    draft["issue_date"] = json!("2026-11-20");
    draft["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    let cn = id(&draft);
    u.put(&p(&format!("invoices/{cn}")), draft).await;
    u.post(&p(&format!("invoices/{cn}/issue")), json!({})).await;
    let refund = u
        .post(
            &p(&format!("invoices/{cn}/payments")),
            json!({ "date": "2026-11-20", "amount": "105", "method": "30", "reference": "TT-9" }),
        )
        .await;
    let rid = refund["payments"][0]["id"].as_str().unwrap().to_string();
    let v = u.get(&voucher(&cn, &rid)).await;
    assert_eq!((v["number"].as_str(), v["kind"].as_str()), (Some("PV-00001"), Some("payment")), "{v}");
    // A bill's payment: PV-00002.
    let bill = json!({ "date": "2026-11-02", "supplier_name": "Gulf Supplies LLC", "description": "Stock", "category": "office",
                       "currency": "AED", "net_amount": "500", "vat_amount": "25", "treatment": "standard", "due_date": "2026-12-02" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    u.post(
        &p(&format!("expenses/{bill}/payments")),
        json!({ "date": "2026-11-15", "amount": "525", "method": "cash" }),
    )
    .await;
    let v = u.get(&p(&format!("expenses/{bill}/voucher?format=json"))).await;
    assert_eq!((v["number"].as_str(), d(&v["documents"][0]["balance"])), (Some("PV-00002"), dec("0")), "{v}");
    // Viewers download; another company does not find the payment.
    let mut viewer = co.member("Vera Viewer", "viewer", None).await;
    assert_eq!(viewer.get(&voucher(&invoices[0], &first)).await["number"], "RV-00001");
    // Numbering writes the payment: a viewer, or an accountant who only sees the area (as an auditor), never numbers
    // one, and the series does not move; the bill's payment likewise.
    let mut reader =
        co.member("Rami Reader", "accountant", Some(json!({ "sales": "view", "purchases": "view" }))).await;
    let rest = co
        .owner
        .post(
            &p(&format!("invoices/{}/payments", invoices[0])),
            json!({ "date": "2026-11-25", "amount": "50", "method": "10" }),
        )
        .await;
    let rest = rest["payments"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap().to_string();
    let bill = json!({ "date": "2026-11-03", "supplier_name": "Gulf Paper LLC", "description": "Paper", "category": "office",
                       "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard", "due_date": "2026-12-03" });
    let bill = id(&co.owner.post(&p("expenses"), bill).await);
    co.owner
        .post(
            &p(&format!("expenses/{bill}/payments")),
            json!({ "date": "2026-11-16", "amount": "105", "method": "cash" }),
        )
        .await;
    for u in [&mut viewer, &mut reader] {
        for path in [voucher(&invoices[0], &rest), p(&format!("expenses/{bill}/voucher?format=json"))] {
            let err = u.fails(StatusCode::CONFLICT, "GET", &path, None).await;
            assert_eq!(err["error"], "voucher_not_numbered", "{path}");
        }
    }
    assert_eq!(co.owner.get(&voucher(&invoices[0], &rest)).await["number"], "RV-00004");
    assert_eq!(co.owner.get(&p(&format!("expenses/{bill}/voucher?format=json"))).await["number"], "PV-00003");
    assert_eq!(reader.get(&voucher(&invoices[0], &rest)).await["number"], "RV-00004", "a numbered one is a read");
    let Some(mut other) = Co::start("Other Owner", profile("Elsewhere LLC", "شركة أخرى", "100123456700003")).await
    else {
        return;
    };
    other
        .owner
        .fails(
            StatusCode::NOT_FOUND,
            "GET",
            &format!("{}/invoices/{}/payments/{first}/voucher", other.base, invoices[0]),
            None,
        )
        .await;
}

/// Subscriptions (B154): a 1,000 a month plan from 1 January 2027 upgraded to 1,500 on 16 January, before January is
/// invoiced: January's invoice bills 1,500 less 241.94 (15/31 of 500 at the old price); MRR at the end of January is
/// 1,500 with 1,000 new and 500 expansion; a prorated change beyond the next invoice's period is refused; a
/// cancellation effective 1 April ends the schedule on 31 March and shows as churn in April. A plain schedule is no
/// subscription.
#[tokio::test]
async fn subscriptions_prorate_changes_and_report_mrr_and_churn() {
    let Some((_app, db, _inbox, mut ceo, base, _run)) = company("subs").await else { return };
    let cust = customer(&mut ceo, &base, "Oasis", Some("ap@oasis.ae"), "100765432100003").await;
    let line = |price: &str| {
        json!({ "description": "Analytics plan", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": price, "tax_category": "S" })
    };
    let template = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2027-01-01", "currency": "AED",
                           "payment_means": "30", "transaction_flags": "00000000", "lines": [line("1000")] });
    let plain = ceo
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": template.clone(), "frequency": "monthly", "start_date": "2027-01-01" })),
        )
        .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/recurring/{}/change", plain["id"].as_str().unwrap()),
            Some(json!({ "lines": [line("1500")] })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_subscription")));
    let sub = ceo
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": template, "frequency": "monthly", "start_date": "2027-01-01",
               "subscription": { "plan": "Analytics Basic", "changes": [{ "date": "2020-01-01", "mrr": "99" }] } })),
        )
        .await;
    let id = sub["id"].as_str().unwrap().to_string();
    // MRR is as of today: none before the schedule starts on 1 January 2027.
    let mrr = if today() < time::macros::date!(2027 - 01 - 01) { "0" } else { "1000.00" };
    assert_eq!(
        (sub["mrr"].as_str(), sub["subscription"]["changes"].as_array().unwrap().len()),
        (Some(mrr), 1),
        "the log is the app's: it starts with the schedule"
    );
    // Two simultaneous upgrades wait for the schedule: the second sees the new price and adds nothing.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM recurring WHERE id=$1::uuid FOR UPDATE").bind(&id).execute(&mut *tx).await.unwrap();
    let mut second = ceo.clone();
    let path = format!("{base}/recurring/{id}/change");
    let change = json!({ "lines": [line("1500")], "plan": "Analytics Pro",
               "date": "2027-01-16", "prorate": true, "reason": "More dashboards" });
    let (up, two, ()) =
        tokio::join!(ceo.ok("POST", &path, Some(change.clone())), second.ok("POST", &path, Some(change)), async {
            common::wait_blocked(&db, 2, "recurring").await;
            tx.commit().await.unwrap();
        });
    for done in [&up, &two] {
        assert!(done["prorated_document_id"].is_null(), "January's own invoice takes the difference: {done}");
    }
    let saved = ceo.ok("GET", &format!("{base}/recurring/{id}"), None).await;
    let pending = saved["subscription"]["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "one allowance, not two: {saved}");
    let allowance = &pending[0];
    assert_eq!(
        (allowance["amount"].as_str(), allowance["charge"].as_bool(), allowance["tax_category"].as_str()),
        (Some("241.94"), Some(false), Some("S")),
        "{saved}"
    );
    assert!(allowance["reason"].as_str().unwrap().contains("15 of 31 days"));
    assert!(ceo.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().is_empty());
    assert_eq!(up["template"]["lines"][0]["unit_price"], "1500", "the next runs bill the new plan");
    let mrr = ceo.ok("GET", &format!("{base}/reports/mrr?from=2027-01&to=2027-04"), None).await;
    let jan = &mrr["months"][0];
    assert_eq!(
        (jan["mrr"].as_str(), jan["arr"].as_str(), jan["new"].as_str(), jan["expansion"].as_str()),
        (Some("1500.00"), Some("18000.00"), Some("1000.00"), Some("500.00"))
    );
    // February's change while January's invoice is still to make: January's run would bill it too early.
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/recurring/{id}/change"),
            Some(json!({ "lines": [line("1200")], "date": "2027-02-10", "prorate": true })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("beyond_next_period"))
    );
    // Cancelled from 1 April: the schedule ends on 31 March, April shows the churn.
    let (status, _) =
        ceo.call("POST", &format!("{base}/recurring/{id}/cancel"), Some(json!({ "date": "2027-01-01" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "not on its first day");
    let gone = ceo
        .ok(
            "POST",
            &format!("{base}/recurring/{id}/cancel"),
            Some(json!({ "date": "2027-04-01", "reason": "Budget cuts" })),
        )
        .await;
    assert_eq!(
        (gone["end_date"].as_str(), gone["subscription"]["cancelled_on"].as_str()),
        (Some("2027-03-31"), Some("2027-04-01"))
    );
    let mrr = ceo.ok("GET", &format!("{base}/reports/mrr?from=2027-01&to=2027-04"), None).await;
    let apr = &mrr["months"][3];
    assert_eq!(
        (apr["mrr"].as_str(), apr["churn"].as_str(), apr["active"].as_u64()),
        (Some("0"), Some("1500.00"), Some(0))
    );
    assert_eq!(mrr["months"][2]["mrr"], "1500.00", "still there in March");
    let (status, csv) = ceo.call("GET", &format!("{base}/reports/mrr?from=2027-01&to=2027-04&format=csv"), None).await;
    assert!(status.is_success() && csv.as_str().unwrap().contains("Churn"));
    let (status, _) =
        ceo.call("POST", &format!("{base}/recurring/{id}/change"), Some(json!({ "lines": [line("1")] }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "a cancelled subscription changes no more");
}

/// The first day of the month `back` months before this one.
fn month_start(back: i32) -> time::Date {
    let t = today();
    let m = t.year() * 12 + (u8::from(t.month()) as i32 - 1) - back;
    let month = time::Month::try_from((m.rem_euclid(12) + 1) as u8).unwrap();
    time::Date::from_calendar_date(m.div_euclid(12), month, 1).unwrap()
}

/// A monthly subscription of `lines` from `start` (`max_runs` runs at most); its id.
async fn subscription(ceo: &mut Browser, base: &str, lines: Value, start: time::Date, max_runs: Option<u32>) -> String {
    let cust = customer(ceo, base, "Oasis", None, "100765432100003").await;
    let template = json!({ "kind": "invoice", "customer_id": cust, "issue_date": start.to_string(), "currency": "AED",
                           "payment_means": "30", "transaction_flags": "00000000", "lines": lines });
    let sub = ceo
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": template, "frequency": "monthly", "start_date": start.to_string(), "max_runs": max_runs,
                         "subscription": { "plan": "Analytics" } })),
        )
        .await;
    sub["id"].as_str().unwrap().to_string()
}

fn plan_line(price: &str, category: &str) -> Value {
    json!({ "description": format!("Analytics {category}"), "item_type": "S", "quantity": "1", "unit_code": "C62",
            "unit_price": price, "tax_category": category })
}

#[tokio::test]
async fn stale_edits_cannot_restart_a_cancelled_subscription() {
    let Some((_app, db, _inbox, mut ceo, base, _run)) = company("stopplan").await else { return };
    let id = subscription(&mut ceo, &base, json!([plan_line("100", "S")]), month_start(1), None).await;
    let path = format!("{base}/recurring/{id}");
    let mut stale = ceo.ok("GET", &path, None).await;
    stale["name"] = json!("New memo");
    let end = month_start(0);
    let mut current = ceo.ok("POST", &format!("{path}/cancel"), Some(json!({"date": end.to_string()}))).await;
    let (status, err) = ceo.call("PUT", &path, Some(stale)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("recurring_changed")));

    current["end_date"] = Value::Null;
    let saved = ceo.ok("PUT", &path, Some(current)).await;
    assert_eq!(saved["end_date"], (end - Duration::DAY).to_string());
    assert_eq!(saved["upcoming"], json!([month_start(1).to_string()]));
    let mut plain = saved;
    plain["subscription"] = Value::Null;
    assert!(!ceo.call("PUT", &path, Some(plain)).await.0.is_success());

    // A next date left over from an older edit is never claimed or invoiced.
    sqlx::query("UPDATE recurring SET next_run = $2 WHERE id = $1::uuid")
        .bind(&id)
        .bind(end)
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let detail = ceo.ok("GET", &path, None).await;
    assert!(detail["next_run"].is_null());
    assert_eq!(detail["history"], json!([]));
}

#[tokio::test]
async fn fixed_term_revenue_ends_after_the_last_service_period() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("fixedterm").await else { return };
    let start = month_start(4);
    let id = subscription(&mut ceo, &base, json!([plan_line("100", "S")]), start, Some(3)).await;
    let from = &start.to_string()[..7];
    let to = &month_start(0).to_string()[..7];
    let path = format!("{base}/recurring/{id}");
    let report = format!("{base}/reports/mrr?from={from}&to={to}");
    for max_runs in [true, false] {
        let detail = ceo.ok("GET", &path, None).await;
        let data = ceo.ok("GET", &report, None).await;
        let m = &data["months"];
        assert_eq!(m[2]["mrr"], "100.00", "the entire final period counts");
        assert_eq!(m[3]["churn"], "100.00", "{data}");
        assert_eq!(m[4]["active"], 0);
        for amount in [&m[4]["mrr"], &m[4]["arr"], &data["subscriptions"][0]["mrr"], &detail["mrr"]] {
            assert!(dec(amount).is_zero());
        }
        assert_eq!(detail["subscription"]["changes"].as_array().unwrap().len(), 1);
        if max_runs {
            let mut by_date = detail;
            by_date["max_runs"] = Value::Null;
            by_date["end_date"] = json!(month_start(2).to_string());
            ceo.ok("PUT", &path, Some(by_date)).await;
        }
    }
}

/// The invoice the run of `day` made.
async fn run_invoice(ceo: &mut Browser, base: &str, id: &str, day: time::Date) -> Value {
    let detail = ceo.ok("GET", &format!("{base}/recurring/{id}"), None).await;
    let run = detail["history"].as_array().unwrap().iter().find(|h| h["run_date"] == day.to_string()).cloned();
    let inv = run.unwrap_or_else(|| panic!("no run on {day}: {detail}"))["invoice_id"].as_str().unwrap().to_string();
    ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await
}

/// A prorated upgrade on the 16th of a period not invoiced yet bills each day once: the period's invoice and any
/// prorated document together come to 1,000 × 15 / N + 1,500 × (N − 15) / N, and the next period bills 1,500.
#[tokio::test]
async fn a_change_before_the_periods_invoice_bills_each_day_once() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subrun").await else { return };
    let start = month_start(1);
    let days = rust_decimal::Decimal::from(time::util::days_in_month(start.month(), start.year()));
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), start, None).await;
    let change =
        json!({ "lines": [plan_line("1500", "S")], "date": (start + Duration::days(15)).to_string(), "prorate": true });
    let up = ceo.ok("POST", &format!("{base}/recurring/{id}/change"), Some(change)).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let first = run_invoice(&mut ceo, &base, &id, start).await;
    let mut billed = dec(&first["totals"]["tax_exclusive"]);
    if let Some(doc) = up["prorated_document_id"].as_str() {
        let doc = ceo.ok("GET", &format!("{base}/invoices/{doc}"), None).await;
        let sign = if doc["kind"] == "credit_note" { -rust_decimal::Decimal::ONE } else { rust_decimal::Decimal::ONE };
        billed += sign * dec(&doc["totals"]["tax_exclusive"]);
    }
    let fifteen = rust_decimal::Decimal::from(15);
    let owed =
        (rust_decimal::Decimal::from(1000) * fifteen + rust_decimal::Decimal::from(1500) * (days - fifteen)) / days;
    assert!((billed - owed).abs() <= rust_decimal::Decimal::new(1, 2), "billed {billed}, owed {owed}: {first}");
    let next = run_invoice(&mut ceo, &base, &id, month_start(0)).await;
    assert_eq!(dec(&next["totals"]["tax_exclusive"]), rust_decimal::Decimal::from(1500), "{next}");
}

/// A prorated change bills each VAT category at its own rate: only the zero-rated line goes up by 310 from the 16th,
/// so the prorated invoice is zero-rated, with no VAT, even though the first line is standard-rated.
#[tokio::test]
async fn a_prorated_change_keeps_each_lines_vat_category() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subvat").await else { return };
    let start = month_start(1);
    let days = rust_decimal::Decimal::from(time::util::days_in_month(start.month(), start.year()));
    let id =
        subscription(&mut ceo, &base, json!([plan_line("1000", "S"), plan_line("500", "Z")]), start, Some(1)).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let change = json!({ "lines": [plan_line("1000", "S"), plan_line("810", "Z")], "date": (start + Duration::days(15)).to_string(),
                         "prorate": true });
    let up = ceo.ok("POST", &format!("{base}/recurring/{id}/change"), Some(change)).await;
    let doc = up["prorated_document_id"].as_str().unwrap_or_else(|| panic!("{up}"));
    let doc = ceo.ok("GET", &format!("{base}/invoices/{doc}"), None).await;
    let left = (rust_decimal::Decimal::from(310) * (days - rust_decimal::Decimal::from(15)) / days).round_dp(2);
    let lines = doc["lines"].as_array().unwrap();
    assert_eq!(
        (lines.len(), lines[0]["tax_category"].as_str(), dec(&lines[0]["unit_price"])),
        (1, Some("Z"), left),
        "{doc}"
    );
    assert_eq!(dec(&doc["totals"]["tax_total"]), rust_decimal::Decimal::ZERO, "{doc}");

    // An equal net price can still require a taxable credit and a zero-rated invoice.
    let original = run_invoice(&mut ceo, &base, &id, start).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", original["id"].as_str().unwrap()), None).await;
    let change = json!({ "lines": [plan_line("690", "S"), plan_line("1120", "Z")],
        "date": (start + Duration::days(15)).to_string(), "prorate": true });
    let mixed = ceo.ok("POST", &format!("{base}/recurring/{id}/change"), Some(change)).await;
    for (field, kind, category) in
        [("prorated_document_id", "invoice", "Z"), ("prorated_credit_id", "credit_note", "S")]
    {
        let doc = ceo.ok("GET", &format!("{base}/invoices/{}", mixed[field].as_str().unwrap()), None).await;
        assert_eq!((&doc["kind"], &doc["lines"][0]["tax_category"]), (&json!(kind), &json!(category)));
        assert_eq!(dec(&doc["totals"]["tax_exclusive"]), left);
    }
}

/// Two prorated changes before the period's first invoice, the second moving the plan from standard-rated to
/// zero-rated: the invoice bills each day once at the price and VAT category it had, 1,000 standard-rated for 9 days,
/// 1,500 standard-rated for 10 and 1,500 zero-rated for the rest, and VAT only on the standard-rated part.
#[tokio::test]
async fn two_changes_before_the_first_invoice_keep_each_days_price_and_vat() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subtwo").await else { return };
    let start = month_start(1);
    let n = rust_decimal::Decimal::from(time::util::days_in_month(start.month(), start.year()));
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), start, Some(1)).await;
    let path = format!("{base}/recurring/{id}/change");
    for (lines, day) in [(json!([plan_line("1500", "S")]), 9), (json!([plan_line("1500", "Z")]), 19)] {
        let change = json!({ "lines": lines, "date": (start + Duration::days(day)).to_string(), "prorate": true });
        let up = ceo.ok("POST", &path, Some(change)).await;
        assert!(up["prorated_document_id"].is_null(), "the period's own invoice takes it: {up}");
    }
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let inv = run_invoice(&mut ceo, &base, &id, start).await;
    let d = rust_decimal::Decimal::from;
    let standard = (d(1000) * d(9) + d(1500) * d(10)) / n;
    let zero = d(1500) * (n - d(19)) / n;
    let cent = rust_decimal::Decimal::new(2, 2);
    let net = dec(&inv["totals"]["tax_exclusive"]);
    assert!((net - standard - zero).abs() <= cent, "net {net}, owed {}: {inv}", standard + zero);
    let vat = dec(&inv["totals"]["tax_total"]);
    assert!((vat - standard * rust_decimal::Decimal::new(5, 2)).abs() <= cent, "VAT {vat} on {standard}: {inv}");
}

/// A downgrade needs its period's own issued invoice, even if a later one has been issued.
#[tokio::test]
async fn a_downgrade_credits_the_invoice_of_its_period() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subcn").await else { return };
    let (first, second) = (month_start(2), month_start(1));
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), first, Some(2)).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let jan = run_invoice(&mut ceo, &base, &id, first).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", jan["id"].as_str().unwrap()), None).await;
    let down =
        |from: time::Date| json!({ "lines": [plan_line("800", "S")], "date": from.to_string(), "prorate": true });
    let path = format!("{base}/recurring/{id}/change");
    // No third run is scheduled. Neither a credit nor a stand-alone increase belongs to it.
    let absent = month_start(0);
    let (status, err) = ceo.call("POST", &path, Some(down(absent))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("nothing_to_credit")));
    let change = json!({"lines":[plan_line("1100", "S")], "date":absent.to_string(), "prorate":true});
    assert_eq!(ceo.call("POST", &path, Some(change)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, err) = ceo.call("POST", &path, Some(down(second + Duration::days(9)))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("nothing_to_credit")),
        "the second period's invoice is a draft: never the first period's: {err}"
    );
    let feb = run_invoice(&mut ceo, &base, &id, second).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", feb["id"].as_str().unwrap()), None).await;
    let up = ceo.ok("POST", &path, Some(down(first + Duration::days(15)))).await;
    let cn = ceo.ok("GET", &format!("{base}/invoices/{}", up["prorated_document_id"].as_str().unwrap()), None).await;
    assert_eq!(
        (cn["kind"].as_str(), &cn["credit_note"]["original_invoice_id"]),
        (Some("credit_note"), &jan["id"]),
        "{cn}"
    );
}

/// A plan at 100 goes up by 10 for each of the period's N days on the 2nd (billed: 10 × (N − 1)) and back on the 3rd
/// (credited: 10 × (N − 2)): the credit comes off the invoice of the increase, and 100 + 10 = 110 of net stay. A further
/// cut by N on the 4th takes N − 3 back: the 10 left of the increase, the rest off the period's own invoice, on one note.
#[tokio::test]
async fn a_credit_comes_off_all_invoices_of_its_period() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subspread").await else { return };
    let start = month_start(1);
    let n = i64::from(time::util::days_in_month(start.month(), start.year()));
    let id = subscription(&mut ceo, &base, json!([plan_line("100", "S")]), start, Some(1)).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let own = run_invoice(&mut ceo, &base, &id, start).await;
    let issue = async |ceo: &mut Browser, doc: &Value| {
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", doc.as_str().unwrap()), None).await
    };
    issue(&mut ceo, &own["id"]).await;
    let path = format!("{base}/recurring/{id}/change");
    let to = |price: i64, day: i64| {
        json!({ "lines": [plan_line(&price.to_string(), "S")], "date": (start + Duration::days(day - 1)).to_string(),
                "prorate": true })
    };
    let up = ceo.ok("POST", &path, Some(to(100 + 10 * n, 2))).await["prorated_document_id"].clone();
    // The increase is a draft: the period's own 100 does not hold the credit, which could never be issued.
    let (status, err) = ceo.call("POST", &path, Some(to(100, 3))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_exceeds_period")), "{err}");
    let up = issue(&mut ceo, &up).await;
    let net = |doc: &Value| dec(&doc["totals"]["tax_exclusive"]);
    assert_eq!(net(&up), (10 * (n - 1)).into());
    let back = ceo.ok("POST", &path, Some(to(100, 3))).await["prorated_document_id"].clone();
    let back = issue(&mut ceo, &back).await;
    assert_eq!((back["kind"].as_str(), &back["credit_note"]["original_invoice_id"]), (Some("credit_note"), &up["id"]));
    assert_eq!(net(&own) + net(&up) - net(&back), 110.into());
    let cut = ceo.ok("POST", &path, Some(to(100 - n, 4))).await["prorated_document_id"].clone();
    let cut = issue(&mut ceo, &cut).await;
    assert_eq!(net(&cut), (n - 3).into(), "{cut}");
    let note = &cut["credit_note"];
    assert_eq!((&note["original_invoice_id"], &note["references"][0]["invoice_id"]), (&up["id"], &own["id"]), "{cut}");
}

/// Members of a VAT group share its TRN: opening invoices come to the one of their name, and a name that fits neither is
/// asked about, so that 100 stays Oasis's and 200 Palm's.
#[tokio::test]
async fn opening_invoices_find_the_member_of_a_vat_group() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("group").await else { return };
    let mut ids = Vec::new();
    for (name, tin) in [("Oasis", "1111111111"), ("Palm", "1222222222")] {
        let member = json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"),
            "trn": "100765432100003", "tin": tin,
            "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
        ids.push(ceo.ok("POST", &format!("{base}/customers"), Some(member)).await["id"].clone());
    }
    let cut = day(-40);
    let lines = json!([{ "account": "1100", "debit": "300", "credit": "0" }, { "account": "3000", "debit": "0", "credit": "300" }]);
    let opening = json!({ "date": cut, "memo": "Opening balances", "lines": lines });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(opening)).await;
    let body = |second: &str| {
        json!({ "cutover": cut, "kind": "invoices", "vat": "none", "rows": [
            { "number": "OLD-1", "date": day(-60), "contact": "Oasis", "trn": "100765432100003", "open": "100" },
            { "number": "OLD-2", "date": day(-60), "contact": second, "trn": "100765432100003", "open": "200" }] })
    };
    let path = format!("{base}/opening-items");
    let (status, err) = ceo.call("POST", &format!("{path}/preview"), Some(body("Dana"))).await;
    assert_eq!(
        (status, err["fields"]["rows.1.contact"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("several_customers")),
        "{err}"
    );
    let done = ceo.ok("POST", &format!("{path}/import"), Some(body("Palm"))).await;
    assert_eq!((done["new"].as_i64(), done["customers_new"].as_i64()), (Some(2), Some(0)), "{done}");
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    for (number, customer) in [("OLD-1", &ids[0]), ("OLD-2", &ids[1])] {
        let inv = list.as_array().unwrap().iter().find(|i| i["number"] == number).unwrap();
        assert_eq!(&inv["customer_id"], customer, "{number}");
    }
}

/// What a plan change left for the next invoice is an amount in that currency, for that period: the schedule keeps both
/// until then. One left from a skipped period never comes back in another currency.
#[tokio::test]
async fn a_waiting_difference_keeps_the_schedules_currency() {
    let Some((_app, db, _inbox, mut ceo, base, _run)) = company("subfx").await else { return };
    let start = month_start(-1);
    let id = subscription(&mut ceo, &base, json!([plan_line("3672.50", "S")]), start, None).await;
    let path = format!("{base}/recurring/{id}");
    let change =
        json!({ "lines": [plan_line("7345", "S")], "date": (start + Duration::days(15)).to_string(), "prorate": true });
    let changed = ceo.ok("POST", &format!("{path}/change"), Some(change)).await;
    let pending = changed["subscription"]["pending"].clone();
    assert_eq!(pending.as_array().map(Vec::len), Some(1), "{changed}");
    let mut usd = changed.clone();
    (usd["template"]["currency"], usd["template"]["exchange_rate"]) = (json!("USD"), json!("3.6725"));
    usd["template"]["lines"] = json!([plan_line("2000", "S")]);
    let (status, err) = ceo.call("PUT", &path, Some(usd.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("pending_currency")), "{err}");
    let mut later = changed.clone();
    later["start_date"] = json!(month_start(-2).to_string());
    let (status, err) = ceo.call("PUT", &path, Some(later)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("pending_start")), "{err}");
    // The difference is of a month's days: the schedule does not turn weekly or two-monthly under it, its start kept.
    for (key, value) in [("frequency", json!("weekly")), ("interval", json!(2))] {
        let mut other = changed.clone();
        other[key] = value;
        let (status, err) = ceo.call("PUT", &path, Some(other)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("pending_start")), "{key}: {err}");
    }
    let mut named = changed;
    named["name"] = json!("Analytics for Oasis");
    let saved = ceo.ok("PUT", &path, Some(named)).await;
    assert_eq!((saved["template"]["currency"].as_str(), &saved["subscription"]["pending"]), (Some("AED"), &pending));
    // The schedule stands a month further: with the edit its first period would be due again, before the day the new price
    // was announced for.
    sqlx::query("UPDATE recurring SET next_run = $2 WHERE id = $1::text::uuid")
        .bind(&id)
        .bind(month_start(-2))
        .execute(&db)
        .await
        .unwrap();
    usd["updated_at"] = saved["updated_at"].clone();
    let (status, err) = ceo.call("PUT", &path, Some(usd)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("pending_start")), "{err}");
}

/// 1,000 a month, dearer by 500 from the middle of the next one. The schedule is ended before that month by mistake and taken up
/// again: its invoice still charges the days before the change apart, and it is not taken up under another period.
#[tokio::test]
async fn a_schedule_taken_up_again_keeps_the_waiting_difference() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subterm").await else { return };
    let (this, next) = (month_start(0), month_start(-1));
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), this, None).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let path = format!("{base}/recurring/{id}");
    let change =
        json!({ "lines": [plan_line("1500", "S")], "date": (next + Duration::days(14)).to_string(), "prorate": true });
    let changed = ceo.ok("POST", &format!("{path}/change"), Some(change)).await;
    let (due, pending) = (changed["next_run"].clone(), changed["subscription"]["pending"].clone());
    assert_eq!(
        (due.as_str(), pending.as_array().map(Vec::len)),
        (Some(next.to_string().as_str()), Some(1)),
        "{changed}"
    );
    let mut ended = changed;
    ended["end_date"] = json!((next - Duration::days(1)).to_string());
    let ended = ceo.ok("PUT", &path, Some(ended)).await;
    assert_eq!(ended["next_run"], Value::Null, "{ended}");
    let mut other = ended.clone();
    (other["end_date"], other["frequency"]) = (Value::Null, json!("weekly"));
    let (status, err) = ceo.call("PUT", &path, Some(other)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("pending_start")), "{err}");
    let mut again = ended;
    again["end_date"] = Value::Null;
    let again = ceo.ok("PUT", &path, Some(again)).await;
    assert_eq!((&again["next_run"], &again["subscription"]["pending"]), (&due, &pending), "{again}");
}

/// What an accountant's schedule makes follows the company's approval rules as the accountant would, whoever opens the
/// company: the recurring invoice waits as an unnumbered draft, the booked recurring bill and the journal wait unposted
/// (nothing reaches the books) until approved; a journal without a reversal posts once. A recurring bill is never a
/// supplier advance or a credit.
#[tokio::test]
async fn an_accountants_run_waits_for_approval() {
    let Some((app, _db, inbox, mut ceo, base, run)) = company("rcap").await else { return };
    let mut acct = member(&app, &inbox, &mut ceo, &base, "accountant", &run).await;
    let start = month_start(0);
    let cust = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let template = json!({ "kind": "invoice", "customer_id": cust, "issue_date": start.to_string(), "currency": "AED",
                           "payment_means": "30", "transaction_flags": "00000000",
                           "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                       "unit_price": "1000", "tax_category": "S" }] });
    let inv = acct
        .ok(
            "POST",
            &format!("{base}/recurring"),
            Some(json!({ "template": template, "frequency": "monthly", "start_date": start.to_string(), "max_runs": 1,
                         "auto_issue": true, "name": "Retainer" })),
        )
        .await;
    let bill = json!({ "supplier_name": "Gulf Paper Trading LLC", "supplier_trn": "100222333444003", "description": "Paper",
                       "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" });
    let bills = format!("{base}/recurring-bills");
    for category in ["supplier_advance"] {
        let mut b = bill.clone();
        b["category"] = json!(category);
        let (status, err) = ceo
            .call("POST", &bills, Some(json!({ "frequency": "monthly", "start_date": start.to_string(), "bill": b })))
            .await;
        assert_eq!(
            (status, err["fields"]["bill.category"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
        );
    }
    let booked = acct
        .ok(
            "POST",
            &bills,
            Some(json!({ "frequency": "monthly", "start_date": start.to_string(), "max_runs": 1, "book": true, "bill": bill })),
        )
        .await;
    let expected = acct
        .ok(
            "POST",
            &bills,
            Some(json!({ "frequency": "monthly", "start_date": start.to_string(), "max_runs": 1, "bill": bill })),
        )
        .await;
    let journals = format!("{base}/ledger/recurring-journals");
    let journal = acct
        .ok(
            "POST",
            &journals,
            Some(json!({ "frequency": "monthly", "start_date": start.to_string(), "max_runs": 1, "reverse": false,
                         "journal": { "memo": "Office rent", "lines": [{ "account": "6100", "debit": "3000", "credit": "0" },
                                                                       { "account": "2500", "debit": "0", "credit": "3000" }] } })),
        )
        .await;
    let mut rules = ceo.ok("GET", &format!("{base}/approvals"), None).await["settings"].clone();
    rules["enabled"] = json!(true);
    rules["invoices"] = json!({ "enabled": true, "threshold_aed": null });
    rules["journals"] = json!({ "enabled": true, "threshold_aed": null });
    ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(rules)).await;

    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(
        (ran["sales"]["recurring"]["created"].as_i64(), ran["sales"]["recurring"]["issued"].as_i64()),
        (Some(4), Some(0)),
        "{ran}"
    );
    let history = |d: &Value| d["history"][0].clone();
    let i = history(&ceo.ok("GET", &format!("{base}/recurring/{}", inv["id"].as_str().unwrap()), None).await);
    assert_eq!((i["status"].as_str(), i["number"].as_str()), (Some("draft"), None), "waits unnumbered: {i}");
    let b = history(&ceo.ok("GET", &format!("{bills}/{}", booked["id"].as_str().unwrap()), None).await);
    assert_eq!(b["status"], "pending", "{b}");
    let j = history(&ceo.ok("GET", &format!("{journals}/{}", journal["id"].as_str().unwrap()), None).await);
    assert_eq!(j["status"], "pending", "{j}");
    // The supplier's invoice confirms the expected bill: as the accountant's own purchase it waits too, and a
    // confirmation of a version since changed is refused.
    let e = history(&ceo.ok("GET", &format!("{bills}/{}", expected["id"].as_str().unwrap()), None).await);
    let e_url = format!("{base}/expenses/{}", e["document_id"].as_str().unwrap());
    let confirm = |at: &str| json!({ "document_number": "GP-77", "date": start.to_string(), "updated_at": at });
    let (status, err) = acct.call("POST", &format!("{e_url}/confirm"), Some(confirm("2020-01-01T00:00:00Z"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("expense_changed")), "{err}");
    let at = ceo.ok("GET", &e_url, None).await["updated_at"].as_str().unwrap().to_string();
    let confirmed = acct.ok("POST", &format!("{e_url}/confirm"), Some(confirm(&at))).await;
    assert_eq!(
        (confirmed["approval"].as_str(), confirmed["document_number"].as_str()),
        (Some("pending"), Some("GP-77"))
    );
    let end = month_start(-1).previous_day().unwrap().to_string();
    for code in ["1100", "1300", "2000", "6100", "2500"] {
        assert_eq!(control(&mut ceo, &base, code, &end).await, rust_decimal::Decimal::ZERO, "{code} waits");
    }

    // Approved by the owner: the journal posts once, never reversed; the bill is booked with its VAT.
    let jid = j["document_id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/ledger/journals/{jid}/approve"), Some(json!({}))).await;
    let bid = b["document_id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/expenses/{bid}/approve"), Some(json!({}))).await;
    let j = history(&ceo.ok("GET", &format!("{journals}/{}", journal["id"].as_str().unwrap()), None).await);
    assert_eq!(j["status"], "posted", "{j}");
    let far = month_start(-3).to_string();
    assert_eq!(
        (control(&mut ceo, &base, "6100", &far).await, control(&mut ceo, &base, "2500", &far).await),
        (rust_decimal::Decimal::from(3000), rust_decimal::Decimal::from(-3000)),
        "no reversal"
    );
    assert_eq!(
        (control(&mut ceo, &base, "1300", &end).await, control(&mut ceo, &base, "2000", &end).await),
        (rust_decimal::Decimal::from(50), rust_decimal::Decimal::from(-1050))
    );
}

/// Sales settings are checked as one: at most six reminder levels, at least one when reminders are on, a credit
/// control mode of off, warn or block. Payment reminders are paused only on issued invoices.
#[tokio::test]
async fn sales_settings_and_reminder_pauses_are_checked() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("rset").await else { return };
    let settings = format!("{base}/sales/settings");
    let level = |days: i32| json!({ "days": days });
    for (body, f, code) in [
        (json!({ "reminders": { "levels": (1..=7).map(level).collect::<Vec<_>>() } }), "reminders.levels", "too_long"),
        (json!({ "reminders": { "enabled": true, "offsets": [], "levels": [] } }), "reminders.levels", "required"),
        (json!({ "credit": { "mode": "maybe" } }), "credit.mode", "invalid"),
    ] {
        let (status, err) = ceo.call("PUT", &settings, Some(body.clone())).await;
        assert_eq!(
            (status, err["fields"][f].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{body}: {err}"
        );
    }
    let cust = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": cust, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                         "transaction_flags": "00000000",
                         "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] })),
        )
        .await;
    let (status, err) = ceo
        .call(
            "PUT",
            &format!("{base}/invoices/{}/reminders", draft["id"].as_str().unwrap()),
            Some(json!({ "pause": { "until": day(10) } })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_issued")), "{err}");
    // Only a quote or an order goes out as a proforma invoice: an invoice is the tax invoice itself.
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{}/email", draft["id"].as_str().unwrap()),
            Some(json!({ "to": ["ap@oasis.ae"], "proforma": true })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["proforma"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "{err}"
    );
}

/// A prorated plan change in the period not invoiced yet waits on the subscription for its first run: the cash-flow
/// forecast counts that run at the new price less the days before the change (an allowance of 500 × 15 / N, with its
/// VAT), and the runs after it at the new price.
#[tokio::test]
async fn a_pending_plan_change_moves_the_forecast_of_its_first_run() {
    use rust_decimal::{Decimal, RoundingStrategy};
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subfc").await else { return };
    let start = month_start(-1);
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), start, None).await;
    let change =
        json!({ "lines": [plan_line("1500", "S")], "date": (start + Duration::days(15)).to_string(), "prorate": true });
    ceo.ok("POST", &format!("{base}/recurring/{id}/change"), Some(change)).await;
    let detail = ceo.ok("GET", &format!("{base}/recurring/{id}"), None).await;
    assert_eq!(detail["subscription"]["pending_on"], start.to_string(), "{detail}");

    let f = ceo.ok("GET", &format!("{base}/ledger/reports/cash-forecast?months=6"), None).await;
    let mut runs: Vec<(String, Decimal)> = f["flows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["source"] == "recurring")
        .map(|x| (x["date"].as_str().unwrap().to_string(), dec(&x["amount"])))
        .collect();
    runs.sort();
    let round = |x: Decimal| x.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    let n = Decimal::from(time::util::days_in_month(start.month(), start.year()));
    let allowance = Decimal::from(500) - round(Decimal::from(500) * (n - Decimal::from(15)) / n);
    let net = Decimal::from(1500) - allowance;
    let first = net + round(net * Decimal::new(5, 2));
    assert!(runs.len() >= 2, "{f}");
    assert_eq!((runs[0].1, runs[1].1), (first, Decimal::new(157500, 2)), "{runs:?}");
}

/// An assistant or MCP client sends line amounts as text: "3 seats", "AED 1,200" or "10%" is refused with the
/// field, never read as one unit, a zero price or no discount, and nothing is made.
#[tokio::test]
async fn tool_line_amounts_that_are_not_numbers_are_refused() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Tools LLC", "أدوات", "100123456700003")).await
    else {
        return;
    };
    let cust = co.owner.post(&co.p("customers"), json!({"kind":"individual","name":"Omar","address":{"street":"SZR","city":"Dubai","country":"AE","emirate":"DXB"}})).await;
    co.owner.put(&co.p("ai/enabled"), json!({ "enabled": true, "consent": true })).await;
    let token = co.owner.post(&co.p("tokens"), json!({ "name": "Agent", "scope": "full", "expires_days": 30 })).await;
    let token = token["token"].as_str().unwrap().to_string();
    let app = co.app.clone();
    let call = |tool: &'static str, args: Value| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-forwarded-for", common::random_ip())
                .body(axum::body::Body::from(rpc.to_string()))
                .unwrap();
            let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()["result"].clone()
        }
    };
    let line = |k: &str, v: &str| {
        let mut l = json!({ "description": "Seats", "quantity": "3", "unit_price": "1200" });
        l[k] = json!(v);
        l
    };
    let (cid, db): (uuid::Uuid, _) = (co.cid.parse().unwrap(), co.db.clone());
    let count = |table: &'static str| {
        let db = db.clone();
        async move {
            let sql = format!("SELECT count(*) FROM {table} WHERE company_id = $1");
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).bind(cid).fetch_one(&db).await.unwrap()
        }
    };
    for (tool, extra) in [
        (
            "create_recurring_invoice",
            json!({ "frequency": "monthly", "start_date": today().to_string(), "auto_issue": true }),
        ),
        ("create_quote", json!({})),
        ("create_invoice_draft", json!({})),
    ] {
        for (key, value) in [("quantity", "3 seats"), ("unit_price", "AED 1,200"), ("discount_percent", "10%")] {
            let mut args = json!({ "customer_id": cust["id"], "lines": [line(key, value)] });
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let r = call(tool, args).await;
            assert_eq!(r["isError"], true, "{tool} {key}: {r}");
            let field = format!("lines.0.{key}");
            assert_eq!(r["structuredContent"]["fields"][&field], "invalid_decimal", "{tool}: {r}");
        }
    }
    let r = call("create_quote", json!({ "customer_id": cust["id"], "currency": "USD", "exchange_rate": "3.67 AED", "lines": [line("quantity", "3")] })).await;
    assert_eq!(r["structuredContent"]["fields"]["exchange_rate"], "invalid_decimal", "{r}");
    assert_eq!(
        (count("recurring").await, count("quotes").await, count("invoices").await),
        (0, 0, 0),
        "nothing was made"
    );
    // A grouped amount is a number: three seats at AED 1,200.50.
    let r = call("create_quote", json!({ "customer_id": cust["id"], "lines": [line("unit_price", "1,200.50")] })).await;
    assert_eq!(r["isError"], false, "{r}");
    let quote =
        co.owner.get(&co.p(&format!("quotes/{}", r["structuredContent"]["created"]["id"].as_str().unwrap()))).await;
    assert_eq!(quote["totals"]["tax_exclusive"], "3601.50", "{quote}");
}

/// The next invoice bills the whole period at the template's prices, so a new price without proration starts on its day at
/// the latest: one announced for later is refused until that invoice is made.
#[tokio::test]
async fn a_price_announced_for_later_is_not_billed_before_it() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("sublater").await else { return };
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), month_start(0), None).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let path = format!("{base}/recurring/{id}");
    let next = ceo.ok("GET", &path, None).await["next_run"].as_str().unwrap().to_string();
    let next = time::Date::parse(&next, time::macros::format_description!("[year]-[month]-[day]")).unwrap();
    let to = |from: time::Date| Some(json!({ "lines": [plan_line("1500", "S")], "date": from.to_string() }));
    for later in [next + Duration::DAY, next + Duration::days(40)] {
        let (status, err) = ceo.call("POST", &format!("{path}/change"), to(later)).await;
        let got = (status, err["fields"]["date"].as_str());
        assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("beyond_next_period")), "{err}");
    }
    let kept = ceo.ok("GET", &path, None).await;
    assert_eq!(kept["template"]["lines"][0]["unit_price"], "1000");
    let changed = ceo.ok("POST", &format!("{path}/change"), to(next)).await;
    assert_eq!(changed["template"]["lines"][0]["unit_price"], "1500");
}

/// A price announced for the next invoice, on the first of next month: the schedule is not moved to the 15th, where it
/// would come two weeks early. To a later day it is.
#[tokio::test]
async fn an_announced_price_does_not_come_forward_with_the_schedule() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("submove").await else { return };
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), month_start(0), None).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let path = format!("{base}/recurring/{id}");
    let next = month_start(-1);
    let to = json!({ "lines": [plan_line("1500", "S")], "date": next.to_string() });
    let announced = ceo.ok("POST", &format!("{path}/change"), Some(to)).await;
    assert_eq!(announced["next_run"], next.to_string());
    let mut moved = announced.clone();
    moved["start_date"] = json!((month_start(1) + Duration::days(14)).to_string());
    let (status, err) = ceo.call("PUT", &path, Some(moved)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("pending_start")), "{err}");
    let mut weekly = announced.clone();
    weekly["frequency"] = json!("weekly");
    let (status, err) = ceo.call("PUT", &path, Some(weekly)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("pending_start")), "{err}");
    let mut later = announced;
    later["start_date"] = json!((next + Duration::days(4)).to_string());
    let later = ceo.ok("PUT", &path, Some(later)).await;
    assert_eq!(later["next_run"], (next + Duration::days(4)).to_string());
}

/// Two services of 1,000 each, on an account and a project of their own, billed for November. From the 16th, half the month,
/// one costs 1,600 and the other 800: an invoice of 300 for the first and a credit note of 100 for the second, each where
/// its service is booked, both with the site reference the invoices print. VAT is 5% of 2,200.
#[tokio::test]
async fn opposite_changes_of_a_plan_go_to_their_own_projects() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subtwo").await else { return };
    let site = json!({ "key": "site", "record": "sales", "label": "Site", "type": "text", "print": true });
    ceo.ok("PUT", &format!("{base}/custom-fields"), Some(json!({ "fields": [site] }))).await;
    let cust = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let mut lines = Vec::new();
    for (code, name) in [("4055", "Hosting"), ("4056", "Support")] {
        let account = json!({ "code": code, "name": name, "type": "income" });
        ceo.ok("POST", &format!("{base}/ledger/accounts"), Some(account)).await;
        let project = json!({ "name": name, "customer_id": cust, "billing": "project_rate", "hourly_rate": "100" });
        let project = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].clone();
        let mut line = plan_line("1000", "S");
        (line["account"], line["project_id"]) = (json!(code), project);
        lines.push(line);
    }
    let template = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2026-11-01", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": lines, "custom_fields": { "site": "DX-7" } });
    let sub = json!({ "template": template, "frequency": "monthly", "start_date": "2026-11-01", "max_runs": 1,
                      "subscription": { "plan": "Care" } });
    let id = ceo.ok("POST", &format!("{base}/recurring"), Some(sub)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let own = run_invoice(&mut ceo, &base, &id, time::macros::date!(2026 - 11 - 01)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", own["id"].as_str().unwrap()), None).await;
    let projects = [&lines[0], &lines[1]].map(|l| l["project_id"].as_str().unwrap().to_string());
    (lines[0]["unit_price"], lines[1]["unit_price"]) = (json!("1600"), json!("800"));
    let change = json!({ "lines": lines, "date": "2026-11-16", "prorate": true });
    let out = ceo.ok("POST", &format!("{base}/recurring/{id}/change"), Some(change)).await;
    let d = |s: &str| dec(&json!(s));
    for (key, kind, net, account) in
        [("prorated_document_id", "invoice", "300", "4055"), ("prorated_credit_id", "credit_note", "100", "4056")]
    {
        let doc = ceo.ok("POST", &format!("{base}/invoices/{}/issue", out[key].as_str().unwrap()), None).await;
        assert_eq!((doc["kind"].as_str(), dec(&doc["totals"]["tax_exclusive"])), (Some(kind), d(net)), "{doc}");
        assert_eq!(doc["lines"][0]["account"], account);
        assert_eq!(doc["custom_fields"], json!({ "site": "DX-7" }), "{doc}");
    }
    let now = (today() + Duration::days(1)).to_string();
    let mut booked = Vec::new();
    for account in ["4055", "4056", "2100"] {
        booked.push(control(&mut ceo, &base, account, &now).await);
    }
    assert_eq!(booked, [d("-1300"), d("-900"), d("-110")]);
    for (project, revenue) in projects.iter().zip(["1300", "900"]) {
        let shown = ceo.ok("GET", &format!("{base}/projects/{project}"), None).await;
        assert_eq!(dec(&shown["figures"]["revenue"]), d(revenue), "{shown}");
    }
}

/// A Dubai company bills a plan of its Abu Dhabi branch under PO-77, to an account and a project of its own. From
/// 16 October (16 of 31 days) 1,000 becomes 3,000: 1,032.26 with VAT of 51.61 for the same emirate, order, account and
/// project. Back to 1,000 from the same day, the credit note takes it off there again.
#[tokio::test]
async fn a_plan_change_is_billed_as_its_schedule_bills() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subhead").await else { return };
    let monthly = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(monthly)).await;
    let account = json!({ "code": "4055", "name": "Subscriptions", "type": "income" });
    ceo.ok("POST", &format!("{base}/ledger/accounts"), Some(account)).await;
    let cust = customer(&mut ceo, &base, "Oasis", None, "100765432100003").await;
    let project = json!({ "name": "Portal", "customer_id": cust, "billing": "project_rate", "hourly_rate": "100" });
    let project = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].clone();
    let line = |price: &str| {
        let mut l = plan_line(price, "S");
        (l["account"], l["project_id"]) = (json!("4055"), project.clone());
        l
    };
    let template = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2026-10-01", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "emirate": "AUH", "purchase_order": "PO-77",
        "buyer_reference": "Marketing", "lines": [line("1000")] });
    let sub = json!({ "template": template, "frequency": "monthly", "start_date": "2026-10-01", "max_runs": 1,
                      "subscription": { "plan": "Analytics" } });
    let id = ceo.ok("POST", &format!("{base}/recurring"), Some(sub)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let own = run_invoice(&mut ceo, &base, &id, time::macros::date!(2026 - 10 - 01)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", own["id"].as_str().unwrap()), None).await;
    let month = today().replace_day(1).unwrap().to_string();
    let change = async |ceo: &mut Browser, price: &str| {
        let body = json!({ "lines": [line(price)], "date": "2026-10-16", "prorate": true });
        let out = ceo.ok("POST", &format!("{base}/recurring/{id}/change"), Some(body)).await;
        let doc = out["prorated_document_id"].as_str().unwrap().to_string();
        let doc = ceo.ok("POST", &format!("{base}/invoices/{doc}/issue"), None).await;
        assert_eq!((doc["lines"][0]["account"].as_str(), &doc["lines"][0]["project_id"]), (Some("4055"), &project));
        assert_eq!(
            (dec(&doc["totals"]["tax_exclusive"]), doc["emirate"].as_str()),
            (dec(&json!("1032.26")), Some("AUH"))
        );
        let f = ceo.ok("GET", &format!("{base}/filings/vat/{month}"), None).await;
        let boxed = |k: &str| {
            let b = f["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == k).unwrap().clone();
            (dec(&b["amount"]), dec(&b["vat"]))
        };
        let (accounts, now) = (["4000", "4055"], (today() + Duration::days(1)).to_string());
        let booked = [control(ceo, &base, accounts[0], &now).await, control(ceo, &base, accounts[1], &now).await];
        (doc, boxed("1a"), boxed("1b"), booked)
    };
    let d = |s: &str| dec(&json!(s));
    let none = (d("0"), d("0"));
    let (up, auh, dxb, booked) = change(&mut ceo, "3000").await;
    assert_eq!((up["purchase_order"].as_str(), up["buyer_reference"].as_str()), (Some("PO-77"), Some("Marketing")));
    assert_eq!((auh, dxb, booked), ((d("1032.26"), d("51.61")), none, [d("0"), d("-2032.26")]));
    let (down, auh, dxb, booked) = change(&mut ceo, "1000").await;
    assert_eq!(down["kind"], "credit_note");
    assert_eq!((auh, dxb, booked), (none, none, [d("0"), d("-1000")]));
}

/// October's invoice of 1,000 is credited and re-issued. From the 16th the plan costs 500: the credit note of 258.06
/// (16 of 31 days of 500) is of the copy, the invoice that stands.
#[tokio::test]
async fn a_downgrade_credits_the_re_issued_invoice() {
    let Some((_app, _db, _inbox, mut ceo, base, _run)) = company("subagain").await else { return };
    let start = time::macros::date!(2026 - 10 - 01);
    let id = subscription(&mut ceo, &base, json!([plan_line("1000", "S")]), start, Some(1)).await;
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let own = run_invoice(&mut ceo, &base, &id, start).await;
    let own = format!("{base}/invoices/{}", own["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{own}/issue"), None).await;
    let copy = ceo.ok("POST", &format!("{own}/reissue"), Some(json!({}))).await["draft"]["id"].clone();
    let path = format!("{base}/recurring/{id}/change");
    let down = json!({ "lines": [plan_line("500", "S")], "date": "2026-10-16", "prorate": true });
    // Nothing of the period is billed until the copy is issued.
    let (status, err) = ceo.call("POST", &path, Some(down.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_exceeds_period")), "{err}");
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", copy.as_str().unwrap()), None).await;
    let note = ceo.ok("POST", &path, Some(down)).await["prorated_document_id"].as_str().unwrap().to_string();
    let note = ceo.ok("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    assert_eq!((note["kind"].as_str(), &note["credit_note"]["original_invoice_id"]), (Some("credit_note"), &copy));
    assert_eq!(dec(&note["totals"]["tax_exclusive"]), dec(&json!("258.06")));
}

/// A document's link shows what holds now: a payment recorded after it was sent, a credit note that clears the rest, and a
/// quote's new price, each until the day the link ends as before. A document without a link gets none.
#[tokio::test]
async fn a_customers_link_follows_its_document() {
    let Some((app, db, _, mut ceo, base, run)) = company("live-links").await else { return };
    let c = customer(&mut ceo, &base, "Oasis", Some(&format!("ap-{run}@oasis.ae")), "100765432100003").await;
    let (inv, _) = invoice(&mut ceo, &base, &c, &day(-5), &day(10), "1000", false).await;
    let (other, _) = invoice(&mut ceo, &base, &c, &day(-5), &day(10), "300", false).await;
    let path = format!("{base}/invoices/{inv}");
    let link = ceo.ok("POST", &format!("{path}/share"), None).await;
    let url = link["url"].as_str().unwrap().to_string();
    let due = async |app: &axum::Router| {
        let doc = open_link(app, &url).await.1.unwrap()["doc"].clone();
        [&doc["totals"]["paid"], &doc["totals"]["due"]].map(dec)
    };
    let at = |x: &str| x.parse::<rust_decimal::Decimal>().unwrap();
    assert_eq!(due(&app).await, [at("0"), at("1050")]);
    let paid = json!({ "date": day(-1), "amount": "400", "method": "30" });
    ceo.ok("POST", &format!("{path}/payments"), Some(paid)).await;
    assert_eq!(due(&app).await, [at("400"), at("650")]);
    let credit = ceo.ok("POST", &format!("{path}/credit-note"), Some(json!({ "reason_code": "DL8.61.1.D" }))).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", credit["id"].as_str().unwrap()), None).await;
    assert_eq!(due(&app).await[1], at("0"), "credited in full");
    let ends = ceo.ok("GET", &format!("{path}/sales"), None).await["share"]["expires_at"].clone();
    assert_eq!(ends, link["expires_at"], "the link ends when it did");
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{other}/payments"),
        Some(json!({ "date": day(-1), "amount": "315", "method": "30" })),
    )
    .await;
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM shares WHERE doc_id = $1::uuid")
        .bind(&other)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(made, 0, "nobody asked for a link to this one");

    let quote = |price: &str| {
        json!({ "kind": "invoice", "customer_id": c, "issue_date": day(0), "due_date": day(20), "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work",
                "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })
    };
    let q = ceo.ok("POST", &format!("{base}/quotes"), Some(quote("900"))).await;
    let q = format!("{base}/quotes/{}", q["id"].as_str().unwrap());
    let link = ceo.ok("POST", &format!("{q}/share"), None).await["url"].as_str().unwrap().to_string();
    let proforma = ceo.ok("POST", &format!("{q}/share?proforma=1"), None).await;
    let links = [link.as_str(), proforma["url"].as_str().unwrap()];
    ceo.ok("PUT", &q, Some(quote("700"))).await;
    for url in links {
        assert_eq!(open_link(&app, url).await.1.unwrap()["doc"]["totals"]["tax_inclusive"], "735.00");
    }
    let next = customer(&mut ceo, &base, "Dunes", Some("ap@dunes.ae"), "100888777500003").await;
    let mut moved = quote("1200");
    moved["customer_id"] = json!(next);
    ceo.ok("PUT", &q, Some(moved)).await;
    for url in links {
        assert_eq!(open_link(&app, url).await.0, StatusCode::GONE);
    }
    let fresh = ceo.ok("POST", &format!("{q}/share"), None).await;
    let doc = open_link(&app, fresh["url"].as_str().unwrap()).await.1.unwrap();
    assert_eq!(doc["doc"]["customer"]["name"], "Dunes");
    assert_eq!(doc["doc"]["totals"]["tax_inclusive"], "1260.00");
}
