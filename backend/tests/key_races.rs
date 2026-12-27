//! Key and account changes that race: each scenario holds a row the way the other request would, mid-way,
//! then lets it go. The request under test must end in a consistent state (docs/SECURITY-MODEL.md).
//! `DATABASE_URL_TEST=postgres://… cargo test --test key_races` (skipped when unset).
mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, crypto};
use serde_json::json;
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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

/// A sanctions list screened over the contacts while the company key rotates: no hit is written with the old key, so
/// every hit opens, the next rotation works, and the same list loaded again screens whoever was not reached.
#[tokio::test]
async fn screening_during_a_rotation_leaves_no_unreadable_hit() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("race-screen-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let profile = json!({ "legal_name": "Race Screening LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                          "legal_id_authority": "DET", "vat_registered": false, "address": address });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    const CONTACTS: usize = 5;
    for _ in 0..CONTACTS {
        let c = json!({ "kind": "individual", "name": "Ivan Petrov", "address": address });
        ceo.ok("POST", &format!("{base}/customers"), Some(c)).await;
    }
    let xml = "<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>Ivan</FIRST_NAME><SECOND_NAME>Petrov</SECOND_NAME></INDIVIDUAL></CONSOLIDATED_LIST>";
    let file = format!("data:application/xml;base64,{}", data_encoding::BASE64.encode(xml.as_bytes()));
    let list = json!({ "version": "2026-12-20", "filename": "un.xml", "file": file });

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
