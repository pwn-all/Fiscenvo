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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    tokio::time::sleep(std::time::Duration::from_millis(200)).await; // cut-off requests roll back
    ceo.ok("POST", &path, None).await;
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
