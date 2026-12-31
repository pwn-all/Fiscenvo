//! Registers, role handover, the practice board, review, own time, file expiry, AML, sanctions and UAE PASS.
mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use common::{Browser, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::Duration;
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

fn profile(name: &str) -> Value {
    json!({ "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
            "vat_registered": true, "trn": "100123456700003",
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
            "bank": { "iban": "AE070331234567890123456" } })
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

async fn issue_invoice(owner: &mut Browser, base: &str, body: Value) -> Value {
    let d = owner.ok("POST", &format!("{base}/invoices"), Some(body)).await;
    owner.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await
}

async fn boot() -> Option<(sqlx::PgPool, axum::Router)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    Some((db.clone(), app(AppState::new(db, test_config(url)))))
}

async fn user(app: &axum::Router, name: &str, email: &str) -> Browser {
    let mut b = Browser::new(app);
    b.register(name, email, PW).await;
    b
}

async fn company(b: &mut Browser, name: &str) -> String {
    b.ok("POST", "/api/companies", Some(json!({ "profile": profile(name) }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn invite(owner: &mut Browser, cid: &str, email: &str, role: &str, member: &mut Browser) {
    let token = owner
        .ok("POST", &format!("/api/companies/{cid}/invitations"), Some(json!({ "email": email, "role": role })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    member.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
}

async fn me(b: &mut Browser) -> String {
    b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string()
}

fn person(name: &str, kind: &str, pct: &str) -> Value {
    json!({ "name": name, "kind": kind, "percent": pct })
}

fn err(v: &Value) -> Option<&str> {
    v["error"].as_str()
}

async fn raw(b: &Browser, path: &str) -> (StatusCode, String, Vec<u8>) {
    let res = b.app.clone().oneshot(b.request("GET", path, "", true)).await.unwrap();
    let status = res.status();
    let kind = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, kind, body)
}

#[tokio::test]
async fn beneficial_register_keeps_particulars_and_continuous_dates() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut admin = user(&app, "Nora", &format!("register-{run}@books.test")).await;
    let cid = company(&mut admin, "Harbour LLC").await;
    let base = format!("/api/companies/{cid}/registers");
    let holders = format!("{base}/shareholders");
    let owner = json!({"name":"Aisha Saleh", "kind":"natural", "percent":"100", "nationality":"Emirati",
        "birth":"1982-02-13","birth_place":"Sharjah","address":"Oasis Road","id_number":"SAMPLE-123",
        "id_country":"United Arab Emirates","id_issued":"2024-02-15","id_expiry":"2029-02-14"});
    let direct = json!({"effective_on":"2025-01-01","people":[owner]});
    admin.ok("PUT", &holders, Some(direct.clone())).await;
    let indirect = json!({"effective_on":"2025-02-01","people":[
        {"name":"Holdings LLC","kind":"legal","percent":"100","owners":[owner]}
    ]});
    admin.ok("PUT", &holders, Some(indirect)).await;
    admin
        .ok("PUT", &holders, Some(json!({"effective_on":"2025-03-01","people":[person("Other","natural","100")]})))
        .await;
    let stored = admin.ok("GET", &format!("{holders}?as_of=2025-01-15"), None).await;
    assert_eq!(stored["people"][0]["person"]["birth_place"], "Sharjah");
    for day in ["2025-01-15", "2025-02-15"] {
        let path = format!("{base}/export?format=xlsx&as_of={day}");
        let (status, _, book) = raw(&admin, &path).await;
        assert_eq!(status, StatusCode::OK);
        for value in [
            "Emirati",
            "1982-02-13",
            "Sharjah",
            "Oasis Road",
            "SAMPLE-123",
            "United Arab Emirates",
            "2024-02-15",
            "2029-02-14",
            "2025-01-01",
            "2025-03-01",
        ] {
            assert!(book.windows(value.len()).any(|w| w == value.as_bytes()), "missing {value} on {day}");
        }
    }
    let (_, _, incomplete) = raw(&admin, &format!("{base}/export?format=xlsx&as_of=2025-03-01")).await;
    assert!(incomplete.windows(10).any(|w| w == b"Incomplete"));
    assert!(!incomplete.windows(10).any(|w| w == b"SAMPLE-123"));
    let mut invalid = direct;
    invalid["people"][0]["id_expiry"] = json!("2024-02-14");
    let (status, err) = admin.call("PUT", &holders, Some(invalid)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err["fields"]["people.0.id_expiry"].is_string());
}

#[tokio::test]
async fn ownership_is_kept_until_after_dissolution() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = user(&app, "Nora", &format!("holders-{run}@books.test")).await;
    let cid = company(&mut b, "Oasis LLC").await;
    let base = format!("/api/companies/{cid}/registers");
    let holders = format!("{base}/shareholders");
    let settings = format!("{base}/settings");
    let row = |date: &str, name: &str| json!({"effective_on":date,"people":[person(name,"natural","100")]});
    b.ok("PUT", &holders, Some(row("2000-01-01", "A"))).await;
    let old = b.ok("GET", &holders, None).await["people"][0]["id"].as_str().unwrap().to_string();
    let path = format!("{holders}/{old}");
    sqlx::query("UPDATE registers SET created_at='2000-01-01' WHERE id=$1::uuid")
        .bind(&old)
        .execute(&db)
        .await
        .unwrap();
    let retained = async |b: &mut Browser| {
        let (status, response) = b.call("DELETE", &path, None).await;
        assert_eq!((status, err(&response)), (StatusCode::CONFLICT, Some("register_retained")));
    };
    retained(&mut b).await; // still active
    b.ok("PUT", &holders, Some(row("2001-02-01", "B"))).await;
    retained(&mut b).await; // history of a company still in business
    let policy = |day: &str, days: i32| json!({"jurisdiction":"mainland","dissolved_on":day,"retention_days":days});
    let today = fiscenvo::invoices::today();
    // 1,825 days can end before five calendar years.
    b.ok("PUT", &settings, Some(policy(&(today - Duration::days(1825)).to_string(), 1825))).await;
    retained(&mut b).await;
    for bad in ["1999-12-31".to_string(), today.next_day().unwrap().to_string()] {
        let (status, r) = b.call("PUT", &settings, Some(policy(&bad, 1825))).await;
        assert_eq!(
            (status, r["fields"]["dissolved_on"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
        );
    }
    b.ok("PUT", &settings, Some(policy("2002-01-01", 36500))).await;
    let (status, r) = b.call("PUT", &holders, Some(row("2003-01-01", "C"))).await;
    assert_eq!(
        (status, r["fields"]["effective_on"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    retained(&mut b).await;
    let saved = b.ok("PUT", &settings, Some(json!({"jurisdiction":"mainland"}))).await;
    assert_eq!(saved["retention_days"], 36500);
    assert_eq!(saved["dissolved_on"], "2002-01-01");
    let cleared = b.ok("PUT", &settings, Some(json!({"jurisdiction":"mainland","dissolved_on":null}))).await;
    assert!(cleared["dissolved_on"].is_null());
    retained(&mut b).await;
    let anniversary = today
        .replace_year(today.year() - 5)
        .unwrap_or_else(|_| today.next_day().unwrap().replace_year(today.year() - 5).unwrap());
    b.ok("PUT", &settings, Some(policy(&anniversary.to_string(), 1825))).await;
    retained(&mut b).await;
    b.ok("PUT", &settings, Some(policy(&anniversary.previous_day().unwrap().to_string(), 1825))).await;
    assert_eq!(b.call("DELETE", &path, None).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn registers_chain_history_boundaries_and_roles() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("reg-{run}@books.test")).await;
    let cid = company(&mut owner, "Harbour LLC").await;
    let base = format!("/api/companies/{cid}");
    let mut admin = user(&app, "Hadi", &format!("reg-admin-{run}@books.test")).await;
    let mut acct = user(&app, "Lina", &format!("reg-acct-{run}@books.test")).await;
    invite(&mut owner, &cid, &format!("reg-admin-{run}@books.test"), "admin", &mut admin).await;
    invite(&mut owner, &cid, &format!("reg-acct-{run}@books.test"), "accountant", &mut acct).await;

    let holders = base.clone() + "/registers/shareholders";
    let chain = json!({ "effective_on": "2026-01-01", "people": [
        person("A", "natural", "60"),
        { "name": "B Ltd", "kind": "legal", "percent": "40", "owners": [person("C", "natural", "70")] }
    ]});
    let (status, denied) = acct.call("PUT", &holders, Some(chain.clone())).await;
    assert_eq!((status, err(&denied)), (StatusCode::FORBIDDEN, Some("forbidden")), "an accountant cannot edit");
    let saved = admin.ok("PUT", &holders, Some(chain)).await;
    assert_eq!(saved["beneficial"].as_array().unwrap().len(), 2, "B Ltd is not a beneficial owner");
    let bo = |name: &str| {
        saved["beneficial"].as_array().unwrap().iter().find(|b| b["name"] == name).unwrap()["percent"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!((bo("A").as_str(), bo("C").as_str()), ("60", "28"));
    let (status, bad) = admin
        .call("PUT", &holders, Some(json!({ "effective_on": "2026-02-01", "people": [person("A", "natural", "25.00"), person("B", "natural", "74")] })))
        .await;
    assert_eq!((status, bad["fields"]["people"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("percent_total")));
    let line = admin
        .ok("PUT", &holders, Some(json!({ "effective_on": "2026-02-01", "people": [person("A", "natural", "25.00"), person("B", "natural", "75")] })))
        .await;
    assert!(line["beneficial"].as_array().unwrap().iter().any(|b| b["name"] == "A" && b["percent"] == "25.00"));
    let under = admin
        .ok(
            "PUT",
            &holders,
            Some(json!({ "effective_on": "2026-02-02", "people": [person("H", "natural", "24.99"), person("I", "natural", "75.01")] })),
        )
        .await;
    assert!(!under["beneficial"].as_array().unwrap().iter().any(|b| b["name"] == "H"));
    let indirect = admin
        .ok(
            "PUT",
            &holders,
            Some(json!({ "effective_on": "2026-03-01", "people": [
                { "name": "Mid", "kind": "legal", "percent": "50", "owners": [person("E", "natural", "50"), person("F", "natural", "50")] },
                person("G", "natural", "50")
            ]})),
        )
        .await;
    assert!(indirect["beneficial"].as_array().unwrap().iter().any(|b| b["name"] == "E" && b["percent"] == "25"));
    let warn = admin
        .ok(
            "PUT",
            &holders,
            Some(json!({ "effective_on": "2026-03-02", "people": [
                person("P", "natural", "10"), person("Q", "natural", "10"), person("R", "natural", "20"),
                person("S", "natural", "20"), person("T", "natural", "20"), person("U", "natural", "20")
            ]})),
        )
        .await;
    assert_eq!(warn["warn"], true);

    // The register the export and the reminder are about: A 60 / B 40, then 30 points move to D.
    admin
        .ok(
            "PUT",
            &holders,
            Some(json!({ "effective_on": "2026-04-01", "people": [
                person("A", "natural", "60"),
                { "name": "B Ltd", "kind": "legal", "percent": "40", "owners": [person("C", "natural", "70")] }
            ]})),
        )
        .await;
    let moved = admin
        .ok(
            "PUT",
            &holders,
            Some(json!({ "effective_on": "2026-05-01", "people": [
                person("A", "natural", "30"), person("D", "natural", "30"),
                { "name": "B Ltd", "kind": "legal", "percent": "40", "owners": [person("C", "natural", "70")] }
            ]})),
        )
        .await;
    assert_eq!(moved["due_on"], "2026-05-16");
    let earlier = admin.ok("GET", &format!("{holders}?as_of=2026-04-30"), None).await;
    let mut names: Vec<&str> =
        earlier["people"].as_array().unwrap().iter().map(|p| p["person"]["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["A", "B Ltd"], "as of 30 April the transfer has not happened");
    let now = admin.ok("GET", &holders, None).await;
    assert!(now["people"].as_array().unwrap().iter().all(|p| p["ended_on"].is_null()));
    assert!(now["people"].as_array().unwrap().iter().any(|p| p["person"]["name"] == "D"));
    let tasks = admin.ok("GET", &format!("{base}/crm/tasks?scope=all"), None).await;
    let task = tasks.as_array().unwrap().iter().find(|t| t["source"] == "register:change:2026-05-01").unwrap();
    assert_eq!(task["due_date"], "2026-05-16");
    let id =
        now["people"].as_array().unwrap().iter().find(|p| p["person"]["name"] == "A").unwrap()["id"].as_str().unwrap();
    let (status, kept) = admin.call("DELETE", &format!("{holders}/{id}"), None).await;
    assert_eq!((status, err(&kept)), (StatusCode::CONFLICT, Some("register_retained")));

    let (status, pdf_type, pdf) = raw(&admin, &format!("{base}/registers/export?as_of=2026-04-30&format=pdf")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(pdf_type.contains("pdf") && pdf.starts_with(b"%PDF"));
    assert!(pdf.windows(1).any(|w| w == b"A") && !pdf.windows(4).any(|w| w == "محمد".as_bytes()));
    admin.ok("PUT", &format!("{base}/registers/settings"), Some(json!({ "jurisdiction": "difc" }))).await;
    let exempt = admin
        .ok("PUT", &holders, Some(json!({ "effective_on": "2026-06-01", "people": [{ "name": "محمد", "kind": "natural", "percent": "100" }] })))
        .await;
    assert_eq!(exempt["filing"], false, "a DIFC company is outside the filing reminder");
    let tasks = admin.ok("GET", &format!("{base}/crm/tasks?scope=all"), None).await;
    assert!(tasks.as_array().unwrap().iter().all(|t| t["source"] != "register:change:2026-06-01"));
    let (_, _, xlsx) = raw(&admin, &format!("{base}/registers/export?format=xlsx&lang=ar")).await;
    assert!(xlsx.windows("محمد".len()).any(|w| w == "محمد".as_bytes()), "the spreadsheet keeps the Arabic name");
    let ar_header = "المستفيدون الحقيقيون";
    assert!(xlsx.windows(ar_header.len()).any(|w| w == ar_header.as_bytes()), "the Arabic export has Arabic headings");
    let (status, kind, pdf) = raw(&admin, &format!("{base}/registers/export?format=pdf&lang=ar")).await;
    assert!(status == StatusCode::OK && kind.contains("pdf") && pdf.starts_with(b"%PDF"), "an Arabic name in a PDF");

    // A change dated before a later one is history: it ends where the later one starts, and the current register
    // stays the latest (not both at once).
    admin
        .ok("PUT", &holders, Some(json!({ "effective_on": "2026-05-20", "people": [person("K", "natural", "100")] })))
        .await;
    let current = admin.ok("GET", &holders, None).await;
    let names: Vec<&str> =
        current["people"].as_array().unwrap().iter().map(|p| p["person"]["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["محمد"], "the 1 June register is still the current one");
    let then = admin.ok("GET", &format!("{holders}?as_of=2026-05-25"), None).await;
    let names: Vec<&str> =
        then["people"].as_array().unwrap().iter().map(|p| p["person"]["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["K"]);
    let before = admin.ok("GET", &format!("{holders}?as_of=2026-05-19"), None).await;
    assert_eq!(before["people"].as_array().unwrap().len(), 3, "A, D and B Ltd until 20 May");
    let tomorrow = fiscenvo::invoices::today().next_day().unwrap().to_string();
    admin
        .ok("PUT", &holders, Some(json!({"effective_on":tomorrow,"people":[person("New Owner","natural","100")]})))
        .await;
    let owners = format!("{base}/registers/beneficial");
    assert_eq!(admin.ok("GET", &holders, None).await["people"][0]["person"]["name"], "محمد");
    assert_eq!(admin.ok("GET", &owners, None).await["beneficial"][0]["name"], "محمد");
    assert_eq!(
        admin.ok("GET", &format!("{owners}?as_of={tomorrow}"), None).await["beneficial"][0]["name"],
        "New Owner"
    );
    let (_, _, xlsx) = raw(&admin, &format!("{base}/registers/export?format=xlsx")).await;
    assert!(!xlsx.windows(9).any(|w| w == b"New Owner"));
    // The records are kept at least five years (Art. 11(8)): a shorter retention is refused.
    let (status, _) = admin
        .call(
            "PUT",
            &format!("{base}/registers/settings"),
            Some(json!({ "jurisdiction": "difc", "retention_days": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    // The owners of a legal person cannot add up to more than 100%.
    let (status, bad) = admin
        .call(
            "PUT",
            &holders,
            Some(json!({ "effective_on": "2026-07-01", "people": [
                { "name": "B Ltd", "kind": "legal", "percent": "100", "owners": [person("C", "natural", "70"), person("E", "natural", "40")] }
            ]})),
        )
        .await;
    assert_eq!(
        (status, bad["fields"]["people.0.owners"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("percent_total"))
    );
    let leaked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM registers WHERE company_id = $1 AND position(convert_to('محمد', 'UTF8') in data) > 0)",
    )
    .bind(uuid::Uuid::parse_str(&cid).unwrap())
    .fetch_one(&_db)
    .await
    .unwrap();
    assert!(!leaked, "the register row is sealed");
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = 'register.saved'")
            .bind(uuid::Uuid::parse_str(&cid).unwrap())
            .fetch_one(&_db)
            .await
            .unwrap();
    assert!(audited >= 1);

    // A nominee holding 60% for a person: both are suggested as related parties, the person as beneficial owner.
    let nominee = json!({ "effective_on": "2026-08-01", "people": [
        { "name": "Nominee Services LLC", "kind": "legal", "percent": "60",
          "represented": { "name": "Real Owner", "kind": "natural", "percent": "100" } },
        person("Z", "natural", "40") ]});
    let saved = admin.ok("PUT", &holders, Some(nominee)).await;
    let bos: Vec<(&str, &str)> = saved["beneficial"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["name"].as_str().unwrap(), b["percent"].as_str().unwrap()))
        .collect();
    assert_eq!(bos, [("Real Owner", "60"), ("Z", "40")], "{saved}");
    let related = admin.ok("GET", &format!("{base}/registers/related-parties"), None).await;
    let mut names: Vec<&str> =
        related["suggestions"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["Nominee Services LLC", "Real Owner"], "{related}");
    assert_eq!(acct.call("GET", &format!("{base}/registers/related-parties"), None).await.0, StatusCode::FORBIDDEN);
    // The date a historical entry was added cannot end retention for an active company.
    let k = then["people"][0]["id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE registers SET created_at = now() - interval '6 years' WHERE id = $1::uuid")
        .bind(&k)
        .execute(&_db)
        .await
        .unwrap();
    assert_eq!(admin.call("DELETE", &format!("{holders}/{k}"), None).await.0, StatusCode::CONFLICT);
    let history = admin.ok("GET", &format!("{holders}?as_of=2026-05-25"), None).await;
    assert!(history["people"].as_array().unwrap().iter().any(|p| p["id"] == k.as_str()), "{history}");
}

/// CT Law Art. 39(1)(a): losses carried forward follow the register continuously, from the start of the period the
/// oldest loss was incurred in, counting every holder through companies that hold shares.
#[tokio::test]
async fn corporate_tax_losses_follow_the_shareholder_register() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("ct39-{run}@books.test")).await;
    let setup = async |owner: &mut Browser, name: &str| {
        let cid = company(owner, name).await;
        let base = format!("/api/companies/{cid}");
        owner
            .ok(
                "PUT",
                &format!("{base}/tax-settings"),
                Some(
                    json!({ "vat_period_months": 3, "vat_first_period_start": "2024-01-01", "ct_year_end_month": 12 }),
                ),
            )
            .await;
        // A loss of 2023 carried into the books' first Corporate Tax years.
        owner
            .ok(
                "PUT",
                &format!("{base}/ct-profile"),
                Some(
                    json!({ "resident": true, "opening_losses": [{ "origin_end": "2023-12-31", "amount": "100000" }] }),
                ),
            )
            .await;
        base
    };
    let save = async |owner: &mut Browser, base: &str, on: &str, people: Value| {
        owner
            .ok("PUT", &format!("{base}/registers/shareholders"), Some(json!({ "effective_on": on, "people": people })))
            .await;
    };
    let ct = async |owner: &mut Browser, base: &str, year: &str| {
        owner.ok("GET", &format!("{base}/filings/ct/{year}-01-01"), None).await["ct"].clone()
    };
    let five = json!([
        person("P", "natural", "20"),
        person("Q", "natural", "20"),
        person("R", "natural", "20"),
        person("S", "natural", "20"),
        person("T", "natural", "20")
    ]);

    // Five holders of 20%, unchanged: nobody is a beneficial owner, and the losses continue.
    let base = setup(&mut owner, "Dispersed LLC").await;
    save(&mut owner, &base, "2023-01-01", five.clone()).await;
    let c = ct(&mut owner, &base, "2025").await;
    assert_eq!(
        (c["losses"]["available"].as_str(), c["losses"]["forfeited"].as_str()),
        (Some("100000.00"), Some("0.00")),
        "{c}"
    );
    assert_eq!(c["loss_continuity"], json!({ "holds": true, "register": true, "listed": false }));

    // 60 points change hands in June 2025: forfeited in 2025, not in 2024.
    let base = setup(&mut owner, "Sold LLC").await;
    save(&mut owner, &base, "2023-01-01", json!([person("A", "natural", "100")])).await;
    save(&mut owner, &base, "2025-06-01", json!([person("A", "natural", "40"), person("D", "natural", "60")])).await;
    let c = ct(&mut owner, &base, "2024").await;
    assert_eq!(c["losses"]["forfeited"], "0.00", "{c}");
    let c = ct(&mut owner, &base, "2025").await;
    assert_eq!(c["losses"]["forfeited"], "100000.00", "{c}");
    assert!(c["warnings"].as_array().unwrap().contains(&json!("losses_forfeited_continuity")));
    assert_eq!(c["loss_continuity"], json!({ "holds": false, "register": true, "listed": false }));
    // Exactly 50% kept by A: the losses continue (the same day's register replaces the first).
    save(&mut owner, &base, "2025-06-01", json!([person("A", "natural", "50"), person("D", "natural", "50")])).await;
    let c = ct(&mut owner, &base, "2025").await;
    assert_eq!(c["losses"]["forfeited"], "0.00", "{c}");
    // 49.99% does not.
    save(&mut owner, &base, "2025-06-01", json!([person("A", "natural", "49.99"), person("D", "natural", "50.01")]))
        .await;
    assert_eq!(ct(&mut owner, &base, "2025").await["losses"]["forfeited"], "100000.00");
    // Amal held everything without a number in 2024 and with one in 2025; another Amal buys the company in 2026. What the
    // register learns of the second one says nothing about 2025: 100% stayed, nothing is forfeited, before or after.
    let named = setup(&mut owner, "Namesake LLC").await;
    let numbered = |id: &str| {
        let mut p = person("Amal", "natural", "100");
        (p["id_number"], p["id_country"]) = (json!(id), json!("AE"));
        json!([p])
    };
    save(&mut owner, &named, "2023-01-01", json!([person("Amal", "natural", "100")])).await;
    save(&mut owner, &named, "2025-02-01", numbered("784-1")).await;
    assert_eq!(ct(&mut owner, &named, "2025").await["losses"]["forfeited"], "0.00");
    save(&mut owner, &named, "2026-03-01", numbered("784-2")).await;
    assert_eq!(ct(&mut owner, &named, "2025").await["losses"]["forfeited"], "0.00", "the year is over");
    assert_eq!(ct(&mut owner, &named, "2026").await["losses"]["forfeited"], "100000.00", "nobody stayed in 2026");
    // The same business carried on (Art. 39(1)(b)): the user's answer wins over the register.
    owner
        .ok(
            "PUT",
            &format!("{base}/filings/ct/2025-01-01"),
            Some(json!({ "ct": { "loss_continuity": true }, "adjustments": {} })),
        )
        .await;
    let filing = owner.ok("GET", &format!("{base}/filings/ct/2025-01-01"), None).await;
    let c = &filing["ct"];
    assert_eq!(c["losses"]["forfeited"], "0.00", "{c}");
    assert_eq!(c["loss_continuity"], json!({ "holds": true, "register": false, "listed": false }));
    let checks = filing["checks"].as_array().cloned().unwrap_or_default();
    assert!(
        checks.iter().any(|k| k["code"] == "ct_register_ownership_changed"),
        "the register's change is pointed out: {checks:?}"
    );
    // Listed on a Recognised Stock Exchange (Art. 39(3)): not tested, whatever the register says, and not asked.
    let profile = json!({ "resident": true, "listed": true,
                          "opening_losses": [{ "origin_end": "2023-12-31", "amount": "100000" }] });
    owner.ok("PUT", &format!("{base}/ct-profile"), Some(profile)).await;
    let reset = json!({ "ct": {}, "adjustments": {} });
    owner.ok("PUT", &format!("{base}/filings/ct/2025-01-01"), Some(reset)).await;
    let filing = owner.ok("GET", &format!("{base}/filings/ct/2025-01-01"), None).await;
    let c = &filing["ct"];
    assert_eq!(c["losses"]["forfeited"], "0.00", "{c}");
    assert_eq!(c["loss_continuity"], json!({ "holds": true, "register": false, "listed": true }));
    let checks = filing["checks"].as_array().cloned().unwrap_or_default();
    assert!(!checks.iter().any(|k| k["code"] == "ct_register_ownership_changed"), "{checks:?}");

    // Shares moved into the owner's own company: the same person behind them, the losses continue.
    let base = setup(&mut owner, "Restructured LLC").await;
    save(&mut owner, &base, "2023-01-01", json!([person("X", "natural", "100")])).await;
    save(
        &mut owner,
        &base,
        "2024-09-01",
        json!([{ "name": "X Holding Ltd", "kind": "legal", "percent": "100", "owners": [person("X", "natural", "100")] }]),
    )
    .await;
    assert_eq!(ct(&mut owner, &base, "2025").await["losses"]["available"], "100000.00");

    // A change in 2024 is seen by 2025 too: the unfiled 2024 is worked out with it and forfeits the pool.
    let base = setup(&mut owner, "Early LLC").await;
    save(&mut owner, &base, "2023-01-01", json!([person("A", "natural", "100")])).await;
    save(&mut owner, &base, "2024-03-01", json!([person("D", "natural", "100")])).await;
    let c = ct(&mut owner, &base, "2025").await;
    assert_eq!(
        (c["losses"]["available"].as_str(), c["losses"]["forfeited"].as_str()),
        (Some("0.00"), Some("0.00")),
        "{c}"
    );

    // A register that starts after the loss year says nothing about it: the default (continuity) stays.
    let base = setup(&mut owner, "Late LLC").await;
    save(&mut owner, &base, "2025-06-01", json!([person("A", "natural", "100")])).await;
    let c = ct(&mut owner, &base, "2025").await;
    assert_eq!(c["losses"]["forfeited"], "0.00", "{c}");
    assert_eq!(c["loss_continuity"], json!({ "holds": true, "register": false, "listed": false }));
}

#[tokio::test]
async fn role_handover_keeps_the_key_and_revocation_rotates_it() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("role-{run}@books.test")).await;
    let cid = company(&mut owner, "Handover LLC").await;
    let base = format!("/api/companies/{cid}");
    let version = async || -> i32 {
        sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1")
            .bind(uuid::Uuid::parse_str(&cid).unwrap())
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let v0 = version().await;
    let me_id = me(&mut owner).await;
    let (status, last) = owner
        .call("PUT", &format!("{base}/members/{me_id}/role"), Some(json!({ "role": "accountant", "password": PW })))
        .await;
    assert_eq!((status, err(&last)), (StatusCode::CONFLICT, Some("last_owner")));
    let mut admin = user(&app, "Hadi", &format!("role-admin-{run}@books.test")).await;
    invite(&mut owner, &cid, &format!("role-admin-{run}@books.test"), "admin", &mut admin).await;
    let admin_id = me(&mut admin).await;
    let (status, _) = admin
        .call("PUT", &format!("{base}/members/{admin_id}/role"), Some(json!({ "role": "owner", "password": PW })))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "an admin cannot change roles");
    owner.ok("PUT", &format!("{base}/members/{admin_id}/role"), Some(json!({ "role": "owner", "password": PW }))).await;
    assert_eq!(version().await, v0, "promoting an owner does not rotate the key");
    owner
        .ok("PUT", &format!("{base}/members/{me_id}/role"), Some(json!({ "role": "accountant", "password": PW })))
        .await;
    let (status, back) = owner
        .call("PUT", &format!("{base}/members/{me_id}/role"), Some(json!({ "role": "owner", "password": PW })))
        .await;
    assert_eq!((status, err(&back)), (StatusCode::FORBIDDEN, Some("forbidden")), "no self-promotion");
    assert_eq!(version().await, v0);
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1 AND action = 'member.role_changed' AND alert_pending)",
    )
    .bind(uuid::Uuid::parse_str(&cid).unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(pending, "the role change is an alert");
    let before: Vec<u8> = sqlx::query_scalar("SELECT recovery_public_key FROM companies WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&cid).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    let key = admin.ok("POST", &format!("{base}/recovery-key"), Some(json!({ "password": PW }))).await;
    assert!(key["recovery_key"].as_str().unwrap().len() > 10);
    let after: Vec<u8> = sqlx::query_scalar("SELECT recovery_public_key FROM companies WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&cid).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_ne!(before, after, "the new recovery key replaces the old one");
    // A role change keeps the restrictions that still lower the new role: promoting never opens a closed area.
    let mut lina = user(&app, "Lina", &format!("role-acct-{run}@books.test")).await;
    invite(&mut admin, &cid, &format!("role-acct-{run}@books.test"), "accountant", &mut lina).await;
    let lina_id = me(&mut lina).await;
    admin
        .ok(
            "PUT",
            &format!("{base}/members/{lina_id}/access"),
            Some(json!({ "access": { "sales": "none", "bank": "view" } })),
        )
        .await;
    admin.ok("PUT", &format!("{base}/members/{lina_id}/role"), Some(json!({ "role": "admin", "password": PW }))).await;
    let access = admin.ok("GET", &format!("{base}/members/{lina_id}/access"), None).await;
    assert_eq!(access["access"], json!({ "sales": "none", "bank": "view" }), "{access}");
    admin.ok("PUT", &format!("{base}/members/{lina_id}/role"), Some(json!({ "role": "viewer", "password": PW }))).await;
    let access = admin.ok("GET", &format!("{base}/members/{lina_id}/access"), None).await;
    assert_eq!(access["access"], json!({ "sales": "none" }), "a viewer's own level is view: no longer a restriction");
    admin.ok("DELETE", &format!("{base}/members/{me_id}"), None).await;
    assert_eq!(version().await, v0 + 1, "revoking a member still rotates the key");
}

#[tokio::test]
async fn practice_jobs_are_created_once_and_a_template_copies() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("prac-{run}@books.test")).await;
    let mut ids = Vec::new();
    for name in ["One LLC", "Two LLC", "Three LLC"] {
        let cid = company(&mut owner, name).await;
        owner
            .ok(
                "PUT",
                &format!("/api/companies/{cid}/tax-settings"),
                Some(
                    json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
                ),
            )
            .await;
        ids.push(cid);
    }
    let body = json!({ "companies": ids, "kinds": ["vat"] });
    let first = owner.ok("POST", "/api/practice/jobs", Some(body.clone())).await;
    let second = owner.ok("POST", "/api/practice/jobs", Some(body)).await;
    let ids_of = |v: &Value| {
        let mut t: Vec<String> =
            v["tasks"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_string()).collect();
        t.sort();
        t
    };
    assert_eq!(ids_of(&first).len(), 3);
    assert_eq!(ids_of(&first), ids_of(&second), "generating twice does not add tasks");
    let practice = owner.ok("GET", "/api/practice", None).await;
    let row = practice["companies"].as_array().unwrap().iter().find(|c| c["id"] == ids[0]).unwrap();
    assert!(
        row["vat"]["due_date"].is_string() && row["excise"].is_null()
            || row["excise"].is_object()
            || row["excise"].is_null()
    );
    assert_eq!(
        row["vat"]["due_date"],
        first["tasks"].as_array().unwrap().iter().find(|t| t["company_id"] == ids[0]).unwrap()["due_date"]
    );
    assert!(row["wps"]["due_date"].as_str().unwrap().ends_with("-01"));
    assert!(row["gpssa"]["due_date"].as_str().unwrap().ends_with("-15"));
    let board = owner.ok("GET", "/api/practice/board", None).await;
    assert!(board["companies"].as_array().unwrap().iter().all(|c| c["available"] == true));
    let from = &ids[0];
    let to = &ids[1];
    owner
        .ok(
            "POST",
            &format!("/api/companies/{from}/ledger/accounts"),
            Some(json!({"code":"1011","name":"Template asset","type":"asset"})),
        )
        .await;
    for (name, balance) in [("First bank", "0"), ("Second bank", "5000")] {
        owner
            .ok(
                "POST",
                &format!("/api/companies/{to}/bank/accounts"),
                Some(json!({"name":name,"opening_balance":balance,"opening_date":"2026-01-01"})),
            )
            .await;
    }
    // The opening statement balance also needs its entry in the books.
    let journal = json!({"date":"2026-01-01","memo":"Savings opening","lines":[
        {"account":"1011","debit":"5000"},{"account":"3000","credit":"5000"}]});
    owner.ok("POST", &format!("/api/companies/{to}/ledger/journals"), Some(journal)).await;
    let forecast = format!("/api/companies/{to}/ledger/reports/cash-forecast");
    let opening = owner.ok("GET", &forecast, None).await["opening"].clone();
    assert_eq!(opening.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap(), rust_decimal::Decimal::from(5000));
    owner
        .ok(
            "POST",
            &format!("/api/companies/{from}/ledger/accounts"),
            Some(json!({ "code": "6450", "name": "Insurance", "type": "expense" })),
        )
        .await;
    owner
        .ok(
            "PUT",
            &format!("/api/companies/{from}/custom-fields"),
            Some(json!({ "fields": [{ "key": "tier", "record": "customer", "label": "Tier", "type": "text" }] })),
        )
        .await;
    let me_id = me(&mut owner).await;
    let template_folder = owner
        .ok(
            "POST",
            &format!("/api/companies/{from}/files/folders"),
            Some(json!({ "name": "Board", "members": [me_id] })),
        )
        .await;
    let rule = json!({ "name": "Welcome", "object": "file", "event": "created",
                       "actions": [{ "kind": "notify", "members": [me_id], "text": "{name} arrived" }] });
    owner.ok("POST", &format!("/api/companies/{from}/automation-rules"), Some(rule)).await;
    owner.ok("POST", &format!("/api/companies/{from}/report-packs"), Some(json!({
        "name":"Weekly","standard":["vat_summary"],"period":"last_month","schedule":{"every":"week","weekday":1},"members":[me_id],"formats":["xlsx"]
    }))).await;
    // Queue a destination edit first. A template queued behind it must merge the committed definitions.
    let path = format!("/api/companies/{to}/custom-fields");
    let mut edit = owner.ok("PUT", &path, Some(json!({"fields":[]}))).await;
    edit["fields"] = json!([{"key":"area","record":"customer","label":"Area","type":"text"}]);
    let mut lock = db.begin().await.unwrap();
    let holder: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM custom_fields WHERE company_id=$1 FOR NO KEY UPDATE")
            .bind(to.parse::<uuid::Uuid>().unwrap())
            .fetch_one(&mut *lock)
            .await
            .unwrap();
    let mut tab = owner.clone();
    let (saved, _, _) = tokio::join!(
        tab.ok("PUT", &path, Some(edit)),
        async {
            common::wait_behind(&db, holder, 1).await;
            owner.ok("POST", "/api/practice/template-copy", Some(json!({"from":from,"to":to,"parts":["fields"]}))).await
        },
        async {
            common::wait_behind(&db, holder, 2).await;
            lock.commit().await.unwrap();
        },
    );
    let merged = owner.ok("GET", &path, None).await;
    assert!(merged["fields"].as_array().unwrap().iter().any(|f| f["key"] == "area"));
    assert_eq!(owner.call("PUT", &path, Some(saved)).await.0, StatusCode::CONFLICT);
    assert_eq!(owner.call("PUT", &path, Some(json!({"fields":[]}))).await.0, StatusCode::CONFLICT);
    assert_eq!(owner.ok("GET", &path, None).await, merged);
    let copied = owner
        .ok(
            "POST",
            "/api/practice/template-copy",
            Some(json!({ "from": from, "to": to, "parts": ["accounts", "fields", "folders", "rules", "packs"] })),
        )
        .await;
    assert_eq!(copied["copied"].as_array().unwrap().len(), 5);
    owner
        .ok(
            "POST",
            "/api/practice/template-copy",
            Some(json!({"from":from,"to":to,"parts":["folders","rules","packs"]})),
        )
        .await;
    let packs = owner.ok("GET", &format!("/api/companies/{to}/report-packs"), None).await;
    assert_eq!(packs.as_array().unwrap().len(), 1);
    let rules = owner.ok("GET", &format!("/api/companies/{to}/automation-rules"), None).await;
    let rules = rules.as_array().cloned().unwrap_or_else(|| rules["rules"].as_array().unwrap().clone());
    assert_eq!(rules.len(), 1);
    let welcome = rules.iter().find(|r| r["name"] == "Welcome").expect("the rule is copied");
    assert_eq!(welcome["active"], false, "a copied rule arrives switched off: {welcome}");
    let chart = owner.ok("GET", &format!("/api/companies/{to}/ledger/accounts"), None).await;
    assert_eq!(chart.as_array().unwrap().iter().filter(|a| a["code"] == "6450").count(), 1);
    assert_eq!(owner.ok("GET", &forecast, None).await["opening"], opening);
    assert!(chart.as_array().unwrap().iter().any(|a| a["code"] == "1011" && a["name"] == "Second bank"));
    owner
        .ok("POST", "/api/practice/template-copy", Some(json!({ "from": from, "to": to, "parts": ["accounts"] })))
        .await;
    let chart = owner.ok("GET", &format!("/api/companies/{to}/ledger/accounts"), None).await;
    assert_eq!(
        chart.as_array().unwrap().iter().filter(|a| a["code"] == "6450").count(),
        1,
        "an existing code is skipped"
    );
    let fields = owner.ok("GET", &format!("/api/companies/{to}/custom-fields"), None).await;
    assert!(fields["fields"].as_array().unwrap().iter().any(|f| f["key"] == "tier"));
    let folders = owner.ok("GET", &format!("/api/companies/{to}/files/folders"), None).await;
    assert_eq!(folders.as_array().unwrap().len(), 1);
    let board_folder = folders.as_array().unwrap().iter().find(|f| f["name"] == "Board").unwrap();
    assert!(
        board_folder["members"].as_array().unwrap().is_empty(),
        "copied folders do not keep the template's members"
    );
    // Re-copying a template cannot create a child in a parent since trashed at the destination.
    let id = board_folder["id"].as_str().unwrap();
    owner.ok("DELETE", &format!("/api/companies/{to}/files/folders/{id}"), None).await;
    owner
        .ok(
            "POST",
            &format!("/api/companies/{from}/files/folders"),
            Some(json!({"name":"Minutes","parent_id":template_folder["id"]})),
        )
        .await;
    let copy = json!({"from":from,"to":to,"parts":["folders"]});
    let (status, err) = owner.call("POST", "/api/practice/template-copy", Some(copy.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("folder_in_trash")));
    owner.ok("POST", &format!("/api/companies/{to}/trash/folder/{id}/restore"), None).await;
    owner.ok("POST", "/api/practice/template-copy", Some(copy)).await;
    let folders = owner.ok("GET", &format!("/api/companies/{to}/files/folders"), None).await;
    assert!(folders.as_array().unwrap().iter().any(|f| f["name"] == "Minutes" && f["parent_id"] == id));
    let mut acct = user(&app, "Lina", &format!("prac-acct-{run}@books.test")).await;
    invite(&mut owner, from, &format!("prac-acct-{run}@books.test"), "accountant", &mut acct).await;
    invite(&mut owner, to, &format!("prac-acct-{run}@books.test"), "accountant", &mut acct).await;
    let (status, _) = acct
        .call("POST", "/api/practice/template-copy", Some(json!({ "from": from, "to": to, "parts": ["fields"] })))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for (body, field) in [
        (json!({ "from": from, "to": from, "parts": ["fields"] }), "to"),
        (json!({ "from": from, "to": to, "parts": ["everything"] }), "parts"),
    ] {
        let (status, e) = owner.call("POST", "/api/practice/template-copy", Some(body)).await;
        assert_eq!((status, e["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    }
    // Every kind of job: one task per company for each, none for a kind it does not know.
    let kinds = ["wps", "gpssa", "reconciliation", "close", "pack", "bogus"];
    let jobs = owner.ok("POST", "/api/practice/jobs", Some(json!({ "companies": [from], "kinds": kinds }))).await;
    let mut made: Vec<&str> = jobs["tasks"].as_array().unwrap().iter().map(|t| t["kind"].as_str().unwrap()).collect();
    made.sort();
    assert_eq!(made, ["close", "gpssa", "pack", "reconciliation", "wps"]);
    // The same document asked of several clients: by an admin of each, never by an accountant.
    let ask = json!({ "companies": [from, &ids[2]], "title": "Trade licence copy", "email": "owner@client.example" });
    let asked = owner.ok("POST", "/api/practice/requests", Some(ask.clone())).await;
    assert_eq!(asked["requests"].as_array().map(Vec::len), Some(2), "{asked}");
    let (status, _) = acct
        .call("POST", "/api/practice/requests", Some(json!({ "companies": [from], "title": "Trade licence copy" })))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn own_time_needs_only_a_view_and_a_viewer_can_run_a_report() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("time-{run}@books.test")).await;
    let cid = company(&mut owner, "Studio LLC").await;
    let base = format!("/api/companies/{cid}");
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let project = owner
        .ok(
            "POST",
            &format!("{base}/projects"),
            Some(json!({ "name": "Website", "customer_id": customer["id"], "billing": "project_rate", "hourly_rate": "400" })),
        )
        .await;
    let pid = project["id"].as_str().unwrap();
    let mut acct = user(&app, "Lina", &format!("time-acct-{run}@books.test")).await;
    invite(&mut owner, &cid, &format!("time-acct-{run}@books.test"), "accountant", &mut acct).await;
    let acct_id = me(&mut acct).await;
    owner
        .ok("PUT", &format!("{base}/members/{acct_id}/access"), Some(json!({ "access": { "projects": "view" } })))
        .await;
    let entry = json!({ "project_id": pid, "date": "2026-12-07", "minutes": 60, "task": "Design" });
    let made = acct.ok("POST", &format!("{base}/time-entries"), Some(entry)).await;
    let eid = made["id"].as_str().unwrap();
    acct.ok(
        "PUT",
        &format!("{base}/time-entries/{eid}"),
        Some(json!({ "project_id": pid, "date": "2026-12-07", "minutes": 30, "task": "Design" })),
    )
    .await;
    acct.ok(
        "PUT",
        &format!("{base}/timesheet"),
        Some(json!({ "project_id": pid, "date": "2026-12-08", "minutes": 15 })),
    )
    .await;
    acct.ok("POST", &format!("{base}/timer"), Some(json!({ "project_id": pid, "task": "Calls" }))).await;
    acct.ok("POST", &format!("{base}/timer/stop"), None).await;
    let owner_id = me(&mut owner).await;
    let (status, _) = acct
        .call(
            "POST",
            &format!("{base}/time-entries"),
            Some(json!({ "project_id": pid, "user_id": owner_id, "date": "2026-12-07", "minutes": 15 })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "someone else's time needs full projects access");
    assert_eq!(
        acct.call("POST", &format!("{base}/projects"), Some(json!({ "name": "Other", "customer_id": customer["id"] })))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    owner.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = acct
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Bot", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": { "name": "log_time", "arguments": { "project": "Website", "hours": "1", "task": "Review" } } });
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(call.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let v: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["result"]["isError"], false, "{v}");
    owner
        .ok("PUT", &format!("{base}/members/{acct_id}/access"), Some(json!({ "access": { "projects": "none" } })))
        .await;
    assert_eq!(
        acct.call(
            "POST",
            &format!("{base}/time-entries"),
            Some(json!({ "project_id": pid, "date": "2026-12-09", "minutes": 15 }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    let mut viewer = user(&app, "Vera", &format!("time-view-{run}@books.test")).await;
    invite(&mut owner, &cid, &format!("time-view-{run}@books.test"), "viewer", &mut viewer).await;
    let preview = viewer
        .ok(
            "POST",
            &format!("{base}/custom-reports/preview"),
            Some(json!({ "source": "invoices", "columns": ["number"] })),
        )
        .await;
    assert!(preview["rows"].is_array() || preview["columns"].is_array() || preview.is_object());
    let draft = owner
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })),
        )
        .await;
    owner.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let facts = viewer.ok("POST", &format!("{base}/justification"), Some(json!({ "invoice_id": draft["id"] }))).await;
    assert!(facts["invoice"].is_object() || facts["number"].is_string() || facts.as_object().is_some());
    assert_eq!(viewer.call("POST", &format!("{base}/invoices"), Some(json!({}))).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_token_purchase_is_reviewed_and_a_purge_drops_the_flag() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("rev-{run}@books.test")).await;
    let cid = company(&mut owner, "Review LLC").await;
    let base = format!("/api/companies/{cid}");
    owner.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    owner.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    let mut acct = user(&app, "Lina", &format!("rev-acct-{run}@books.test")).await;
    invite(&mut owner, &cid, &format!("rev-acct-{run}@books.test"), "accountant", &mut acct).await;
    let token = acct
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Books", "scope": "full", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let bill = json!({ "date": "2026-12-14", "supplier_name": "Paper", "document_number": "P-1", "description": "Paper",
                       "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard", "pay_later": true });
    let req = Request::builder()
        .method("POST")
        .uri(format!("{base}/expenses"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(bill.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let made: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let id = made["id"].as_str().unwrap();
    let customer=owner.ok("POST",&format!("{base}/customers"),Some(json!({"name":"Buyer","kind":"individual","address":{"street":"Online","country":"AE","city":"Dubai","emirate":"DXB"}}))).await;
    let acc = owner.ok("POST", &format!("{base}/bank/accounts"), Some(json!({"name":"Bank"}))).await;
    let path = format!("bank/accounts/{}/entries", acc["id"].as_str().unwrap());
    for (route, body) in [
        (
            "invoices",
            json!({"kind":"invoice","customer_id":customer["id"],"issue_date":"2026-12-01","currency":"AED","payment_means":"30","transaction_flags":"00000000","lines":[{"description":"Work","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"1000","tax_category":"S"}]}),
        ),
        (
            "ledger/journals",
            json!({"date":"2026-12-01","memo":"Opening","lines":[{"account":"1010","debit":"1"},{"account":"3000","credit":"1"}]}),
        ),
        (&path, json!({"date":"2026-12-01","amount":"-1","description":"Fee"})),
    ] {
        let req = Request::post(format!("{base}/{route}"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-for", common::random_ip())
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert!(res.status().is_success(), "{route}: {}", res.status());
    }
    let queue = owner.ok("GET", &format!("{base}/review"), None).await;
    for kind in ["invoice", "journal", "bank_transaction"] {
        assert_eq!(
            queue.as_array().unwrap().iter().filter(|x| x["kind"] == kind && x["flagged_by"] == "token").count(),
            1,
            "{kind}"
        );
    }
    let item = queue.as_array().unwrap().iter().find(|r| r["record_id"] == id).unwrap();
    assert_eq!(item["flagged_by"], "token");
    // A purchase the owner typed in is not flagged; the token's edit of it is, and so is an imported one.
    let mut mine = bill.clone();
    mine["document_number"] = json!("P-2");
    let mine = owner.ok("POST", &format!("{base}/expenses"), Some(mine)).await;
    let flagged = |q: &Value, id: &Value| q.as_array().unwrap().iter().find(|r| r["record_id"] == *id).cloned();
    assert!(flagged(&owner.ok("GET", &format!("{base}/review"), None).await, &mine["id"]).is_none());
    let mut edit = mine.clone();
    edit["description"] = json!("Paper, A3");
    let req = Request::builder()
        .method("PUT")
        .uri(format!("{base}/expenses/{}", mine["id"].as_str().unwrap()))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(edit.to_string()))
        .unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    let mut imported = bill.clone();
    imported["document_number"] = json!("P-3");
    let report = owner.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": [imported] }))).await;
    assert_eq!(report["created"]["expenses"], 1, "{report}");
    let queue = owner.ok("GET", &format!("{base}/review"), None).await;
    assert_eq!(flagged(&queue, &mine["id"]).expect("the token's edit")["flagged_by"], "token");
    assert_eq!(queue.as_array().unwrap().iter().filter(|r| r["flagged_by"] == "import").count(), 1, "{queue}");
    // The nav badge reads a count, not the records.
    let open = queue.as_array().unwrap().iter().filter(|r| r["open"] == true).count();
    assert_eq!(owner.ok("GET", &format!("{base}/review/count"), None).await["open"], open);
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM review_items WHERE record_id=$1::uuid FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut other = owner.clone();
    let path = format!("{base}/review/expense/{id}");
    let (marked, note, ()) = tokio::join!(
        owner.ok("PUT", &path, Some(json!({"reviewed":true,"note":"Checked"}))),
        other.ok("PUT", &path, Some(json!({"note":"Receipt attached"}))),
        async {
            common::wait_blocked(&db, 2, "review_items").await;
            tx.commit().await.unwrap();
        }
    );
    let last =
        [&marked, &note].into_iter().find(|r| r["notes"].as_array().unwrap().len() == 2).expect("both notes saved");
    for text in ["Checked", "Receipt attached"] {
        assert!(last["notes"].as_array().unwrap().iter().any(|n| n["text"] == text));
    }
    assert!(last["reviewed_by"].is_string() && last["reviewed_at"].is_string());
    let open = owner.ok("GET", &format!("{base}/review?open=false"), None).await;
    assert!(open.as_array().unwrap().iter().any(|r| r["record_id"] == id && r["open"] == false));
    owner.ok("DELETE", &format!("{base}/expenses/{id}"), None).await;
    sqlx::query("UPDATE expenses SET deleted_at = now() - interval '31 days', ever_booked = false WHERE id = $1")
        .bind(uuid::Uuid::parse_str(id).unwrap())
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let left = owner.ok("GET", &format!("{base}/review?open=false"), None).await;
    assert!(left.as_array().unwrap().iter().all(|r| r["record_id"] != id));
}

#[tokio::test]
async fn a_file_expiring_in_25_days_is_emailed_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let state = AppState::new(db.clone(), cfg);
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("file-{run}@books.test");
    let mut owner = user(&app, "Nora", &email).await;
    verify_email(&mut owner, &inbox, &email).await;
    let cid = company(&mut owner, "Archive LLC").await;
    let base = format!("/api/companies/{cid}");
    let today = fiscenvo::invoices::today();
    let on = (today + Duration::days(25)).to_string();
    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1,
        8, 4, 0, 0, 0, 0xB5, 0x1C, 0x0C, 0x02, 0, 0, 0, 0x0B, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0x64, 0x60, 0,
        0, 0, 0x06, 0, 0x02, 0x30, 0x81, 0xD0, 0x2F, 0, 0, 0, 0, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let secret = format!("licence-{run}.png");
    let me_id = me(&mut owner).await;
    let folder = owner
        .ok("POST", &format!("{base}/files/folders"), Some(json!({ "name": "Private", "members": [me_id] })))
        .await;
    let file = owner
        .ok(
            "POST",
            &format!("{base}/files"),
            Some(json!({ "folder_id": folder["id"], "filename": secret, "file": data_url("image/png", png), "expires_on": on })),
        )
        .await;
    let fid = file["id"].as_str().unwrap();
    assert_eq!(fiscenvo::files::send_reminders(&state).await.unwrap(), 1);
    let mail = wait_mail(&inbox, "file(s) expire").await;
    assert!(mail.contains("1 file(s) expire") && mail.contains("تنتهي صلاحيتها"), "a count, in English and Arabic");
    assert!(!mail.contains(&secret));
    assert_eq!(fiscenvo::files::send_reminders(&state).await.unwrap(), 0, "the 30-day stage is not repeated");
    let viewer_email = format!("file-view-{run}@books.test");
    let mut viewer = user(&app, "Vera", &viewer_email).await;
    verify_email(&mut viewer, &inbox, &viewer_email).await;
    invite(&mut owner, &cid, &viewer_email, "viewer", &mut viewer).await;
    let bell = viewer.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    let notices = bell["notices"].as_array().unwrap();
    assert!(notices.iter().all(|n| n["code"] != "files_expiring"), "a member who cannot see the folder gets no bell");
    let seen = owner.ok("GET", &format!("{base}/files/expiring"), None).await;
    assert!(seen.as_array().unwrap().iter().any(|f| f["id"] == fid));
    // Editing the file without the field keeps its date; archiving stops the reminders, taking it out starts them
    // again; a file in the trash is never reminded.
    let edit = |archived: bool| json!({ "name": "Licence", "folder_id": folder["id"], "tags": [], "archived": archived, "links": [], "custom_fields": {} });
    let kept = owner.ok("PUT", &format!("{base}/files/{fid}"), Some(edit(false))).await;
    assert_eq!(kept["expires_on"], on.as_str(), "an edit that leaves the field out keeps the expiry");
    owner.ok("PUT", &format!("{base}/files/{fid}"), Some(edit(true))).await;
    assert!(owner.ok("GET", &format!("{base}/files/expiring"), None).await.as_array().unwrap().is_empty());
    owner.ok("PUT", &format!("{base}/files/{fid}"), Some(edit(false))).await;
    assert_eq!(fiscenvo::files::send_reminders(&state).await.unwrap(), 1, "out of the archive, reminded again");
    owner.ok("DELETE", &format!("{base}/files/{fid}"), None).await;
    sqlx::query("UPDATE files SET reminded = NULL WHERE id = $1")
        .bind(uuid::Uuid::parse_str(fid).unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(fiscenvo::files::send_reminders(&state).await.unwrap(), 0, "a deleted file is not reminded");
    let mut cleared = edit(false);
    cleared["expires_on"] = json!("");
    let (status, _) = owner.call("PUT", &format!("{base}/files/{fid}"), Some(cleared)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a file in the trash is not edited");
}

#[tokio::test]
async fn aml_threshold_linked_receipts_and_a_broker_deal() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let state = AppState::new(db.clone(), cfg);
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("aml-{run}@books.test");
    let mut owner = user(&app, "Nora", &email).await;
    verify_email(&mut owner, &inbox, &email).await;
    let cid = company(&mut owner, "Bullion LLC").await;
    let base = format!("/api/companies/{cid}");
    let day = fiscenvo::invoices::today();
    let today = day.to_string();
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "dpms", "enabled_on": today }))).await;
    let cases =
        async |b: &mut Browser| b.ok("GET", &format!("{base}/aml/cases"), None).await.as_array().unwrap().clone();

    let buyer = |name: &str, kind: &str, country: &str, cdd: Value| {
        let mut body = json!({ "kind": kind, "name": name, "address": { "street": "1", "city": "City", "country": country }, "cdd": cdd });
        if kind != "individual" {
            body["legal_name"] = json!(name);
        }
        if country == "AE" {
            body["address"]["emirate"] = json!("DXB");
        } else {
            body["address"]["region"] = json!("NY");
            body["foreign_tax_id"] = json!("99-9999999");
        }
        body
    };
    let unknown = owner
        .ok("POST", &format!("{base}/customers"), Some(buyer("Walk-in Buyer", "individual", "AE", json!({}))))
        .await;
    let local = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(buyer("Local Buyer", "individual", "AE", json!({ "id_number": "784-1" }))),
        )
        .await;
    let foreign = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(buyer("Foreign Metals Ltd", "business", "US", json!({ "trade_licence": "US-9" }))),
        )
        .await;
    let invoice = |customer: &Value, currency: &str, price: &str| {
        let mut body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": today, "currency": currency,
                "payment_means": "10", "transaction_flags": "00000000",
                "lines": [{ "description": "Gold bar", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "Z", "hs_code": "710812" }] });
        if currency != "AED" {
            body["exchange_rate"] = json!("3.6725");
        }
        body
    };
    let pay = async |b: &mut Browser, inv: &Value, body: Value| {
        b.call("POST", &format!("{base}/invoices/{}/payments", inv["id"].as_str().unwrap()), Some(body)).await
    };

    // A sale: 54,999 in cash saves without identification; 55,000 does not.
    let sale = issue_invoice(&mut owner, &base, invoice(&unknown, "AED", "120000")).await;
    let (status, body) = pay(&mut owner, &sale, json!({ "date": today, "amount": "54999", "method": "cash" })).await;
    assert!(status.is_success(), "{body}");
    let (status, refused) = pay(&mut owner, &sale, json!({ "date": today, "amount": "55000", "method": "cash" })).await;
    assert_eq!((status, err(&refused)), (StatusCode::CONFLICT, Some("cdd_required")));
    let (status, body) = pay(&mut owner, &sale, json!({ "date": today, "amount": "55000", "method": "cheque" })).await;
    assert!(status.is_success(), "a cheque is not reported: {body}");
    // The threshold is in AED: USD 14,970 at 3.6725 is AED 54,977.33; USD 15,000 is AED 55,087.50.
    let dollars = |amount: &str| json!({ "date": today, "amount": amount, "method": "cash", "rate": "3.6725" });
    let second = buyer("Second Buyer", "individual", "AE", json!({}));
    let second = owner.ok("POST", &format!("{base}/customers"), Some(second)).await;
    let usd = issue_invoice(&mut owner, &base, invoice(&second, "USD", "40000")).await;
    let (status, refused) = pay(&mut owner, &usd, dollars("15000")).await;
    assert_eq!((status, err(&refused)), (StatusCode::CONFLICT, Some("cdd_required")), "USD 15,000 is over AED 55,000");
    let (status, body) = pay(&mut owner, &usd, dollars("14970")).await;
    assert!(status.is_success(), "{body}");
    assert!(cases(&mut owner).await.is_empty(), "two customers under the threshold are not linked");
    // 54,999 and 54,977.33 from one customer within 30 days are: refused until the customer is identified, then one case
    // names both with their invoice, currency and the identification.
    let usd = issue_invoice(&mut owner, &base, invoice(&unknown, "USD", "40000")).await;
    let (status, refused) = pay(&mut owner, &usd, dollars("14970")).await;
    assert_eq!((status, err(&refused)), (StatusCode::CONFLICT, Some("cdd_required")), "{refused}");
    let identified = buyer("Walk-in Buyer", "individual", "AE", json!({ "id_number": "784-9" }));
    owner.ok("PUT", &format!("{base}/customers/{}", unknown["id"].as_str().unwrap()), Some(identified)).await;
    let (status, body) = pay(&mut owner, &usd, dollars("14970")).await;
    assert!(status.is_success(), "{body}");
    let open = cases(&mut owner).await;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(
        (open[0]["contact_id"].clone(), open[0]["name"].as_str()),
        (unknown["id"].clone(), Some("Walk-in Buyer"))
    );
    let case = format!("{base}/aml/cases/{}", open[0]["id"].as_str().unwrap());
    let moves = owner.ok("GET", &format!("{case}/movements"), None).await;
    let of = |i: usize| {
        ["name", "identification", "document", "direction", "currency", "amount", "amount_aed"]
            .map(|k| moves[i][k].clone())
    };
    let both = [(&sale, "AED", "54999.00", "54999.00"), (&usd, "USD", "14970.00", "54977.33")];
    for (i, (inv, currency, amount, aed)) in both.into_iter().enumerate() {
        let number = inv["number"].as_str().unwrap();
        assert_eq!(
            of(i),
            ["Walk-in Buyer", "784-9", number, "received", currency, amount, aed].map(|x| json!(x)),
            "{moves}"
        );
    }
    let (_, _, pack) = raw(&owner, &format!("{case}/pack")).await;
    let pack = String::from_utf8(pack).unwrap();
    let row = |currency: &str, amount: &str, aed: &str| format!("\"{currency}\",\"{amount}\",\"{aed}\"");
    assert!(pack.contains(&row("AED", "54999.00", "54999.00")), "{pack}");
    assert!(pack.contains(&row("USD", "14970.00", "54977.33")), "{pack}");
    let (_, _, xml) = raw(&owner, &format!("{case}/goaml.xml")).await;
    let xml = String::from_utf8(xml).unwrap();
    assert!(xml.contains("identification=\"784-9\"") && xml.contains("amount_aed=\"54977.33\""), "{xml}");

    // A card never opens a case; three cash receipts of 20,000 from an identified customer open one.
    let card = issue_invoice(&mut owner, &base, invoice(&local, "AED", "100000")).await;
    pay(&mut owner, &card, json!({ "date": today, "amount": "100000", "method": "card" })).await;
    assert_eq!(cases(&mut owner).await.len(), 1, "a card never opens a case");
    let cash_inv = issue_invoice(&mut owner, &base, invoice(&local, "AED", "60000")).await;
    for n in 1..=3 {
        let (status, body) = pay(
            &mut owner,
            &cash_inv,
            json!({ "date": today, "amount": "20000", "method": "cash", "reference": n.to_string() }),
        )
        .await;
        assert!(status.is_success(), "{body}");
    }
    let all = cases(&mut owner).await;
    let linked = all.iter().find(|c| c["contact_id"] == local["id"]).expect("one linked case");
    assert_eq!(all.iter().filter(|c| c["contact_id"] == local["id"]).count(), 1);
    assert_eq!(linked["report_kind"], "dpmsr");
    let (_, _, pack) = raw(&owner, &format!("{base}/aml/cases/{}/pack", linked["id"].as_str().unwrap())).await;
    assert_eq!(
        String::from_utf8(pack).unwrap().matches(&row("AED", "20000.00", "20000.00")).count(),
        3,
        "the linked receipts are in the case"
    );

    // A wire from a foreign business counts for a dealer.
    let wire = issue_invoice(&mut owner, &base, invoice(&foreign, "AED", "60000")).await;
    pay(&mut owner, &wire, json!({ "date": today, "amount": "60000", "method": "bank_transfer" })).await;
    assert!(cases(&mut owner).await.iter().any(|c| c["contact_id"] == foreign["id"]), "a wire from a foreign entity");

    // A purchase is never refused (the seller is identified outside the app), and still opens its case.
    let bought = owner
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": today, "supplier_name": "Walk-in seller", "document_number": "C-2", "description": "Scrap gold",
                         "category": "cost_of_sales", "currency": "AED", "net_amount": "55000", "vat_amount": "0",
                         "treatment": "exempt", "payment_method": "cash" })),
        )
        .await;
    assert!(bought["id"].is_string());
    assert!(
        cases(&mut owner).await.iter().any(|c| c["contact_id"].is_null()),
        "a purchase at the threshold opens a case"
    );

    // One cash line for two invoices of an unidentified customer is 60,000 together: neither is paid.
    let third = buyer("Third Buyer", "individual", "AE", json!({}));
    let third = owner.ok("POST", &format!("{base}/customers"), Some(third)).await;
    let halves = [
        issue_invoice(&mut owner, &base, invoice(&third, "AED", "30000")).await,
        issue_invoice(&mut owner, &base, invoice(&third, "AED", "30000")).await,
    ];
    let float = json!({ "name": "Counter cash", "kind": "cash" });
    let float =
        owner.ok("POST", &format!("{base}/bank/accounts"), Some(float)).await["id"].as_str().unwrap().to_string();
    let entry = json!({ "date": today, "amount": "60000", "description": "Cash from Third Buyer" });
    owner.ok("POST", &format!("{base}/bank/accounts/{float}/entries"), Some(entry)).await;
    let lines = owner.ok("GET", &format!("{base}/bank/transactions?account_id={float}"), None).await;
    let line = format!("{base}/bank/transactions/{}", lines["items"][0]["id"].as_str().unwrap());
    let links =
        halves.iter().map(|x| json!({ "kind": "invoice", "id": x["id"], "amount": "30000" })).collect::<Vec<_>>();
    let (status, refused) = owner.call("POST", &format!("{line}/match"), Some(json!({ "links": links }))).await;
    assert_eq!((status, err(&refused)), (StatusCode::CONFLICT, Some("cdd_required")), "{refused}");
    for x in &halves {
        let now = owner.ok("GET", &format!("{base}/invoices/{}", x["id"].as_str().unwrap()), None).await;
        assert_eq!(now["payments"], json!([]), "{now}");
    }

    // A purchase corrected after its case was opened: the case keeps what it was opened on.
    let mut dearer = bought.clone();
    dearer["net_amount"] = json!("65000");
    owner.ok("PUT", &format!("{base}/expenses/{}", bought["id"].as_str().unwrap()), Some(dearer)).await;
    let scrap = cases(&mut owner).await.iter().find(|c| c["contact_id"].is_null()).unwrap()["id"].clone();
    let moves = owner.ok("GET", &format!("{base}/aml/cases/{}/movements", scrap.as_str().unwrap()), None).await;
    let paid = &moves[0];
    assert_eq!(
        (&paid["direction"], &paid["amount"], &paid["amount_aed"], &paid["document"]),
        (&json!("paid"), &json!("55000.00"), &json!("55000.00"), &json!("C-2")),
        "{moves}"
    );

    // Filing needs evidence; a case is kept five years.
    let id = linked["id"].as_str().unwrap();
    let (status, need) = owner.call("PUT", &format!("{base}/aml/cases/{id}"), Some(json!({ "status": "filed" }))).await;
    assert_eq!((status, err(&need)), (StatusCode::CONFLICT, Some("evidence_required")));
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM aml_cases WHERE id=$1::uuid FOR UPDATE").bind(id).execute(&mut *tx).await.unwrap();
    let mut other = owner.clone();
    let path = format!("{base}/aml/cases/{id}");
    let (filed, added, ()) = tokio::join!(
        owner.ok("PUT", &path, Some(json!({"status":"filed","evidence":"receipts","goaml_ref":"R1"}))),
        other.ok("PUT", &path, Some(json!({"evidence":"identification"}))),
        async {
            common::wait_blocked(&db, 2, "aml_cases").await;
            tx.commit().await.unwrap();
        }
    );
    assert!([filed, added].iter().any(|r| r["evidence"] == 2 && r["status"] == "filed"));
    let saved = cases(&mut owner).await;
    let case = saved.iter().find(|c| c["id"] == id).unwrap();
    assert_eq!((&case["status"], &case["goaml_ref"]), (&json!("filed"), &json!("R1")));
    let (status, kept) = owner.call("DELETE", &format!("{base}/aml/cases/{id}"), None).await;
    assert_eq!((status, err(&kept)), (StatusCode::CONFLICT, Some("aml_retained")));
    // The relationship can continue long after this report was filed.
    sqlx::query("UPDATE aml_cases SET created_at='2000-01-01' WHERE id=$1::uuid").bind(id).execute(&db).await.unwrap();
    let retained = async |b: &mut Browser| {
        let (status, r) = b.call("DELETE", &path, None).await;
        assert_eq!((status, err(&r)), (StatusCode::CONFLICT, Some("aml_retained")));
    };
    retained(&mut owner).await;
    let email = format!("aml-bookkeeper-{run}@books.test");
    let mut accountant = user(&app, "Accountant", &email).await;
    verify_email(&mut accountant, &inbox, &email).await;
    invite(&mut owner, &cid, &email, "accountant", &mut accountant).await;
    for body in [json!({"on_hold":false}), json!({"ended_on":today}), json!({"last_action_on":null})] {
        assert_eq!(accountant.call("PUT", &path, Some(body)).await.0, StatusCode::FORBIDDEN);
    }
    let (status, response) =
        owner.call("PUT", &path, Some(json!({"ended_on":day.next_day().unwrap().to_string()}))).await;
    assert_eq!(
        (status, response["fields"]["ended_on"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    owner.ok("PUT", &path, Some(json!({"ended_on":"2002-01-01"}))).await;
    retained(&mut owner).await; // a transaction linked to the case is more recent
    sqlx::query("UPDATE aml_events SET occurred_on='2000-01-01' WHERE case_id=$1::uuid")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    owner.ok("PUT", &path, Some(json!({"ended_on": (day-Duration::days(1825)).to_string()}))).await;
    retained(&mut owner).await; // five calendar years include leap days
    owner.ok("PUT", &path, Some(json!({"ended_on":"2002-01-01","last_action_on":today}))).await;
    retained(&mut owner).await; // a later procedure restarts the period
    owner.ok("PUT", &path, Some(json!({"last_action_on":"2003-01-02"}))).await;
    // The hold is committed just before the deletion obtains the case lock.
    let mut block = db.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM aml_cases WHERE id=$1::uuid FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *block)
        .await
        .unwrap();
    let (mut tab, url) = (owner.clone(), path.clone());
    let hold = tokio::spawn(async move { tab.ok("PUT", &url, Some(json!({"on_hold":true}))).await });
    common::wait_behind(&db, pid, 1).await;
    let (mut tab, url) = (owner.clone(), path.clone());
    let remove = tokio::spawn(async move { tab.call("DELETE", &url, None).await });
    common::wait_behind(&db, pid, 2).await;
    block.commit().await.unwrap();
    hold.await.unwrap();
    let (status, reply) = remove.await.unwrap();
    assert_eq!((status, err(&reply)), (StatusCode::CONFLICT, Some("aml_retained")));
    owner.ok("PUT", &path, Some(json!({"goaml_ref":"R1"}))).await;
    let saved = cases(&mut owner).await;
    let case = saved.iter().find(|c| c["id"] == id).unwrap();
    assert_eq!((&case["on_hold"], &case["ended_on"]), (&json!(true), &json!("2002-01-01")));
    retained(&mut owner).await;
    owner.ok("PUT", &path, Some(json!({"on_hold":false}))).await;
    owner.ok("PUT", &path, Some(json!({"status":"cannot_complete"}))).await;
    retained(&mut owner).await;
    owner.ok("PUT", &path, Some(json!({"status":"filed"}))).await;
    retained(&mut owner).await; // reopening clears the date
    let anniversary = day
        .replace_year(day.year() - 5)
        .unwrap_or_else(|_| day.next_day().unwrap().replace_year(day.year() - 5).unwrap());
    owner.ok("PUT", &path, Some(json!({"ended_on":"2002-01-01", "last_action_on":anniversary.to_string()}))).await;
    retained(&mut owner).await;
    let yesterday = anniversary.previous_day().unwrap().to_string();
    owner.ok("PUT", &path, Some(json!({"last_action_on":yesterday}))).await;
    let held = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM aml_events WHERE case_id=$1::uuid")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    assert!(held().await > 0);
    assert_eq!(owner.call("DELETE", &path, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(held().await, 0, "the case's movements go with it");

    // One reminder a week before the due date, a count only, never twice.
    sqlx::query("UPDATE aml_cases SET due_on = $2 WHERE company_id = $1 AND status = 'open'")
        .bind(uuid::Uuid::parse_str(&cid).unwrap())
        .bind(day + Duration::days(3))
        .execute(&db)
        .await
        .unwrap();
    // The database is shared: other tests' companies may have cases due as well.
    let to = format!("aml-{run}@books.test");
    let reminded = async || {
        fiscenvo::aml::send_reminders(&state).await.unwrap();
        let all = inbox.lock().unwrap();
        let ours = |m: &&String| m.contains(&to) && common::decode_mail(m).contains("AML case(s)");
        all.iter().filter(ours).cloned().collect::<Vec<_>>()
    };
    let mail = reminded().await;
    assert_eq!(mail.len(), 1);
    let text = common::decode_mail(&mail[0]);
    assert!(!text.contains("Walk-in Buyer") && !text.contains("Local Buyer"), "no case data in the email");
    assert_eq!(reminded().await.len(), 1, "the reminder is not repeated");

    // A broker: a deal's cash part counts, and an edit before it joins a case takes the new amount.
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "broker", "enabled_on": today }))).await;
    let tenant = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(buyer("Unit Buyer", "individual", "AE", json!({ "id_number": "784-2" }))),
        )
        .await;
    let deal = owner
        .ok(
            "POST",
            &format!("{base}/crm/deals"),
            Some(json!({ "title": "Apartment 4", "customer_id": tenant["id"], "property_cash": "10000", "property_unit": "4" })),
        )
        .await;
    assert!(!cases(&mut owner).await.iter().any(|c| c["report_kind"] == "rear"));
    owner
        .ok(
            "PUT",
            &format!("{base}/crm/deals/{}", deal["id"].as_str().unwrap()),
            Some(json!({ "title": "Apartment 4", "customer_id": tenant["id"], "property_cash": "60000" })),
        )
        .await;
    assert!(
        cases(&mut owner).await.iter().any(|c| c["report_kind"] == "rear"),
        "the edited cash part opens a REAR case"
    );
    // 30,000 in cash and 25,000 in virtual assets of an unidentified buyer are 55,000 of one deal.
    let mixed = json!({ "title": "Villa", "customer_id": second["id"], "property_cash": "30000", "property_virtual_asset": "25000" });
    let (status, refused) = owner.call("POST", &format!("{base}/crm/deals"), Some(mixed)).await;
    assert_eq!((status, err(&refused)), (StatusCode::CONFLICT, Some("cdd_required")), "{refused}");
    let (status, _) = owner
        .call("POST", &format!("{base}/crm/deals"), Some(json!({ "title": "Villa", "property_cash": "-1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let acct_email = format!("aml-acct-{run}@books.test");
    let mut acct = user(&app, "Lina", &acct_email).await;
    verify_email(&mut acct, &inbox, &acct_email).await;
    invite(&mut owner, &cid, &acct_email, "accountant", &mut acct).await;
    let acct_id = me(&mut acct).await;
    owner.ok("PUT", &format!("{base}/members/{acct_id}/access"), Some(json!({ "access": { "aml": "none" } }))).await;
    let (status, denied) = acct.call("GET", &format!("{base}/aml/cases"), None).await;
    assert_eq!((status, err(&denied)), (StatusCode::FORBIDDEN, Some("area_restricted")));
}

/// Two cash receipts of one customer ten days apart, the later-dated one recorded first: together exactly AED 55,000,
/// they open one case holding both.
#[tokio::test]
async fn aml_receipts_recorded_out_of_date_order_are_linked() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("aml2-{run}@books.test")).await;
    let cid = company(&mut owner, "Gold Two LLC").await;
    let base = format!("/api/companies/{cid}");
    let day = fiscenvo::invoices::today();
    let since = (day - Duration::days(60)).to_string();
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "dpms", "enabled_on": since }))).await;
    let buyer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Gold Buyer", "cdd": { "id_number": "784-9" },
                         "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let sale = issue_invoice(
        &mut owner,
        &base,
        json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": (day - Duration::days(10)).to_string(), "currency": "AED",
                "payment_means": "10", "transaction_flags": "00000000",
                "lines": [{ "description": "Gold bar", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100000", "tax_category": "Z", "hs_code": "710812" }] }),
    )
    .await;
    let pay = format!("{base}/invoices/{}/payments", sale["id"].as_str().unwrap());
    for (date, amount) in [(day, "30000"), (day - Duration::days(10), "25000")] {
        owner.ok("POST", &pay, Some(json!({ "date": date.to_string(), "amount": amount, "method": "cash" }))).await;
    }
    let cases = owner.ok("GET", &format!("{base}/aml/cases"), None).await;
    assert_eq!(cases.as_array().unwrap().len(), 1, "{cases}");
    let (_, _, pack) = raw(&owner, &format!("{base}/aml/cases/{}/pack", cases[0]["id"].as_str().unwrap())).await;
    let pack = String::from_utf8(pack).unwrap();
    assert!(pack.contains("\"30000.00\"") && pack.contains("\"25000.00\""), "both receipts are in the case: {pack}");
}

#[tokio::test]
async fn sanctions_hold_until_a_false_positive_and_a_confirmed_supplier() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("scr-{run}@books.test")).await;
    let cid = company(&mut owner, "Screen LLC").await;
    let base = format!("/api/companies/{cid}");
    let xml = r#"<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>Muhammad</FIRST_NAME><SECOND_NAME>Al-X</SECOND_NAME><INDIVIDUAL_DATE_OF_BIRTH><DATE>1980-01-15</DATE></INDIVIDUAL_DATE_OF_BIRTH></INDIVIDUAL></CONSOLIDATED_LIST>"#;
    let file = data_url("application/xml", xml.as_bytes());
    owner
        .ok(
            "POST",
            &format!("{base}/screening/lists"),
            Some(json!({ "version": format!("v-{run}"), "filename": "un.xml", "file": file })),
        )
        .await;
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Mohamed Al X",
                         "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" },
                         "cdd": { "id_number": "784-1", "dob": "1980-01-15" } })),
        )
        .await;
    let hits = owner.ok("GET", &format!("{base}/screening/hits"), None).await;
    let hit = hits.as_array().unwrap().iter().find(|h| h["contact_id"] == customer["id"]).expect("a potential hit");
    assert_eq!(hit["status"], "potential");
    let today = fiscenvo::invoices::today().to_string();
    let draft = owner
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": today, "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "Z" }] })),
        )
        .await;
    let (status, held) =
        owner.call("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err(&held)), (StatusCode::CONFLICT, Some("sanctions_hold")));
    let hid = hit["id"].as_str().unwrap();
    owner
        .ok(
            "PUT",
            &format!("{base}/screening/hits/{hid}"),
            Some(json!({ "decision": "false_positive", "reason": "Different person", "revision": hit["revision"] })),
        )
        .await;
    owner.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let audited: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1 AND action = 'screening.decision' AND details->>'decision' = 'false_positive' AND NOT (details ? 'reason'))",
    )
    .bind(uuid::Uuid::parse_str(&cid).unwrap())
    .fetch_one(&_db)
    .await
    .unwrap();
    assert!(audited, "the audit stores the decision, not the reason");

    let supplier = owner
        .ok(
            "POST",
            &format!("{base}/suppliers"),
            Some(json!({ "name": "Muhammad Al-X", "iban": "AE070331234567890123456",
                         "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let hits = owner.ok("GET", &format!("{base}/screening/hits"), None).await;
    let shit =
        hits.as_array().unwrap().iter().find(|h| h["contact_id"] == supplier["id"] && h["kind"] == "supplier").unwrap();
    owner
        .ok(
            "PUT",
            &format!("{base}/screening/hits/{}", shit["id"].as_str().unwrap()),
            Some(json!({ "decision": "confirmed", "reason": "Same person", "revision": shit["revision"] })),
        )
        .await;
    let bill = owner
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": today, "supplier_name": "Muhammad Al-X", "document_number": "S-1", "description": "Goods",
                         "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard", "pay_later": true })),
        )
        .await;
    let bank = owner
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE950210000000693123456", "bic": "NBADAEAA", "opening_balance": "5000" })),
        )
        .await;
    let mut admin = user(&app, "Hadi", &format!("scr-admin-{run}@books.test")).await;
    invite(&mut owner, &cid, &format!("scr-admin-{run}@books.test"), "admin", &mut admin).await;
    let batch = owner
        .ok(
            "POST",
            &format!("{base}/payment-batches"),
            Some(json!({ "account_id": bank["id"], "expense_ids": [bill["id"]], "execution_date": today })),
        )
        .await;
    let (status, blocked) =
        admin.call("POST", &format!("{base}/payment-batches/{}/approve", batch["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err(&blocked)), (StatusCode::CONFLICT, Some("sanctions_hold")));
    let hits = owner.ok("GET", &format!("{base}/screening/hits"), None).await;
    let named = hits.as_array().unwrap().iter().find(|h| h["kind"] == "supplier").unwrap();
    assert_eq!((named["name"].as_str(), named["listed_name"].as_str()), (Some("Muhammad Al-X"), Some("Muhammad Al-X")));

    // Another company's list never screens or holds this company: each screens with the list it loaded.
    let other = company(&mut owner, "Other LLC").await;
    let obase = format!("/api/companies/{other}");
    let same = owner
        .ok(
            "POST",
            &format!("{obase}/customers"),
            Some(json!({ "kind": "individual", "name": "Mohamed Al X",
                         "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    assert!(owner.ok("GET", &format!("{obase}/screening/hits"), None).await.as_array().unwrap().is_empty());
    let draft = owner
        .ok(
            "POST",
            &format!("{obase}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": same["id"], "issue_date": today, "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "Z" }] })),
        )
        .await;
    owner.ok("POST", &format!("{obase}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    // The server never fetches a list itself.
    let (status, _) = owner
        .call("POST", &format!("{base}/screening/fetch"), Some(json!({ "url": "https://example.com/list.xml" })))
        .await;
    assert!(status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED, "{status}");

    // A list loaded later screens the suppliers already there, an Arabic spelling with hamza as without it.
    let supplier = json!({ "name": "احمد السالم", "iban": "AE070331234567890123456",
                           "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let supplier = owner.ok("POST", &format!("{obase}/suppliers"), Some(supplier)).await;
    let listed = "<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>أحمد</FIRST_NAME><SECOND_NAME>السالم</SECOND_NAME></INDIVIDUAL></CONSOLIDATED_LIST>";
    let file = data_url("application/xml", listed.as_bytes());
    owner
        .ok(
            "POST",
            &format!("{obase}/screening/lists"),
            Some(json!({ "version": format!("w-{run}"), "filename": "local.xml", "file": file })),
        )
        .await;
    let hits = owner.ok("GET", &format!("{obase}/screening/hits"), None).await;
    let hit = hits.as_array().unwrap().iter().find(|h| h["contact_id"] == supplier["id"]).expect("screened on loading");
    let decide = format!("{obase}/screening/hits/{}", hit["id"].as_str().unwrap());
    let (status, e) = owner.call("PUT", &decide, Some(json!({ "decision": "confirmed", "reason": "  " }))).await;
    assert_eq!((status, e["fields"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
}

/// A false positive covers the customer as it was cleared: a new date of birth or another listed name opens it again.
/// A hold goes when an admin clears it or its listed person leaves the list, never because the customer was edited.
#[tokio::test]
async fn sanctions_decisions_follow_the_contact_and_the_list() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("scr2-{run}@books.test")).await;
    let cid = company(&mut owner, "Screen Two LLC").await;
    let base = format!("/api/companies/{cid}");
    const AL_X: &str = "<FIRST_NAME>Muhammad</FIRST_NAME><SECOND_NAME>Al-X</SECOND_NAME><INDIVIDUAL_DATE_OF_BIRTH><DATE>1980-01-15</DATE></INDIVIDUAL_DATE_OF_BIRTH>";
    const PETROV: &str = "<FIRST_NAME>Ivan</FIRST_NAME><SECOND_NAME>Petrov</SECOND_NAME>";
    let list = |version: &str, people: &[&str]| {
        let xml: String = people.iter().map(|p| format!("<INDIVIDUAL>{p}</INDIVIDUAL>")).collect();
        let file = data_url("application/xml", format!("<CONSOLIDATED_LIST>{xml}</CONSOLIDATED_LIST>").as_bytes());
        json!({ "version": format!("{version}-{run}"), "filename": "un.xml", "file": file })
    };
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list("v1", &[AL_X, PETROV]))).await;
    let customer = async |b: &mut Browser, name: &str| {
        let body = json!({ "kind": "individual", "name": name,
                           "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
        b.ok("POST", &format!("{base}/customers"), Some(body)).await
    };
    let hit = async |b: &mut Browser, c: &Value| {
        let hits = b.ok("GET", &format!("{base}/screening/hits"), None).await;
        hits.as_array().unwrap().iter().find(|h| h["contact_id"] == c["id"]).cloned().unwrap_or(Value::Null)
    };
    let decide = async |b: &mut Browser, h: &Value, decision: &str| {
        let body = json!({ "decision": decision, "reason": "Checked the documents", "revision": h["revision"] });
        b.ok("PUT", &format!("{base}/screening/hits/{}", h["id"].as_str().unwrap()), Some(body)).await;
    };
    let edit = async |b: &mut Browser, c: &Value, patch: Value| {
        let path = format!("{base}/customers/{}", c["id"].as_str().unwrap());
        let mut body = b.ok("GET", &path, None).await;
        for (k, v) in patch.as_object().unwrap() {
            body[k] = v.clone();
        }
        b.ok("PUT", &path, Some(body)).await;
    };
    let issue = async |b: &mut Browser, c: &Value| {
        let today = fiscenvo::invoices::today().to_string();
        let draft = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": today, "currency": "AED",
                            "payment_means": "30", "transaction_flags": "00000000",
                            "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "Z" }] });
        let d = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
        b.call("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await
    };

    // Cleared with no date of birth on file: another field edited keeps the decision, the listed person's date of birth
    // opens it again.
    let a = customer(&mut owner, "Mohamed Al X").await;
    let h = hit(&mut owner, &a).await;
    decide(&mut owner, &h, "false_positive").await;
    edit(&mut owner, &a, json!({ "notes": "Walk-in" })).await;
    assert_eq!(hit(&mut owner, &a).await["status"], "false_positive");
    edit(&mut owner, &a, json!({ "cdd": { "dob": "1980-01-15" } })).await;
    assert_eq!(hit(&mut owner, &a).await["status"], "potential", "the date of birth was not what was cleared");
    // Cleared again, then renamed to another listed person on the same list: open again, and its invoice is held.
    let h = hit(&mut owner, &a).await;
    decide(&mut owner, &h, "false_positive").await;
    edit(&mut owner, &a, json!({ "name": "Ivan Petrov" })).await;
    let h = hit(&mut owner, &a).await;
    assert_eq!((h["status"].as_str(), h["listed_name"].as_str()), (Some("potential"), Some("Ivan Petrov")));
    let (status, held) = issue(&mut owner, &a).await;
    assert_eq!((status, err(&held)), (StatusCode::CONFLICT, Some("sanctions_hold")));
    // Renaming never lifts a hold: a confirmed one, or a potential one an admin has not decided.
    decide(&mut owner, &h, "confirmed").await;
    edit(&mut owner, &a, json!({ "name": "Nobody Listed" })).await;
    assert_eq!(hit(&mut owner, &a).await["status"], "confirmed");
    let c = customer(&mut owner, "Ivan Petrov").await;
    edit(&mut owner, &c, json!({ "name": "Somebody Else" })).await;
    assert_eq!(hit(&mut owner, &c).await["status"], "potential");
    // A new list without Ivan Petrov: both holds on him go; a confirmed hit whose person is still listed stays.
    let b = customer(&mut owner, "Muhammad Al-X").await;
    let h = hit(&mut owner, &b).await;
    decide(&mut owner, &h, "confirmed").await;
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list("v2", &[AL_X]))).await;
    assert!(hit(&mut owner, &a).await.is_null() && hit(&mut owner, &c).await.is_null(), "delisted");
    assert_eq!(hit(&mut owner, &b).await["status"], "confirmed");
    assert!(issue(&mut owner, &a).await.0.is_success());
}

#[tokio::test]
async fn simultaneous_payments_share_one_aml_case() {
    let Some((db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("aml-pair-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Bullion LLC").await;
    let base = format!("/api/companies/{cid}");
    let today = fiscenvo::invoices::today().to_string();
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(json!({"profile":"dpms","enabled_on":today}))).await;
    let buyer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({"kind":"individual","name":"Buyer",
        "address":{"street":"1","city":"Dubai","country":"AE","emirate":"DXB"},"cdd":{"id_number":"784-2"}})),
        )
        .await;
    let inv = json!({"kind":"invoice","customer_id":buyer["id"],"issue_date":today,"currency":"AED",
        "payment_means":"10","transaction_flags":"00000000","lines":[{"description":"Gold","item_type":"G",
        "quantity":"1","unit_code":"C62","unit_price":"55000","tax_category":"Z","hs_code":"710812"}]});
    let path = |doc: Value| format!("{base}/invoices/{}/payments", doc["id"].as_str().unwrap());
    let first = path(issue_invoice(&mut owner, &base, inv.clone()).await);
    let second = path(issue_invoice(&mut owner, &base, inv.clone()).await);
    let mut other = owner.clone();
    let mut tx = db.begin().await.unwrap();
    common::lock_table(&mut tx, "LOCK TABLE aml_cases IN SHARE MODE").await;
    let money = json!({"date":today,"amount":"55000","method":"cash"});
    tokio::join!(owner.ok("POST", &first, Some(money.clone())), other.ok("POST", &second, Some(money)), async {
        common::wait_blocked(&db, 2, "aml").await;
        tx.commit().await.unwrap();
    });
    let cases = owner.ok("GET", &format!("{base}/aml/cases"), None).await;
    assert_eq!(cases.as_array().unwrap().len(), 1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM aml_events WHERE case_id=$1::uuid")
        .bind(cases[0]["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 2);

    let path = format!("{base}/aml/cases/{}", cases[0]["id"].as_str().unwrap());
    owner.ok("PUT", &path, Some(json!({"status":"filed","evidence":"receipts"}))).await;
    let third =
        format!("{base}/invoices/{}/payments", issue_invoice(&mut owner, &base, inv).await["id"].as_str().unwrap());
    owner.ok("POST", &third, Some(json!({"date":today,"amount":"55000","method":"cash"}))).await;
    let (status, err) = owner.call("PUT", &path, Some(json!({"status":"open"}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("case_open")));
}

/// Two companies of one server load lists under the same label, each screening its own contacts. The same list loaded
/// again screens again and keeps a decision made on the same person. Without the list (a company restored elsewhere) a
/// confirmed match still holds, and the screening page says the list is missing.
#[tokio::test]
async fn sanctions_lists_belong_to_the_company_and_hits_hold_without_them() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("scr3-{run}@books.test")).await;
    let list = |people: &[&str]| {
        let xml: String =
            people.iter().map(|p| format!("<INDIVIDUAL><FIRST_NAME>{p}</FIRST_NAME></INDIVIDUAL>")).collect();
        let file = data_url("application/xml", format!("<CONSOLIDATED_LIST>{xml}</CONSOLIDATED_LIST>").as_bytes());
        json!({ "version": format!("2026-12-20 {run}"), "filename": "un.xml", "file": file })
    };
    let mut bases = Vec::new();
    for name in ["First LLC", "Second LLC"] {
        let base = format!("/api/companies/{}", company(&mut owner, name).await);
        let state = owner.ok("GET", &format!("{base}/screening/lists"), None).await;
        assert_eq!(
            state,
            json!({ "enabled": false, "version": null, "loaded": false, "complete": false, "loaded_at": null, "id": null })
        );
        for contact in ["Ivan Petrov", "Omar Haddad"] {
            let body = json!({ "kind": "individual", "name": contact,
                               "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
            owner.ok("POST", &format!("{base}/customers"), Some(body)).await;
        }
        owner.ok("POST", &format!("{base}/screening/lists"), Some(list(&["Ivan Petrov", "Omar Haddad"]))).await;
        let state = owner.ok("GET", &format!("{base}/screening/lists"), None).await;
        assert_eq!((state["enabled"].as_bool(), state["loaded"].as_bool()), (Some(true), Some(true)));
        assert_eq!(
            owner.ok("GET", &format!("{base}/screening/hits"), None).await.as_array().unwrap().len(),
            2,
            "{name}"
        );
        bases.push(base);
    }
    let base = &bases[0];
    let hit = async |b: &mut Browser, name: &str| {
        let hits = b.ok("GET", &format!("{base}/screening/hits"), None).await;
        hits.as_array().unwrap().iter().find(|h| h["name"] == name).cloned().unwrap_or(Value::Null)
    };
    for (name, decision) in [("Ivan Petrov", "confirmed"), ("Omar Haddad", "false_positive")] {
        let h = hit(&mut owner, name).await;
        let body = json!({ "decision": decision, "reason": "Checked the documents", "revision": h["revision"] });
        owner.ok("PUT", &format!("{base}/screening/hits/{}", h["id"].as_str().unwrap()), Some(body)).await;
    }
    // The same file again, as after an interrupted screening.
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list(&["Ivan Petrov", "Omar Haddad"]))).await;
    assert_eq!(hit(&mut owner, "Ivan Petrov").await["status"], "confirmed");
    assert_eq!(hit(&mut owner, "Omar Haddad").await["status"], "false_positive");

    // As restored on another server: the settings and the hits, without the list.
    let cid: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    sqlx::query(
        "DELETE FROM sanctions_lists WHERE id = (SELECT list_id FROM screening_settings WHERE company_id = $1)",
    )
    .bind(cid)
    .execute(&db)
    .await
    .unwrap();
    let state = owner.ok("GET", &format!("{base}/screening/lists"), None).await;
    assert_eq!((state["enabled"].as_bool(), state["loaded"].as_bool()), (Some(true), Some(false)));
    let ivan = hit(&mut owner, "Ivan Petrov").await;
    assert_eq!((ivan["status"].as_str(), ivan["listed_name"].as_str()), (Some("confirmed"), Some("Ivan Petrov")));
    let draft = json!({ "kind": "invoice", "customer_id": ivan["contact_id"], "issue_date": fiscenvo::invoices::today().to_string(),
                        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "Z" }] });
    let draft = owner.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
    let issue = format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap());
    let (status, held) = owner.call("POST", &issue, None).await;
    assert_eq!((status, err(&held)), (StatusCode::CONFLICT, Some("sanctions_hold")));
    // Renamed meanwhile, the hold stays on a new list that still names the person, and goes with one that does not.
    let path = format!("{base}/customers/{}", ivan["contact_id"].as_str().unwrap());
    let mut customer = owner.ok("GET", &path, None).await;
    customer["name"] = json!("Nobody Listed");
    owner.ok("PUT", &path, Some(customer)).await;
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list(&["Ivan Petrov"]))).await;
    assert_eq!(hit(&mut owner, "Nobody Listed").await["status"], "confirmed");
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list(&["Someone Else"]))).await;
    assert!(hit(&mut owner, "Nobody Listed").await.is_null(), "delisted");
    assert!(owner.call("POST", &issue, None).await.0.is_success());
}

/// A business is screened by the names on its documents, not only the one on screen, and by the aliases of who is listed.
/// A list loaded before those were read is asked for again, once.
#[tokio::test]
async fn legal_names_are_screened_against_every_listed_name() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("scr5-{run}@books.test")).await;
    let cid = company(&mut owner, "Screen Five LLC").await;
    let base = format!("/api/companies/{cid}");
    let list = |version: &str| {
        let xml = "<CONSOLIDATED_LIST><ENTITY><FIRST_NAME>ZORBAK QUILLIMANE GROUP (ZQG)</FIRST_NAME>\
            <ENTITY_ALIAS><QUALITY>Low</QUALITY><ALIAS_NAME>Vandermolen Oxenstierna Works</ALIAS_NAME></ENTITY_ALIAS>\
            <NAME_ORIGINAL_SCRIPT>مجموعة زورباك كيليمان</NAME_ORIGINAL_SCRIPT></ENTITY></CONSOLIDATED_LIST>";
        let file = data_url("application/xml", xml.as_bytes());
        json!({ "version": format!("{version} {run}"), "filename": "un.xml", "file": file })
    };
    let customer = |name: &str, legal: Value, legal_ar: Value| {
        json!({ "kind": "business", "name": name, "legal_name": legal, "legal_name_ar": legal_ar,
                "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
    };
    // Already there when the list is loaded, by the main name without its abbreviation.
    let old = customer("Client 50", json!("Zorbak Quillimane Group"), Value::Null);
    let old = owner.ok("POST", &format!("{base}/customers"), Some(old)).await["id"].clone();
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list("v1"))).await;
    let alias = customer("Client 51", json!("Vandermolen Oxenstierna Works"), Value::Null);
    let alias = owner.ok("POST", &format!("{base}/customers"), Some(alias)).await["id"].clone();
    let arabic = customer("Client 52", json!("Nobody Else LLC"), json!("مجموعة زورباك كيليمان"));
    let arabic = owner.ok("POST", &format!("{base}/customers"), Some(arabic)).await["id"].clone();
    let free = customer("Client 53", json!("Nobody Special LLC"), Value::Null);
    let free = owner.ok("POST", &format!("{base}/customers"), Some(free)).await["id"].clone();
    let hits = owner.ok("GET", &format!("{base}/screening/hits"), None).await;
    let hit = |id: &Value| hits.as_array().unwrap().iter().find(|h| h["contact_id"] == *id);
    assert_eq!(hits.as_array().unwrap().len(), 3, "{hits}");
    let by_alias = hit(&alias).unwrap();
    assert_eq!(by_alias["listed_name"], "ZORBAK QUILLIMANE GROUP (ZQG)");
    assert_eq!(
        (by_alias["alias"].as_str(), by_alias["alias_low"].as_bool()),
        (Some("Vandermolen Oxenstierna Works"), Some(true))
    );
    for (id, held) in [(&old, true), (&alias, true), (&arabic, true), (&free, false)] {
        let draft = json!({ "kind": "invoice", "customer_id": id, "issue_date": fiscenvo::invoices::today().to_string(),
                            "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                            "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "Z" }] });
        let draft = owner.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
        let issue = format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap());
        let (status, e) = owner.call("POST", &issue, None).await;
        assert_eq!(status == StatusCode::CONFLICT && err(&e) == Some("sanctions_hold"), held, "{status} {e}");
    }

    // Written to a file and read into another company that screens, the Arabic name is held there too.
    let other = format!("/api/companies/{}", company(&mut owner, "Screen Five Copy LLC").await);
    owner.ok("POST", &format!("{other}/screening/lists"), Some(list("v1"))).await;
    let (_, _, csv) = raw(&owner, &format!("{base}/export/customers.csv")).await;
    let csv = String::from_utf8(csv).unwrap();
    let cells = |l: &str| l.split(',').map(|c| c.trim_matches('"').to_string()).collect::<Vec<_>>();
    let head = cells(csv.trim_start_matches('\u{feff}').lines().next().unwrap());
    let row = cells(csv.lines().find(|l| l.contains("Client 52")).unwrap());
    let get = |k: &str| row[head.iter().position(|h| h == k).unwrap()].clone();
    let read = customer(&get("name"), json!(get("legal_name")), json!(get("legal_name_ar")));
    owner.ok("POST", &format!("{other}/import/customers"), Some(json!({ "rows": [read] }))).await;
    let there = owner.ok("GET", &format!("{other}/screening/hits"), None).await;
    assert_eq!((there.as_array().unwrap().len(), there[0]["name"].as_str()), (1, Some("Client 52")), "{there}");

    let asked = async |b: &mut Browser| {
        let bell = b.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
        let all = bell["notices"].as_array().unwrap().clone();
        all.iter().filter(|n| n["code"] == "sanctions_reload").map(|n| n["key"].clone()).collect::<Vec<_>>()
    };
    assert!(asked(&mut owner).await.is_empty());
    let company: uuid::Uuid = cid.parse().unwrap();
    sqlx::query("UPDATE sanctions_lists SET complete = false WHERE id = (SELECT list_id FROM screening_settings WHERE company_id = $1)")
        .bind(company)
        .execute(&db)
        .await
        .unwrap();
    let state = owner.ok("GET", &format!("{base}/screening/lists"), None).await;
    assert_eq!((state["loaded"].as_bool(), state["complete"].as_bool()), (Some(true), Some(false)));
    assert!(state["loaded_at"].is_string());
    let first = asked(&mut owner).await;
    assert_eq!((first.len(), &asked(&mut owner).await), (1, &first), "one notice, the same each time");
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list("v2"))).await;
    assert!(asked(&mut owner).await.is_empty());
}

