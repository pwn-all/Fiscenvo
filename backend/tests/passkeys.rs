//! Passkeys with a software authenticator, and email verification over a fake SMTP server.
mod common;

use axum::http::StatusCode;
use ciborium::Value as Cbor;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::crypto;
use fiscenvo::{AppState, app};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};

const ORIGIN: &str = "https://books.test"; // test_config().public_url
const RP_ID: &str = "books.test";

/// A software authenticator holding one discoverable ES256 credential.
struct Authenticator {
    key: SigningKey,
    id: Vec<u8>,
    prf: [u8; 32],
    counter: u32,
}

impl Authenticator {
    fn new() -> Self {
        Self {
            key: SigningKey::from_slice(&crypto::random_bytes::<32>()).unwrap(),
            id: crypto::random_bytes::<16>().to_vec(),
            prf: crypto::random_bytes(),
            counter: 0,
        }
    }

    fn client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
        json!({ "type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false }).to_string().into_bytes()
    }

    fn auth_data(&self, flags: u8, with_credential: bool) -> Vec<u8> {
        let mut d = crypto::sha256(RP_ID.as_bytes()).to_vec();
        d.push(flags);
        d.extend_from_slice(&self.counter.to_be_bytes());
        if with_credential {
            d.extend_from_slice(&[0u8; 16]);
            d.extend_from_slice(&(self.id.len() as u16).to_be_bytes());
            d.extend_from_slice(&self.id);
            let point = self.key.verifying_key().to_sec1_point(false);
            let xy = point.as_bytes();
            let cose = Cbor::Map(vec![
                (Cbor::from(1), Cbor::from(2)),
                (Cbor::from(3), Cbor::from(-7)),
                (Cbor::from(-1), Cbor::from(1)),
                (Cbor::from(-2), Cbor::Bytes(xy[1..33].to_vec())),
                (Cbor::from(-3), Cbor::Bytes(xy[33..].to_vec())),
            ]);
            ciborium::ser::into_writer(&cose, &mut d).unwrap();
        }
        d
    }

    /// Body for POST /api/auth/passkeys.
    fn create(&self, options: &Value, prf: bool) -> Value {
        let client_data = Self::client_data("webauthn.create", options["challenge"].as_str().unwrap(), ORIGIN);
        let att = Cbor::Map(vec![
            (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
            (Cbor::Text("attStmt".into()), Cbor::Map(vec![])),
            (Cbor::Text("authData".into()), Cbor::Bytes(self.auth_data(0x45, true))),
        ]);
        let mut att_bytes = Vec::new();
        ciborium::ser::into_writer(&att, &mut att_bytes).unwrap();
        json!({
            "name": "Test key", "credential_id": crypto::b64u(&self.id), "client_data_json": crypto::b64u(&client_data),
            "attestation_object": crypto::b64u(&att_bytes), "prf": prf.then(|| crypto::b64u(&self.prf)),
        })
    }

    /// Body for POST /api/auth/passkey/login (without the device fields).
    fn get(&mut self, challenge: &str, origin: &str, flags: u8) -> Value {
        self.counter += 1;
        let client_data = Self::client_data("webauthn.get", challenge, origin);
        let auth_data = self.auth_data(flags, false);
        let message = [auth_data.as_slice(), &crypto::sha256(&client_data)].concat();
        let sig: Signature = self.key.sign(&message);
        json!({
            "credential_id": crypto::b64u(&self.id), "client_data_json": crypto::b64u(&client_data),
            "authenticator_data": crypto::b64u(&auth_data), "signature": crypto::b64u(sig.to_der().as_bytes()),
            "prf": crypto::b64u(&self.prf),
        })
    }
}

async fn login_options(b: &mut Browser) -> String {
    let (status, opts) = b.send(b.request("POST", "/api/auth/passkey/options", "{}", false)).await;
    assert_eq!(status, StatusCode::OK, "{opts}");
    assert_eq!(opts["rpId"], RP_ID);
    opts["challenge"].as_str().unwrap().to_string()
}

async fn passkey_login(b: &mut Browser, mut assertion: Value) -> (StatusCode, Value) {
    for (k, v) in b.device().as_object().unwrap() {
        assertion[k] = v.clone();
    }
    b.send(b.request("POST", "/api/auth/passkey/login", &assertion.to_string(), false)).await
}

fn db_url() -> Option<String> {
    std::env::var("DATABASE_URL_TEST").ok().or_else(|| {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        None
    })
}

#[tokio::test]
async fn passkeys_unlock_keys_and_reject_forgeries() {
    let Some(url) = db_url() else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let (email, pw) = (format!("pk-{run}@falcon.ae"), "correct horse battery staple");

    let mut owner = Browser::new(&app);
    owner.register("Aisha", &email, pw).await;
    let me = owner.ok("GET", "/api/me", None).await;
    assert_eq!(me["user"]["email_verified"], true, "without SMTP there is nothing to verify");
    assert_eq!(me["user"]["passkeys"], 0);
    let profile = json!({
        "legal_name": "Passkey Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Registration needs the password again.
    let (status, _) =
        owner.call("POST", "/api/auth/passkeys/options", Some(json!({ "password": "wrong password!" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let mut authn = Authenticator::new();
    let options = owner.ok("POST", "/api/auth/passkeys/options", Some(json!({ "password": pw }))).await;
    assert_eq!(options["authenticatorSelection"]["userVerification"], "required");
    assert_eq!(
        options["user"]["id"],
        crypto::b64u(me["user"]["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap().as_bytes())
    );
    let (status, err) = owner.call("POST", "/api/auth/passkeys", Some(authn.create(&options, false))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("passkey_prf_unsupported")));
    // The refused attempt did not burn the challenge (PRF is checked first), so registration succeeds.
    let created = owner.ok("POST", "/api/auth/passkeys", Some(authn.create(&options, true))).await;
    let (status, _) = owner.call("POST", "/api/auth/passkeys", Some(authn.create(&options, true))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "registration challenges are single use");
    assert_eq!(owner.ok("GET", "/api/me", None).await["user"]["passkeys"], 1);

    // Usernameless sign-in on a new device unlocks the company key.
    let mut phone = Browser::new(&app);
    let challenge = login_options(&mut phone).await;
    let (status, res) = passkey_login(&mut phone, authn.get(&challenge, ORIGIN, 0x05)).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["user"]["email"], email.as_str());
    phone.ok("GET", &format!("/api/companies/{cid}"), None).await;

    // Forgeries.
    let mut eve = Browser::new(&app);
    let challenge = login_options(&mut eve).await;
    let (status, res) = passkey_login(&mut eve, authn.get(&challenge, "https://evil.test", 0x05)).await;
    assert_eq!((status, res["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("passkey_origin")));
    let (status, res) = passkey_login(&mut eve, authn.get(&challenge, ORIGIN, 0x05)).await;
    assert_eq!(res["error"], "passkey_challenge", "a challenge is burned by its first use: {status}");
    let (_, res) = passkey_login(&mut eve, authn.get(&crypto::b64u(&crypto::random_bytes::<32>()), ORIGIN, 0x05)).await;
    assert_eq!(res["error"], "passkey_challenge", "unknown challenge");
    let challenge = login_options(&mut eve).await;
    let (_, res) = passkey_login(&mut eve, authn.get(&challenge, ORIGIN, 0x01)).await;
    assert_eq!(res["error"], "passkey_user_verification");
    let challenge = login_options(&mut eve).await;
    let mut forged = authn.get(&challenge, ORIGIN, 0x05);
    let mut data = crypto::b64u_decode(forged["authenticator_data"].as_str().unwrap()).unwrap();
    *data.last_mut().unwrap() ^= 0x40; // tamper with the signed counter
    forged["authenticator_data"] = json!(crypto::b64u(&data));
    let (_, res) = passkey_login(&mut eve, forged).await;
    assert_eq!(res["error"], "passkey_invalid", "bad signature");
    let challenge = login_options(&mut eve).await;
    let mut wrong_prf = authn.get(&challenge, ORIGIN, 0x05);
    wrong_prf["prf"] = json!(crypto::b64u(&crypto::random_bytes::<32>()));
    let (status, res) = passkey_login(&mut eve, wrong_prf).await;
    assert_eq!((status, res["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("passkey_unlock_failed")));

    // A counter that goes backwards means a cloned authenticator.
    let challenge = login_options(&mut eve).await;
    let (status, _) = passkey_login(&mut eve, authn.get(&challenge, ORIGIN, 0x05)).await;
    assert_eq!(status, StatusCode::OK);
    authn.counter -= 2;
    let challenge = login_options(&mut eve).await;
    let (_, res) = passkey_login(&mut eve, authn.get(&challenge, ORIGIN, 0x05)).await;
    assert_eq!(res["error"], "passkey_cloned");
    // Two assertions read against the same stored counter: the real one (higher) is saved first, the copy's
    // lower one then finds the counter past it and is refused too.
    authn.counter += 2; // above the stored counter, so the copy passes the first check
    let mut real = db.begin().await.unwrap();
    sqlx::query("UPDATE passkeys SET sign_count = $2 WHERE credential_id = $1")
        .bind(&authn.id)
        .bind(i64::from(authn.counter + 10))
        .execute(&mut *real)
        .await
        .unwrap();
    let challenge = login_options(&mut eve).await;
    let (copy, mut tab) = (authn.get(&challenge, ORIGIN, 0x05), eve.clone());
    let login = tokio::spawn(async move { passkey_login(&mut tab, copy).await });
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    real.commit().await.unwrap();
    let (_, res) = login.await.unwrap();
    assert_eq!(res["error"], "passkey_cloned", "{res}");
    authn.counter += 20;

    // Rename, list, delete: a deleted passkey no longer signs in.
    let id = created["id"].as_str().unwrap();
    owner.ok("PATCH", &format!("/api/auth/passkeys/{id}"), Some(json!({ "name": "Phone" }))).await;
    assert_eq!(owner.ok("GET", "/api/auth/passkeys", None).await[0]["name"], "Phone");
    owner.ok("DELETE", &format!("/api/auth/passkeys/{id}"), None).await;
    authn.counter += 10;
    let challenge = login_options(&mut eve).await;
    let (status, res) = passkey_login(&mut eve, authn.get(&challenge, ORIGIN, 0x05)).await;
    assert_eq!((status, res["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("passkey_unknown")));

    // A passkey enrolled as the first factor turns a restricted session into a full one.
    let other = format!("pk-new-{run}@falcon.ae");
    let mut newcomer = Browser::new(&app);
    newcomer.register_raw("Nour", &other, pw).await;
    assert_eq!(newcomer.ok("GET", "/api/me", None).await["user"]["mfa"], false);
    let options = newcomer.ok("POST", "/api/auth/passkeys/options", Some(json!({ "password": pw }))).await;
    newcomer.ok("POST", "/api/auth/passkeys", Some(Authenticator::new().create(&options, true))).await;
    assert_eq!(newcomer.ok("GET", "/api/me", None).await["user"]["mfa"], true);
    // With a passkey and no TOTP, a password alone is refused.
    let (status, err) = Browser::new(&app).login(&other, pw, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("passkey_required")));
}

#[tokio::test]
async fn email_verification_gates_companies_and_invitations() {
    let Some(url) = db_url() else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let (email, pw) = (format!("ver-{run}@falcon.ae"), "correct horse battery staple");
    let profile = json!({
        "legal_name": "Verified Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });

    let mut b = Browser::new(&app);
    b.register("Vera", &email, pw).await;
    assert_eq!(b.ok("GET", "/api/me", None).await["user"]["email_verified"], false);
    let (status, err) = b.call("POST", "/api/companies", Some(json!({ "profile": profile.clone() }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("email_unverified")));
    let (status, err) = b.call("POST", "/api/invitations/accept", Some(json!({ "token": "x" }))).await;
    assert_eq!(err["error"], "email_unverified", "{status}");

    verify_email(&mut b, &inbox, &email).await;
    assert_eq!(b.ok("GET", "/api/me", None).await["user"]["email_verified"], true);
    b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;

    // Links are single use and expire.
    let token: [u8; 32] = crypto::random_bytes();
    let user: uuid::Uuid = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("INSERT INTO email_verifications (token_hash, user_id, expires_at) VALUES ($1, $2, now() - interval '1 minute')")
        .bind(crypto::sha256(&token).as_slice())
        .bind(user)
        .execute(&db)
        .await
        .unwrap();
    let body = json!({ "token": crypto::b64u(&token) }).to_string();
    let (status, _) = b.send(b.request("POST", "/api/auth/verify-email", &body, false)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "expired");
    // Upsert: another test's registration may already have swept the expired row.
    sqlx::query(
        "INSERT INTO email_verifications (token_hash, user_id, expires_at) VALUES ($1, $2, now() + interval '1 hour') \
         ON CONFLICT (token_hash) DO UPDATE SET expires_at = EXCLUDED.expires_at",
    )
    .bind(crypto::sha256(&token).as_slice())
    .bind(user)
    .execute(&db)
    .await
    .unwrap();
    let (status, _) = b.send(b.request("POST", "/api/auth/verify-email", &body, false)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = b.send(b.request("POST", "/api/auth/verify-email", &body, false)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "single use");

    // Resend works while unverified and is rate limited.
    let other = format!("ver2-{run}@falcon.ae");
    let mut c = Browser::new(&app);
    c.register("Sam", &other, pw).await;
    for _ in 0..3 {
        c.ok("POST", "/api/auth/verify-email/resend", None).await;
    }
    let (status, _) = c.call("POST", "/api/auth/verify-email/resend", None).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    verify_email(&mut c, &inbox, &other).await;
}
