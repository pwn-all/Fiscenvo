//! Key and account changes that race: each scenario holds a row the way the other request would, mid-way,
//! then lets it go. The request under test must end in a consistent state (docs/SECURITY-MODEL.md).
//! `DATABASE_URL_TEST=postgres://… cargo test --test key_races` (skipped when unset).
mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};
use uuid::Uuid;

const PW: &str = "correct horse battery staple";
/// Long enough for the request to reach the held row (tests run with a fast KDF).
const HOLD: Duration = Duration::from_millis(1500);

#[tokio::test]
async fn key_changes_that_race() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    let (smtp, inbox) = fake_smtp().await;
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let (owner_email, member_email) = (format!("race-ceo-{run}@falcon.ae"), format!("race-acc-{run}@falcon.ae"));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &owner_email, PW).await;
    verify_email(&mut ceo, &inbox, &owner_email).await;
    let profile = json!({
        "legal_name": "Race Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": false,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid: Uuid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let invite = ceo
        .ok("POST", &format!("{base}/invitations"), Some(json!({ "email": member_email, "role": "accountant" })))
        .await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &member_email, PW).await;
    verify_email(&mut acc, &inbox, &member_email).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let member: Uuid = acc.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().parse().unwrap();
    let wrapped = async || -> bool {
        sqlx::query_scalar("SELECT wrapped_dek IS NOT NULL FROM memberships WHERE company_id = $1 AND user_id = $2")
            .bind(cid)
            .bind(member)
            .fetch_one(&db)
            .await
            .unwrap()
    };

    // --- A rotation never re-seals a key that a reset of the member cleared meanwhile -------------------
    let mut reset = db.begin().await.unwrap();
    sqlx::query("UPDATE memberships SET wrapped_dek = NULL WHERE company_id = $1 AND user_id = $2")
        .bind(cid)
        .bind(member)
        .execute(&mut *reset)
        .await
        .unwrap();
    let mut owner = ceo.clone();
    let path = format!("{base}/rotate-key");
    let rotation = tokio::spawn(async move { owner.call("POST", &path, None).await.0 });
    tokio::time::sleep(HOLD).await;
    reset.commit().await.unwrap();
    assert_eq!(rotation.await.unwrap(), StatusCode::OK);
    assert!(!wrapped().await, "the cleared key stays cleared (it was sealed to the old public key)");
    ceo.ok("POST", &format!("{base}/members/{member}/regrant"), None).await;
    assert!(wrapped().await);

    // --- A token the member creates while being removed never gets the rotated key ----------------------
    let token = acc
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Race", "scope": "read", "expires_days": 30 })))
        .await["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    // The token's grant, written again by a creation still in flight (holding the company FOR SHARE).
    let mut creating = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR SHARE").bind(cid).execute(&mut *creating).await.unwrap();
    let sealed: Vec<u8> = sqlx::query_scalar(
        "DELETE FROM token_company_keys WHERE token_id = $1 AND company_id = $2 RETURNING sealed_dek",
    )
    .bind(token)
    .bind(cid)
    .fetch_one(&mut *creating)
    .await
    .unwrap();
    sqlx::query("INSERT INTO token_company_keys (token_id, company_id, sealed_dek) VALUES ($1, $2, $3)")
        .bind(token)
        .bind(cid)
        .bind(sealed)
        .execute(&mut *creating)
        .await
        .unwrap();
    let mut owner = ceo.clone();
    let path = format!("{base}/members/{member}");
    let removal = tokio::spawn(async move { owner.call("DELETE", &path, None).await.0 });
    tokio::time::sleep(HOLD).await;
    creating.commit().await.unwrap();
    assert_eq!(removal.await.unwrap(), StatusCode::NO_CONTENT);
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM token_company_keys WHERE token_id = $1")
        .bind(token)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(kept, 0, "the removed member's token holds no company key");

    // --- A password change does not write stale keys over a reset that happened meanwhile ----------------
    let mut reset = db.begin().await.unwrap();
    sqlx::query("UPDATE users SET auth_hash = '\\x00' WHERE email = $1")
        .bind(&owner_email)
        .execute(&mut *reset)
        .await
        .unwrap();
    let mut owner = ceo.clone();
    let change = json!({ "current_password": PW, "new_password": "another long passphrase" });
    let changing = tokio::spawn(async move { owner.call("POST", "/api/auth/password", Some(change)).await });
    tokio::time::sleep(HOLD).await;
    reset.commit().await.unwrap();
    let (status, err) = changing.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("account_changed")), "{err}");
}

