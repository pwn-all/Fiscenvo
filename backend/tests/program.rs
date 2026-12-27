//! The programs themselves, as they are started: the server (settings, `/api/health`, SIGTERM) and `fiscenvo-plugin`.
mod common;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const PLUGIN: &str = env!("CARGO_BIN_EXE_fiscenvo-plugin");

/// A folder of its own for one test.
fn folder(name: &str) -> PathBuf {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let dir = std::env::temp_dir().join(format!("einv-program-{name}-{run}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_server_with_a_bad_setting_says_which_one() {
    let good = "postgres://nobody@127.0.0.1:1/none";
    for (database, setting, value, says) in [
        (good, "BIND_ADDR", "nowhere", "BIND_ADDR must be host:port"),
        (good, "SESSION_IP_BINDING", "maybe", "SESSION_IP_BINDING must be strict, subnet or off"),
        (good, "DATA_RESIDENCY", "mars", "DATA_RESIDENCY must be off or ae"),
        ("not an address", "RUST_LOG", "warn", "DATABASE_URL is not the address of a PostgreSQL database"),
    ] {
        let out: Output = Command::new(env!("CARGO_BIN_EXE_fiscenvo"))
            .env("DATABASE_URL", database)
            .env("BIND_ADDR", "127.0.0.1:0")
            .env(setting, value)
            .output()
            .unwrap();
        let said = text(&out.stderr) + &text(&out.stdout);
        assert!(!out.status.success(), "{setting}={value}: {said}");
        assert!(said.contains(says), "{setting}={value}: {said}");
    }
}

#[test]
fn a_plugin_is_signed_packed_and_checked() {
    let dir = folder("plugin");
    let file = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let run = |args: &[&str]| Command::new(PLUGIN).args(args).stdin(Stdio::null()).output().unwrap();

    let made = run(&["keygen"]);
    assert!(made.status.success());
    let public = text(&made.stderr).trim().strip_prefix("public key: ").unwrap().to_string();
    std::fs::write(file("publisher.key"), &made.stdout).unwrap();
    let manifest = serde_json::json!({
        "id": "test.fiscenvo.packed", "name": "Packed", "version": "1.2.3",
        "publisher": { "name": "Tests", "key": "" }, "description": { "en": "Test plugin" },
        "permissions": [{ "id": "ui.extend", "required": true, "reason": "Buttons" }]
    });
    std::fs::write(file("manifest.json"), manifest.to_string()).unwrap();
    std::fs::write(file("plugin.wasm"), include_bytes!("fixtures/hello.wasm")).unwrap();

    let (m, w, k) = (file("manifest.json"), file("plugin.wasm"), file("publisher.key"));
    let packed = run(&["pack", &m, &w, &k]);
    assert!(packed.status.success(), "{}", text(&packed.stderr));
    std::fs::write(file("plugin.fpk"), &packed.stdout).unwrap();
    let checked = run(&["verify", &file("plugin.fpk")]);
    let said = text(&checked.stdout);
    assert!(checked.status.success(), "{}", text(&checked.stderr));
    assert!(said.contains(&format!("signature OK: test.fiscenvo.packed 1.2.3 by Tests ({public})")), "{said}");
    assert!(said.contains("permissions: ui.extend"), "{said}");

    // Another manifest under the same signature, a package that is none, a module that is none, a key that is none, a
    // file that is not there, no command.
    let mut forged: serde_json::Value = serde_json::from_slice(&packed.stdout).unwrap();
    forged["wasm"] = fiscenvo::plugins::manifest::encode_key(b"\0asm changed").into();
    std::fs::write(file("forged.fpk"), forged.to_string()).unwrap();
    std::fs::write(file("bad.key"), "short").unwrap();
    let none = file("none");
    for (args, says) in [
        (vec!["verify", file("forged.fpk").as_str()], "bad_signature"),
        (vec!["verify", m.as_str()], "refused"),
        (vec!["pack", m.as_str(), m.as_str(), k.as_str()], "not_wasm"),
        (vec!["pack", m.as_str(), w.as_str(), file("bad.key").as_str()], "not a key from `keygen`"),
        (vec!["verify", none.as_str()], "none"),
        (vec![], "usage: fiscenvo-plugin keygen"),
    ] {
        let out = run(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty() && text(&out.stderr).contains(says), "{args:?}: {}", text(&out.stderr));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Killed with the test, however it ends.
#[cfg(unix)]
struct Server(std::process::Child);

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The server on a fresh database: it brings the schema up to date and answers; told to stop during a write it takes no
/// new work, finishes the write, answers it and exits with 0.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_told_to_stop_finishes_its_work() {
    use std::time::{Duration, Instant};

    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use serde_json::json;
    use tokio::time::sleep;

    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let shared = fiscenvo::db::connect(&url).await.unwrap();
    let mut fresh = url::Url::parse(&url).unwrap();
    let name = format!("{}_program_{run}", fresh.path().trim_start_matches('/'));
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\""))).execute(&shared).await.unwrap();
    fresh.set_path(&name);

    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_fiscenvo"))
            .envs([("DATABASE_URL", fresh.as_str()), ("BIND_ADDR", &format!("127.0.0.1:{port}"))])
            .envs([("COOKIE_SECURE", "false"), ("TRUST_PROXY", "true"), ("RUST_LOG", "warn")])
            .envs([("ARGON2_MEMORY_KIB", "64"), ("ARGON2_ITERATIONS", "1"), ("WEB_DIR", "/nonexistent")])
            .env_remove("SMTP_URL")
            .spawn()
            .unwrap(),
    );
    let (client, at) = (reqwest::Client::new(), format!("http://127.0.0.1:{port}"));
    let started = Instant::now();
    let health = loop {
        match client.get(format!("{at}/api/health")).send().await {
            Ok(res) => break res,
            Err(e) => assert!(started.elapsed() < Duration::from_secs(60), "not started: {e}"),
        }
        assert_eq!(server.0.try_wait().unwrap(), None, "it ended");
        sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(health.status().as_u16(), 200);
    assert_eq!(health.json::<serde_json::Value>().await.unwrap()["ok"], true);

    // The simulated browser, over the network.
    let forward = {
        let (client, at) = (client.clone(), at.clone());
        move |req: Request| {
            let (client, at) = (client.clone(), at.clone());
            async move {
                let (parts, body) = req.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let sent = client.request(parts.method, format!("{at}{}", parts.uri)).headers(parts.headers).body(body);
                let res = sent.send().await.expect("the server answers");
                let mut out = axum::http::Response::builder().status(res.status());
                *out.headers_mut().unwrap() = res.headers().clone();
                out.body(Body::from(res.bytes().await.unwrap())).unwrap()
            }
        }
    };
    let mut b = common::Browser::new(&axum::Router::new().fallback(forward));
    b.register("Aisha", &format!("stop-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let company = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"].clone();
    let cid: uuid::Uuid = company.as_str().unwrap().parse().unwrap();

    // A write that waits for the company's row while the server is told to stop.
    let db = fiscenvo::db::connect(fresh.as_str()).await.unwrap();
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(cid).execute(&mut *hold).await.unwrap();
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let write =
        tokio::spawn(async move { b.call("POST", &format!("/api/companies/{cid}/customers"), Some(customer)).await });
    common::wait_behind(&db, holder, 1).await;
    let told = Instant::now();
    assert!(Command::new("kill").args(["-TERM", &server.0.id().to_string()]).status().unwrap().success());
    while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
        assert!(told.elapsed() < Duration::from_secs(5), "it still takes new connections");
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(server.0.try_wait().unwrap(), None, "the write is still under way");
    hold.rollback().await.unwrap();
    let (status, answer) = write.await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let ended = loop {
        if let Some(ended) = server.0.try_wait().unwrap() {
            break ended;
        }
        assert!(told.elapsed() < Duration::from_secs(10), "it does not stop");
        sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(ended.code(), Some(0));
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM customers WHERE company_id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(kept, 1);

    db.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE \"{name}\" WITH (FORCE)"))).execute(&shared).await.unwrap();
}
