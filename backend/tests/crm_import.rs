//! Importing a CRM from another app (docs/CRM-IMPORT.md). Files: the bundles the web presets make from each
//! app's synthetic export (tests/fixtures/crm/<app>.json, checked against the export files by the web
//! self-checks). APIs: fake HubSpot, Pipedrive, Freshsales, Bitrix24, Kommo and Salesforce servers that
//! answer like the real ones (paging, rate limits, a missing scope, an expired Salesforce token). Checks
//! customers, people, deals, notes and tasks with their links, stage and owner matching, the dry run,
//! idempotent re-runs, roles, credentials, host rules and data residency.
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use common::{Browser, Inbox, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, crypto};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/crm/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn d(v: &Value) -> Decimal {
    v.as_str().unwrap().parse().unwrap()
}

/// That user joins the company with this role.
async fn join(owner: &mut Browser, base: &str, b: &mut Browser, email: &str, role: &str) {
    let invite = json!({ "email": email, "role": role });
    let token =
        owner.ok("POST", &format!("{base}/invitations"), Some(invite)).await["token"].as_str().unwrap().to_string();
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
}

/// A new member with this name and role, registered, verified and joined.
async fn member(
    app: &axum::Router,
    owner: &mut Browser,
    base: &str,
    inbox: &Inbox,
    name: &str,
    email: &str,
    role: &str,
) -> Browser {
    let mut b = Browser::new(app);
    b.register(name, email, PW).await;
    verify_email(&mut b, inbox, email).await;
    join(owner, base, &mut b, email, role).await;
    b
}

async fn company(ceo: &mut Browser, name: &str) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    format!("/api/companies/{cid}")
}

fn by<'a>(list: &'a Value, key: &str, value: &str) -> &'a Value {
    list.as_array().unwrap().iter().find(|x| x[key] == value).unwrap_or_else(|| panic!("no {key} = {value} in {list}"))
}

fn counts(v: &Value) -> [u64; 5] {
    ["customers", "contacts", "deals", "notes", "tasks"].map(|k| v[k].as_u64().unwrap())
}

/// What every app's data must come over as: the Oasis deal with its company and owner, the won and lost
/// deals, the open task on the Oasis deal for Sara, and Layla on Oasis's timeline.
async fn check_scenario(
    b: &mut Browser,
    base: &str,
    sara: &str,
    me: &str,
    source: &str,
    person_on_lost: bool,
    currency: &str,
) {
    let deals = b.ok("GET", &format!("{base}/crm/deals"), None).await;
    let oasis = by(&deals, "title", "Oasis POS rollout");
    assert_eq!(
        (oasis["customer_name"].as_str(), oasis["owner_id"].as_str()),
        (Some("Oasis Retail LLC"), Some(sara)),
        "{source}: {oasis}"
    );
    assert_eq!(
        (d(&oasis["value"]), oasis["currency"].as_str(), oasis["stage_kind"].as_str()),
        (Decimal::from(120_000), Some(currency), Some("open")),
        "{source}"
    );
    if source != "kommo" {
        assert_eq!(oasis["expected_close"], "2027-01-31", "{source}: Kommo has no expected close date");
    }
    assert!(oasis["source"].as_str().unwrap().starts_with(&format!("{source}:deal:")), "{source}: traceable");
    let won = by(&deals, "title", "Marine fleet tracking");
    assert_eq!(
        (won["stage_kind"].as_str(), won["customer_name"].as_str(), won["owner_id"].as_str()),
        (Some("won"), Some("Gulf Marine FZE"), Some(me)),
        "{source}: an unknown owner is the importer"
    );
    assert!(won["closed_at"].is_string(), "{source}");
    let lost = by(&deals, "title", "Website refresh");
    assert_eq!(lost["stage_kind"], "lost", "{source}");
    if person_on_lost {
        assert_eq!(lost["customer_name"], "Omar Saleh", "{source}: a deal of a person");
    }
    let customers = b.ok("GET", &format!("{base}/customers"), None).await;
    let omar = by(&customers, "name", "Omar Saleh");
    assert_eq!(
        (omar["kind"].as_str(), omar["email"].as_str()),
        (Some("individual"), Some("omar@saleh.example")),
        "{source}"
    );
    let oasis_c = by(&customers, "name", "Oasis Retail LLC");
    assert_eq!(
        (oasis_c["kind"].as_str(), oasis_c["address"]["country"].as_str()),
        (Some("business"), Some("AE")),
        "{source}"
    );
    let timeline = b.ok("GET", &format!("{base}/customers/{}/timeline", oasis_c["id"].as_str().unwrap()), None).await;
    let layla = timeline
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "note" && e["text"].as_str().unwrap().starts_with("Contact: Layla Haddad"));
    assert!(layla.is_some_and(|n| n["text"].as_str().unwrap().contains("layla@oasis.example")), "{source}: {timeline}");
    let tasks = b.ok("GET", &format!("{base}/crm/tasks?scope=all&include_done=true"), None).await;
    if let Some(t) = tasks.as_array().unwrap().iter().find(|t| t["title"] == "Send revised quote") {
        assert_eq!(
            (t["assignee_id"].as_str(), t["deal_id"].as_str(), t["done"].as_bool()),
            (Some(sara), oasis["id"].as_str(), Some(false)),
            "{source}: {t}"
        );
        assert_eq!(t["due_date"], "2027-01-10", "{source}");
    }
}