/// Requests that read the company key before a rotation and the records after it are asked to try again: no answer of a
/// broken server, for reads (here an auditor's, held where each is logged) and for writes (their body comes late).
#[tokio::test]
async fn work_under_way_during_a_rotation_is_asked_to_try_again() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("race-open-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let profile = json!({ "legal_name": "Race Reading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                          "legal_id_authority": "DET", "tin": "1001234567", "vat_registered": false, "address": address });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let cid: Uuid = made["company"]["id"].as_str().unwrap().parse().unwrap();
    let base = format!("/api/companies/{cid}");
    let customer = json!({ "kind": "business", "name": "Palm Stores", "legal_name": "Palm Stores LLC", "legal_id": "7",
                           "legal_id_type": "TL", "legal_id_authority": "DET", "address": address });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await;
    let today = (time::OffsetDateTime::now_utc() + time::Duration::hours(4)).date().to_string();
    let line = json!({ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100",
                       "tax_category": "O" });
    let invoice = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": today, "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
    let invoice = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice)).await;
    let invoice = format!("{base}/invoices/{}", invoice["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{invoice}/issue"), Some(json!({}))).await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = json!({ "name": "Race", "scope": "write", "expires_days": 30 });
    let token = ceo.ok("POST", &format!("{base}/tokens"), Some(token)).await["token"].as_str().unwrap().to_string();

    let version = async || -> i32 {
        sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1").bind(cid).fetch_one(&db).await.unwrap()
    };
    let auditor = async |on: bool| {
        let set = "UPDATE memberships SET auditor = $2 WHERE company_id = $1";
        sqlx::query(set).bind(cid).bind(on).execute(&db).await.unwrap();
    };
    let before = version().await;
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    common::lock_table(&mut hold, "LOCK TABLE audit_log IN SHARE MODE").await;
    auditor(true).await;
    let reads = ["/invoices", "/dashboard"].map(|path| {
        let (mut tab, path) = (ceo.clone(), format!("{base}{path}"));
        tokio::spawn(async move { tab.call("GET", &path, None).await })
    });
    common::wait_behind(&db, holder, 2).await;
    auditor(false).await;
    let (late, body) = tokio::sync::oneshot::channel::<String>();
    let paid = axum::http::Request::builder()
        .method("POST")
        .uri(format!("{invoice}/payments"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(axum::body::Body::from_stream(futures_util::stream::once(body)))
        .unwrap();
    let mut tab = ceo.clone();
    let write = tokio::spawn(async move { tab.send(paid).await });
    tokio::time::sleep(HOLD).await;
    let (mut owner, path) = (ceo.clone(), format!("{base}/rotate-key"));
    let rotation = tokio::spawn(async move { owner.call("POST", &path, None).await.0 });
    while version().await == before {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    hold.commit().await.unwrap();
    late.send(json!({ "date": today, "amount": "40.00", "method": "30" }).to_string()).unwrap();
    assert_eq!(rotation.await.unwrap(), StatusCode::OK);
    for answer in reads.into_iter().chain([write]) {
        let (status, answer) = answer.await.unwrap();
        assert_eq!((status, answer["error"].as_str()), (StatusCode::CONFLICT, Some("key_rotated")), "{answer}");
    }
    ceo.ok("GET", &format!("{base}/dashboard"), None).await;
    let seen = ceo.ok("GET", &invoice, None).await;
    assert_eq!(seen["payments"].as_array().map(Vec::len), Some(0), "nothing was saved: {seen}");
}

/// A company and the list upload of `label` naming only `<first> Petrov`.
async fn screening_company() -> Option<(sqlx::PgPool, Browser, String, impl Fn(&str, &str) -> Value)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("race-screen-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let profile = json!({ "legal_name": "Race Screening LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                          "legal_id_authority": "DET", "vat_registered": false, "address": address });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let list = |label: &str, first: &str| {
        let xml = format!(
            "<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>{first}</FIRST_NAME><SECOND_NAME>Petrov</SECOND_NAME></INDIVIDUAL></CONSOLIDATED_LIST>"
        );
        let file = format!("data:application/xml;base64,{}", data_encoding::BASE64.encode(xml.as_bytes()));
        json!({ "version": label, "filename": "un.xml", "file": file })
    };
    Some((db, ceo, base, list))
}