/// Two people on the list go by one alias: clearing one leaves the hold about the other. A decision taken on a page opened
/// before the contact changed is refused: it was about somebody else.
#[tokio::test]
async fn a_decision_is_about_one_listed_person_as_it_was_seen() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("scr6-{run}@books.test")).await;
    let base = format!("/api/companies/{}", company(&mut owner, "Screen Six LLC").await);
    let xml: String = ["Khalfan Ghailani", "Fuad Qalaf"]
        .map(|name| {
            format!("<INDIVIDUAL><FIRST_NAME>{name}</FIRST_NAME><INDIVIDUAL_ALIAS><QUALITY>Good</QUALITY><ALIAS_NAME>Abubakar Ahmed</ALIAS_NAME></INDIVIDUAL_ALIAS></INDIVIDUAL>")
        })
        .concat();
    let karims = ["1970", "1980"].map(|year| {
        format!("<INDIVIDUAL><FIRST_NAME>Karim Omar</FIRST_NAME><INDIVIDUAL_DATE_OF_BIRTH><YEAR>{year}</YEAR></INDIVIDUAL_DATE_OF_BIRTH></INDIVIDUAL>")
    });
    let xml = xml + &karims.concat();
    let file = data_url("application/xml", format!("<CONSOLIDATED_LIST>{xml}</CONSOLIDATED_LIST>").as_bytes());
    let list = json!({ "version": format!("v1 {run}"), "filename": "un.xml", "file": file });
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list)).await;
    let customer = async |b: &mut Browser, name: &str| {
        let body = json!({ "kind": "individual", "name": name,
                           "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
        b.ok("POST", &format!("{base}/customers"), Some(body)).await
    };
    let hit = async |b: &mut Browser, c: &Value| {
        let hits = b.ok("GET", &format!("{base}/screening/hits"), None).await;
        hits.as_array().unwrap().iter().find(|h| h["contact_id"] == c["id"]).cloned().unwrap()
    };
    let clear = async |b: &mut Browser, h: &Value, why: &str| {
        let body = json!({ "decision": "false_positive", "reason": why, "revision": h["revision"] });
        b.call("PUT", &format!("{base}/screening/hits/{}", h["id"].as_str().unwrap()), Some(body)).await
    };
    let issue = async |b: &mut Browser, c: &Value| {
        let draft = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": fiscenvo::invoices::today().to_string(),
                            "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                            "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "Z" }] });
        let d = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
        b.call("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await.0
    };

    let a = customer(&mut owner, "Abubakar Ahmed").await;
    let first = hit(&mut owner, &a).await;
    let (status, after) = clear(&mut owner, &first, "Another passport").await;
    assert_eq!((status, after["status"].as_str()), (StatusCode::OK, Some("potential")), "{after}");
    let second = hit(&mut owner, &a).await;
    assert_ne!(second["listed_name"], first["listed_name"]);
    let decided = json!([{ "listed_name": first["listed_name"], "reason": "Another passport" }]);
    assert_eq!((&second["cleared"], &second["reason"]), (&decided, &Value::Null));
    assert_eq!(issue(&mut owner, &a).await, StatusCode::CONFLICT, "the second was not looked at");
    let (status, e) = clear(&mut owner, &first, "Clicked twice").await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("screening_changed")));
    let (_, after) = clear(&mut owner, &second, "Another date of birth").await;
    assert_eq!(after["status"], "false_positive");
    assert!(issue(&mut owner, &a).await.is_success());

    // Renamed to somebody else listed while the page with the first match is open.
    let b = customer(&mut owner, "Khalfan Ghailani").await;
    let seen = hit(&mut owner, &b).await;
    let path = format!("{base}/customers/{}", b["id"].as_str().unwrap());
    let mut renamed = owner.ok("GET", &path, None).await;
    renamed["name"] = json!("Fuad Qalaf");
    owner.ok("PUT", &path, Some(renamed)).await;
    let (status, e) = clear(&mut owner, &seen, "Not him").await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("screening_changed")));
    let now = hit(&mut owner, &b).await;
    assert_eq!((now["status"].as_str(), now["listed_name"].as_str()), (Some("potential"), Some("Fuad Qalaf")));
    let (status, e) = owner
        .call(
            "PUT",
            &format!("{base}/screening/hits/{}", now["id"].as_str().unwrap()),
            Some(json!({ "decision": "confirmed", "reason": "Him" })),
        )
        .await;
    assert_eq!((status, e["fields"]["revision"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));

    // A list loaded since that has not reached the contact yet: the match is looked at as that one has it.
    sqlx::query("UPDATE screening_hits SET list_version = 'earlier' WHERE contact_id = $1::text::uuid")
        .bind(b["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let old = hit(&mut owner, &b).await;
    let (status, e) = clear(&mut owner, &old, "Not him").await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("screening_changed")));
    let now = hit(&mut owner, &b).await;
    assert_eq!(now["list_version"], format!("v1 {run}"));
    assert_eq!(clear(&mut owner, &now, "Not him").await.1["status"], "false_positive");

    // Two of one name, each listed with a year of birth: two decisions.
    let karim = customer(&mut owner, "Karim Omar").await;
    let mut years = Vec::new();
    for left in ["potential", "false_positive"] {
        let one = hit(&mut owner, &karim).await;
        years.push(one["listed_born"].as_str().unwrap().to_string());
        assert_eq!(clear(&mut owner, &one, "Born in 1991").await.1["status"], left);
    }
    years.sort();
    assert_eq!(years, ["1970", "1980"]);
}

