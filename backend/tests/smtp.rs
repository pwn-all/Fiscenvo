//! Company SMTP server: only owners and admins configure it, the password is write-only and sealed
//! with the company key (so it survives key rotation), private hosts and plaintext are refused, and
//! company mail goes through it instead of the instance server. Rules: docs/SECURITY-MODEL.md.
mod common;

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// SMTP sink that offers AUTH and records every line it receives, commands included.
async fn auth_smtp() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let store = lines.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let store = store.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut input = BufReader::new(r).lines();
                w.write_all(b"220 company ESMTP\r\n").await.unwrap();
                let mut in_data = false;
                while let Ok(Some(line)) = input.next_line().await {
                    store.lock().unwrap().push(line.clone());
                    if in_data {
                        if line == "." {
                            in_data = false;
                            w.write_all(b"250 OK\r\n").await.unwrap();
                        }
                        continue;
                    }
                    let cmd = line.to_ascii_uppercase();
                    let reply: &[u8] = if cmd.starts_with("EHLO") {
                        b"250-company\r\n250 AUTH PLAIN LOGIN\r\n"
                    } else if cmd.starts_with("AUTH") {
                        b"235 2.7.0 accepted\r\n"
                    } else if cmd.starts_with("DATA") {
                        in_data = true;
                        b"354 go\r\n"
                    } else if cmd.starts_with("QUIT") {
                        let _ = w.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        b"250 OK\r\n"
                    };
                    w.write_all(reply).await.unwrap();
                }
            });
        }
    });
    (port, lines)
}