#[tokio::test]
async fn file_imports_from_every_app() {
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
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("crmi-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let sara_email = format!("sara-{run}@falcon.example");
    let mut sara: Option<Browser> = None;
    let mut sara_id = String::new();

    // Expected per app: customers, people on a company's timeline, deals, notes and activities, tasks.
    let apps: [(&str, [u64; 5]); 8] = [
        ("salesforce", [4, 1, 4, 3, 1]),
        ("hubspot", [3, 1, 3, 1, 1]),
        ("zoho", [3, 1, 3, 2, 1]),
        ("pipedrive", [3, 1, 3, 2, 1]),
        ("dynamics", [3, 1, 3, 0, 2]),
        ("freshsales", [3, 1, 3, 1, 1]),
        ("bitrix24", [3, 1, 3, 0, 0]),
        ("kommo", [3, 1, 3, 0, 0]),
    ];
    for (source, expected) in apps {
        let base = company(&mut ceo, &format!("Falcon {source} LLC")).await;
        match sara.as_mut() {
            None => {
                sara = Some(member(&app, &mut ceo, &base, &inbox, "Sara Khan", &sara_email, "accountant").await);
                sara_id =
                    sara.as_mut().unwrap().ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
            }
            Some(s) => {
                join(&mut ceo, &base, s, &sara_email, "accountant").await;
            }
        }
        let bundle: Value =
            serde_json::from_str(&fixture(&format!("{source}.json")).replace("sara@falcon.example", &sara_email))
                .unwrap();
        let body = |dry: bool, extra: Value| {
            let mut b = json!({ "source": source, "namespace": "main", "bundle": bundle, "dry_run": dry });
            b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            b
        };

        // The dry run writes nothing and proposes the stages and owners.
        let report = ceo.ok("POST", &format!("{base}/crm/import"), Some(body(true, json!({})))).await["report"].clone();
        assert_eq!(counts(&report["counts"]), expected, "{source}: {report}");
        assert_eq!(ceo.ok("GET", &format!("{base}/crm/deals"), None).await.as_array().unwrap().len(), 0);
        let sara_row = report["owners"].as_array().unwrap().iter().find(|o| o["suggested"] == sara_id.as_str());
        assert!(sara_row.is_some(), "{source}: Sara found by email or name: {}", report["owners"]);
        let kinds: HashMap<String, String> = report["stages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["kind"].as_str().unwrap().to_string(), s["suggested"].as_str().unwrap().to_string()))
            .collect();
        assert_eq!(
            (kinds.get("won").map(String::as_str), kinds.get("lost").map(String::as_str)),
            (Some("won"), Some("lost")),
            "{source}: {}",
            report["stages"]
        );

        // Salesforce in depth: a custom stage mapped by hand, an owner reassigned, the timeline.
        let extra = if source == "salesforce" {
            let custom = by(&report["stages"], "source", "Id. Decision Makers");
            assert_eq!(custom["suggested"], "negotiation", "a custom stage gets the nearest of ours");
            assert_eq!(by(&report["stages"], "source", "Proposal/Price Quote")["suggested"], "proposal");
            assert_eq!(report["counts"]["customers_matched"], 0);
            json!({ "stages": { "Id. Decision Makers": "qualified" } })
        } else {
            json!({})
        };
        let done = ceo.ok("POST", &format!("{base}/crm/import"), Some(body(false, extra.clone()))).await;
        assert_eq!(counts(&done["result"]), expected, "{source}");
        check_scenario(&mut ceo, &base, &sara_id, &me, source, source != "freshsales", "AED").await;

        // Again: nothing new, everything already there.
        let again = ceo.ok("POST", &format!("{base}/crm/import"), Some(body(false, extra))).await["result"].clone();
        assert_eq!(counts(&again), [0; 5], "{source}: {again}");
        assert!(again["already"].as_u64().unwrap() >= expected[2] + expected[3] + expected[4], "{source}: {again}");
        assert_eq!(
            ceo.ok("GET", &format!("{base}/crm/deals"), None).await.as_array().unwrap().len() as u64,
            expected[2]
        );

        if source == "salesforce" {
            let deals = ceo.ok("GET", &format!("{base}/crm/deals"), None).await;
            assert_eq!(by(&deals, "title", "Oasis loyalty app")["stage"], "qualified", "the hand-picked stage");
            assert_eq!(by(&deals, "title", "Oasis POS rollout")["notes"], "40 stores, phase 1");
            let customers = ceo.ok("GET", &format!("{base}/customers"), None).await;
            let oasis = by(&customers, "name", "Oasis Retail LLC");
            assert_eq!(
                (oasis["trn"].as_str(), oasis["address"]["emirate"].as_str()),
                (Some("100765432100003"), Some("DXB"))
            );
            assert_eq!(oasis["phone"], "+97141234567", "a local number gets +971");
            assert!(customers.as_array().unwrap().iter().any(|c| c["name"] == "Café Nour LLC"));
            let gulf = by(&customers, "name", "Gulf Marine FZE");
            assert_eq!(gulf["address"]["emirate"], "SHJ");
            let timeline =
                ceo.ok("GET", &format!("{base}/customers/{}/timeline", gulf["id"].as_str().unwrap()), None).await;
            let call = by(&timeline, "type", "call");
            assert!(call["text"].as_str().unwrap().starts_with("Intro call"), "a logged call is history, not a task");
            let timeline =
                ceo.ok("GET", &format!("{base}/customers/{}/timeline", oasis["id"].as_str().unwrap()), None).await;
            let meeting = by(&timeline, "type", "meeting");
            assert!(meeting["at"].as_str().unwrap().starts_with("2025-06-15"), "the meeting keeps its date: {meeting}");
            assert!(
                timeline
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["type"] == "note" && e["text"].as_str().unwrap().contains("Budget approved"))
            );

            // Roles: a viewer cannot import, an accountant can import files but not connect an app, and
            // API tokens cannot import at all.
            let mut viewer =
                member(&app, &mut ceo, &base, &inbox, "Vera", &format!("viewer-{run}@falcon.ae"), "viewer").await;
            let (status, _) = viewer.call("POST", &format!("{base}/crm/import"), Some(body(true, json!({})))).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let s = sara.as_mut().unwrap();
            let (status, _) = s.call("POST", &format!("{base}/crm/import"), Some(body(true, json!({})))).await;
            assert_eq!(status, StatusCode::OK, "an accountant imports files");
            let (status, _) = s
                .call(
                    "POST",
                    &format!("{base}/crm/import/connect"),
                    Some(json!({ "source": "hubspot", "token": "pat-x" })),
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "connections are for owners and admins");
            ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
            let token = ceo
                .ok(
                    "POST",
                    &format!("{base}/tokens"),
                    Some(json!({ "name": "Zapier", "scope": "full", "expires_days": 30 })),
                )
                .await["token"]
                .as_str()
                .unwrap()
                .to_string();
            let req = axum::http::Request::builder()
                .method("POST")
                .uri(format!("{base}/crm/import"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-forwarded-for", common::random_ip())
                .body(axum::body::Body::from(body(true, json!({})).to_string()))
                .unwrap();
            let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "API tokens cannot import");

            // Audit: counts and the app, never names.
            let audit: Value = sqlx::query_scalar("SELECT details FROM audit_log WHERE company_id = $1::uuid AND action = 'crm.imported' ORDER BY id LIMIT 1")
                .bind(base.trim_start_matches("/api/companies/"))
                .fetch_one(&db)
                .await
                .unwrap();
            assert_eq!(audit["source"], "salesforce");
            assert!(!audit.to_string().contains("Oasis"), "{audit}");
        }

        // HubSpot in two runs: companies and people first, then deals and tasks, which link to them through
        // the ids remembered from the first run.
        if source == "hubspot" {
            let base2 = company(&mut ceo, "Falcon HubSpot two LLC").await;
            join(&mut ceo, &base2, sara.as_mut().unwrap(), &sara_email, "accountant").await;
            let mut first = bundle.clone();
            first["deals"] = json!([]);
            first["tasks"] = json!([]);
            let one = ceo
                .ok(
                    "POST",
                    &format!("{base2}/crm/import"),
                    Some(json!({ "source": "hubspot", "namespace":"main", "bundle": first })),
                )
                .await;
            assert_eq!(counts(&one["result"]), [3, 1, 0, 0, 0]);
            let mut second = bundle.clone();
            second["accounts"] = json!([]);
            second["contacts"] = json!([]);
            let two = ceo
                .ok(
                    "POST",
                    &format!("{base2}/crm/import"),
                    Some(json!({ "source": "hubspot", "namespace":"main", "bundle": second })),
                )
                .await;
            assert_eq!(counts(&two["result"]), [0, 0, 3, 1, 1], "{two}");
            check_scenario(&mut ceo, &base2, &sara_id, &me, source, true, "AED").await;
            assert_eq!(
                ceo.ok("GET", &format!("{base2}/customers"), None).await.as_array().unwrap().len(),
                3,
                "nothing twice"
            );
        }
    }

    // Bad input is refused field by field; a bundle needs its app.
    let base = company(&mut ceo, "Falcon checks LLC").await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/crm/import"), Some(json!({ "source": "nope", "bundle": {} }))).await;
    assert_eq!((status, err["fields"]["source"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let messy = json!({ "deals": [
        { "id": "x1", "title": "Odd deal", "amount": "lots", "currency": "dirhams", "close_date": "someday", "stage": "Weird" },
        { "id": "x2", "title": "" }
    ], "notes": [{ "id": "n1", "body": "Nobody's note" }] });
    let report = ceo
        .ok(
            "POST",
            &format!("{base}/crm/import"),
            Some(json!({ "source": "other", "namespace":"main", "bundle": messy, "dry_run": true })),
        )
        .await["report"]
        .clone();
    let problems: HashMap<String, u64> = report["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["code"].as_str().unwrap().to_string(), p["count"].as_u64().unwrap()))
        .collect();
    for code in ["invalid_amount", "invalid_currency", "invalid_date", "deal_without_title", "unlinked_note"] {
        assert_eq!(problems.get(code), Some(&1), "{code}: {report}");
    }
    assert_eq!(report["counts"]["deals"], 1);
    assert_eq!(
        by(&report["stages"], "source", "Weird")["suggested"],
        "lead",
        "an unknown stage goes to the first open one"
    );

    // An export without ids links by name only: an empty id is no link to the last id-less record.
    let no_ids = json!({
        "accounts": [{ "name": "Alpha Trading LLC" }, { "name": "Beta Trading LLC" }],
        "contacts": [{ "name": "Rami Aziz", "account_name": "Alpha Trading LLC" }],
        "deals": [{ "title": "Alpha deal", "account_name": "Alpha Trading LLC" }, { "title": "Beta deal", "account_name": "Beta Trading LLC" }],
        "notes": [{ "body": "Floating note" }]
    });
    let done = ceo
        .ok(
            "POST",
            &format!("{base}/crm/import"),
            Some(json!({ "source": "other", "namespace":"main", "bundle": no_ids })),
        )
        .await["result"]
        .clone();
    assert_eq!(counts(&done), [2, 1, 2, 0, 0], "the unlinked note stays out: {done}");
    let deals = ceo.ok("GET", &format!("{base}/crm/deals"), None).await;
    assert_eq!(by(&deals, "title", "Alpha deal")["customer_name"], "Alpha Trading LLC");
    let customers = ceo.ok("GET", &format!("{base}/customers"), None).await;
    let alpha = by(&customers, "name", "Alpha Trading LLC")["id"].as_str().unwrap().to_string();
    let timeline = ceo.ok("GET", &format!("{base}/customers/{alpha}/timeline"), None).await;
    assert!(timeline.to_string().contains("Contact: Rami Aziz"), "{timeline}");

    // Two overlapping files in one bundle: each record comes over once, in the dry run and the import.
    let row = |v: Value| json!([v.clone(), v]);
    let overlap = json!({
        "accounts": row(json!({ "id": "a1", "name": "Gamma LLC" })),
        "contacts": row(json!({ "id": "c1", "name": "Huda Nasser", "account": "a1" })),
        "deals": row(json!({ "id": "d1", "title": "Gamma deal", "account": "a1" })),
        "notes": row(json!({ "id": "n1", "body": "Call notes", "deal": "d1" })),
        "tasks": row(json!({ "id": "t1", "subject": "Follow up", "deal": "d1" }))
    });
    let body = |dry: bool| json!({ "source": "other", "namespace":"main", "bundle": overlap, "dry_run": dry });
    let report = ceo.ok("POST", &format!("{base}/crm/import"), Some(body(true))).await["report"].clone();
    assert_eq!(counts(&report["counts"]), [1, 1, 1, 1, 1], "{report}");
    let done = ceo.ok("POST", &format!("{base}/crm/import"), Some(body(false))).await["result"].clone();
    assert_eq!(counts(&done), [1, 1, 1, 1, 1], "{done}");
    let deals = ceo.ok("GET", &format!("{base}/crm/deals"), None).await;
    assert_eq!(deals.as_array().unwrap().iter().filter(|d| d["title"] == "Gamma deal").count(), 1);
    let tasks = ceo.ok("GET", &format!("{base}/crm/tasks?scope=all&include_done=true"), None).await;
    assert_eq!(tasks.as_array().unwrap().len(), 1, "{tasks}");

    // Id-less rows that differ only in a link or owner are different records; an exact repeat comes once.
    let deal =
        |who: &str| json!({ "title": "Delta deal", "contact_name": who, "amount": "500", "close_date": "2027-03-31" });
    let task = |owner: &str| json!({ "subject": "Call back", "contact_name": "Omar Saleh", "owner": owner });
    let alike = json!({
        "contacts": [{ "name": "Omar Saleh" }, { "name": "Mona Saleh" }],
        "deals": [deal("Omar Saleh"), deal("Mona Saleh"), deal("Omar Saleh")],
        "tasks": [task("a@example.com"), task("b@example.com"), task("a@example.com")]
    });
    let done = ceo
        .ok(
            "POST",
            &format!("{base}/crm/import"),
            Some(json!({ "source": "other", "namespace":"main", "bundle": alike })),
        )
        .await["result"]
        .clone();
    assert_eq!(counts(&done), [2, 0, 2, 0, 2], "{done}");
    let deals = ceo.ok("GET", &format!("{base}/crm/deals"), None).await;
    let mut people: Vec<_> =
        deals.as_array().unwrap().iter().filter(|d| d["title"] == "Delta deal").map(|d| &d["customer_name"]).collect();
    people.sort_by_key(|p| p.to_string());
    assert_eq!(people, [&json!("Mona Saleh"), &json!("Omar Saleh")]);

    // External IDs are local to the account that exported them. A later activities file
    // must find its own deal even when that deal is absent from the file.
    let import = format!("{base}/crm/import");
    let file = |namespace: &str, bundle: Value| json!({"source":"bitrix24","namespace":namespace,"bundle":bundle});
    for name in ["North", "South"] {
        let deal = file(name, json!({"deals":[{"id":"17","title":name}]}));
        assert_eq!(ceo.ok("POST", &import, Some(deal.clone())).await["result"]["deals"], 1);
        assert_eq!(ceo.ok("POST", &import, Some(deal)).await["result"]["already"], 1);
        let tasks = file(name, json!({"tasks":[{"id":"4","subject":name,"deal":"17"}]}));
        assert_eq!(ceo.ok("POST", &import, Some(tasks)).await["result"]["tasks"], 1);
    }
    let deals = ceo.ok("GET", &format!("{base}/crm/deals"), None).await;
    let tasks = ceo.ok("GET", &format!("{base}/crm/tasks?scope=all&include_done=true"), None).await;
    for name in ["North", "South"] {
        assert_eq!(by(&tasks, "title", name)["deal_id"], by(&deals, "title", name)["id"]);
    }
    let (status, err) = ceo.call("POST", &import, Some(file("  ", json!({})))).await;
    assert_eq!((status, err["fields"]["namespace"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let overview = ceo.ok("GET", &import, None).await;
    assert_eq!(overview["imported"]["bitrix24"], 4);

    // Prior imports had no account attribution. They can only be claimed explicitly, once.
    let mut existing = json!({"source":"zoho","namespace":"East","bundle":{"deals":[{"id":"17","title":"East"}]}});
    ceo.ok("POST", &import, Some(existing.clone())).await;
    sqlx::query(
        "UPDATE migration_records SET source='crm:zoho' WHERE company_id=$1::uuid AND source LIKE 'crm:zoho:%'",
    )
    .bind(base.trim_start_matches("/api/companies/"))
    .execute(&db)
    .await
    .unwrap();
    let (status, err) = ceo.call("POST", &import, Some(existing.clone())).await;
    assert_eq!((status, err["fields"]["adopt_legacy"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    existing["adopt_legacy"] = json!(true);
    assert_eq!(ceo.ok("POST", &import, Some(existing)).await["result"]["already"], 1);
    let new_account = json!({"source":"zoho","namespace":"West","bundle":{"deals":[{"id":"17","title":"West"}]}});
    assert_eq!(ceo.ok("POST", &import, Some(new_account)).await["result"]["deals"], 1);
}

// ---------------------------------------------------------------------------
// API connections against fake apps
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Fake {
    sara: Mutex<String>,
    /// Salesforce PKCE challenge, from the authorize URL the server built.
    challenge: Mutex<String>,
    hits: Mutex<HashMap<String, usize>>,
    base: Mutex<String>,
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'?'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form(body: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|p| p.split_once('=').map(|(k, v)| (decode(k), decode(v))))
        .collect()
}

async fn fake(State(f): State<Arc<Fake>>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let path = uri.path().to_string();
    let q = decode(uri.query().unwrap_or_default());
    let n = {
        let mut h = f.hits.lock().unwrap();
        let c = h.entry(path.clone()).or_default();
        *c += 1;
        *c
    };
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    let sara = f.sara.lock().unwrap().clone();
    let ghost = "ghost@falcon.example";
    let ok = |v: Value| (StatusCode::OK, axum::Json(v)).into_response();
    let refuse = |s: StatusCode| (s, axum::Json(json!({ "message": "no" }))).into_response();
    let rows = |key: &str, v: Value| json!({ key: v });

    if path == "/hubspot/account-info/v3/details" {
        return ok(json!({"portalId":12345}));
    }
    if let Some(p) = path.strip_prefix("/hubspot/crm/v3") {
        if auth == "Bearer pat-slow" {
            // Slow enough for the test to rotate the company key while the read runs.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            return refuse(StatusCode::UNAUTHORIZED);
        }
        if auth != "Bearer pat-test" {
            return refuse(StatusCode::UNAUTHORIZED);
        }
        // The first companies page is rate-limited: the reader waits and asks again.
        if p == "/objects/companies" && n == 1 {
            return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")], "{}").into_response();
        }
        let assoc = |kind: &str, id: &str| json!({ kind: { "results": [{ "id": id, "type": "x" }, { "id": id, "type": "x_unlabeled" }] } });
        return match p {
            "/owners" if q.contains("archived=true") => ok(json!({ "results": [] })),
            "/owners" if !q.contains("after=") => ok(
                json!({ "results": [{ "id": "11", "email": sara, "firstName": "Sara", "lastName": "Khan" }], "paging": { "next": { "after": "p2" } } }),
            ),
            "/owners" => {
                ok(json!({ "results": [{ "id": "12", "email": ghost, "firstName": "Ghost", "lastName": "User" }] }))
            }
            "/pipelines/deals" => ok(json!({ "results": [{ "id": "default", "label": "Sales", "stages": [
                { "id": "appointmentscheduled", "label": "Appointment scheduled", "metadata": { "isClosed": "false", "probability": "0.2" } },
                { "id": "closedwon", "label": "Closed won", "metadata": { "isClosed": "true", "probability": "1.0" } },
                { "id": "closedlost", "label": "Closed lost", "metadata": { "isClosed": "true", "probability": "0.0" } }] }] })),
            "/objects/companies" => ok(json!({ "results": [
                { "id": "5001", "properties": { "name": "Oasis Retail LLC", "domain": "oasis.example", "phone": "+971 4 123 4567", "address": "Khalifa St", "city": "Dubai", "state": "Dubai", "zip": null, "country": "United Arab Emirates" } },
                { "id": "5002", "properties": { "name": "Gulf Marine FZE", "city": "Sharjah", "country": "UAE" } }] })),
            "/objects/contacts" => ok(json!({ "results": [
                { "id": "7001", "properties": { "firstname": "Layla", "lastname": "Haddad", "email": "layla@oasis.example", "phone": "050 123 4567", "jobtitle": "CFO", "associatedcompanyid": "5001" } },
                { "id": "7002", "properties": { "firstname": "Omar", "lastname": "Saleh", "email": "omar@saleh.example" } }] })),
            "/objects/deals" => ok(json!({ "results": [
                { "id": "9001", "properties": { "dealname": "Oasis POS rollout", "amount": "120000", "dealstage": "appointmentscheduled", "closedate": "2027-01-31T00:00:00Z", "deal_currency_code": "AED", "hubspot_owner_id": "11", "createdate": "2025-06-01T10:00:00Z" },
                  "associations": { "companies": assoc("companies", "5001")["companies"], "contacts": assoc("contacts", "7001")["contacts"] } },
                { "id": "9002", "properties": { "dealname": "Marine fleet tracking", "amount": "45000.5", "dealstage": "closedwon", "closedate": "2026-10-15T00:00:00Z", "deal_currency_code": "USD", "hubspot_owner_id": "12" },
                  "associations": assoc("companies", "5002") },
                { "id": "9003", "properties": { "dealname": "Website refresh", "amount": "8000", "dealstage": "closedlost", "hubspot_owner_id": "11" },
                  "associations": assoc("contacts", "7002") }] })),
            "/objects/notes" => ok(
                json!({ "results": [{ "id": "801", "properties": { "hs_note_body": "<p>Budget approved</p>", "hs_timestamp": "2025-06-20T12:00:00Z", "hubspot_owner_id": "11" }, "associations": assoc("deals", "9001") }] }),
            ),
            "/objects/calls" => ok(
                json!({ "results": [{ "id": "802", "properties": { "hs_call_title": "Intro call", "hs_call_body": "Discussed fleet size", "hs_timestamp": "2025-04-02T08:00:00Z", "hubspot_owner_id": "12" }, "associations": assoc("companies", "5002") }] }),
            ),
            // A scope the token lacks: that kind is skipped with a problem.
            "/objects/meetings" => refuse(StatusCode::FORBIDDEN),
            "/objects/emails" => ok(json!({ "results": [] })),
            "/objects/tasks" => ok(
                json!({ "results": [{ "id": "803", "properties": { "hs_task_subject": "Send revised quote", "hs_task_body": "Include the loyalty module", "hs_task_status": "NOT_STARTED", "hs_timestamp": "2027-01-10T09:00:00Z", "hubspot_owner_id": "11" }, "associations": assoc("deals", "9001") }] }),
            ),
            _ => refuse(StatusCode::NOT_FOUND),
        };
    }
    if let Some(p) = path.strip_prefix("/pipedrive/api") {
        if headers.get("x-api-token").and_then(|v| v.to_str().ok()) != Some("pd-test") {
            return refuse(StatusCode::UNAUTHORIZED);
        }
        let list = |v: Value, next: Value| {
            ok(json!({ "success": true, "data": v, "additional_data": { "next_cursor": next } }))
        };
        return match p {
            "/v1/users" => ok(
                json!({ "data": [{ "id": 1, "email": sara, "name": "Sara Khan" }, { "id": 2, "email": ghost, "name": "Ghost User" }] }),
            ),
            "/v2/stages" => {
                list(json!([{ "id": 1, "name": "Qualified" }, { "id": 2, "name": "Proposal Made" }]), Value::Null)
            }
            "/v2/organizations" => list(
                json!([
                { "id": 101, "name": "Oasis Retail LLC", "address": { "value": "Khalifa St, Dubai", "route": "Khalifa St", "locality": "Dubai", "country": "United Arab Emirates" } },
                { "id": 102, "name": "Gulf Marine FZE", "address": null }]),
                Value::Null,
            ),
            "/v2/persons" if !q.contains("cursor=c2") => list(
                json!([
                { "id": 201, "name": "Layla Haddad", "emails": [{ "value": "layla@oasis.example", "primary": true }], "phones": [{ "value": "050 123 4567", "primary": true }], "org_id": 101 }]),
                json!("c2"),
            ),
            "/v2/persons" => list(
                json!([{ "id": 202, "name": "Omar Saleh", "emails": [{ "value": "omar@saleh.example", "primary": true }], "org_id": null }]),
                Value::Null,
            ),
            "/v2/deals" => list(
                json!([
                { "id": 301, "title": "Oasis POS rollout", "value": 120000, "currency": "AED", "stage_id": 2, "status": "open", "expected_close_date": "2027-01-31", "org_id": 101, "person_id": 201, "owner_id": 1, "add_time": "2025-06-01T10:00:00Z" },
                { "id": 302, "title": "Marine fleet tracking", "value": 45000.5, "currency": "USD", "stage_id": 2, "status": "won", "expected_close_date": "2026-04-15", "won_time": "2026-03-28T21:30:00Z", "org_id": 102, "owner_id": 2 },
                { "id": 303, "title": "Website refresh", "value": 8000, "currency": "AED", "stage_id": 1, "status": "lost", "person_id": 202, "owner_id": 1 }]),
                Value::Null,
            ),
            "/v2/activities" => list(
                json!([
                { "id": 401, "subject": "Send revised quote", "type": "task", "due_date": "2027-01-09", "due_time": "21:30", "done": false, "note": "Include the loyalty module", "deal_id": 301, "owner_id": 1 },
                { "id": 402, "subject": "Intro call", "type": "call", "due_date": "2025-04-02", "done": true, "note": "Discussed fleet size", "org_id": 102, "owner_id": 2 }]),
                Value::Null,
            ),
            "/v1/notes" => ok(
                json!({ "data": [{ "id": 501, "content": "<p>Budget approved</p>", "deal_id": 301, "user_id": 1, "add_time": "2025-06-20 12:00:00" }],
                "additional_data": { "pagination": { "start": 0, "limit": 500, "more_items_in_collection": false } } }),
            ),
            _ => refuse(StatusCode::NOT_FOUND),
        };
    }
    if let Some(p) = path.strip_prefix("/freshsales/crm/sales/api") {
        if auth != "Token token=fs-test" {
            return refuse(StatusCode::UNAUTHORIZED);
        }
        if q.contains("page=2") {
            return ok(
                json!({ "tasks": [], "sales_activities": [], "contacts": [], "deals": [], "sales_accounts": [] }),
            );
        }
        return match p {
            "/selector/owners" => ok(rows(
                "users",
                json!([{ "id": 1, "display_name": "Sara Khan", "email": sara }, { "id": 2, "display_name": "Ghost User", "email": ghost }]),
            )),
            "/selector/deal_stages" => ok(rows(
                "deal_stages",
                json!([{ "id": 10, "name": "New", "forecast_type": "Open" }, { "id": 11, "name": "Won", "forecast_type": "Closed Won" }, { "id": 12, "name": "Lost", "forecast_type": "Closed Lost" }]),
            )),
            "/selector/currencies" => ok(rows(
                "currencies",
                json!([{ "id": 1, "currency_code": "AED" }, { "id": 2, "currency_code": "USD" }]),
            )),
            "/selector/sales_activity_types" => ok(rows("sales_activity_types", json!([{ "id": 1, "name": "Call" }]))),
            "/sales_accounts/filters" => {
                ok(rows("filters", json!([{ "id": 5, "name": "My Accounts" }, { "id": 6, "name": "All Accounts" }])))
            }
            "/contacts/filters" => ok(rows("filters", json!([{ "id": 7, "name": "All Contacts" }]))),
            "/deals/filters" => ok(rows("filters", json!([{ "id": 8, "name": "All Deals" }]))),
            "/sales_accounts/view/6" => ok(json!({ "sales_accounts": [
                { "id": 31, "name": "Oasis Retail LLC", "city": "Dubai", "country": "United Arab Emirates", "phone": "+971 4 123 4567" },
                { "id": 32, "name": "Gulf Marine FZE", "city": "Sharjah" }], "meta": { "total_pages": 1 } })),
            "/contacts/view/7" => ok(json!({ "contacts": [
                { "id": 21, "first_name": "Layla", "last_name": "Haddad", "email": "layla@oasis.example", "mobile_number": "050 123 4567", "job_title": "CFO", "sales_accounts": [{ "id": 31 }] },
                { "id": 22, "first_name": "Omar", "last_name": "Saleh", "email": "omar@saleh.example" }], "meta": { "total_pages": 1 } })),
            "/deals/view/8" => ok(json!({ "deals": [
                { "id": 41, "name": "Oasis POS rollout", "amount": "120000.0", "currency_id": 1, "deal_stage_id": 10, "expected_close": "2027-01-31", "sales_account_id": 31, "owner_id": 1, "created_at": "2025-06-01T10:00:00+04:00" },
                { "id": 42, "name": "Marine fleet tracking", "amount": "45000.5", "currency_id": 2, "deal_stage_id": 11, "closed_date": "2026-10-15", "sales_account_id": 32, "owner_id": 2 },
                { "id": 43, "name": "Website refresh", "amount": "8000", "currency_id": 1, "deal_stage_id": 12, "owner_id": 1 }], "meta": { "total": 3 } })),
            "/tasks" if q.contains("filter=open") => ok(rows(
                "tasks",
                json!([{ "id": 51, "title": "Send revised quote", "description": "Include the loyalty module", "due_date": "2027-01-10T09:00:00+04:00", "owner_id": 1, "targetable_type": "Deal", "targetable_id": 41 }]),
            )),
            "/tasks" => ok(rows("tasks", json!([]))),
            "/sales_activities" => ok(rows(
                "sales_activities",
                json!([{ "id": 61, "title": "Intro call", "notes": "Discussed fleet size", "start_date": "2025-04-02T08:00:00Z", "sales_activity_type_id": 1, "targetable_type": "SalesAccount", "targetable_id": 32, "owner_id": 2 }]),
            )),
            _ => refuse(StatusCode::NOT_FOUND),
        };
    }
    if let Some(method) = path.strip_prefix("/bitrix24/rest/1/abc123/") {
        let req: Value = serde_json::from_slice(&body).unwrap_or_default();
        let result = |v: Value| ok(json!({ "result": v, "total": v.as_array().map_or(0, Vec::len) }));
        return match method {
            "user.get.json" => result(
                json!([{ "ID": "1", "EMAIL": sara, "NAME": "Sara", "LAST_NAME": "Khan" }, { "ID": "2", "EMAIL": ghost, "NAME": "Ghost", "LAST_NAME": "User" }]),
            ),
            "crm.status.list.json" => result(json!([
                { "ENTITY_ID": "DEAL_STAGE", "STATUS_ID": "NEW", "NAME": "New", "SEMANTICS": null },
                { "ENTITY_ID": "DEAL_STAGE", "STATUS_ID": "PREPARATION", "NAME": "Preparing documents", "SEMANTICS": null },
                { "ENTITY_ID": "DEAL_STAGE", "STATUS_ID": "WON", "NAME": "Deal won", "SEMANTICS": "S" },
                { "ENTITY_ID": "DEAL_STAGE", "STATUS_ID": "LOSE", "NAME": "Deal lost", "SEMANTICS": "F" },
                { "ENTITY_ID": "SOURCE", "STATUS_ID": "CALL", "NAME": "Call" }])),
            // Two pages: 50 per page, `next` to the second.
            "crm.company.list.json" if req["start"] == 0 => ok(
                json!({ "result": [{ "ID": "1", "TITLE": "Oasis Retail LLC", "PHONE": [{ "VALUE": "+971 4 123 4567" }], "ADDRESS_CITY": "Dubai", "ADDRESS_COUNTRY": "United Arab Emirates" }], "next": 50, "total": 2 }),
            ),
            "crm.company.list.json" => {
                result(json!([{ "ID": "2", "TITLE": "Gulf Marine FZE", "ADDRESS_CITY": "Sharjah" }]))
            }
            "crm.contact.list.json" => result(json!([
                { "ID": "21", "NAME": "Layla", "LAST_NAME": "Haddad", "POST": "CFO", "COMPANY_ID": "1", "EMAIL": [{ "VALUE": "layla@oasis.example" }], "PHONE": [{ "VALUE": "050 123 4567" }] },
                { "ID": "22", "NAME": "Omar", "LAST_NAME": "Saleh", "COMPANY_ID": "0", "EMAIL": [{ "VALUE": "omar@saleh.example" }] }])),
            "crm.deal.list.json" => result(json!([
                { "ID": "41", "TITLE": "Oasis POS rollout", "OPPORTUNITY": "120000.00", "CURRENCY_ID": "AED", "STAGE_ID": "PREPARATION", "STAGE_SEMANTIC_ID": "P", "CLOSEDATE": "2027-01-31T03:00:00+03:00", "COMPANY_ID": "1", "CONTACT_ID": "21", "ASSIGNED_BY_ID": "1", "DATE_CREATE": "2025-06-01T10:00:00+03:00" },
                { "ID": "42", "TITLE": "Marine fleet tracking", "OPPORTUNITY": "45000.50", "CURRENCY_ID": "USD", "STAGE_ID": "WON", "STAGE_SEMANTIC_ID": "S", "COMPANY_ID": "2", "CONTACT_ID": "0", "ASSIGNED_BY_ID": "2" },
                { "ID": "43", "TITLE": "Website refresh", "OPPORTUNITY": "8000.00", "CURRENCY_ID": "AED", "STAGE_ID": "LOSE", "STAGE_SEMANTIC_ID": "F", "COMPANY_ID": "0", "CONTACT_ID": "22", "ASSIGNED_BY_ID": "1" }])),
            "crm.activity.list.json" => result(json!([
                { "ID": "61", "OWNER_TYPE_ID": "2", "OWNER_ID": "41", "TYPE_ID": "3", "SUBJECT": "Send revised quote", "DESCRIPTION": "Include the loyalty module", "DEADLINE": "2027-01-10T09:00:00+03:00", "COMPLETED": "N", "RESPONSIBLE_ID": "1" },
                { "ID": "62", "OWNER_TYPE_ID": "4", "OWNER_ID": "2", "TYPE_ID": "2", "SUBJECT": "Intro call", "DESCRIPTION": "Discussed fleet size", "START_TIME": "2025-04-02T08:00:00+03:00", "COMPLETED": "Y", "RESPONSIBLE_ID": "2" },
                { "ID": "63", "OWNER_TYPE_ID": "1", "OWNER_ID": "9", "TYPE_ID": "2", "SUBJECT": "A lead's call", "COMPLETED": "Y" }])),
            _ => ok(json!({ "error": "ERROR_METHOD_NOT_FOUND" })),
        };
    }
    if let Some(p) = path.strip_prefix("/kommo/api/v4") {
        if auth != "Bearer km-test" {
            return refuse(StatusCode::UNAUTHORIZED);
        }
        let page = |key: &str, v: Value, next: bool| {
            let links = if next { json!({ "self": {}, "next": { "href": "x" } }) } else { json!({ "self": {} }) };
            ok(json!({ "_embedded": { key: v }, "_links": links }))
        };
        if q.contains("page=2") && p != "/contacts" {
            return StatusCode::NO_CONTENT.into_response();
        }
        return match p {
            "/account" => ok(json!({ "currency": "AED", "subdomain": "falcon" })),
            "/users" => page(
                "users",
                json!([{ "id": 11, "name": "Sara Khan", "email": sara }, { "id": 12, "name": "Ghost User", "email": ghost }]),
                false,
            ),
            "/leads/pipelines" => page(
                "pipelines",
                json!([{ "id": 1, "name": "Sales", "_embedded": { "statuses": [
                { "id": 100, "name": "Decision making", "type": 0 }, { "id": 142, "name": "Successfully realized", "type": 0 }, { "id": 143, "name": "Closed - lost", "type": 0 }] } }]),
                false,
            ),
            "/companies" => page(
                "companies",
                json!([
                { "id": 61, "name": "Oasis Retail LLC", "custom_fields_values": [{ "field_code": "PHONE", "values": [{ "value": "+97141234567", "enum_code": "WORK" }] }] },
                { "id": 62, "name": "Gulf Marine FZE", "custom_fields_values": null }]),
                false,
            ),
            "/contacts" if !q.contains("page=2") => page(
                "contacts",
                json!([
                { "id": 63, "name": "Layla Haddad", "first_name": "Layla", "last_name": "Haddad", "custom_fields_values": [
                    { "field_code": "EMAIL", "values": [{ "value": "layla@oasis.example" }] }, { "field_code": "POSITION", "values": [{ "value": "CFO" }] }],
                  "_embedded": { "companies": [{ "id": 61 }] } }]),
                true,
            ),
            "/contacts" => page(
                "contacts",
                json!([{ "id": 64, "name": "Omar Saleh", "custom_fields_values": [{ "field_code": "EMAIL", "values": [{ "value": "omar@saleh.example" }] }], "_embedded": { "companies": [] } }]),
                false,
            ),
            "/leads" => page(
                "leads",
                json!([
                { "id": 51, "name": "Oasis POS rollout", "price": 120000, "status_id": 100, "responsible_user_id": 11, "created_at": 1748772000, "closed_at": null,
                  "_embedded": { "companies": [{ "id": 61 }], "contacts": [{ "id": 63, "is_main": true }] } },
                { "id": 52, "name": "Marine fleet tracking", "price": 45000, "status_id": 142, "responsible_user_id": 12, "closed_at": 1792065600, "_embedded": { "companies": [{ "id": 62 }] } },
                { "id": 53, "name": "Website refresh", "price": 8000, "status_id": 143, "responsible_user_id": 11, "_embedded": { "contacts": [{ "id": 64, "is_main": true }] } }]),
                false,
            ),
            "/tasks" => page(
                "tasks",
                json!([
                { "id": 71, "text": "Send revised quote", "complete_till": 1799571600, "is_completed": false, "entity_type": "leads", "entity_id": 51, "responsible_user_id": 11, "task_type_id": 3 },
                { "id": 72, "text": "Intro call", "complete_till": 1743580800, "is_completed": true, "entity_type": "companies", "entity_id": 62, "responsible_user_id": 12, "task_type_id": 1, "result": { "text": "Discussed fleet size" } }]),
                false,
            ),
            "/leads/notes" => page(
                "notes",
                json!([
                { "id": 81, "entity_id": 51, "note_type": "common", "params": { "text": "Budget approved" }, "created_at": 1750420800, "responsible_user_id": 11 },
                { "id": 82, "entity_id": 51, "note_type": "service_message", "params": { "text": "system" } }]),
                false,
            ),
            "/contacts/notes" => StatusCode::NO_CONTENT.into_response(),
            "/companies/notes" => page(
                "notes",
                json!([{ "id": 83, "entity_id": 62, "note_type": "call_out", "params": { "phone": "+97165550101" }, "created_at": 1743580800, "responsible_user_id": 12 }]),
                false,
            ),
            _ => refuse(StatusCode::NOT_FOUND),
        };
    }
    if path == "/sf-login/services/oauth2/token" {
        let f2 = form(&body);
        let good = match f2.get("grant_type").map(String::as_str) {
            Some("authorization_code") => {
                let verifier = f2.get("code_verifier").cloned().unwrap_or_default();
                let challenge = crypto::b64u(&crypto::sha256(verifier.as_bytes()));
                f2.get("code").map(String::as_str) == Some("sf-code")
                    && challenge == *f.challenge.lock().unwrap()
                    && f2.get("client_secret").map(String::as_str) == Some("sf-secret")
                    && f2.get("redirect_uri").map(String::as_str) == Some("https://books.test/crm/import/callback")
            }
            Some("refresh_token") => f2.get("refresh_token").map(String::as_str) == Some("sf-rt"),
            _ => false,
        };
        if !good {
            return refuse(StatusCode::BAD_REQUEST);
        }
        let token = if f2["grant_type"] == "refresh_token" { "sf-at-2" } else { "sf-at-1" };
        let base = f.base.lock().unwrap().clone();
        return ok(
            json!({ "access_token": token, "refresh_token": "sf-rt", "id":"https://login.salesforce.com/id/00D012345678901234/005012345678901234","instance_url": format!("{base}/sf-instance"), "token_type": "Bearer" }),
        );
    }
    if let Some(p) = path.strip_prefix("/sf-instance/services/data/v62.0/query") {
        // The first access token has expired: the reader refreshes it once.
        if auth != "Bearer sf-at-2" {
            return (StatusCode::UNAUTHORIZED, axum::Json(json!([{ "errorCode": "INVALID_SESSION_ID" }])))
                .into_response();
        }
        if p == "/01gACC-2000" {
            return ok(
                json!({ "done": true, "records": [{ "Id": "001B", "Name": "Gulf Marine FZE", "BillingCity": "Sharjah", "BillingCountry": "UAE" }] }),
            );
        }
        let soql = q.trim_start_matches("q=").to_string();
        let entity = soql.split(" FROM ").nth(1).and_then(|s| s.split_whitespace().next()).unwrap_or_default();
        let done = |v: Value| ok(json!({ "done": true, "totalSize": v.as_array().unwrap().len(), "records": v }));
        return match entity {
            "User" => done(
                json!([{ "Id": "005A", "Name": "Sara Khan", "Email": sara }, { "Id": "005B", "Name": "Ghost User", "Email": ghost }]),
            ),
            "OpportunityStage" => done(
                json!([{ "MasterLabel": "Prospecting", "IsClosed": false, "IsWon": false }, { "MasterLabel": "Closed Won", "IsClosed": true, "IsWon": true }, { "MasterLabel": "Closed Lost", "IsClosed": true, "IsWon": false }]),
            ),
            "Account" => ok(json!({ "done": false, "nextRecordsUrl": "/services/data/v62.0/query/01gACC-2000",
                "records": [{ "Id": "001A", "Name": "Oasis Retail LLC", "Phone": "+971 4 123 4567", "BillingStreet": "Khalifa St", "BillingCity": "Dubai", "BillingCountry": "United Arab Emirates" }] })),
            "Contact" => done(json!([
                { "Id": "003A", "FirstName": "Layla", "LastName": "Haddad", "Title": "CFO", "Email": "layla@oasis.example", "Phone": "050 123 4567", "AccountId": "001A" },
                { "Id": "003B", "FirstName": "Omar", "LastName": "Saleh", "Email": "omar@saleh.example", "AccountId": null }])),
            // A single-currency org has no CurrencyIsoCode: the reader asks again without it.
            "Opportunity" if soql.contains("CurrencyIsoCode") => {
                (StatusCode::BAD_REQUEST, axum::Json(json!([{ "errorCode": "INVALID_FIELD" }]))).into_response()
            }
            "Opportunity" => done(json!([
                { "Id": "006A", "Name": "Oasis POS rollout", "AccountId": "001A", "Amount": 120000.0, "StageName": "Prospecting", "CloseDate": "2027-01-31", "IsClosed": false, "IsWon": false, "OwnerId": "005A", "CreatedDate": "2025-06-01T10:00:00.000+0000" },
                { "Id": "006B", "Name": "Marine fleet tracking", "AccountId": "001B", "Amount": 45000.5, "StageName": "Closed Won", "CloseDate": "2026-10-15", "IsClosed": true, "IsWon": true, "OwnerId": "005B" },
                { "Id": "006C", "Name": "Website refresh", "AccountId": null, "Amount": 8000, "StageName": "Closed Lost", "CloseDate": "2026-09-30", "IsClosed": true, "IsWon": false, "OwnerId": "005A" }])),
            "Task" => done(json!([
                { "Id": "00TA", "Subject": "Send revised quote", "Description": "Include the loyalty module", "ActivityDate": "2027-01-10", "IsClosed": false, "TaskSubtype": "Task", "WhatId": "006A", "OwnerId": "005A" },
                { "Id": "00TB", "Subject": "Intro call", "Description": "Discussed fleet size", "ActivityDate": "2025-04-02", "IsClosed": true, "TaskSubtype": "Call", "WhatId": "001B", "OwnerId": "005B", "CreatedDate": "2025-04-02T08:00:00.000+0000" }])),
            "Event" => done(json!([])),
            "Note" => done(
                json!([{ "Id": "002A", "Title": "Budget", "Body": "Budget approved", "ParentId": "006A", "OwnerId": "005A", "CreatedDate": "2025-06-20T12:00:00.000+0000" }]),
            ),
            _ => refuse(StatusCode::NOT_FOUND),
        };
    }
    refuse(StatusCode::NOT_FOUND)
}

/// Polls a connection until it stops reading.
async fn wait(b: &mut Browser, base: &str, id: &str) -> Value {
    for _ in 0..150 {
        let s = b.ok("GET", &format!("{base}/crm/import/jobs/{id}"), None).await;
        if s["status"] != "fetching" {
            return s;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the read did not finish");
}

/// (app, what to connect with, customers, people, deals, notes, tasks, a problem the read reports,
/// whether the lost deal belongs to a person)
type Case = (&'static str, Value, [u64; 5], Option<&'static str>, bool);

#[tokio::test]
async fn api_connections() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let f = Arc::new(Fake::default());
    *f.base.lock().unwrap() = fake_url.clone();
    let f2 = f.clone();
    tokio::spawn(
        async move { axum::serve(listener, axum::Router::new().fallback(fake).with_state(f2)).await.unwrap() },
    );
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url.clone());
    cfg.smtp_url = Some(smtp);
    cfg.migrate.test_base = Some(fake_url.clone());
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("crma-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let sara_email = format!("sara-api-{run}@falcon.example");
    *f.sara.lock().unwrap() = sara_email.clone();
    let mut sara: Option<Browser> = None;
    let mut sara_id = String::new();

    // (app, what to connect with, customers, people, deals, notes, tasks, a problem the read reports,
    // whether the lost deal belongs to a person)
    let cases: [Case; 5] = [
        ("hubspot", json!({ "token": "pat-test" }), [3, 1, 3, 2, 1], Some("activities_unavailable"), true),
        ("pipedrive", json!({ "token": "pd-test", "host": "falcon.pipedrive.com" }), [3, 1, 3, 2, 1], None, true),
        (
            "freshsales",
            json!({ "token": "fs-test", "host": "https://falcon.myfreshworks.com/" }),
            [3, 1, 3, 1, 1],
            Some("notes_unavailable"),
            false,
        ),
        ("bitrix24", json!({ "token": "https://falcon.bitrix24.com/rest/1/abc123/" }), [3, 1, 3, 1, 1], None, true),
        ("kommo", json!({ "token": "km-test", "host": "falcon.kommo.com" }), [3, 1, 3, 3, 1], None, true),
    ];
    for (source, creds, expected, problem, person_on_lost) in cases {
        let base = company(&mut ceo, &format!("Falcon API {source} LLC")).await;
        match sara.as_mut() {
            None => {
                sara = Some(member(&app, &mut ceo, &base, &inbox, "Sara Khan", &sara_email, "accountant").await);
                sara_id =
                    sara.as_mut().unwrap().ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
            }
            Some(s) => {
                join(&mut ceo, &base, s, &sara_email, "accountant").await;
            }
        }
        let mut body = json!({ "source": source });
        body.as_object_mut().unwrap().extend(creds.as_object().unwrap().clone());
        let started = ceo.ok("POST", &format!("{base}/crm/import/connect"), Some(body.clone())).await;
        assert!(started["authorize_url"].is_null());
        let id = started["id"].as_str().unwrap().to_string();
        let ready = wait(&mut ceo, &base, &id).await;
        assert_eq!(ready["status"], "ready", "{source}: {ready}");
        assert_eq!(ready["counts"]["deals"], 3, "{source}: {ready}");
        let report =
            ceo.ok("POST", &format!("{base}/crm/import"), Some(json!({ "job": id, "dry_run": true }))).await["report"]
                .clone();
        assert_eq!(counts(&report["counts"]), expected, "{source}: {report}");
        if let Some(code) = problem {
            assert!(report["problems"].as_array().unwrap().iter().any(|p| p["code"] == code), "{source}: {report}");
        }
        assert!(
            report["owners"].as_array().unwrap().iter().any(|o| o["suggested"] == sara_id.as_str()),
            "{source}: {}",
            report["owners"]
        );
        // An accountant cannot import what a connection read.
        let (status, _) = sara
            .as_mut()
            .unwrap()
            .call("POST", &format!("{base}/crm/import"), Some(json!({ "job": id, "dry_run": true })))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let done = ceo.ok("POST", &format!("{base}/crm/import"), Some(json!({ "job": id }))).await;
        assert_eq!(counts(&done["result"]), expected, "{source}");
        check_scenario(&mut ceo, &base, &sara_id, &me, source, person_on_lost, "AED").await;
        // Times are the UAE's: a task due at 21:30 UTC is one of 01:30 the next day, with its time; a won deal closed on
        // the day it was won, whatever day it was expected to.
        let due = match source {
            "pipedrive" => Some("2027-01-09T21:30:00Z"),
            "kommo" => Some("2027-01-10T09:00:00Z"),
            _ => None,
        };
        if let Some(at) = due {
            let tasks = ceo.ok("GET", &format!("{base}/crm/tasks?scope=all&include_done=true"), None).await;
            assert_eq!(by(&tasks, "title", "Send revised quote")["due_at"], at, "{source}");
        }
        if source == "pipedrive" {
            let deals = ceo.ok("GET", &format!("{base}/crm/deals"), None).await;
            let won = by(&deals, "title", "Marine fleet tracking");
            assert_eq!(
                (won["closed_at"].as_str(), won["expected_close"].as_str()),
                (Some("2026-03-29"), Some("2026-04-15"))
            );
        }
        // The connection is done: the data read is gone, and it cannot be imported twice.
        let after = ceo.ok("GET", &format!("{base}/crm/import/jobs/{id}"), None).await;
        assert_eq!((after["status"].as_str(), after["counts"].is_null()), (Some("done"), true));
        let (status, err) = ceo.call("POST", &format!("{base}/crm/import"), Some(json!({ "job": id }))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("import_not_ready")));
        // Reading again brings nothing new.
        let again = ceo.ok("POST", &format!("{base}/crm/import/connect"), Some(body.clone())).await["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(wait(&mut ceo, &base, &again).await["status"], "ready");
        let second =
            ceo.ok("POST", &format!("{base}/crm/import"), Some(json!({ "job": again }))).await["result"].clone();
        assert_eq!(counts(&second), [0; 5], "{source}: {second}");
        if source == "bitrix24" {
            let from = body["token"].as_str().unwrap().replace("falcon.bitrix24.com", "south.bitrix24.com");
            body["token"] = json!(from);
            let third = ceo.ok("POST", &format!("{base}/crm/import/connect"), Some(body)).await["id"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(wait(&mut ceo, &base, &third).await["status"], "ready");
            let result = ceo.ok("POST", &format!("{base}/crm/import"), Some(json!({"job":third}))).await;
            assert_eq!(result["result"]["deals"], 3);
        }
        let audit: Vec<Value> = sqlx::query_scalar(
            "SELECT details FROM audit_log WHERE company_id = $1::uuid AND action LIKE 'crm.import%'",
        )
        .bind(base.trim_start_matches("/api/companies/"))
        .fetch_all(&db)
        .await
        .unwrap();
        assert!(audit.iter().all(|a| !a.to_string().contains("test")), "no credential in the audit log: {audit:?}");
    }

    // Credentials and hosts are checked before anything is called.
    let base = company(&mut ceo, "Falcon API checks LLC").await;
    for (body, field) in [
        (json!({ "source": "kommo", "token": "km-test", "host": "evil.example.com" }), "host"),
        (json!({ "source": "freshsales", "token": "fs-test", "host": "127.0.0.1" }), "host"),
        (json!({ "source": "pipedrive", "token": "pd-test" }), "host"),
        (json!({ "source": "bitrix24", "token": "https://127.0.0.1/rest/1/abc/" }), "token"),
        (json!({ "source": "bitrix24", "token": "https://falcon.bitrix24.com.evil.io/rest/1/abc/" }), "token"),
        (json!({ "source": "hubspot" }), "token"),
        (json!({ "source": "salesforce", "client_id": "x", "client_secret": "y", "host": "evil.com" }), "host"),
        (json!({ "source": "zoho", "token": "x" }), "source"),
    ] {
        let (status, err) = ceo.call("POST", &format!("{base}/crm/import/connect"), Some(body.clone())).await;
        assert_eq!(
            (status, err["fields"][field].is_string()),
            (StatusCode::UNPROCESSABLE_ENTITY, true),
            "{body}: {err}"
        );
    }
    // A refused token fails the connection, audited without details.
    let id = ceo
        .ok("POST", &format!("{base}/crm/import/connect"), Some(json!({ "source": "hubspot", "token": "pat-wrong" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let failed = wait(&mut ceo, &base, &id).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert!(failed["error"].as_str().unwrap().contains("refused"), "{failed}");

    // Salesforce: the company's own app, OAuth with PKCE; a forged state and a refusal are handled; the
    // expired access token is refreshed; the account list comes in two pages.
    let started = ceo
        .ok(
            "POST",
            &format!("{base}/crm/import/connect"),
            Some(json!({ "source": "salesforce", "client_id": "sf-client", "client_secret": "sf-secret" })),
        )
        .await;
    let auth_url = started["authorize_url"].as_str().unwrap();
    assert!(auth_url.starts_with(&format!("{fake_url}/sf-login/services/oauth2/authorize?response_type=code&client_id=sf-client&redirect_uri=https%3A%2F%2Fbooks.test%2Fcrm%2Fimport%2Fcallback")), "{auth_url}");
    assert!(auth_url.contains("code_challenge_method=S256") && !auth_url.contains("sf-secret"), "{auth_url}");
    let param = |k: &str| decode(auth_url.split(&format!("{k}=")).nth(1).unwrap().split('&').next().unwrap());
    *f.challenge.lock().unwrap() = param("code_challenge");
    let sid = started["id"].as_str().unwrap().to_string();
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/crm/import/jobs/{sid}/callback"),
            Some(json!({ "state": "forged", "code": "sf-code" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invalid_state")));
    ceo.ok(
        "POST",
        &format!("{base}/crm/import/jobs/{sid}/callback"),
        Some(json!({ "state": param("state"), "code": "sf-code" })),
    )
    .await;
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/crm/import/jobs/{sid}/callback"),
            Some(json!({ "state": param("state"), "code": "sf-code" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "the state is single use");
    let ready = wait(&mut ceo, &base, &sid).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    join(&mut ceo, &base, sara.as_mut().unwrap(), &sara_email, "accountant").await;
    // The organisation has one currency. No opportunity supplies a currency code.
    let path = format!("{base}/crm/import");
    let (status, err) = ceo.call("POST", &path, Some(json!({"job":sid}))).await;
    assert_eq!(
        (status, err["fields"]["source_currency"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let preview = ceo.ok("POST", &path, Some(json!({"job":sid, "dry_run":true}))).await;
    assert_eq!(preview["report"]["missing_currency"], 3);
    assert!(preview["report"]["currencies"].as_array().unwrap().contains(&json!("USD")));
    let (status, err) = ceo.call("POST", &path, Some(json!({"job":sid, "source_currency":"dollars"}))).await;
    assert_eq!(
        (status, err["fields"]["source_currency"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let done = ceo.ok("POST", &path, Some(json!({ "job": sid, "source_currency":"USD" }))).await;
    assert_eq!(counts(&done["result"]), [3, 1, 3, 2, 1], "{done}");
    check_scenario(&mut ceo, &base, &sara_id, &me, "salesforce", false, "USD").await;
    let started = ceo.ok("POST", &format!("{base}/crm/import/connect"), Some(json!({ "source": "salesforce", "client_id": "sf-client", "client_secret": "sf-secret", "sandbox": true }))).await;
    let sandbox_url = started["authorize_url"].as_str().unwrap().to_string();
    let state = decode(sandbox_url.split("state=").nth(1).unwrap().split('&').next().unwrap());
    let sid = started["id"].as_str().unwrap();
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/crm/import/jobs/{sid}/callback"),
            Some(json!({ "state": state, "error": "access_denied" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("access_denied")));
    assert_eq!(ceo.ok("GET", &format!("{base}/crm/import/jobs/{sid}"), None).await["status"], "failed");

    // Data residency: with DATA_RESIDENCY=ae and the app's host not approved, nothing is called.
    let mut cfg = test_config(url);
    cfg.migrate.test_base = Some(fake_url);
    cfg.residency_ae = true;
    let mut ceo2 = ceo.clone();
    ceo2.app = fiscenvo::app(AppState::new(db.clone(), cfg));
    let id = ceo2
        .ok("POST", &format!("{base}/crm/import/connect"), Some(json!({ "source": "hubspot", "token": "pat-test" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let blocked = wait(&mut ceo2, &base, &id).await;
    assert_eq!(blocked["status"], "failed");
    assert!(blocked["error"].as_str().unwrap().contains("residency"), "{blocked}");

    // The company key is rotated while a read runs: the result cannot be saved, so the connection is
    // deleted rather than left with its re-sealed token until it expires.
    let id = ceo
        .ok("POST", &format!("{base}/crm/import/connect"), Some(json!({ "source": "hubspot", "token": "pat-slow" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let mut left = Some("fetching".to_string());
    for _ in 0..50 {
        left = sqlx::query_scalar("SELECT status FROM crm_imports WHERE id = $1::uuid")
            .bind(&id)
            .fetch_optional(&db)
            .await
            .unwrap();
        if left.as_deref() != Some("fetching") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(left, None, "a connection that could not be saved keeps no credentials");
}

#[tokio::test]
async fn companies_of_one_name_and_their_instructions_stay_as_they_were() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url)));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("crmn-{}@falcon.ae", crypto::hex(&crypto::random_bytes::<4>())), PW).await;
    let base = company(&mut ceo, "Falcon Names LLC").await;
    let text = "Accept only if price < 5000 AED. Call Omar first.";
    let account = |id: &str, trn: &str| json!({ "id": id, "name": "Al Noor", "trn": trn });
    let deal = |id: &str, account: &str, name: &str, description: &str| json!({ "id": id, "title": format!("Deal {id}"), "account": account, "account_name": name, "description": description });
    let body = json!({ "source": "zoho", "namespace": "main", "dry_run": false, "bundle": {
        "accounts": [account("A", "100123456700003"), account("B", "100123456800003")],
        "deals": [deal("1", "A", "Al Noor", text), deal("2", "B", "Al Noor", "<p>Two<br>lines</p>"), deal("3", "", "Al Noor", "")],
    } });
    for run in 0..2 {
        let done = ceo.ok("POST", &format!("{base}/crm/import"), Some(body.clone())).await;
        assert_eq!(counts(&done["result"]), if run == 0 { [2, 0, 3, 0, 0] } else { [0; 5] }, "{done}");
        let customers = ceo.ok("GET", &format!("{base}/customers"), None).await;
        assert_eq!(customers.as_array().unwrap().len(), 2, "{customers}");
        let of = |trn: &str| by(&customers, "trn", trn)["id"].clone();
        let deals = ceo.ok("GET", &format!("{base}/crm/deals"), None).await;
        let (one, two) = (by(&deals, "title", "Deal 1"), by(&deals, "title", "Deal 2"));
        assert_eq!((&one["customer_id"], &two["customer_id"]), (&of("100123456700003"), &of("100123456800003")));
        assert_eq!((one["notes"].as_str(), two["notes"].as_str()), (Some(text), Some("Two\nlines")));
        assert!(by(&deals, "title", "Deal 3")["customer_id"].is_null(), "which of the two is not said");
    }
    // One without a TRN is the first of two rows with one; the second is a company of its own, in the check as in the
    // import.
    let pearl = |trn: Option<&str>| {
        json!({ "kind": "business", "name": "Pearl", "legal_name": "Pearl LLC", "trn": trn,
                "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
    };
    ceo.ok("POST", &format!("{base}/customers"), Some(pearl(None))).await;
    let rows = [pearl(Some("100123456900003")), pearl(Some("100123457000003"))];
    for dry_run in [true, false] {
        let body = json!({ "rows": rows, "dry_run": dry_run });
        let done = ceo.ok("POST", &format!("{base}/import/customers"), Some(body)).await;
        assert_eq!((&done["created"]["customers"], &done["skipped"]), (&json!(1), &json!(1)), "{done}");
    }
}