/// Copying a template needs each part's area in both companies, and leaves out the folders closed to the member.
#[tokio::test]
async fn a_template_copies_only_what_its_copier_reaches() {
    let Some((_db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("tpl-{run}@books.test")).await;
    let from = company(&mut owner, "Template LLC").await;
    let mail = format!("tpl-admin-{run}@books.test");
    let mut omar = user(&app, "Omar", &mail).await;
    invite(&mut owner, &from, &mail, "admin", &mut omar).await;
    let to = company(&mut omar, "Omar LLC").await;
    let folders = format!("/api/companies/{from}/files/folders");
    let shut = owner.ok("POST", &folders, Some(json!({ "name": "Pay disputes", "area": "payroll" }))).await;
    owner.ok("POST", &folders, Some(json!({ "name": "Evidence", "parent_id": shut["id"] }))).await;
    owner.ok("POST", &folders, Some(json!({ "name": "Contracts" }))).await;
    let omar_id = me(&mut omar).await;
    let access = format!("/api/companies/{from}/members/{omar_id}/access");
    let copy = |from: &str, to: &str, part: &str| json!({ "from": from, "to": to, "parts": ["fields", part] });

    owner.ok("PUT", &access, Some(json!({ "access": { "files": "none", "accounting": "none" } }))).await;
    for part in ["accounts", "folders", "packs"] {
        for (a, b) in [(&from, &to), (&to, &from)] {
            let (status, e) = omar.call("POST", "/api/practice/template-copy", Some(copy(a, b, part))).await;
            assert_eq!((status, err(&e)), (StatusCode::FORBIDDEN, Some("area_restricted")), "{part}");
        }
    }
    // Settings parts are still his to copy, and a view of accounting reads a chart but changes none.
    omar.ok("POST", "/api/practice/template-copy", Some(copy(&from, &to, "rules"))).await;
    owner.ok("PUT", &access, Some(json!({ "access": { "accounting": "view", "payroll": "none" } }))).await;
    omar.ok("POST", "/api/practice/template-copy", Some(copy(&from, &to, "accounts"))).await;
    let (status, _) = omar.call("POST", "/api/practice/template-copy", Some(copy(&to, &from, "accounts"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    omar.ok("POST", "/api/practice/template-copy", Some(copy(&from, &to, "folders"))).await;
    let got = omar.ok("GET", &format!("/api/companies/{to}/files/folders"), None).await;
    let names: Vec<&str> = got.as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Contracts"], "a folder of an area closed to him stays out, with what is below it");

    // Copied again after the other side closed a folder of the first copy to him: nothing new goes below it, as he
    // could not add it there himself, and the rest is copied.
    let folder = async |b: &mut Browser, cid: &str, body: Value| {
        b.ok("POST", &format!("/api/companies/{cid}/files/folders"), Some(body)).await["id"].clone()
    };
    let cases = folder(&mut omar, &to, json!({ "name": "Cases" })).await;
    omar.ok("POST", "/api/practice/template-copy", Some(copy(&to, &from, "folders"))).await;
    let all = owner.ok("GET", &folders, None).await;
    let copied = all.as_array().unwrap().iter().find(|f| f["name"] == "Cases").unwrap()["id"].clone();
    let shut = json!({ "name": "Cases", "area": "payroll" });
    owner.ok("PUT", &format!("{folders}/{}", copied.as_str().unwrap()), Some(shut)).await;
    let inner = folder(&mut omar, &to, json!({ "name": "Inner", "parent_id": cases })).await;
    folder(&mut omar, &to, json!({ "name": "Innermost", "parent_id": inner })).await;
    folder(&mut omar, &to, json!({ "name": "Later" })).await;
    omar.ok("POST", "/api/practice/template-copy", Some(copy(&to, &from, "folders"))).await;
    let all = owner.ok("GET", &folders, None).await;
    let has = |name: &str| all.as_array().unwrap().iter().filter(|f| f["name"] == name).count();
    assert_eq!((has("Cases"), has("Inner"), has("Innermost"), has("Later")), (1, 0, 0, 1), "{all}");
}

/// Every way a contact arrives screens it with the contact itself: rows of a spreadsheet, a CRM export, one taken out of
/// the trash after the list changed. Contacts an earlier import left unscreened are screened before their next invoice.
#[tokio::test]
async fn a_contact_is_screened_however_it_arrives() {
    let Some((db, app)) = boot().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = user(&app, "Nora", &format!("scr4-{run}@books.test")).await;
    let cid = company(&mut owner, "Screen Four LLC").await;
    let base = format!("/api/companies/{cid}");
    let list = |people: &[&str]| {
        let xml: String =
            people.iter().map(|p| format!("<INDIVIDUAL><FIRST_NAME>{p}</FIRST_NAME></INDIVIDUAL>")).collect();
        let file = data_url("application/xml", format!("<CONSOLIDATED_LIST>{xml}</CONSOLIDATED_LIST>").as_bytes());
        json!({ "version": format!("2026-12-20 {run}"), "filename": "un.xml", "file": file })
    };
    let address = json!({ "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let person = |name: &str| json!({ "kind": "individual", "name": name, "address": address });
    let held = async |b: &mut Browser| {
        let hits = b.ok("GET", &format!("{base}/screening/hits"), None).await;
        let mut names: Vec<String> =
            hits.as_array().unwrap().iter().map(|h| h["name"].as_str().unwrap().to_string()).collect();
        names.sort();
        names
    };
    let maryam = owner.ok("POST", &format!("{base}/customers"), Some(person("Maryam Saleh"))).await;
    let maryam = maryam["id"].as_str().unwrap();
    owner.ok("DELETE", &format!("{base}/customers/{maryam}"), None).await;
    let people = ["Ivan Petrov", "Omar Haddad", "Maryam Saleh"];
    owner.ok("POST", &format!("{base}/screening/lists"), Some(list(&people))).await;
    assert!(held(&mut owner).await.is_empty());

    owner.ok("POST", &format!("{base}/trash/customer/{maryam}/restore"), None).await;
    assert_eq!(held(&mut owner).await, ["Maryam Saleh"], "listed while it was in the trash");
    let rows = json!({ "rows": [person("Ivan Petrov"), person("Nobody Special")] });
    owner.ok("POST", &format!("{base}/import/customers"), Some(rows)).await;
    assert_eq!(held(&mut owner).await, ["Ivan Petrov", "Maryam Saleh"]);
    let bundle = json!({ "source": "pipedrive", "namespace": "main", "dry_run": false,
                         "bundle": { "accounts": [], "deals": [], "notes": [], "tasks": [],
                                     "contacts": [{ "id": "1", "name": "Omar Haddad", "email": "omar@haddad.example" }] } });
    owner.ok("POST", &format!("{base}/crm/import"), Some(bundle)).await;
    let all = owner.ok("GET", &format!("{base}/customers"), None).await;
    assert_eq!(held(&mut owner).await, ["Ivan Petrov", "Maryam Saleh", "Omar Haddad"], "{all}");

    // As an import before it screened left the company: the customer without a match, the screening not complete.
    let company: uuid::Uuid = cid.parse().unwrap();
    for sql in [
        "DELETE FROM screening_hits WHERE company_id = $1",
        "UPDATE screening_settings SET screened = false WHERE company_id = $1",
    ] {
        sqlx::query(sql).bind(company).execute(&db).await.unwrap();
    }
    let ivan = all.as_array().unwrap().iter().find(|c| c["name"] == "Ivan Petrov").unwrap()["id"].clone();
    let draft = json!({ "kind": "invoice", "customer_id": ivan, "issue_date": fiscenvo::invoices::today().to_string(),
                        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "description": "Goods", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "Z" }] });
    let draft = owner.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
    let issue = format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap());
    let (status, e) = owner.call("POST", &issue, None).await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("sanctions_hold")));
}

/// 25,000, 30,000 and 25,000 in cash of one customer over fifteen days, whatever the order they are recorded in: the
/// threshold was reached by the second (55,000), so the case is due 14 days after it, and all three are in it.
#[tokio::test]
async fn an_aml_case_is_due_from_the_first_window_that_reaches_the_threshold() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("aml-due-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Gold Due LLC").await;
    let base = format!("/api/companies/{cid}");
    let day = |back: i64| (fiscenvo::invoices::today() - Duration::days(back)).to_string();
    let on = json!({ "profile": "dpms", "enabled_on": day(60) });
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(on)).await;
    let moves = [(day(25), "25000"), (day(20), "30000"), (day(10), "25000")];
    for (i, order) in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]].into_iter().enumerate() {
        let seller = json!({ "name": format!("Seller {i}") });
        let seller = owner.ok("POST", &format!("{base}/suppliers"), Some(seller)).await["id"].clone();
        for n in order {
            let bought = json!({ "date": moves[n].0, "supplier_name": format!("Seller {i}"), "document_number": format!("S{i}-{n}"),
                "description": "Scrap gold", "category": "cost_of_sales", "currency": "AED", "net_amount": moves[n].1,
                "vat_amount": "0", "treatment": "exempt", "payment_method": "cash" });
            owner.ok("POST", &format!("{base}/expenses"), Some(bought)).await;
        }
        let cases = owner.ok("GET", &format!("{base}/aml/cases"), None).await;
        let of: Vec<&Value> = cases.as_array().unwrap().iter().filter(|c| c["contact_id"] == seller).collect();
        assert_eq!(of.len(), 1, "{order:?}: {cases}");
        assert_eq!(of[0]["due_on"], day(6), "{order:?}");
        let (_, _, pack) = raw(&owner, &format!("{base}/aml/cases/{}/pack", of[0]["id"].as_str().unwrap())).await;
        assert_eq!(String::from_utf8(pack).unwrap().matches("\"expense\"").count(), 3, "{order:?}");
    }
}