async fn wait_for(lines: &Arc<Mutex<Vec<String>>>, needle: &str) -> bool {
    for _ in 0..200 {
        if lines.lock().unwrap().iter().any(|l| l.contains(needle)) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn company_smtp() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (instance_smtp, instance_inbox) = fake_smtp().await;
    let (port, company_lines) = auth_smtp().await;
    let mut cfg = test_config(url.clone());
    cfg.smtp_url = Some(instance_smtp);
    // The production checks are exercised by `strict` below; this app may talk to a local test server.
    cfg.allow_private_smtp = true;
    cfg.allow_insecure_smtp = true;
    let app = app(AppState::new(db.clone(), cfg.clone()));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let ceo_email = format!("ceo-{run}@falcon.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &instance_inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let smtp = format!("{base}/smtp");
    assert_eq!(ceo.ok("GET", &smtp, None).await["configured"], false);

    // --- Validation ----------------------------------------------------------------------------
    let secret = format!("s3cret-PASS-{run}");
    let settings = json!({ "host": "127.0.0.1", "port": port, "security": "starttls", "username": "mailer",
                           "password": secret, "from_name": "Falcon Billing", "from_email": "billing@falcon.ae",
                           "reply_to": "accounts@falcon.ae" });
    let mut bad = settings.clone();
    bad["security"] = json!("none");
    bad["from_email"] = json!("not-an-email");
    bad["host"] = json!("smtp example");
    let (status, err) = ceo.call("PUT", &smtp, Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (err["fields"]["security"].as_str(), err["fields"]["from_email"].as_str(), err["fields"]["host"].as_str()),
        (Some("invalid"), Some("invalid_email"), Some("invalid"))
    );
    let mut no_password = settings.clone();
    no_password["password"] = json!("");
    let (status, err) = ceo.call("PUT", &smtp, Some(no_password.clone())).await;
    assert_eq!((status, err["fields"]["password"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));

    // --- Saved sealed; the password is write-only ---------------------------------------------------
    let saved = ceo.ok("PUT", &smtp, Some(settings.clone())).await;
    assert_eq!((saved["configured"].as_bool(), saved["has_password"].as_bool()), (Some(true), Some(true)));
    assert!(saved.get("password").is_none() && !saved.to_string().contains(&secret), "{saved}");
    // A blank password keeps the stored one only for the same server and login, never for another server.
    let mut moved = settings.clone();
    moved["host"] = json!("localhost");
    moved["password"] = json!("");
    let (status, err) = ceo.call("PUT", &smtp, Some(moved)).await;
    assert_eq!((status, err["fields"]["password"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let raw: Vec<u8> = sqlx::query_scalar("SELECT smtp_enc FROM companies WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&cid).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = String::from_utf8_lossy(&raw);
    for plain in [secret.as_str(), "mailer", "billing@falcon.ae", "127.0.0.1"] {
        assert!(!raw.contains(plain), "{plain} is stored in clear text");
    }
    let kept = ceo.ok("PUT", &smtp, Some(no_password)).await;
    assert_eq!(kept["has_password"], true, "an empty password keeps the stored one");
    let read = ceo.ok("GET", &smtp, None).await;
    assert_eq!((read["host"].as_str(), read["username"].as_str()), (Some("127.0.0.1"), Some("mailer")));
    assert!(!read.to_string().contains(&secret));

    // --- Only owners and admins -------------------------------------------------------------------
    let acc_email = format!("acc-{run}@falcon.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acc_email, "role": "accountant" }))).await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &acc_email, pw).await;
    verify_email(&mut acc, &instance_inbox, &acc_email).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(acc.call("GET", &smtp, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acc.call("PUT", &smtp, Some(settings.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acc.call("POST", &format!("{smtp}/test"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acc.call("DELETE", &smtp, None).await.0, StatusCode::FORBIDDEN);

    // --- Test message, with the stored credentials ------------------------------------------------
    let tested = ceo.ok("POST", &format!("{smtp}/test"), None).await;
    assert_eq!((tested["ok"].as_bool(), tested["to"].as_str()), (Some(true), Some(ceo_email.as_str())));
    let auth = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, format!("\0mailer\0{secret}"));
    assert!(wait_for(&company_lines, &format!("AUTH PLAIN {auth}")).await, "authenticated with the stored password");
    assert!(wait_for(&company_lines, "Subject: Fiscenvo SMTP test").await);

    // --- Company mail goes through the company server -----------------------------------------------
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "email": format!("ap-{run}@oasis.ae"),
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "1000", "tax_category": "S" }] }),
            ),
        )
        .await;
    let inv = draft["id"].as_str().unwrap().to_string();
    let number =
        ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await["number"].as_str().unwrap().to_string();
    let card = ceo.ok("GET", &format!("{base}/invoices/{inv}/sales"), None).await;
    assert_eq!(card["email_enabled"], true);
    let before = instance_inbox.lock().unwrap().len();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/email"), Some(json!({ "language": "en" }))).await;
    assert!(wait_for(&company_lines, &format!("RCPT TO:<ap-{run}@oasis.ae>")).await, "sent through the company server");
    let lines = company_lines.lock().unwrap().join("\n");
    assert!(
        lines.contains("From: \"Falcon Billing\" <billing@falcon.ae>")
            || lines.contains("From: Falcon Billing <billing@falcon.ae>"),
        "{lines}"
    );
    assert!(lines.contains("Reply-To: accounts@falcon.ae"), "{lines}");
    assert!(lines.contains(&number));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(instance_inbox.lock().unwrap().len(), before, "nothing went through the instance server");

    // --- Key rotation re-seals the settings ---------------------------------------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let rotated: Vec<u8> = sqlx::query_scalar("SELECT smtp_enc FROM companies WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&cid).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_ne!(String::from_utf8_lossy(&rotated), raw, "re-encrypted with the new key");
    company_lines.lock().unwrap().clear();
    ceo.ok("POST", &format!("{smtp}/test"), None).await;
    assert!(wait_for(&company_lines, &format!("AUTH PLAIN {auth}")).await, "still readable after rotation");

    // --- Without the development flag TLS is mandatory: a server without STARTTLS gets nothing -----
    let mut tls_cfg = test_config(url.clone());
    tls_cfg.allow_private_smtp = true;
    ceo.app = fiscenvo::app(AppState::new(db.clone(), tls_cfg));
    company_lines.lock().unwrap().clear();
    let (status, err) = ceo.call("POST", &format!("{smtp}/test"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("smtp_tls_failed")), "{err}");
    assert!(!err.to_string().contains("STARTTLS"), "the server's own text is not echoed");
    let sent = company_lines.lock().unwrap().join("\n");
    assert!(!sent.contains("AUTH") && !sent.contains("MAIL FROM"), "no credentials or mail in clear text: {sent}");
    ceo.app = app.clone();

    // --- Removing it falls back to the instance server ----------------------------------------------
    assert_eq!(ceo.call("DELETE", &smtp, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ceo.ok("GET", &smtp, None).await["configured"], false);
    let (status, err) = ceo.call("POST", &format!("{smtp}/test"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("smtp_not_configured")));
    ceo.ok("POST", &format!("{base}/invoices/{inv}/email"), Some(json!({ "language": "en" }))).await;
    common::wait_mail(&instance_inbox, &format!("invoice {number}")).await;

    // --- Taken without a reply: it may have arrived, and the person is told so ----------------------------------------
    let (port, letters) = scripted_smtp(&["cut"]).await;
    let mut cut_cfg = cfg.clone();
    cut_cfg.smtp_url = Some(format!("smtp://127.0.0.1:{port}"));
    ceo.app = fiscenvo::app(AppState::new(db.clone(), cut_cfg));
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{inv}/email"), Some(json!({ "language": "en" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("email_unconfirmed")), "{err}");
    assert_eq!(letters.lock().unwrap().len(), 1);

    // --- Production rules: public hosts and the standard ports only ---------------------------------
    let mut strict_cfg = test_config(url);
    strict_cfg.smtp_url = cfg.smtp_url.clone();
    let strict = fiscenvo::app(AppState::new(db.clone(), strict_cfg));
    ceo.app = strict;
    let mut private = settings.clone();
    private["port"] = json!(587);
    let (status, err) = ceo.call("PUT", &smtp, Some(private.clone())).await;
    assert_eq!((status, err["fields"]["host"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("private_address")));
    private["host"] = json!("localhost");
    let (status, err) = ceo.call("PUT", &smtp, Some(private.clone())).await;
    assert_eq!((status, err["fields"]["host"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("private_address")));
    private["port"] = json!(port);
    let (status, err) = ceo.call("PUT", &smtp, Some(private)).await;
    assert_eq!((status, err["fields"]["port"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
}

/// A mail server whose connections go as `script` says, one word each, the last one for all further ones: `450` asks to
/// repeat the letter later, `454` cannot check the password right now, `drop` hangs up before its greeting, `cut` takes
/// the letter and hangs up without a reply, `ok` takes it, `stay` too but never answers the goodbye. Returns its port and
/// the letters it took.
async fn scripted_smtp(script: &'static [&'static str]) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let letters = Arc::new(Mutex::new(Vec::new()));
    let store = letters.clone();
    tokio::spawn(async move {
        for n in 0.. {
            let Ok((sock, _)) = listener.accept().await else { return };
            let (act, store) = (script[n.min(script.len() - 1)], store.clone());
            tokio::spawn(async move {
                if act == "drop" {
                    return;
                }
                let (r, mut w) = sock.into_split();
                let mut input = BufReader::new(r).lines();
                w.write_all(b"220 test\r\n").await.unwrap();
                let mut text: Option<String> = None;
                while let Ok(Some(line)) = input.next_line().await {
                    if let Some(t) = &mut text {
                        if line != "." {
                            *t += &format!("{line}\n");
                            continue;
                        }
                        store.lock().unwrap().push(text.take().unwrap());
                        if act == "cut" {
                            return;
                        }
                    }
                    let command = line.to_ascii_uppercase();
                    let reply: &[u8] = match command.split([' ', ':']).next().unwrap_or_default() {
                        "EHLO" => b"250-test\r\n250 AUTH PLAIN\r\n",
                        "AUTH" if act == "454" => b"454 4.7.0 Temporary authentication failure\r\n",
                        "AUTH" => b"235 2.7.0 Accepted\r\n",
                        "QUIT" if act == "stay" => continue,
                        "RCPT" if act == "450" => b"450 4.2.0 Greylisted, try again in 5 minutes\r\n",
                        "DATA" => {
                            text = Some(String::new());
                            b"354 go\r\n"
                        }
                        _ => b"250 OK\r\n",
                    };
                    if w.write_all(reply).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, letters)
}

/// A letter refused for now, or a server that hangs up, is tried again until it is taken once; one handed over without
/// a reply may have arrived and is not sent a second time.
#[tokio::test]
async fn letters_refused_for_now_go_again() {
    const QUICK: &[std::time::Duration] = &[std::time::Duration::from_millis(50); 4];
    let mailer = |port: u16| {
        let url = format!("smtp://app:secret@127.0.0.1:{port}");
        let from = "Fiscenvo <no-reply@fiscenvo.test>";
        let mut m = fiscenvo::mail::Mailer::from_config(Some(&url), from, false).unwrap();
        m.again = QUICK;
        Arc::new(m)
    };
    let to = || vec!["ap@oasis.example".to_string()];
    for script in [&["450", "drop", "454", "ok"][..], &["ok"], &["cut"]] {
        let (port, letters) = scripted_smtp(script).await;
        assert!(fiscenvo::mail::send_later_with(Some(mailer(port)), to(), "Invitation".into(), "Join us".into()));
        for _ in 0..100 {
            if !letters.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let got = letters.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "{script:?}: {got:?}");
        assert!(got[0].contains("Subject: Invitation") && got[0].contains("Join us"), "{got:?}");
    }
    let failures =
        [(&["450"][..], "try_later"), (&["454"], "try_later"), (&["drop"], "connect_failed"), (&["cut"], "unanswered")];
    for (script, failure) in failures {
        let (port, _) = scripted_smtp(script).await;
        let sent = mailer(port).send("ap@oasis.example", "Invoice", "Body".into()).await;
        assert_eq!(sent, Err(failure.to_string()));
    }
    // Taken is sent: the time of the goodbye is not the letter's.
    let (port, letters) = scripted_smtp(&["stay"]).await;
    let started = std::time::Instant::now();
    assert_eq!(mailer(port).send("ap@oasis.example", "Invoice", "Body".into()).await, Ok(()));
    assert!(started.elapsed() < std::time::Duration::from_secs(4), "{:?}", started.elapsed());
    assert_eq!(letters.lock().unwrap().len(), 1);
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A server that refuses a recipient, naming it in its answer: the log says which letter failed and why, never to whom.
#[tokio::test]
async fn a_refused_recipient_is_not_logged() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let (r, mut w) = sock.into_split();
            let mut input = BufReader::new(r).lines();
            w.write_all(b"220 test\r\n").await.unwrap();
            while let Ok(Some(line)) = input.next_line().await {
                let reply = match line.to_ascii_uppercase() {
                    l if l.starts_with("EHLO") => "250 test\r\n".to_string(),
                    l if l.starts_with("RCPT") => format!("550 5.1.1 {line} user unknown\r\n"),
                    _ => "250 OK\r\n".to_string(),
                };
                if w.write_all(reply.as_bytes()).await.is_err() {
                    break;
                }
            }
        }
    });
    let log = Log::default();
    let out = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || out.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let url = format!("smtp://127.0.0.1:{port}");
    let mailer =
        fiscenvo::mail::Mailer::from_config(Some(&url), "Fiscenvo <no-reply@fiscenvo.test>", false).map(Arc::new);
    let to = vec!["sealed.employee@private.example".to_string()];
    assert!(fiscenvo::mail::send_later_with(mailer.clone(), to.clone(), "Payslip".into(), "Body".into()));
    let text = || String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for _ in 0..200 {
        if text().contains("failed") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let text = text();
    assert!(text.contains("smtp.rs") && text.contains("recipient 1 of 1 failed: rejected"), "{text}");
    assert!(!text.contains("sealed.employee") && !text.contains("private.example"), "{text}");
    let direct = mailer.unwrap().send(&to[0], "Payslip", "Body".into()).await;
    assert_eq!(direct, Err("rejected".to_string()), "callers that log or show the failure get no address either");
}
