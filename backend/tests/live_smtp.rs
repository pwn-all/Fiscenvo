//! Live check of a company SMTP server through the real code path (public host, mandatory TLS with
//! certificate verification, authentication). Not run by default (`#[ignore]`); credentials come from
//! the environment only, and the test email goes to `LIVE_SMTP_TO` (default: the SMTP user itself).
//!
//! ```sh
//! LIVE_SMTP_HOST=… LIVE_SMTP_PORT=587 LIVE_SMTP_USER=… LIVE_SMTP_PASS=… DATABASE_URL_TEST=… \
//!   cargo test --test live_smtp -- --ignored --nocapture
//! ```
mod common;

use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::json;

#[tokio::test]
#[ignore = "sends a real email: set LIVE_SMTP_HOST, LIVE_SMTP_USER and LIVE_SMTP_PASS"]
async fn live_company_smtp() {
    let (Ok(url), Ok(host), Ok(user), Ok(pass)) = (
        std::env::var("DATABASE_URL_TEST"),
        std::env::var("LIVE_SMTP_HOST"),
        std::env::var("LIVE_SMTP_USER"),
        std::env::var("LIVE_SMTP_PASS"),
    ) else {
        eprintln!("DATABASE_URL_TEST, LIVE_SMTP_HOST, LIVE_SMTP_USER and LIVE_SMTP_PASS are required");
        return;
    };
    let port: u16 = std::env::var("LIVE_SMTP_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(587);
    let to = std::env::var("LIVE_SMTP_TO").unwrap_or_else(|_| user.clone());
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // The production path: no private addresses, no plaintext.
    let mut cfg = test_config(url);
    (cfg.allow_private_smtp, cfg.allow_insecure_smtp) = (false, false);
    let app = app(AppState::new(db.clone(), cfg));
    let mut ceo = Browser::new(&app);
    // The test email goes to the signed-in user's address.
    sqlx::query("DELETE FROM users WHERE email = $1").bind(&to).execute(&db).await.unwrap();
    ceo.register("Live check", &to, "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let smtp = format!("/api/companies/{cid}/smtp");
    let security = if port == 465 { "tls" } else { "starttls" };
    let saved = ceo
        .ok(
            "PUT",
            &smtp,
            Some(json!({ "host": host, "port": port, "security": security, "username": user, "password": pass,
                         "from_name": "Fiscenvo live check", "from_email": user })),
        )
        .await;
    assert_eq!(saved["has_password"], true);
    assert!(!saved.to_string().contains(&pass), "the password never comes back");
    let (status, res) = ceo.call("POST", &format!("{smtp}/test"), None).await;
    println!("test email via {host}:{port} ({security}) to {to} → {status} {res}");
    assert!(status.is_success(), "{status} {res}");
    sqlx::query("DELETE FROM users WHERE email = $1").bind(&to).execute(&db).await.unwrap();
}