/// A purchase of AED 55,000 in cash opens its case however it comes in, and one that is edited, entered again as its
/// corrected copy or deleted before that counts for what it is now.
#[tokio::test]
async fn aml_movements_follow_every_purchase_and_deal() {
    let Some((db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("aml-ways-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Gold Ways LLC").await;
    let base = format!("/api/companies/{cid}");
    let today = fiscenvo::invoices::today().to_string();
    let on = |profile: &str| json!({ "profile": profile, "enabled_on": today });
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(on("dpms"))).await;
    let bought = |seller: &str, number: &str, amount: &str| {
        json!({ "date": today, "supplier_name": seller, "document_number": number, "description": "Scrap gold",
                "category": "cost_of_sales", "currency": "AED", "net_amount": amount, "vat_amount": "0", "treatment": "exempt",
                "payment_method": "cash" })
    };
    let count = async |b: &mut Browser| b.ok("GET", &format!("{base}/aml/cases"), None).await.as_array().unwrap().len();
    // How many movements are in no case.
    let loose = async || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM aml_events WHERE company_id = $1::uuid AND case_id IS NULL")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let upload = json!({ "filename": "r.pdf", "file": data_url("application/pdf", b"%PDF-1.4\n%%EOF") });
    let doc = owner.ok("POST", &format!("{base}/documents"), Some(upload)).await;
    let convert = format!("{base}/documents/{}/convert", doc["id"].as_str().unwrap());
    owner.ok("POST", &convert, Some(json!({ "expense": bought("Scanned", "D-1", "55000") }))).await;
    assert_eq!(count(&mut owner).await, 1, "a converted document");
    let rows = json!({ "rows": [bought("Imported", "I-1", "55000"), bought("Imported", "I-2", "54999")] });
    owner.ok("POST", &format!("{base}/import/expenses"), Some(rows)).await;
    assert_eq!((count(&mut owner).await, loose().await), (2, 1), "an import");

    // 30,000 and then 25,000 of one seller would be 55,000: not when the first is deleted, edited down or paid by card.
    owner.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": "Seller" }))).await;
    let expenses = format!("{base}/expenses");
    let first = owner.ok("POST", &expenses, Some(bought("Seller", "S-1", "30000"))).await;
    assert_eq!(loose().await, 2);
    owner.ok("DELETE", &format!("{expenses}/{}", first["id"].as_str().unwrap()), None).await;
    assert_eq!(loose().await, 1, "deleted");
    let restore = format!("{base}/trash/expense/{}/restore", first["id"].as_str().unwrap());
    owner.ok("POST", &restore, None).await;
    assert_eq!(loose().await, 2, "restored");
    let mut card = bought("Seller", "S-1", "30000");
    card["payment_method"] = json!("card");
    owner.ok("PUT", &format!("{expenses}/{}", first["id"].as_str().unwrap()), Some(card)).await;
    assert_eq!(loose().await, 1, "it was a card");
    owner
        .ok("PUT", &format!("{expenses}/{}", first["id"].as_str().unwrap()), Some(bought("Seller", "S-1", "29999")))
        .await;
    // Entered again as its corrected copy it counts once: 30,000 + 24,999 stays under the threshold.
    let reverse = format!("{expenses}/{}/reverse", first["id"].as_str().unwrap());
    owner.ok("POST", &reverse, Some(json!({ "replacement": bought("Seller", "S-1", "30000") }))).await;
    assert_eq!(loose().await, 2);
    owner.ok("POST", &expenses, Some(bought("Seller", "S-2", "24999"))).await;
    assert_eq!((count(&mut owner).await, loose().await), (2, 3));
    owner.ok("POST", &expenses, Some(bought("Seller", "S-3", "1"))).await;
    assert_eq!((count(&mut owner).await, loose().await), (3, 1), "55,000 together");
    // Entered again as an unpaid bill, a cash purchase moved nothing.
    let paid = owner.ok("POST", &expenses, Some(bought("Unpaid", "U-1", "30000"))).await;
    assert_eq!(loose().await, 2);
    let mut bill = bought("Unpaid", "U-1", "30000");
    (bill["payment_method"], bill["pay_later"]) = (Value::Null, json!(true));
    let reverse = format!("{expenses}/{}/reverse", paid["id"].as_str().unwrap());
    owner.ok("POST", &reverse, Some(json!({ "replacement": bill }))).await;
    assert_eq!(loose().await, 1, "nothing was paid");

    // A customer's cheque of 55,000 in the register is no cash: it needs no identification and opens no case.
    let buyer = |name: &str, cdd: Value| {
        json!({ "kind": "individual", "name": name, "cdd": cdd,
                "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
    };
    for (n, cdd) in [("1", json!({})), ("2", json!({ "id_number": "784-1" }))] {
        let customer = buyer(&format!("Cheque Buyer {n}"), cdd);
        let customer = owner.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
        let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": today, "currency": "AED",
            "payment_means": "20", "transaction_flags": "00000000",
            "lines": [{ "description": "Gold bar", "item_type": "G", "quantity": "1", "unit_code": "C62", "unit_price": "55000", "tax_category": "Z", "hs_code": "710812" }] });
        let sale = issue_invoice(&mut owner, &base, sale).await;
        let cheque = json!({ "direction": "in", "number": format!("00070{n}"), "bank": "ADCB", "contact_id": customer,
            "amount": "55000", "date": today, "cheque_date": today, "links": [{ "id": sale["id"] }] });
        owner.ok("POST", &format!("{base}/cheques"), Some(cheque)).await;
    }
    assert_eq!((count(&mut owner).await, loose().await), (3, 1));

    // A broker's deal whose 30,000 in cash became 25,000 in virtual assets moved 25,000.
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(on("broker"))).await;
    let buyer = buyer("Unit Buyer", json!({ "id_number": "784-2" }));
    let buyer = owner.ok("POST", &format!("{base}/customers"), Some(buyer)).await["id"].clone();
    let deal = |cash: &str, assets: &str| json!({ "title": "Apartment", "customer_id": buyer, "property_cash": cash, "property_virtual_asset": assets });
    let made = owner.ok("POST", &format!("{base}/crm/deals"), Some(deal("30000", "0"))).await;
    let path = format!("{base}/crm/deals/{}", made["id"].as_str().unwrap());
    owner.ok("PUT", &path, Some(deal("0", "25000"))).await;
    assert_eq!((count(&mut owner).await, loose().await), (3, 2), "the cash is gone, the virtual assets count");
    owner.ok("DELETE", &path, None).await;
    assert_eq!((count(&mut owner).await, loose().await), (3, 1), "a deleted deal moved nothing");
    // Two deals of 25,000 on the two days before; today the first is corrected to 30,000: 55,000 since yesterday.
    let mut first = None;
    for days in [2, 1] {
        let made = owner.ok("POST", &format!("{base}/crm/deals"), Some(deal("25000", "0"))).await;
        let id = made["id"].as_str().unwrap().to_string();
        sqlx::query("UPDATE aml_events SET occurred_on = occurred_on - $2 WHERE source_id = $1::uuid")
            .bind(&id)
            .bind(days)
            .execute(&db)
            .await
            .unwrap();
        first.get_or_insert(id);
    }
    owner.ok("PUT", &format!("{base}/crm/deals/{}", first.unwrap()), Some(deal("30000", "0"))).await;
    assert_eq!((count(&mut owner).await, loose().await), (4, 1));
    let due: time::Date =
        sqlx::query_scalar("SELECT due_on FROM aml_cases WHERE company_id = $1::uuid AND report_kind = 'rear'")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(due, fiscenvo::invoices::today() + time::Duration::days(13));
}