/// A sanctions list screened over the contacts while the company key rotates: no hit is written with the old key, so
/// every hit opens, the next rotation works, and the same list loaded again screens whoever was not reached.
#[tokio::test]
async fn screening_during_a_rotation_leaves_no_unreadable_hit() {
    let Some((db, mut ceo, base, list)) = screening_company().await else { return };
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    const CONTACTS: usize = 5;
    for _ in 0..CONTACTS {
        let c = json!({ "kind": "individual", "name": "Ivan Petrov", "address": address });
        ceo.ok("POST", &format!("{base}/customers"), Some(c)).await;
    }
    let list = list("2026-12-20", "Ivan");

    // The first hit waits to be written while an owner rotates the key.
    let mut hold = db.begin().await.unwrap();
    common::lock_table(&mut hold, "LOCK TABLE screening_hits IN SHARE MODE").await;
    let (mut tab, path, body) = (ceo.clone(), format!("{base}/screening/lists"), list.clone());
    let loading = tokio::spawn(async move { tab.call("POST", &path, Some(body)).await });
    common::wait_blocked(&db, 1, "INSERT INTO screening_hits").await;
    let (mut owner, path) = (ceo.clone(), format!("{base}/rotate-key"));
    let rotation = tokio::spawn(async move { owner.call("POST", &path, None).await.0 });
    tokio::time::sleep(HOLD).await;
    hold.commit().await.unwrap();
    assert_eq!(rotation.await.unwrap(), StatusCode::OK);
    let (status, answer) = loading.await.unwrap();
    assert!(
        status == StatusCode::CREATED
            || (status, answer["error"].as_str()) == (StatusCode::CONFLICT, Some("key_rotated")),
        "{status} {answer}"
    );

    let hits =
        async |b: &mut Browser| b.ok("GET", &format!("{base}/screening/hits"), None).await.as_array().unwrap().len();
    assert!(hits(&mut ceo).await <= CONTACTS, "each opens with the new key");
    ceo.ok("POST", &format!("{base}/screening/lists"), Some(list)).await;
    assert_eq!(hits(&mut ceo).await, CONTACTS);
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(hits(&mut ceo).await, CONTACTS);
}

/// A contact and its match are written together: neither is there while the match waits to be written, a save whose browser
/// went away then ends with both or with neither, and a key rotated meanwhile waits for both. So no matching contact is
/// ever without its hold.
#[tokio::test]
async fn a_contact_is_never_saved_without_its_screening() {
    let Some((db, mut ceo, base, list)) = screening_company().await else { return };
    ceo.ok("POST", &format!("{base}/screening/lists"), Some(list("2026-12-20", "Ivan"))).await;
    let cid: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let count = async |table: &str| -> i64 {
        let sql = format!("SELECT count(*) FROM {table} WHERE company_id = $1");
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(cid).fetch_one(&db).await.unwrap()
    };
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    for (table, body) in [
        ("customers", json!({ "kind": "individual", "name": "Ivan Petrov", "address": address })),
        ("suppliers", json!({ "name": "Ivan Petrov", "address": address })),
    ] {
        for cut_off in [true, false] {
            let mut body = body.clone();
            if table == "suppliers" {
                body["trn"] = json!(if cut_off { "100222333444003" } else { "100333222444003" }); // two profiles
            }
            let (kept, before) = (count(table).await, count("screening_hits").await);
            let mut hold = db.begin().await.unwrap();
            common::lock_table(&mut hold, "LOCK TABLE screening_hits IN SHARE MODE").await;
            let (mut tab, path, body) = (ceo.clone(), format!("{base}/{table}"), body.clone());
            let saving = tokio::spawn(async move { tab.call("POST", &path, Some(body)).await.0 });
            common::wait_blocked(&db, 1, "INSERT INTO screening_hits").await;
            assert_eq!(count(table).await, kept, "not saved before it is screened");
            if cut_off {
                saving.abort();
                assert!(saving.await.is_err());
                hold.commit().await.unwrap();
                tokio::time::sleep(HOLD).await;
                assert_eq!(count(table).await - kept, count("screening_hits").await - before, "both or neither");
                continue;
            }
            let (mut owner, path) = (ceo.clone(), format!("{base}/rotate-key"));
            let rotation = tokio::spawn(async move { owner.call("POST", &path, None).await.0 });
            tokio::time::sleep(HOLD).await;
            hold.commit().await.unwrap();
            assert_eq!((saving.await.unwrap(), rotation.await.unwrap()), (StatusCode::CREATED, StatusCode::OK));
            assert_eq!((count(table).await, count("screening_hits").await), (kept + 1, before + 1));
        }
    }
    let saved = count("customers").await + count("suppliers").await;
    let hits = ceo.ok("GET", &format!("{base}/screening/hits"), None).await;
    assert_eq!(hits.as_array().unwrap().len() as i64, saved);
}

