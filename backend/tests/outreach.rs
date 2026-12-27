//! AI outreach (docs/OUTREACH.md): the autonomous assistant's opt-in and key, the company mailbox,
//! campaigns in approve and auto mode, the guardrails (sending and calling hours on an injected clock,
//! do-not-contact), replies read over IMAP (promise, meeting, paid, opt-out, bounce, auto-reply,
//! escalation), threading, the calls stub, roles, encryption at rest and key rotation.
//!
//! Everything runs in one test: replacing `AGENT_KEY` revokes the grants of every company in the
//! shared database, which would break a parallel test of the same kind.
mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use common::{Browser, Inbox, decode_mail, fake_smtp, test_config, verify_email};
use fiscenvo::company::Role;
use fiscenvo::outreach::{self, AgentConfig};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tower::ServiceExt;
use uuid::Uuid;

const PW: &str = "correct horse battery staple";

/// Raw messages in the fake mailbox; a message's UID is its position + 1.
type Mails = Arc<Mutex<Vec<Vec<u8>>>>;

/// A minimal IMAP server on loopback: LOGIN (checked), SELECT, UID SEARCH, UID FETCH, LOGOUT. SELECT
/// waits the returned number of milliseconds (a slow server).
async fn fake_imap(user: &'static str, pass: &'static str) -> (u16, Mails, Arc<AtomicU64>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mails: Mails = Arc::default();
    let store = mails.clone();
    let slow = Arc::new(AtomicU64::new(0));
    let delay = slow.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let store = store.clone();
            let delay = delay.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"* OK fake IMAP ready\r\n").await.unwrap();
                while let Ok(Some(line)) = lines.next_line().await {
                    let (tag, cmd) = line.split_once(' ').unwrap_or((&line, ""));
                    let upper = cmd.to_ascii_uppercase();
                    let mut out = Vec::<u8>::new();
                    if upper.starts_with("LOGIN") {
                        let ok = cmd.contains(&format!("\"{user}\"")) && cmd.contains(&format!("\"{pass}\""));
                        out.extend(format!("{tag} {}\r\n", if ok { "OK LOGIN done" } else { "NO bad login" }).bytes());
                    } else if upper.starts_with("SELECT") {
                        tokio::time::sleep(std::time::Duration::from_millis(delay.load(Ordering::SeqCst))).await;
                        let n = store.lock().unwrap().len();
                        out.extend(
                            format!("* {n} EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n{tag} OK SELECT done\r\n").bytes(),
                        );
                    } else if upper.starts_with("UID SEARCH") {
                        let from: usize = cmd.rsplit(' ').next().unwrap().trim_end_matches(":*").parse().unwrap();
                        let n = store.lock().unwrap().len();
                        // RFC 3501: "n:*" includes the last message even when n is past it.
                        let uids: Vec<String> =
                            if n == 0 { vec![] } else { (from.min(n)..=n).map(|u| u.to_string()).collect() };
                        out.extend(format!("* SEARCH {}\r\n{tag} OK SEARCH done\r\n", uids.join(" ")).bytes());
                    } else if upper.starts_with("UID FETCH") {
                        let uid: usize = cmd.split(' ').nth(2).unwrap().parse().unwrap();
                        let raw = store.lock().unwrap()[uid - 1].clone();
                        out.extend(format!("* {uid} FETCH (UID {uid} BODY[] {{{}}}\r\n", raw.len()).bytes());
                        out.extend(raw);
                        out.extend(format!(")\r\n{tag} OK FETCH done\r\n").bytes());
                    } else if upper.starts_with("LOGOUT") {
                        let _ = w.write_all(format!("* BYE\r\n{tag} OK LOGOUT done\r\n").as_bytes()).await;
                        return;
                    } else {
                        out.extend(format!("{tag} BAD unknown\r\n").bytes());
                    }
                    w.write_all(&out).await.unwrap();
                }
            });
        }
    });
    (port, mails, slow)
}

type Seen = Arc<Mutex<Vec<Value>>>;

/// `days` after today (UAE time). The customers reply with dates ahead of the rounds that read them (`at(2, 11)`,
/// `at(5, 11)`): a promise already past would be followed up in the same round.
fn ahead(days: i64) -> String {
    (fiscenvo::invoices::today() + Duration::days(days)).to_string()
}

/// A fake model: drafts a short email from the facts; reads replies by their words.
async fn fake_ai() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let s = seen.clone();
    let (promise, meeting) = (ahead(9), ahead(11));
    let router = Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            s.lock().unwrap().push(body.clone());
            let (promise, meeting) = (promise.clone(), meeting.clone());
            async move {
                let all = body.to_string();
                let user = body["messages"].to_string();
                let reply = if all.contains("You write one business email") {
                    json!({ "subject": "Your open invoices with Falcon Trading", "body": "Dear customer,\n\nA friendly reminder about your open invoices.\n\nRegards,\nFalcon Trading" })
                } else if user.contains(&format!("pay by {promise}")) {
                    json!({ "outcome": "promised", "date": promise, "amount": null, "summary": "Promises to pay by then." })
                } else if user.contains(&format!("meet on {meeting}")) {
                    json!({ "outcome": "meeting", "date": meeting, "amount": null, "summary": "Agrees to meet then." })
                } else if user.contains("paid") {
                    json!({ "outcome": "paid", "date": null, "amount": "2100.00", "summary": "Says both invoices were paid." })
                } else if user.contains("lawyer") {
                    json!({ "outcome": "escalate_to_human", "date": null, "amount": null, "summary": "Disputes the amount." })
                } else {
                    json!({ "outcome": "other", "date": null, "amount": null, "summary": "Unclear." })
                };
                Json(json!({ "stop_reason": "end_turn",
                             "content": [{ "type": "text", "text": reply.to_string() }] }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

async fn member(app: &Router, owner: &mut Browser, base: &str, inbox: &Inbox, role: &str) -> Browser {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("out-{role}-{run}@falcon.ae");
    let token =
        owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await["token"]
            .as_str()
            .unwrap()
            .to_string();
    let mut b = Browser::new(app);
    b.register(role, &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    b
}

async fn bearer(app: &Router, token: &str, path: &str) -> StatusCode {
    let req =
        Request::builder().uri(path).header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let _ = res.into_body().collect().await;
    status
}

/// Outreach emails received by the fake SMTP server: (Message-ID, raw message, decoded text).
fn sent(inbox: &Inbox) -> Vec<(String, String, String)> {
    inbox
        .lock()
        .unwrap()
        .iter()
        .filter_map(|raw| {
            let id = raw.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                (k.eq_ignore_ascii_case("message-id") && v.contains("<outreach.")).then(|| v.trim().to_string())
            })?;
            Some((id, raw.clone(), decode_mail(raw)))
        })
        .collect()
}

fn header<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    raw.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()))
}