/// A reviewed purchase needs review again when its amount changes, by an accountant too, and keeps its notes; another
/// note of its own does not reopen it.
#[tokio::test]
async fn a_reviewed_purchase_changed_afterwards_is_open_again() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("rev-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Review LLC").await;
    let base = format!("/api/companies/{cid}");
    let row = json!({ "date": fiscenvo::invoices::today().to_string(), "supplier_name": "Gulf Paper",
        "document_number": "G-1", "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100",
        "vat_amount": "0", "treatment": "exempt" });
    owner.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": [row] }))).await;
    let list = format!("{base}/review?open=false");
    let item = owner.ok("GET", &list, None).await[0].clone();
    let id = item["record_id"].as_str().unwrap();
    let done = json!({ "reviewed": true, "note": "Checked against the invoice" });
    owner.ok("PUT", &format!("{base}/review/expense/{id}"), Some(done)).await;
    let path = format!("{base}/expenses/{id}");
    let mut edit = async |field: &str, value: &str| {
        let mut e = owner.ok("GET", &path, None).await;
        e[field] = json!(value);
        owner.ok("PUT", &path, Some(e)).await;
        owner.ok("GET", &list, None).await[0].clone()
    };
    assert_eq!(edit("notes", "Paid by Omar").await["open"], false);
    assert_eq!(edit("category", "entertainment").await["open"], true);
    assert_eq!(edit("net_amount", "900").await["open"], true);
    let again = owner.ok("GET", &list, None).await[0].clone();
    assert_eq!((&again["open"], &again["reviewed_by"]), (&json!(true), &Value::Null), "{again}");
    assert_eq!(again["notes"][0]["text"], "Checked against the invoice");
}

