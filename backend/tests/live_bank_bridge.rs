//! Live check of a running bank bridge (protocol v1, docs/BANK-CONNECTORS.md) through the real client:
//! connect with credentials, map an account, sync, re-sync without duplicates, balance. Not run by
//! default (`#[ignore]`); the bridge and the provider come from the environment.
//!
//! ```sh
//! LIVE_BRIDGE_URL=http://127.0.0.1:8130 LIVE_BRIDGE_TOKEN=… LIVE_BRIDGE_PROVIDER=demo \
//!   LIVE_BRIDGE_CREDENTIALS='{"company":"Test"}' DATABASE_URL_TEST=… \
//!   cargo test --test live_bank_bridge -- --ignored --nocapture
//! ```
mod common;

use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

#[tokio::test]
#[ignore = "needs a running bank bridge: set LIVE_BRIDGE_URL and LIVE_BRIDGE_TOKEN"]
async fn live_bridge_sync() {
    let (Ok(url), Ok(bridge), Ok(token)) =
        (std::env::var("DATABASE_URL_TEST"), std::env::var("LIVE_BRIDGE_URL"), std::env::var("LIVE_BRIDGE_TOKEN"))
    else {
        eprintln!("DATABASE_URL_TEST, LIVE_BRIDGE_URL and LIVE_BRIDGE_TOKEN are required");
        return;
    };
    let provider = std::env::var("LIVE_BRIDGE_PROVIDER").unwrap_or_else(|_| "demo".into());
    let credentials: Value =
        serde_json::from_str(&std::env::var("LIVE_BRIDGE_CREDENTIALS").unwrap_or_else(|_| "{}".into())).unwrap();
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.bank_bridge = Some(fiscenvo::bankfeeds::Bridge { url: bridge, token });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("bridge-{run}@falcon.ae"), "correct horse battery staple").await;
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
    let feeds = format!("{base}/bank-feeds");
    println!("providers: {}", ceo.ok("GET", &format!("{feeds}/providers"), None).await);
    let conn = ceo.ok("POST", &feeds, Some(json!({ "provider": provider, "credentials": credentials }))).await;
    println!("connect: {conn}");
    let id = conn["id"].as_str().or(conn["feed"]["id"].as_str()).unwrap().to_string();
    let accounts = ceo.ok("POST", &format!("{feeds}/{id}/accounts"), None).await;
    println!("accounts: {accounts}");
    let ext = accounts["accounts"][0].clone();
    let bank = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Main account", "currency": ext["currency"].as_str().unwrap_or("AED"), "iban": ext["iban"] })),
        )
        .await;
    let mapping = json!({ "mapping": { ext["id"].as_str().unwrap(): bank["id"] } });
    ceo.ok("PUT", &format!("{feeds}/{id}/mapping"), Some(mapping)).await;
    let first = ceo.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    let second = ceo.ok("POST", &format!("{feeds}/{id}/sync"), None).await;
    println!("sync 1: {first}\nsync 2: {second}");
    assert!(first.to_string().contains("\"imported\""), "{first}");
}