fn reply(from: &str, in_reply_to: Option<&str>, references: &str, extra: &str, body: &str) -> Vec<u8> {
    let id = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<6>());
    let irt = in_reply_to.map(|i| format!("In-Reply-To: {i}\r\n")).unwrap_or_default();
    format!(
        "From: {from}\r\nTo: billing@falcon.ae\r\nSubject: Re: Your open invoices\r\nMessage-ID: <r{id}@customer.ae>\r\n\
         {irt}References: {references}\r\n{extra}MIME-Version: 1.0\r\n{body}"
    )
    .into_bytes()
}

fn plain(text: &str) -> String {
    format!("Content-Type: text/plain; charset=utf-8\r\n\r\n{}\r\n", text.replace('\n', "\r\n"))
}

/// The drafts of one campaign waiting in Approvals.
async fn drafts(b: &mut Browser, out: &str, campaign: &str) -> Vec<Value> {
    let all = b.ok("GET", &format!("{out}/approvals"), None).await;
    all.as_array().unwrap().iter().filter(|m| m["campaign_id"] == campaign).cloned().collect()
}

async fn raw_contains(db: &sqlx::PgPool, sql: &'static str, cid: Uuid, needle: &str) -> bool {
    let rows: Vec<Vec<u8>> = sqlx::query_scalar(sql).bind(cid).fetch_all(db).await.unwrap();
    assert!(!rows.is_empty(), "{sql}");
    rows.iter().any(|r| r.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

#[tokio::test]
async fn campaigns_email_read_replies_and_respect_the_rules() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let (ai_url, seen) = fake_ai().await;
    let (imap_port, mails, slow_imap) = fake_imap("billing@falcon.ae", "imap-pass-123").await;
    let mut cfg = test_config(url.clone());
    cfg.smtp_url = Some(smtp);
    cfg.ai_anthropic_url = ai_url;
    // The fake mailbox is plaintext on loopback (development and tests only).
    cfg.allow_private_smtp = true;
    cfg.allow_insecure_smtp = true;
    cfg.agent = AgentConfig { key: Some(zeroize::Zeroizing::new([5u8; 32])) };
    let state = AppState::new(db.clone(), cfg.clone());
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let email = format!("out-{run}@falcon.ae");
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let company = Uuid::parse_str(&cid).unwrap();
    let base = format!("/api/companies/{cid}");
    let out = format!("{base}/outreach");
    let mut acct = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let mut viewer = member(&app, &mut ceo, &base, &inbox, "viewer").await;

    // Customers with an overdue invoice each (and a private note that must never reach a draft).
    let today = fiscenvo::invoices::today();
    let mut customers = std::collections::HashMap::new();
    for (i, name) in
        ["Oasis Retail", "Palm Foods", "Dune Trading", "Coral Cafe", "Sand Studio", "Ghost Co", "Reef Marine"]
            .iter()
            .enumerate()
    {
        let slug = name.split(' ').next().unwrap().to_lowercase();
        let c = ceo
            .ok(
                "POST",
                &format!("{base}/customers"),
                Some(json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"),
                             "trn": format!("1007654321{i:03}03"), "email": format!("{slug}@{slug}.ae"),
                             "phone": "+971501234567", "notes": "VIP secret note",
                             "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
            )
            .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let d = ceo
            .ok(
                "POST",
                &format!("{base}/invoices"),
                Some(json!({ "kind": "invoice", "customer_id": c, "issue_date": (today - Duration::days(60)).to_string(),
                             "issue_date_reason": "Issued 60 days ago for the reminder scenario",
                             "due_date": (today - Duration::days(30)).to_string(), "currency": "AED",
                             "payment_means": "30", "transaction_flags": "00000000",
                             "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "2", "unit_code": "C62",
                                         "unit_price": "1000", "tax_category": "S" }] })),
            )
            .await;
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
        customers.insert(slug, c);
    }
    let cust = |s: &str| customers[s].clone();
    // A fixed clock: `at(days, hour)` is that many days from today at that hour, UAE time.
    let at = |days: i64, hour: u8| -> OffsetDateTime {
        (today + Duration::days(days)).with_hms(hour, 0, 0).unwrap().assume_offset(time::macros::offset!(+4))
    };
    let parse = |v: &Value| OffsetDateTime::parse(v.as_str().unwrap(), &Rfc3339).unwrap();

    // --- The autonomous assistant: AI first, owner or admin with consent ------------------------------
    let agent = format!("{out}/agent");
    let (status, err) = ceo.call("PUT", &agent, Some(json!({ "enabled": true, "consent": true }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("ai_disabled")));
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let (status, err) = ceo.call("PUT", &agent, Some(json!({ "enabled": true }))).await;
    assert_eq!((status, err["fields"]["consent"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    assert_eq!(
        acct.call("PUT", &agent, Some(json!({ "enabled": true, "consent": true }))).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(outreach::agent_ctx(&state, company).await.is_err(), "off until switched on");
    // A campaign cannot start without it.
    let collect = json!({ "name": "Overdue December", "goal": "collect_overdue", "mode": "approve",
                          "steps": [{ "channel": "email", "delay_days": 0 }, { "channel": "call", "delay_days": 2 },
                                    { "channel": "email", "delay_days": 5 }],
                          "language": "auto", "tone": "warm", "max_touches": 5, "send_from": 8, "send_until": 20 });
    let a = ceo.ok("POST", &format!("{out}/campaigns"), Some(collect.clone())).await;
    let a_id = a["id"].as_str().unwrap().to_string();
    assert_eq!((a["status"].as_str(), a["results"]["targets"].as_i64()), (Some("draft"), Some(0)));
    ceo.ok(
        "POST",
        &format!("{out}/campaigns/{a_id}/targets"),
        Some(json!({ "customer_ids": [cust("oasis"), cust("palm")] })),
    )
    .await;
    let (status, err) =
        ceo.call("POST", &format!("{out}/campaigns/{a_id}/status"), Some(json!({ "status": "active" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("agent_disabled")));
    let on = ceo.ok("PUT", &agent, Some(json!({ "enabled": true, "consent": true }))).await;
    assert_eq!((on["enabled"].as_bool(), on["enabled_by"].as_str()), (Some(true), Some("Aisha")));
    let ctx = outreach::agent_ctx(&state, company).await.unwrap();
    assert_eq!(ctx.role, Role::Accountant, "the owner's assistant acts as an accountant at most");
    let off_server = AppState::new(db.clone(), test_config(url.clone()));
    assert!(outreach::agent_ctx(&off_server, company).await.is_err(), "nothing without AGENT_KEY");

    // --- The mailbox: owners and admins, password write-only and sealed ------------------------------------
    let mailbox = json!({ "host": "127.0.0.1", "port": imap_port, "username": "billing@falcon.ae",
                          "password": "imap-pass-123", "folder": "INBOX" });
    assert_eq!(acct.call("PUT", &format!("{out}/mailbox"), Some(mailbox.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acct.call("GET", &format!("{out}/mailbox"), None).await.0, StatusCode::FORBIDDEN);
    let mut no_pw = mailbox.clone();
    no_pw["password"] = json!(null);
    let (status, err) = ceo.call("PUT", &format!("{out}/mailbox"), Some(no_pw.clone())).await;
    assert_eq!((status, err["fields"]["password"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let saved = ceo.ok("PUT", &format!("{out}/mailbox"), Some(mailbox.clone())).await;
    assert_eq!((saved["has_password"].as_bool(), saved.get("password")), (Some(true), None));
    ceo.ok("PUT", &format!("{out}/mailbox"), Some(no_pw)).await; // kept for the same server and login
    assert_eq!(ceo.ok("POST", &format!("{out}/mailbox/test"), None).await["ok"], true);
    let sql = "SELECT imap_enc FROM companies WHERE id = $1";
    assert!(
        !raw_contains(&db, sql, company, "imap-pass-123").await && !raw_contains(&db, sql, company, "billing@").await
    );

    // --- Approve mode, with sending hours on an injected clock ----------------------------------------
    ceo.ok("POST", &format!("{out}/campaigns/{a_id}/status"), Some(json!({ "status": "active" }))).await;
    outreach::run_company(&state, &ctx, at(1, 23), true).await.unwrap();
    let a = ceo.ok("GET", &format!("{out}/campaigns/{a_id}"), None).await;
    for t in a["targets"].as_array().unwrap() {
        assert_eq!(parse(&t["next_at"]), at(2, 8), "23:00 is outside 8–20: tomorrow at 08:00 UAE time");
    }
    assert!(ceo.ok("GET", &format!("{out}/approvals"), None).await.as_array().unwrap().is_empty());
    // A company restored from a backup writes to nobody on its own until its automatic work is resumed.
    for paused in [true, false] {
        sqlx::query("UPDATE companies SET automation_paused = $2 WHERE id = $1")
            .bind(company)
            .bind(paused)
            .execute(&db)
            .await
            .unwrap();
        if paused {
            outreach::work_round(&state, at(2, 10)).await.unwrap();
            // Nor when a person checks the replies.
            let round = outreach::run_company(&state, &ctx, at(2, 10), true).await.unwrap();
            assert_eq!(round, json!({ "replies": 0, "calls": 0, "steps": 0 }));
            assert!(ceo.ok("GET", &format!("{out}/approvals"), None).await.as_array().unwrap().is_empty());
        }
    }
    outreach::run_company(&state, &ctx, at(2, 10), true).await.unwrap();
    let queue = ceo.ok("GET", &format!("{out}/approvals"), None).await;
    let queue = queue.as_array().unwrap();
    assert_eq!(queue.len(), 2, "{queue:?}");
    assert!(sent(&inbox).is_empty(), "nothing goes out before approval");
    let draft = |name: &str| queue.iter().find(|m| m["customer_name"] == name).unwrap().clone();
    // From here on approvals go out at once (the real clock may be outside 8–20).
    let mut anytime = collect.clone();
    (anytime["send_from"], anytime["send_until"]) = (json!(0), json!(24));
    ceo.ok("PUT", &format!("{out}/campaigns/{a_id}"), Some(anytime)).await;
    let oasis_draft = draft("Oasis Retail");
    let body = oasis_draft["body"].as_str().unwrap();
    assert!(
        body.contains("unsubscribe") && body.contains("AI assistant") && body.contains("الذكاء الاصطناعي"),
        "{body}"
    );
    let asked =
        seen.lock().unwrap().iter().map(Value::to_string).filter(|s| s.contains("business email")).collect::<Vec<_>>();
    assert!(asked.iter().all(|s| s.contains("INV-") && !s.contains("VIP secret note")), "facts only: {asked:?}");
    // Viewers cannot approve; accountants can, with edits; a second click is refused.
    let approve = |id: &Value| format!("{out}/messages/{}/approve", id.as_str().unwrap());
    assert_eq!(viewer.call("POST", &approve(&oasis_draft["id"]), Some(json!({}))).await.0, StatusCode::FORBIDDEN);
    let done = acct
        .ok("POST", &approve(&oasis_draft["id"]), Some(json!({ "subject": "Invoice reminder from Falcon Trading" })))
        .await;
    assert_eq!(done["status"], "sent");
    let (status, err) = acct.call("POST", &approve(&oasis_draft["id"]), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_decided")));
    ceo.ok("POST", &format!("{out}/messages/{}/skip", draft("Palm Foods")["id"].as_str().unwrap()), None).await;
    let mail = sent(&inbox);
    assert_eq!(mail.len(), 1);
    let (oasis_id, raw, text) = &mail[0];
    assert_eq!(header(raw, "Subject"), Some("Invoice reminder from Falcon Trading"));
    assert_eq!(header(raw, "Reply-To"), Some("billing@falcon.ae"), "replies reach the mailbox the assistant reads");
    assert!(oasis_id.ends_with("@books.test>") && text.contains("unsubscribe"), "{oasis_id}");
    let a = ceo.ok("GET", &format!("{out}/campaigns/{a_id}"), None).await;
    let target = |c: &Value, name: &str| {
        c["targets"].as_array().unwrap().iter().find(|t| t["customer_name"] == name).unwrap().clone()
    };
    let oasis = target(&a, "Oasis Retail");
    assert_eq!(
        (oasis["state"].as_str(), oasis["touches"].as_i64(), oasis["step"].as_i64()),
        (Some("contacted"), Some(1), Some(1))
    );
    assert_eq!(
        (target(&a, "Palm Foods")["state"].as_str(), target(&a, "Palm Foods")["touches"].as_i64()),
        (Some("pending"), Some(0))
    );

    // A promise with a date: the sequence waits until the day after, and a task reminds the team.
    mails.lock().unwrap().push(reply(
        "Omar <oasis@oasis.ae>",
        Some(oasis_id),
        oasis_id,
        "",
        &plain(&format!(
            "We will pay by {}, sorry for the delay.\n\nOn Mon, Falcon Trading wrote:\n> Dear customer",
            ahead(9)
        )),
    ));
    let round = outreach::run_company(&state, &ctx, at(2, 11), true).await.unwrap();
    assert_eq!(round["replies"], 1);
    let a = ceo.ok("GET", &format!("{out}/campaigns/{a_id}"), None).await;
    let oasis = target(&a, "Oasis Retail");
    assert_eq!((oasis["state"].as_str(), oasis["outcome"].as_str()), (Some("outcome"), Some("promised")));
    assert_eq!(oasis["promised_date"], ahead(9));
    assert_eq!(parse(&oasis["next_at"]), at(10, 9), "the day after the promise, 09:00 UAE time");
    let convo = ceo.ok("GET", &format!("{out}/targets/{}", oasis["id"].as_str().unwrap()), None).await;
    let incoming = convo["messages"].as_array().unwrap().iter().find(|m| m["direction"] == "in").unwrap().clone();
    assert_eq!(
        incoming["body"],
        format!("We will pay by {}, sorry for the delay.", ahead(9)),
        "quoted thread stripped"
    );
    let tasks = ceo.ok("GET", &format!("{base}/crm/tasks?scope=all"), None).await;
    let task =
        tasks.as_array().unwrap().iter().find(|t| t["title"] == "Check Oasis Retail's promised payment").unwrap();
    assert_eq!(task["due_date"], ahead(10));
    let timeline = ceo.ok("GET", &format!("{base}/customers/{}/timeline", cust("oasis")), None).await;
    let notes: Vec<&str> = timeline.as_array().unwrap().iter().filter_map(|e| e["text"].as_str()).collect();
    assert!(
        notes.iter().any(|n| n.starts_with("Outreach email sent")) && notes.iter().any(|n| n.contains("promised")),
        "{notes:?}"
    );
    // Read again: nothing new (UIDs are remembered, and a message is stored once).
    assert_eq!(outreach::run_company(&state, &ctx, at(2, 12), true).await.unwrap()["replies"], 0);

    // --- Auto mode on a deal: the email goes out by itself; the call step meets the calls stub -----------
    let deal = ceo
        .ok(
            "POST",
            &format!("{base}/crm/deals"),
            Some(json!({ "title": "Dune fit-out", "customer_id": cust("dune"), "value": "9000" })),
        )
        .await;
    let b = ceo
        .ok(
            "POST",
            &format!("{out}/campaigns"),
            Some(json!({ "name": "Meetings", "goal": "book_meeting", "mode": "auto", "max_touches": 3,
                         "steps": [{ "channel": "email", "delay_days": 0 }, { "channel": "call", "delay_days": 1 }] })),
        )
        .await;
    let b_id = b["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{out}/campaigns/{b_id}/targets"), Some(json!({ "deal_ids": [deal["id"]] }))).await;
    ceo.ok("POST", &format!("{out}/campaigns/{b_id}/status"), Some(json!({ "status": "active" }))).await;
    outreach::run_company(&state, &ctx, at(3, 10), true).await.unwrap();
    let dune_mail =
        sent(&inbox).into_iter().find(|(_, raw, _)| raw.contains("dune@dune.ae")).expect("sent without approval");
    // 19:00 is after calling hours (9–18 UAE): the call waits for the next morning.
    outreach::run_company(&state, &ctx, at(4, 19), true).await.unwrap();
    let b = ceo.ok("GET", &format!("{out}/campaigns/{b_id}"), None).await;
    assert_eq!(parse(&target(&b, "Dune Trading")["next_at"]), at(5, 9));
    outreach::run_company(&state, &ctx, at(5, 10), true).await.unwrap();
    let b = ceo.ok("GET", &format!("{out}/campaigns/{b_id}"), None).await;
    let dune = target(&b, "Dune Trading");
    assert_eq!(
        (dune["state"].as_str(), dune["last_error"].as_str()),
        (Some("contacted"), Some("calls_not_configured"))
    );
    let convo = ceo.ok("GET", &format!("{out}/targets/{}", dune["id"].as_str().unwrap()), None).await;
    let call = convo["messages"].as_array().unwrap().iter().find(|m| m["channel"] == "call").unwrap().clone();
    assert_eq!((call["status"].as_str(), call["error"].as_str()), (Some("failed"), Some("calls_not_configured")));
    // (the real calls module answers `calls_not_configured` while no telephony provider is set up)
    // A meeting: the deal moves on and a task is set for the day.
    mails.lock().unwrap().push(reply(
        "dune@dune.ae",
        Some(&dune_mail.0),
        &dune_mail.0,
        "",
        &plain(&format!("Happy to meet on {} at 11.", ahead(11))),
    ));
    outreach::run_company(&state, &ctx, at(5, 11), true).await.unwrap();
    let b = ceo.ok("GET", &format!("{out}/campaigns/{b_id}"), None).await;
    assert_eq!(
        (target(&b, "Dune Trading")["state"].as_str(), target(&b, "Dune Trading")["outcome"].as_str()),
        (Some("done"), Some("meeting"))
    );
    let moved = ceo.ok("GET", &format!("{base}/crm/deals/{}", deal["id"].as_str().unwrap()), None).await;
    assert_eq!(moved["stage"], "qualified", "lead → the next open stage");
    let tasks = ceo.ok("GET", &format!("{base}/crm/tasks?scope=all"), None).await;
    assert!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["title"] == "Meeting with Dune Trading" && t["due_date"] == ahead(11))
    );

    // --- Opt-out, bounce, auto-reply, escalation, threading and paid -------------------------------------
    let c = ceo
        .ok(
            "POST",
            &format!("{out}/campaigns"),
            Some(json!({ "name": "Collect all", "goal": "collect_overdue", "mode": "auto", "max_touches": 3,
                         "steps": [{ "channel": "email", "delay_days": 0 }, { "channel": "email", "delay_days": 3 }] })),
        )
        .await;
    let c_id = c["id"].as_str().unwrap().to_string();
    let ids: Vec<String> = ["coral", "sand", "ghost", "reef"].iter().map(|s| cust(s)).collect();
    ceo.ok("POST", &format!("{out}/campaigns/{c_id}/targets"), Some(json!({ "customer_ids": ids }))).await;
    ceo.ok("POST", &format!("{out}/campaigns/{c_id}/status"), Some(json!({ "status": "active" }))).await;
    outreach::run_company(&state, &ctx, at(6, 10), true).await.unwrap();
    let first = |addr: &str| sent(&inbox).into_iter().find(|(_, raw, _)| raw.contains(addr)).unwrap();
    let (coral_1, sand_1, ghost_1, reef_1) =
        (first("coral@coral.ae").0, first("sand@sand.ae").0, first("ghost@ghost.ae").0, first("reef@reef.ae").0);
    let stop = reply("sand@sand.ae", Some(&sand_1), &sand_1, "", &plain("Please unsubscribe me from these emails."));
    let own = header(std::str::from_utf8(&stop).unwrap(), "Message-ID").unwrap();
    // Interrupt processing at the contact write, then deliver the same reply through the mailbox.
    let mut gate = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar(
        "INSERT INTO outreach_contacts(company_id,customer_id) VALUES($1,$2::uuid) \
        ON CONFLICT(company_id,customer_id) DO UPDATE SET updated_at=now() RETURNING pg_backend_pid()",
    )
    .bind(company)
    .bind(cust("sand"))
    .fetch_one(&mut *gate)
    .await
    .unwrap();
    tokio::select! {
        _=common::wait_behind(&db,holder,1)=>{},
        _=outreach::handle_reply(&state,&ctx,&stop)=>panic!("contact was not locked"),
    }
    let processed: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM outreach_messages WHERE company_id=$1 AND message_id=$2)")
            .bind(company)
            .bind(own)
            .fetch_one(&db)
            .await
            .unwrap();
    gate.rollback().await.unwrap();
    assert!(!processed, "a retry needs to be able to apply the suppression");
    mails.lock().unwrap().extend([
        stop,
        reply("coral@coral.ae", Some(&coral_1), &coral_1, "Auto-Submitted: auto-replied\r\n", &plain("I am out of office.")),
        reply("reef@reef.ae", Some(&reef_1), &reef_1, "", &plain("The amount is wrong, I will forward this to our lawyer.")),
        format!(
            "From: MAILER-DAEMON@mx.ghost.ae\r\nTo: billing@falcon.ae\r\nSubject: Undelivered Mail Returned to Sender\r\n\
             Message-ID: <bounce-{run}@mx.ghost.ae>\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/report; report-type=delivery-status; boundary=\"b1\"\r\n\r\n\
             --b1\r\nContent-Type: text/plain\r\n\r\nThe mail system could not deliver your message.\r\n\
             --b1\r\nContent-Type: message/rfc822\r\n\r\nMessage-ID: {ghost_1}\r\nSubject: Reminder\r\n\r\nHello\r\n--b1--\r\n"
        )
        .into_bytes(),
    ]);
    outreach::run_company(&state, &ctx, at(6, 11), true).await.unwrap();
    let c = ceo.ok("GET", &format!("{out}/campaigns/{c_id}"), None).await;
    let state_of = |c: &Value, n: &str| {
        (target(c, n)["state"].as_str().map(String::from), target(c, n)["outcome"].as_str().map(String::from))
    };
    let s = |x: &str| Some(x.to_string());
    assert_eq!(state_of(&c, "Sand Studio"), (s("done"), s("opt_out")));
    assert_eq!(state_of(&c, "Ghost Co"), (s("done"), s("wrong_contact")));
    assert_eq!(state_of(&c, "Reef Marine"), (s("done"), s("escalate_to_human")));
    assert_eq!(state_of(&c, "Coral Cafe"), (s("contacted"), None), "an auto-reply changes nothing");
    let dnc = ceo.ok("GET", &format!("{out}/contacts/{}", cust("sand")), None).await;
    assert_eq!((dnc["do_not_contact"].as_bool(), dnc["email_opt_out"].as_bool()), (Some(true), Some(true)));
    let tasks = ceo.ok("GET", &format!("{base}/crm/tasks?scope=all"), None).await;
    let titles: Vec<&str> = tasks.as_array().unwrap().iter().filter_map(|t| t["title"].as_str()).collect();
    assert!(
        titles.contains(&"Find the right contact at Ghost Co") && titles.contains(&"Reply to Reef Marine in person"),
        "{titles:?}"
    );
    let escalated: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = 'outreach.escalated'")
            .bind(company)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(escalated, 1);
    // The second email continues the thread; the reply quotes it in References only (HTML).
    outreach::run_company(&state, &ctx, at(10, 10), true).await.unwrap();
    let coral_mails: Vec<_> = sent(&inbox).into_iter().filter(|(_, raw, _)| raw.contains("coral@coral.ae")).collect();
    assert_eq!(coral_mails.len(), 2, "only Coral is still in the sequence");
    let (coral_2, raw2, _) = &coral_mails[1];
    assert_eq!(
        (header(raw2, "In-Reply-To"), header(raw2, "References")),
        (Some(coral_1.as_str()), Some(coral_1.as_str()))
    );
    let html =
        "Content-Type: text/html; charset=utf-8\r\n\r\n<div>We <b>paid</b> both invoices this morning.</div>\r\n";
    mails.lock().unwrap().push(reply("coral@coral.ae", None, &format!("{coral_1} {coral_2}"), "", html));
    outreach::run_company(&state, &ctx, at(10, 11), true).await.unwrap();
    let c = ceo.ok("GET", &format!("{out}/campaigns/{c_id}"), None).await;
    assert_eq!(state_of(&c, "Coral Cafe"), (s("done"), s("paid")));
    assert_eq!((c["results"]["targets"].as_i64(), c["results"]["converted"].as_i64()), (Some(4), Some(1)));
    // The do-not-contact list holds in every campaign.
    let d = ceo
        .ok("POST", &format!("{out}/campaigns"), Some(json!({ "name": "Again", "goal": "re_engage", "mode": "auto" })))
        .await;
    let d_id = d["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{out}/campaigns/{d_id}/targets"), Some(json!({ "customer_ids": [cust("sand")] }))).await;
    ceo.ok("POST", &format!("{out}/campaigns/{d_id}/status"), Some(json!({ "status": "active" }))).await;
    let before = sent(&inbox).len();
    outreach::run_company(&state, &ctx, at(11, 10), true).await.unwrap();
    let d = ceo.ok("GET", &format!("{out}/campaigns/{d_id}"), None).await;
    assert_eq!(
        (target(&d, "Sand Studio")["state"].as_str(), target(&d, "Sand Studio")["last_error"].as_str()),
        (Some("done"), Some("do_not_contact"))
    );
    assert_eq!(sent(&inbox).len(), before);

    // --- Roles, tokens and the audit trail ---------------------------------------------------------------
    assert_eq!(acct.call("POST", &format!("{out}/campaigns"), Some(collect.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(viewer.call("POST", &format!("{out}/run"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(viewer.call("GET", &format!("{out}/campaigns"), None).await.0, StatusCode::OK);
    let token = ceo
        .ok(
            "POST",
            &format!("{base}/tokens"),
            Some(json!({ "name": "Bot", "scope": "write", "expires_days": 30, "company_ids": [cid] })),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(bearer(&app, &token, &format!("{out}/campaigns")).await, StatusCode::FORBIDDEN, "people only");
    let details: Vec<Value> =
        sqlx::query_scalar("SELECT details FROM audit_log WHERE company_id = $1 AND action = 'outreach.sent'")
            .bind(company)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(details.len(), 7, "seven emails went out");
    for d in &details {
        let mut keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        keys.retain(|k| *k != "via_token");
        assert_eq!(keys, ["campaign", "channel", "target"], "no content in the audit trail");
    }
    let mailbox_logs: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE company_id = $1 AND action = 'outreach.mailbox_updated'",
    )
    .bind(company)
    .fetch_all(&db)
    .await
    .unwrap();
    assert!(!mailbox_logs.is_empty() && mailbox_logs.iter().all(|d| d.get("host").is_none()), "no mail server either");

    // --- Encryption at rest -------------------------------------------------------------------------------
    for (sql, needle) in [
        ("SELECT data FROM outreach_campaigns WHERE company_id = $1", "Overdue December"),
        ("SELECT data FROM outreach_messages WHERE company_id = $1", format!("pay by {}", ahead(9)).as_str()),
        ("SELECT data FROM outreach_messages WHERE company_id = $1", "Invoice reminder from Falcon"),
        ("SELECT data FROM outreach_targets WHERE company_id = $1", ahead(9).as_str()),
    ] {
        assert!(!raw_contains(&db, sql, company, needle).await, "{sql} holds {needle} in clear");
    }

    // --- Another mailbox folder starts from its first message (already seen replies count once) -----------
    let cursor = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM outreach_mailbox_state WHERE company_id = $1")
            .bind(company)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    assert_eq!(cursor().await, 1);
    ceo.ok("PUT", &format!("{out}/mailbox"), Some(mailbox.clone())).await;
    assert_eq!(cursor().await, 1, "the same account and folder keep their place");
    let mut archive = mailbox.clone();
    archive["folder"] = json!("Archive");
    ceo.ok("PUT", &format!("{out}/mailbox"), Some(archive)).await;
    assert_eq!(cursor().await, 0);
    ceo.ok("PUT", &format!("{out}/mailbox"), Some(mailbox.clone())).await;
    assert_eq!(ceo.ok("POST", &format!("{out}/run"), None).await["replies"], 0, "read again, handled once");
    // A round releases its lease before answering (B166): "Check replies now" twice in a row is never `409 busy`.
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM job_leases WHERE key = $1")
        .bind(format!("outreach:{cid}"))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(held, 0, "the round left its lease behind");
    ceo.ok("POST", &format!("{out}/run"), None).await;
    // A poll that began before a folder change does not write the old folder's place back.
    slow_imap.store(1500, Ordering::SeqCst);
    let (mut runner, run_path) = (ceo.clone(), format!("{out}/run"));
    let run = tokio::spawn(async move { runner.ok("POST", &run_path, None).await });
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let mut archive = mailbox.clone();
    archive["folder"] = json!("Archive");
    ceo.ok("PUT", &format!("{out}/mailbox"), Some(archive)).await;
    run.await.unwrap();
    slow_imap.store(0, Ordering::SeqCst);
    assert_eq!(cursor().await, 0, "the old folder's place is not restored");
    ceo.ok("PUT", &format!("{out}/mailbox"), Some(mailbox.clone())).await;
    assert_eq!(ceo.ok("POST", &format!("{out}/run"), None).await["replies"], 0, "read again, handled once");

    // --- Stale drafts, pauses and the assistant switch --------------------------------------------------
    let mut fresh = std::collections::HashMap::new();
    for (i, name) in ["Lagoon Labs", "Mangrove Media"].iter().enumerate() {
        let slug = name.split(' ').next().unwrap().to_lowercase();
        let c = ceo
            .ok(
                "POST",
                &format!("{base}/customers"),
                Some(json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"),
                             "trn": format!("1007654329{i:03}03"), "email": format!("{slug}@{slug}.ae"),
                             "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
            )
            .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let d = ceo
            .ok(
                "POST",
                &format!("{base}/invoices"),
                Some(
                    json!({ "kind": "invoice", "customer_id": c, "issue_date": (today - Duration::days(60)).to_string(),
                             "issue_date_reason": "Issued 60 days ago for the reminder scenario",
                             "due_date": (today - Duration::days(30)).to_string(), "currency": "AED",
                             "payment_means": "30", "transaction_flags": "00000000",
                             "lines": [{ "description": "Design", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                         "unit_price": "500", "tax_category": "S" }] }),
                ),
            )
            .await;
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
        fresh.insert(slug, c);
    }
    let e = ceo
        .ok(
            "POST",
            &format!("{out}/campaigns"),
            Some(json!({ "name": "Checks", "goal": "collect_overdue", "mode": "approve", "max_touches": 5,
                         "send_from": 0, "send_until": 24,
                         "steps": [{ "channel": "email", "delay_days": 0 }, { "channel": "email", "delay_days": 3 }] })),
        )
        .await;
    let e_id = e["id"].as_str().unwrap().to_string();
    ceo.ok(
        "POST",
        &format!("{out}/campaigns/{e_id}/targets"),
        Some(json!({ "customer_ids": [fresh["lagoon"], fresh["mangrove"]] })),
    )
    .await;
    ceo.ok("POST", &format!("{out}/campaigns/{e_id}/status"), Some(json!({ "status": "active" }))).await;
    outreach::run_company(&state, &ctx, at(12, 10), true).await.unwrap();
    assert_eq!(drafts(&mut ceo, &out, &e_id).await.len(), 2);
    // Paused and resumed: still one draft per customer (two could both be approved and sent).
    for s in ["paused", "active"] {
        ceo.ok("POST", &format!("{out}/campaigns/{e_id}/status"), Some(json!({ "status": s }))).await;
    }
    outreach::run_company(&state, &ctx, at(12, 11), true).await.unwrap();
    let queue = drafts(&mut ceo, &out, &e_id).await;
    assert_eq!(queue.len(), 2, "{queue:?}");
    let lagoon_draft = queue.iter().find(|m| m["customer_name"] == "Lagoon Labs").unwrap().clone();
    let mangrove_draft = queue.iter().find(|m| m["customer_name"] == "Mangrove Media").unwrap().clone();
    // The address changed after drafting: nothing goes to the old one; the next round drafts for the new.
    let lagoon_path = format!("{base}/customers/{}", fresh["lagoon"]);
    let mut lagoon = ceo.ok("GET", &lagoon_path, None).await;
    lagoon["email"] = json!("accounts@lagoon.ae");
    ceo.ok("PUT", &lagoon_path, Some(lagoon)).await;
    let (status, err) = acct.call("POST", &approve(&lagoon_draft["id"]), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("draft_outdated")));
    assert!(!sent(&inbox).iter().any(|(_, raw, _)| raw.contains("lagoon@lagoon.ae")));
    outreach::run_company(&state, &ctx, at(12, 12), true).await.unwrap();
    let again = drafts(&mut ceo, &out, &e_id).await.into_iter().find(|m| m["customer_name"] == "Lagoon Labs").unwrap();
    assert_eq!(again["to"], "accounts@lagoon.ae");
    assert_eq!(acct.ok("POST", &approve(&again["id"]), Some(json!({}))).await["status"], "sent");
    let to_lagoon = || sent(&inbox).iter().filter(|(_, raw, _)| raw.contains("accounts@lagoon.ae")).count();
    assert_eq!(to_lagoon(), 1);
    // A draft of an earlier step (the customer has moved on) is refused.
    let old = Uuid::parse_str(lagoon_draft["id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE outreach_messages SET status = 'draft' WHERE id = $1").bind(old).execute(&db).await.unwrap();
    let (status, err) = acct.call("POST", &approve(&lagoon_draft["id"]), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("draft_outdated")));
    assert_eq!(to_lagoon(), 1);

    // The assistant off: approvals wait, and a round reads replies but drafts and sends nothing.
    let lagoon_target = Uuid::parse_str(again["target_id"].as_str().unwrap()).unwrap();
    let due_now = async || {
        sqlx::query("UPDATE outreach_targets SET next_at = now() - interval '1 minute' WHERE id = $1")
            .bind(lagoon_target)
            .execute(&db)
            .await
            .unwrap();
    };
    due_now().await;
    ceo.ok("PUT", &agent, Some(json!({ "enabled": false }))).await;
    let (status, err) = acct.call("POST", &approve(&mangrove_draft["id"]), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("agent_disabled")));
    let before = sent(&inbox).len();
    assert_eq!(ceo.ok("POST", &format!("{out}/run"), None).await["steps"], 0);
    assert_eq!((sent(&inbox).len(), drafts(&mut ceo, &out, &e_id).await.len()), (before, 1));
    ceo.ok("PUT", &agent, Some(json!({ "enabled": true, "consent": true }))).await;
    let ctx = outreach::agent_ctx(&state, company).await.unwrap();
    assert_eq!(acct.ok("POST", &approve(&mangrove_draft["id"]), Some(json!({}))).await["status"], "sent");

    // A crash mid-send (`sending`): it is never sent again, and the customer moves on.
    outreach::run_company(&state, &ctx, at(13, 10), true).await.unwrap();
    let step2 = drafts(&mut ceo, &out, &e_id).await.into_iter().find(|m| m["customer_name"] == "Lagoon Labs").unwrap();
    let step2_id = Uuid::parse_str(step2["id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE outreach_messages SET status = 'sending' WHERE id = $1")
        .bind(step2_id)
        .execute(&db)
        .await
        .unwrap();
    due_now().await;
    outreach::run_company(&state, &ctx, at(13, 11), true).await.unwrap();
    assert_eq!(to_lagoon(), 1);
    let convo = ceo.ok("GET", &format!("{out}/targets/{lagoon_target}"), None).await;
    let m = convo["messages"].as_array().unwrap().iter().find(|m| m["id"] == step2["id"]).unwrap().clone();
    assert_eq!((m["status"].as_str(), m["error"].as_str()), (Some("sent"), Some("unconfirmed")));
    assert_eq!((convo["touches"].as_i64(), convo["state"].as_str()), (Some(2), Some("contacted")));

    // --- Switching off revokes the grant and rotates the key; the data stays readable -------------------
    let version = async || -> i32 {
        sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1")
            .bind(company)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let grants = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM agent_grants WHERE company_id = $1")
            .bind(company)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let v = version().await;
    let off = ceo.ok("PUT", &agent, Some(json!({ "enabled": false }))).await;
    assert_eq!((off["enabled"].as_bool(), grants().await, version().await), (Some(false), 0, v + 1));
    assert!(outreach::agent_ctx(&state, company).await.is_err());
    let a = ceo.ok("GET", &format!("{out}/campaigns/{a_id}"), None).await;
    assert_eq!(a["name"], "Overdue December", "re-encrypted with the new key");
    let convo =
        ceo.ok("GET", &format!("{out}/targets/{}", target(&a, "Oasis Retail")["id"].as_str().unwrap()), None).await;
    assert!(convo["messages"].as_array().unwrap().len() >= 2);
    assert_eq!(ceo.ok("GET", &format!("{out}/mailbox"), None).await["host"], "127.0.0.1");

    // AI off switches the assistant off too.
    ceo.ok("PUT", &agent, Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": false }))).await;
    assert_eq!(ceo.ok("GET", &agent, None).await["enabled"], false);
    assert!(outreach::agent_ctx(&state, company).await.is_err());

    // A replaced AGENT_KEY revokes the grants at start-up; the key rotates at the next admin visit.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &agent, Some(json!({ "enabled": true, "consent": true }))).await;
    assert!(outreach::agent_ctx(&state, company).await.is_ok());
    let mut replaced = cfg.clone();
    replaced.agent = AgentConfig { key: Some(zeroize::Zeroizing::new([6u8; 32])) };
    let restarted = AppState::new(db.clone(), replaced);
    assert!(outreach::revoke_stale(&restarted).await.unwrap() >= 1);
    assert_eq!(grants().await, 0);
    assert!(
        outreach::agent_ctx(&state, company).await.is_err() && outreach::agent_ctx(&restarted, company).await.is_err()
    );
    assert_eq!(ceo.ok("GET", &agent, None).await["enabled"], false);
    let v = version().await;
    let rotated = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!((rotated["rotated"].as_bool(), version().await), (Some(true), v + 1));
}

/// Drafts and reads replies with a real model; nothing is sent.
///
/// ```sh
/// LIVE_PROVIDER=anthropic LIVE_KEY=… DATABASE_URL_TEST=… cargo test --test outreach -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "calls a real AI provider: set LIVE_PROVIDER and LIVE_KEY"]
async fn live_draft_and_classify() {
    let (Ok(url), Ok(provider), Ok(key)) =
        (std::env::var("DATABASE_URL_TEST"), std::env::var("LIVE_PROVIDER"), std::env::var("LIVE_KEY"))
    else {
        eprintln!("DATABASE_URL_TEST, LIVE_PROVIDER and LIVE_KEY are required");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = "https://api.anthropic.com".into();
    cfg.ai_openai_url = "https://api.openai.com".into();
    cfg.ai_xai_url = "https://api.x.ai".into();
    cfg.ai_google_url = "https://generativelanguage.googleapis.com".into();
    cfg.agent = AgentConfig { key: Some(zeroize::Zeroizing::new([5u8; 32])) };
    let state = AppState::new(db.clone(), cfg);
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("out-live-{run}@falcon.ae"), PW).await;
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
    let mut ai = json!({ "provider": provider, "api_key": key, "consent": true });
    if let Ok(model) = std::env::var("LIVE_MODEL") {
        ai["model"] = json!(model);
    }
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &format!("{base}/ai"), Some(ai)).await;
    ceo.ok("PUT", &format!("{base}/outreach/agent"), Some(json!({ "enabled": true, "consent": true }))).await;
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "email": "accounts@oasis.example", "notes": "VIP secret note",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ctx = outreach::agent_ctx(&state, Uuid::parse_str(&cid).unwrap()).await.unwrap();
    let c = fiscenvo::customers::load(&db, &ctx, Uuid::parse_str(&customer).unwrap()).await.unwrap();
    let campaign = outreach::CampaignData { name: "Live".into(), ..Default::default() };
    let facts = json!({ "customer": { "name": "Oasis Retail" }, "today": "2026-12-11",
                        "open_invoices": [{ "number": "INV-2026-0042", "due_date": "2026-11-10", "currency": "AED",
                                            "amount_due": "2100.00", "overdue": true,
                                            "payment_link": "https://pay.example/inv-42" }] });
    let (subject, body) = outreach::draft(&state, &ctx, &campaign, &c, &facts).await.unwrap();
    println!("SUBJECT: {subject}\n{body}");
    assert!(body.contains("INV-2026-0042") && body.contains("2,100") || body.contains("2100"), "{body}");
    assert!(!body.contains("VIP secret note"));
    for (text, want) in [
        ("Sorry for the delay, we will transfer the full amount by 2026-12-20.", "promised"),
        ("Please remove me from your mailing list.", "opt_out"),
        ("We already paid this last week, see the attached remittance.", "paid"),
        ("Could we meet next Tuesday at 10 to discuss a new order?", "meeting"),
    ] {
        let v = outreach::classify(&state, &ctx, &campaign, text).await.unwrap();
        println!("{text} → {v}");
        assert_eq!(v["outcome"], want, "{text}");
    }
}