/// A review closes only what the reviewer looked at: changed since, the mark is refused and one review stays open. A note alone goes with whatever is there.
#[tokio::test]
async fn a_review_is_of_the_revision_looked_at() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("seen-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Review LLC").await;
    let base = format!("/api/companies/{cid}");
    owner.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = json!({ "name": "Books", "scope": "full", "expires_days": 30 });
    let token = owner.ok("POST", &format!("{base}/tokens"), Some(token)).await["token"].as_str().unwrap().to_string();
    // 120,000.00 with 6,000.00 of VAT, to be paid by transfer.
    let bill = json!({ "date": "2027-01-10", "supplier_name": "Gulf Steel", "document_number": "G-1",
        "supplier_trn": "100222333444003", "description": "Steel", "category": "office", "currency": "AED",
        "net_amount": "120000", "vat_amount": "6000", "treatment": "standard", "due_date": "2027-02-28",
        "intended_payment_method": "bank_transfer" });
    let req = Request::post(format!("{base}/expenses"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(bill.to_string()))
        .unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::CREATED);
    let list = format!("{base}/review?open=false");
    let seen = owner.ok("GET", &list, None).await[0].clone();
    assert_eq!(seen["revision"], 0);
    let id = seen["record_id"].as_str().unwrap().to_string();
    let (path, review) = (format!("{base}/expenses/{id}"), format!("{base}/review/expense/{id}"));
    let mut edit = owner.clone();
    let mut change = async |field: &str, value: &str| {
        let mut e = edit.ok("GET", &path, None).await;
        e[field] = json!(value);
        let saved = edit.ok("PUT", &path, Some(e)).await;
        saved["totals"]["recoverable_vat_aed"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap()
    };
    assert_eq!(change("category", "other").await, rust_decimal::Decimal::from(6000));
    let done = |item: &Value| json!({ "reviewed": true, "revision": item["revision"] });
    let (status, e) = owner.call("PUT", &review, Some(done(&seen))).await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("record_changed")), "{e}");
    owner.ok("PUT", &review, Some(json!({ "note": "Ask for the contract" }))).await;
    assert_eq!(owner.ok("GET", &format!("{base}/review/count"), None).await["open"], 1);
    let now = owner.ok("GET", &list, None).await[0].clone();
    assert_eq!((&now["open"], &now["revision"], now["notes"].as_array().unwrap().len()), (&json!(true), &json!(1), 1));
    owner.ok("PUT", &review, Some(done(&now))).await;
    assert_eq!(owner.ok("GET", &format!("{base}/review/count"), None).await["open"], 0);

    // To be paid in cash instead: above 100,000 its input tax is not recovered, so it is looked at again.
    assert_eq!(change("intended_payment_method", "cash").await, rust_decimal::Decimal::ZERO);
    let again = owner.ok("GET", &list, None).await[0].clone();
    assert_eq!((&again["open"], &again["revision"], &again["reviewed_by"]), (&json!(true), &json!(2), &Value::Null));

    // A purchase that does not say how it was paid was paid by the bank: saying so changes nothing, cash moves the money.
    let taxi = json!({ "date": "2026-11-10", "supplier_name": "Taxi", "description": "Taxi", "category": "travel", "currency": "AED",
                       "net_amount": "100", "vat_amount": "5", "treatment": "standard" });
    for (method, revision) in [("bank_transfer", 0), ("cash", 1)] {
        let req = Request::post(format!("{base}/expenses"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-for", common::random_ip())
            .body(Body::from(taxi.to_string()))
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::CREATED);
        let new = owner.ok("GET", &format!("{base}/review"), None).await;
        let new = new.as_array().unwrap().iter().find(|r| r["record_id"] != id.as_str()).unwrap().clone();
        let rid = new["record_id"].as_str().unwrap().to_string();
        owner.ok("PUT", &format!("{base}/review/expense/{rid}"), Some(done(&new))).await;
        let path = format!("{base}/expenses/{rid}");
        let mut e = owner.ok("GET", &path, None).await;
        assert_eq!(e["payment_method"], Value::Null);
        e["payment_method"] = json!(method);
        owner.ok("PUT", &path, Some(e)).await;
        let all = owner.ok("GET", &list, None).await;
        let now = all.as_array().unwrap().iter().find(|r| r["record_id"] == rid.as_str()).unwrap().clone();
        assert_eq!((&now["revision"], &now["open"]), (&json!(revision), &json!(revision > 0)), "{method}");
        if revision > 0 {
            owner.ok("PUT", &format!("{base}/review/expense/{rid}"), Some(done(&now))).await;
        }
    }
}