/// A list replaced while its contacts are still being screened: that pass stops instead of deleting the hits of the list
/// in force, whether or not the two carry the same label.
#[tokio::test]
async fn a_replaced_list_lifts_no_hold() {
    let Some((db, mut ceo, base, list)) = screening_company().await else { return };
    let cid: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let ivan = json!({ "kind": "individual", "name": "Ivan Petrov",
                       "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    ceo.ok("POST", &format!("{base}/customers"), Some(ivan)).await;
    for label in ["2026-12-20", "2026-12-21"] {
        ceo.ok("POST", &format!("{base}/screening/lists"), Some(list("2026-12-20", "Ivan"))).await;
        let current = async || -> Uuid {
            sqlx::query_scalar("SELECT list_id FROM screening_settings WHERE company_id = $1")
                .bind(cid)
                .fetch_one(&db)
                .await
                .unwrap()
        };
        let newer = current().await;
        // A list without him is loaded and read, and waits to read the contacts …
        let mut hold = db.begin().await.unwrap();
        common::lock_table(&mut hold, "LOCK TABLE customers IN ACCESS EXCLUSIVE MODE").await;
        let (mut tab, path, body) = (ceo.clone(), format!("{base}/screening/lists"), list(label, "Nobody"));
        let loading = tokio::spawn(async move { tab.call("POST", &path, Some(body)).await.0 });
        for _ in 0..500 {
            if current().await != newer {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        common::wait_blocked(&db, 1, "FROM customers").await;
        tokio::time::sleep(HOLD).await;
        // … while the one with him, already screened, comes into force.
        sqlx::query("UPDATE screening_settings SET list_id = $2, list_version = '2026-12-20', screened = true WHERE company_id = $1")
            .bind(cid)
            .bind(newer)
            .execute(&mut *hold)
            .await
            .unwrap();
        hold.commit().await.unwrap();
        assert_eq!(loading.await.unwrap(), StatusCode::CREATED);
        let hits = ceo.ok("GET", &format!("{base}/screening/hits"), None).await;
        assert_eq!((hits.as_array().unwrap().len(), hits[0]["status"].as_str()), (1, Some("potential")), "{label}");
    }
}

/// Issues an invoice of 100 to `customer`.
async fn invoice_to(b: &mut Browser, base: &str, customer: &Value) -> (StatusCode, Value) {
    let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": fiscenvo::invoices::today().to_string(),
                        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                    "unit_price": "100", "tax_category": "O" }] });
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
    b.call("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await
}

fn person(name: &str) -> Value {
    json!({ "kind": "individual", "name": name,
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
}

/// While one pass screens everybody after a list was loaded, an invoice screens its own customer and waits for no other,
/// and no second pass starts.
#[tokio::test]
async fn an_invoice_waits_only_for_the_screening_of_its_own_customer() {
    let Some((db, mut ceo, base, list)) = screening_company().await else { return };
    let cid: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    ceo.ok("POST", &format!("{base}/screening/lists"), Some(list("2026-12-20", "Ivan"))).await;
    let mut contacts = Vec::new();
    for name in ["Ivan Petrov", "Maryam Saleh", "Omar Haddad", "Ivan Petrov"] {
        contacts.push(ceo.ok("POST", &format!("{base}/customers"), Some(person(name))).await["id"].clone());
    }
    // As left by a version that did not screen imports: without their matches, the screening not complete.
    sqlx::query("DELETE FROM screening_hits WHERE company_id = $1").bind(cid).execute(&db).await.unwrap();
    sqlx::query("UPDATE screening_settings SET screened = false WHERE company_id = $1")
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    // The pass waits at the first one, whom somebody else is changing.
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM customers WHERE id = $1::uuid FOR UPDATE")
        .bind(contacts[0].as_str().unwrap())
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let (mut visit, run) = (ceo.clone(), format!("{base}/automation/run"));
    let pass = tokio::spawn(async move { visit.call("POST", &run, None).await.0 });
    common::wait_behind(&db, holder, 1).await;
    let work = async {
        let (mut a, mut b, mut c) = (ceo.clone(), ceo.clone(), ceo.clone());
        let run = format!("{base}/automation/run");
        tokio::join!(
            invoice_to(&mut a, &base, &contacts[1]),
            invoice_to(&mut b, &base, &contacts[2]),
            c.call("POST", &run, None)
        )
    };
    let (a, b, visit) = tokio::time::timeout(Duration::from_secs(20), work).await.expect("nobody waits for the pass");
    assert_eq!((a.0, b.0, visit.0), (StatusCode::OK, StatusCode::OK, StatusCode::OK), "{} {} {}", a.1, b.1, visit.1);
    // One the pass has not reached yet: his own invoice finds his match.
    let (status, e) = invoice_to(&mut ceo, &base, &contacts[3]).await;
    assert_eq!((status, e["error"].as_str()), (StatusCode::CONFLICT, Some("sanctions_hold")));
    assert!(!pass.is_finished());
    hold.commit().await.unwrap();
    assert_eq!(pass.await.unwrap(), StatusCode::OK);
    let screened: bool = sqlx::query_scalar("SELECT screened FROM screening_settings WHERE company_id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(screened);
    assert_eq!(ceo.ok("GET", &format!("{base}/screening/hits"), None).await.as_array().unwrap().len(), 2);
}

/// A customer renamed while everybody is screened: the pass had read the old name, and screens the new one.
#[tokio::test]
async fn a_screening_under_way_does_not_bring_an_old_name_back() {
    let Some((db, mut ceo, base, list)) = screening_company().await else { return };
    let cid: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let path = format!("{base}/customers");
    let mut ivan = ceo.ok("POST", &path, Some(person("Ivan Petrov"))).await;
    ceo.ok("POST", &format!("{base}/screening/lists"), Some(list("2026-12-20", "Ivan"))).await;
    for sql in [
        "DELETE FROM screening_hits WHERE company_id = $1",
        "UPDATE screening_settings SET screened = false WHERE company_id = $1",
    ] {
        sqlx::query(sql).bind(cid).execute(&db).await.unwrap();
    }
    // The pass has read the contacts and waits for the matches; so does the edit, its new name already written.
    let mut hold = db.begin().await.unwrap();
    common::lock_table(&mut hold, "LOCK TABLE screening_hits IN ACCESS EXCLUSIVE MODE").await;
    let (mut visit, run) = (ceo.clone(), format!("{base}/automation/run"));
    let pass = tokio::spawn(async move { visit.call("POST", &run, None).await.0 });
    common::wait_blocked(&db, 1, "FROM screening_hits").await;
    ivan["name"] = json!("Maryam Saleh");
    let id: Uuid = ivan["id"].as_str().unwrap().parse().unwrap();
    let (mut tab, own) = (ceo.clone(), format!("{path}/{id}"));
    let edit = tokio::spawn(async move { tab.call("PUT", &own, Some(ivan)).await.0 });
    // Other tests wait for the same table: the edit has written once nobody else can share its row.
    let written = async {
        let free = "SELECT 1 FROM customers WHERE id = $1 FOR SHARE SKIP LOCKED";
        while sqlx::query(free).bind(id).fetch_optional(&db).await.unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), written).await.expect("the new name is written");
    hold.commit().await.unwrap();
    assert_eq!((pass.await.unwrap(), edit.await.unwrap()), (StatusCode::OK, StatusCode::OK));
    assert_eq!(ceo.ok("GET", &format!("{base}/screening/hits"), None).await, json!([]));
}

/// A screening of many contacts that is cut off goes on from there at the next visit: those done are not gone through again.
#[tokio::test]
async fn a_screening_goes_on_where_it_stopped() {
    let Some((db, mut ceo, base, list)) = screening_company().await else { return };
    let cid: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let first = ceo.ok("POST", &format!("{base}/customers"), Some(person("Ivan Petrov"))).await["id"].clone();
    let rows: Vec<Value> = (0..600).map(|n| person(&format!("Contact {n}"))).collect();
    let made = ceo.ok("POST", &format!("{base}/import/customers"), Some(json!({ "rows": rows }))).await;
    assert_eq!(made["created"]["customers"], 600, "{made}");
    let last = ceo.ok("POST", &format!("{base}/customers"), Some(person("Ivan Petrov"))).await["id"].clone();
    ceo.ok("POST", &format!("{base}/screening/lists"), Some(list("2026-12-20", "Ivan"))).await;
    let held = async |b: &mut Browser| -> Vec<Value> {
        let hits = b.ok("GET", &format!("{base}/screening/hits"), None).await;
        hits.as_array().unwrap().iter().map(|h| h["contact_id"].clone()).collect()
    };
    assert_eq!(held(&mut ceo).await.len(), 2);
    let forget = "DELETE FROM screening_hits WHERE company_id = $1";
    for sql in [forget, "UPDATE screening_settings SET screened = false WHERE company_id = $1"] {
        sqlx::query(sql).bind(cid).execute(&db).await.unwrap();
    }
    // Somebody else holds the last contact longer than a visit waits.
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM customers WHERE id = $1::uuid FOR UPDATE")
        .bind(last.as_str().unwrap())
        .execute(&mut *hold)
        .await
        .unwrap();
    let run = format!("{base}/automation/run");
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    let hasty = fiscenvo::db::connect(&common::with_option(&url, "lock_timeout=1s")).await.unwrap();
    let mut visit = ceo.at(&app(AppState::new(hasty, test_config(url))));
    // A visit another test's lock cuts off before the contacts comes again, as the next one would.
    for _ in 0..30 {
        assert!(!visit.call("POST", &run, None).await.0.is_success());
        if !held(&mut ceo).await.is_empty() {
            break;
        }
    }
    hold.commit().await.unwrap();
    assert_eq!(held(&mut ceo).await, std::slice::from_ref(&first), "the first five hundred are done");
    // Without the first one's match again, the next visit shows whom it goes through.
    sqlx::query(forget).bind(cid).execute(&db).await.unwrap();
    ceo.ok("POST", &run, None).await;
    assert_eq!(held(&mut ceo).await, [last]);
    let screened: bool = sqlx::query_scalar("SELECT screened FROM screening_settings WHERE company_id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(screened);
}

/// A list loaded while an import is still writing its contacts waits for it, then screens them: also the first list of the
/// company, and the one loaded again after a restore, when the import found no list to screen with.
#[tokio::test]
async fn a_first_list_screens_the_contacts_of_an_import_under_way() {
    for restored in [false, true] {
        let Some((db, mut ceo, base, list)) = screening_company().await else { return };
        let cid: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
        if restored {
            sqlx::query("INSERT INTO screening_settings (company_id, enabled) VALUES ($1, true)")
                .bind(cid)
                .execute(&db)
                .await
                .unwrap();
        }
        let mut hold = db.begin().await.unwrap();
        common::lock_table(&mut hold, "LOCK TABLE crm_deals IN SHARE MODE").await;
        let bundle = json!({ "source": "other", "namespace": "main", "dry_run": false, "bundle": {
            "contacts": [{ "id": "1", "name": "Ivan Petrov", "email": "ivan@petrov.example" }],
            "deals": [{ "id": "D1", "title": "Renewal", "contact": "1" }] } });
        let (mut tab, path) = (ceo.clone(), format!("{base}/crm/import"));
        let importing = tokio::spawn(async move { tab.call("POST", &path, Some(bundle)).await });
        common::wait_blocked(&db, 1, "INSERT INTO crm_deals").await;
        let (mut tab, path, body) = (ceo.clone(), format!("{base}/screening/lists"), list("2026-12-20", "Ivan"));
        let loading = tokio::spawn(async move { tab.call("POST", &path, Some(body)).await.0 });
        tokio::time::sleep(HOLD).await;
        assert!(!loading.is_finished(), "the list waits for the import");
        hold.commit().await.unwrap();
        let (status, done) = importing.await.unwrap();
        assert!(status.is_success(), "{done}");
        assert_eq!(loading.await.unwrap(), StatusCode::CREATED);
        let hits = ceo.ok("GET", &format!("{base}/screening/hits"), None).await;
        assert_eq!((hits.as_array().unwrap().len(), hits[0]["name"].as_str()), (1, Some("Ivan Petrov")), "{hits}");
        let (status, e) = invoice_to(&mut ceo, &base, &hits[0]["contact_id"]).await;
        assert_eq!((status, e["error"].as_str()), (StatusCode::CONFLICT, Some("sanctions_hold")));
    }
}