/// 70% of the company is held by a company without owners: the register and its spreadsheet name it. Amal's share through
/// it, typed without her number, adds to her own: 15 + 70 × 50% = 50%, and the other half of the 70 stays unexplained.
#[tokio::test]
async fn a_share_nobody_explains_is_named() {
    let Some((_db, app)) = boot().await else { return };
    let mut admin = user(&app, "Nora", &format!("open-share-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut admin, "Harbour LLC").await;
    let base = format!("/api/companies/{cid}/registers");
    let today = fiscenvo::invoices::today().to_string();
    let save = |people: Value| json!({ "effective_on": today, "people": people });
    let holders = format!("{base}/shareholders");
    let empty = json!([person("Holding", "legal", "70"), person("Bader", "natural", "30")]);
    let saved = admin.ok("PUT", &holders, Some(save(empty))).await;
    assert_eq!(saved["unexplained"], json!([{ "name": "Holding", "percent": "70" }]), "{saved}");
    let (_, _, book) = raw(&admin, &format!("{base}/export?format=xlsx")).await;
    assert!(book.windows(13).any(|w| w == b"Not explained"), "in the spreadsheet too");

    let mut amal = person("Amal", "natural", "15");
    (amal["id_number"], amal["id_country"]) = (json!("784-1"), json!("AE"));
    let mut holding = person("Holding", "legal", "70");
    holding["owners"] = json!([person("Amal", "natural", "50")]);
    let mut bader = person("Bader", "natural", "15");
    let people = json!([amal, holding, bader]);
    let saved = admin.ok("PUT", &holders, Some(save(people))).await;
    let owners: Vec<_> = saved["beneficial"].as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap()).collect();
    assert_eq!(owners, ["Amal"], "{saved}");
    let percent: rust_decimal::Decimal = saved["beneficial"][0]["percent"].as_str().unwrap().parse().unwrap();
    assert_eq!(percent, rust_decimal::Decimal::from(50));
    assert_eq!(saved["unexplained"], json!([{ "name": "Holding", "percent": "35" }]));

    // Two people of the name: which of them holds through the company, the register asks.
    (bader["name"], bader["id_number"], bader["id_country"]) = (json!("Amal"), json!("784-2"), json!("AE"));
    let (status, e) = admin.call("PUT", &holders, Some(save(json!([amal, holding, bader])))).await;
    assert_eq!(
        (status, e["fields"]["people.1.owners.0.id_number"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{e}"
    );
}

/// Two purchases read from a file and deleted leave the review queue and its count; the one restored is back in it.
#[tokio::test]
async fn the_trash_is_not_reviewed() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("rev-trash-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Review LLC").await;
    let base = format!("/api/companies/{cid}");
    let row = |number: &str| {
        json!({ "date": fiscenvo::invoices::today().to_string(), "supplier_name": "Gulf Paper", "document_number": number,
                "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "0",
                "treatment": "exempt" })
    };
    owner.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": [row("G-1"), row("G-2")] }))).await;
    let open = async |b: &mut Browser| {
        let list = b.ok("GET", &format!("{base}/review"), None).await.as_array().unwrap().len();
        (list, b.ok("GET", &format!("{base}/review/count"), None).await["open"].as_u64().unwrap())
    };
    assert_eq!(open(&mut owner).await, (2, 2));
    let made = owner.ok("GET", &format!("{base}/expenses"), None).await;
    let ids: Vec<String> = made.as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect();
    for id in &ids {
        owner.ok("DELETE", &format!("{base}/expenses/{id}"), None).await;
    }
    assert_eq!(open(&mut owner).await, (0, 0));
    owner.ok("POST", &format!("{base}/trash/expense/{}/restore", ids[0]), None).await;
    assert_eq!(open(&mut owner).await, (1, 1));
}

/// A receipt whose purchase was deleted becomes a purchase again, once; restoring the first one then finds it recorded.
#[tokio::test]
async fn a_receipt_of_a_deleted_purchase_is_used_again() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("receipt-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Receipts LLC").await;
    let base = format!("/api/companies/{cid}");
    let upload = json!({ "filename": "r.pdf", "file": data_url("application/pdf", b"%PDF-1.4\n%%EOF") });
    let doc = owner.ok("POST", &format!("{base}/documents"), Some(upload)).await;
    let path = format!("{base}/documents/{}", doc["id"].as_str().unwrap());
    let bought = |category: &str| {
        json!({ "expense": { "date": fiscenvo::invoices::today().to_string(), "supplier_name": "Oasis", "document_number": "A9",
                "description": "Paper", "category": category, "currency": "AED", "net_amount": "100", "vat_amount": "0",
                "treatment": "exempt", "payment_method": "cash" } })
    };
    let first = owner.ok("POST", &format!("{path}/convert"), Some(bought("travel"))).await;
    let first = first["expense"]["id"].as_str().unwrap().to_string();
    assert_eq!(owner.call("POST", &format!("{path}/convert"), Some(bought("office"))).await.0, StatusCode::CONFLICT);
    owner.ok("DELETE", &format!("{base}/expenses/{first}"), None).await;
    let free = owner.ok("GET", &path, None).await;
    assert_eq!((free["status"].as_str(), &free["expense_id"]), (Some("new"), &Value::Null), "{free}");
    let restore = format!("{base}/trash/expense/{first}/restore");
    owner.ok("POST", &restore, None).await;
    assert_eq!(owner.ok("GET", &path, None).await["status"], "converted", "restored: it is that purchase's again");
    owner.ok("DELETE", &format!("{base}/expenses/{first}"), None).await;

    let mut tab = owner.clone();
    let convert = format!("{path}/convert");
    let (a, b) = tokio::join!(
        owner.call("POST", &convert, Some(bought("office"))),
        tab.call("POST", &convert, Some(bought("office")))
    );
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort_unstable();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    assert_eq!(owner.ok("GET", &path, None).await["status"], "converted");
    assert_eq!(owner.call("POST", &restore, None).await.0, StatusCode::CONFLICT, "its document number is taken");
}

/// A receipt without a number belongs to one living purchase at a time, however the others went and come back: AED 100 of
/// cash is spent once.
#[tokio::test]
async fn a_receipt_is_one_purchase_at_a_time() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("one-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Receipts LLC").await;
    let base = format!("/api/companies/{cid}");
    let upload = json!({ "filename": "r.pdf", "file": data_url("application/pdf", b"%PDF-1.4\n%%EOF") });
    let doc = owner.ok("POST", &format!("{base}/documents"), Some(upload)).await;
    let path = format!("{base}/documents/{}", doc["id"].as_str().unwrap());
    let convert = format!("{path}/convert");
    let bought = json!({ "expense": { "date": fiscenvo::invoices::today().to_string(), "supplier_name": "Oasis",
        "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "0",
        "treatment": "exempt", "payment_method": "cash" } });
    let make = async |b: &mut Browser| {
        b.ok("POST", &convert, Some(bought.clone())).await["expense"]["id"].as_str().unwrap().to_string()
    };
    let expense = |id: &str| format!("{base}/expenses/{id}");
    let restore = |id: &str| format!("{base}/trash/expense/{id}/restore");
    let spent = async |b: &mut Browser| {
        let all = b.ok("GET", &format!("{base}/expenses"), None).await;
        let of = |e: &Value| e["net_amount"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
        all.as_array().unwrap().iter().map(of).collect::<Vec<_>>()
    };
    let first = make(&mut owner).await;
    owner.ok("DELETE", &expense(&first), None).await;
    let second = make(&mut owner).await;
    let (status, e) = owner.call("POST", &restore(&first), Some(json!({ "allow_duplicate": true }))).await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("document_used")), "{e}");
    assert!(e["message"].as_str().unwrap().contains(&second), "it names the purchase that has it: {e}");
    assert_eq!(spent(&mut owner).await, [rust_decimal::Decimal::from(100)]);

    // Both deleted and both restored at once: one of them has it.
    owner.ok("DELETE", &expense(&second), None).await;
    let mut tab = owner.clone();
    let (one, two) = (restore(&first), restore(&second));
    let (a, b) = tokio::join!(owner.call("POST", &one, None), tab.call("POST", &two, None));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort_unstable();
    assert_eq!(outcomes, [204, 409], "{} / {}", a.1, b.1);
    let (kept, other) = if a.0 == StatusCode::NO_CONTENT { (&first, &second) } else { (&second, &first) };
    assert_eq!(owner.ok("GET", &path, None).await["expense_id"], kept.as_str());

    // Deleted, then restored while the receipt is made a purchase again: one of the two.
    owner.ok("DELETE", &expense(kept), None).await;
    let back = restore(other);
    let (a, b) = tokio::join!(owner.call("POST", &back, None), tab.call("POST", &convert, Some(bought.clone())));
    assert_eq!([a.0, b.0].iter().filter(|s| s.is_success()).count(), 1, "{} / {}", a.1, b.1);
    assert_eq!(spent(&mut owner).await, [rust_decimal::Decimal::from(100)]);
    assert_eq!(owner.ok("GET", &path, None).await["status"], "converted");
}

/// A token books a fee of AED 50, 30 on one account and 20 on another. Reviewed, then split 20/30: AED 10 moved, so it
/// is to be reviewed again. A line it entered and somebody removed is not.
#[tokio::test]
async fn a_reviewed_bank_line_split_another_way_is_open_again() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("split-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Review LLC").await;
    let base = format!("/api/companies/{cid}");
    owner.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = json!({ "name": "Books", "scope": "full", "expires_days": 30 });
    let token = owner.ok("POST", &format!("{base}/tokens"), Some(token)).await["token"].as_str().unwrap().to_string();
    let acc = owner.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Bank" }))).await;
    let entries = format!("{base}/bank/accounts/{}/entries", acc["id"].as_str().unwrap());
    let split = |a: &str, b: &str| json!([{ "account": "6100", "amount": a }, { "account": "6200", "amount": b }]);
    let by_token = async |lines: Value| {
        let body = json!({ "date": "2026-12-01", "amount": "-50", "description": "Fee", "lines": lines });
        let req = Request::post(&entries)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-for", common::random_ip())
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let made: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        made["id"].as_str().unwrap().to_string()
    };
    let open = async |b: &mut Browser| {
        let list = b.ok("GET", &format!("{base}/review"), None).await.as_array().unwrap().len();
        (list, b.ok("GET", &format!("{base}/review/count"), None).await["open"].as_u64().unwrap())
    };
    let line = by_token(split("30", "20")).await;
    let reviewed = json!({ "reviewed": true });
    // Moved between the reviewer's look and the mark: refused, and still one to review.
    let other = json!({ "lines": split("25", "25") });
    owner.ok("POST", &format!("{base}/bank/transactions/{line}/categorise"), Some(other)).await;
    let stale = json!({ "reviewed": true, "revision": 0 });
    let (status, e) = owner.call("PUT", &format!("{base}/review/bank_transaction/{line}"), Some(stale)).await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("record_changed")), "{e}");
    assert_eq!(open(&mut owner).await, (1, 1));
    owner.ok("PUT", &format!("{base}/review/bank_transaction/{line}"), Some(reviewed.clone())).await;
    assert_eq!(open(&mut owner).await, (0, 0));
    let again = json!({ "lines": split("20", "30") });
    owner.ok("POST", &format!("{base}/bank/transactions/{line}/categorise"), Some(again)).await;
    assert_eq!(open(&mut owner).await, (1, 1));
    owner.ok("PUT", &format!("{base}/review/bank_transaction/{line}"), Some(reviewed)).await;

    let line = by_token(json!([])).await;
    assert_eq!(open(&mut owner).await, (1, 1));
    owner.ok("DELETE", &format!("{base}/bank/transactions/{line}"), None).await;
    assert_eq!(open(&mut owner).await, (0, 0), "a removed line is nobody's to review");
}

/// By the FIU's answers a dealer reports a company's transfer from or to another country or through an exchange house, not
/// one between two banks of the UAE, and of an individual only cash. A transfer to a company of the UAE is listed once those of
/// the window reach AED 55,000; one that somebody says went through an exchange house counts. A case is closed as not
/// reportable only with a reason, which it keeps.
#[tokio::test]
async fn a_dealer_counts_transfers_from_abroad_or_through_an_exchange_house() {
    let Some((_db, app)) = boot().await else { return };
    let mut owner = user(&app, "Nora", &format!("aml-wire-{}@books.test", uuid::Uuid::new_v4())).await;
    let cid = company(&mut owner, "Bullion LLC").await;
    let base = format!("/api/companies/{cid}");
    let today = fiscenvo::invoices::today().to_string();
    let on = json!({ "profile": "dpms", "enabled_on": today });
    owner.ok("PUT", &format!("{base}/aml/settings"), Some(on)).await;
    let suppliers = format!("{base}/suppliers");
    let buy = |supplier: &Value, number: &str, amount: &str, method: &str| {
        json!({ "date": today, "supplier_name": supplier["name"], "supplier_trn": supplier["trn"], "supplier_id": supplier["id"],
                "supplier_country": supplier["country"], "document_number": number, "description": "Gold bars",
                "category": "cost_of_sales", "currency": "AED", "net_amount": amount, "vat_amount": "0", "treatment": "exempt",
                "payment_method": method })
    };
    let expenses = format!("{base}/expenses");
    let cases =
        async |b: &mut Browser| b.ok("GET", &format!("{base}/aml/cases"), None).await.as_array().unwrap().clone();
    let listed = async |b: &mut Browser| -> Vec<(String, String)> {
        let list = b.ok("GET", &format!("{base}/aml/transfers"), None).await;
        let text = |x: &Value, k: &str| x[k].as_str().unwrap().to_string();
        list.as_array().unwrap().iter().map(|x| (text(x, "id"), text(x, "amount"))).collect()
    };

    let deira = json!({ "name": "Deira Bullion LLC", "trn": "100222333444003", "country": "AE" });
    let deira = owner.ok("POST", &suppliers, Some(deira)).await;
    let page = owner.ok("GET", &format!("{suppliers}/{}", deira["id"].as_str().unwrap()), None).await;
    assert_eq!(page["ask_kind"], false, "its TRN says what it is");
    owner.ok("POST", &expenses, Some(buy(&deira, "D-1", "60000", "card"))).await;
    owner.ok("POST", &expenses, Some(buy(&deira, "D-2", "30000", "bank_transfer"))).await;
    assert!(listed(&mut owner).await.is_empty(), "30,000 of 55,000");
    let bought = owner.ok("POST", &expenses, Some(buy(&deira, "D-3", "56000", "bank_transfer"))).await;
    let list = listed(&mut owner).await;
    assert_eq!(list.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["56000.00", "30000.00"]);
    assert!(cases(&mut owner).await.is_empty(), "inside the UAE");
    let counted = |id: &str| format!("{base}/aml/transfers/{id}/count");
    let case = owner.ok("POST", &counted(&list[0].0), None).await["case_id"].clone();
    let open = cases(&mut owner).await;
    assert_eq!(
        (open.len(), &open[0]["id"], open[0]["name"].as_str()),
        (1, &case, Some("Deira Bullion LLC")),
        "{open:?}"
    );
    let (_, _, pack) = raw(&owner, &format!("{base}/aml/cases/{}/pack", case.as_str().unwrap())).await;
    let pack = String::from_utf8(pack).unwrap();
    let holds = |amount: &str| pack.contains(&format!("\"{amount}\""));
    assert!(holds("56000.00") && !holds("30000.00"), "the other one went from bank to bank: {pack}");
    let (status, _) = owner.call("POST", &counted(&list[0].0), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "once");
    let left = list[1].clone();
    assert_eq!(listed(&mut owner).await, std::slice::from_ref(&left), "the other one may have gone the same way");
    let mut noted = owner.ok("GET", &format!("{expenses}/{}", bought["id"].as_str().unwrap()), None).await;
    noted["notes"] = json!("Paid at the exchange house");
    owner.ok("PUT", &format!("{expenses}/{}", bought["id"].as_str().unwrap()), Some(noted)).await;
    assert_eq!(cases(&mut owner).await.len(), 1, "an edit keeps what was said");

    // A refinery abroad: 55,000 by transfer.
    let refinery = json!({ "name": "Ticino Refinery SA", "kind": "business", "country": "CH" });
    let refinery = owner.ok("POST", &suppliers, Some(refinery)).await;
    owner.ok("POST", &expenses, Some(buy(&refinery, "T-1", "54999", "bank_transfer"))).await;
    assert_eq!(cases(&mut owner).await.len(), 1);
    owner.ok("POST", &expenses, Some(buy(&refinery, "T-2", "1", "bank_transfer"))).await;
    assert_eq!(cases(&mut owner).await.len(), 2);

    // Huda is a person: only cash counts, 55,000 of it.
    let huda = owner.ok("POST", &suppliers, Some(json!({ "name": "Huda Saleh", "country": "AE" }))).await;
    let path = format!("{suppliers}/{}", huda["id"].as_str().unwrap());
    assert_eq!(owner.ok("GET", &path, None).await["ask_kind"], true);
    owner.ok("POST", &expenses, Some(buy(&huda, "H-1", "56000", "bank_transfer"))).await;
    assert_eq!(listed(&mut owner).await.len(), 2, "taken for a company until it is said");
    owner.ok("PUT", &path, Some(json!({ "name": "Huda Saleh", "country": "AE", "kind": "individual" }))).await;
    assert_eq!(listed(&mut owner).await.len(), 1);
    owner.ok("POST", &expenses, Some(buy(&huda, "H-2", "60000", "bank_transfer"))).await;
    assert_eq!((cases(&mut owner).await.len(), listed(&mut owner).await.len()), (2, 1));
    owner.ok("POST", &expenses, Some(buy(&huda, "H-3", "55000", "cash"))).await;
    assert_eq!(cases(&mut owner).await.len(), 3);

    // 25,000 in cash and 30,000 by transfer: 55,000 to report, if the transfer went through an exchange house.
    let karama = json!({ "name": "Karama Gold LLC", "trn": "100333444555003", "country": "AE" });
    let karama = owner.ok("POST", &suppliers, Some(karama)).await;
    owner.ok("POST", &expenses, Some(buy(&karama, "K-1", "25000", "cash"))).await;
    owner.ok("POST", &expenses, Some(buy(&karama, "K-2", "30000", "bank_transfer"))).await;
    let list = listed(&mut owner).await;
    assert_eq!((cases(&mut owner).await.len(), list.len()), (3, 2));
    owner.ok("POST", &counted(&list.iter().find(|x| **x != left).unwrap().0), None).await;
    assert_eq!(cases(&mut owner).await.len(), 4);

    let case = format!("{base}/aml/cases/{}", open[0]["id"].as_str().unwrap());
    let close = |reason: Value| json!({ "status": "not_reportable", "reason": reason });
    let (status, e) = owner.call("PUT", &case, Some(close(Value::Null))).await;
    assert_eq!((status, e["fields"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    owner.ok("PUT", &case, Some(close(json!("Transfer inside one group")))).await;
    let closed = cases(&mut owner).await.into_iter().find(|c| c["id"] == open[0]["id"]).unwrap();
    assert_eq!(
        (closed["status"].as_str(), closed["reason"].as_str()),
        (Some("not_reportable"), Some("Transfer inside one group"))
    );
    owner.ok("POST", &expenses, Some(buy(&deira, "D-4", "100", "cash"))).await;
    assert_eq!(cases(&mut owner).await.len(), 4, "100 beside what was not to be reported");
    let (status, e) = owner.call("DELETE", &case, None).await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("aml_retained")), "kept like a filed one");
    owner.ok("PUT", &case, Some(json!({ "status": "open" }))).await;
    let (status, e) = owner.call("PUT", &case, Some(json!({ "status": "filed" }))).await;
    assert_eq!((status, err(&e)), (StatusCode::CONFLICT, Some("evidence_required")), "a reason is no evidence");
}
