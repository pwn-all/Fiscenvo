//! Server-side requests (SSRF), open redirects, timing-safe secret comparison, pathological inputs
//! (ReDoS-style: the crate has no regex engine, so its hand-written parsers) and log injection.
#![allow(unused_imports)]

use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Internal addresses in every spelling that reaches this machine: the trap below sees a connection if
/// the server dials one of them.
const LOOPBACK: &[&str] = &[
    "127.0.0.1",
    "localhost",
    "localhost.",
    "LOCALHOST",
    "0.0.0.0",
    "[::1]",
    "[::ffff:127.0.0.1]",
    "[::ffff:7f00:1]",
    "2130706433",
    "0x7f000001",
    "0177.0.0.1",
    "127.1",
    "127.000.000.001",
];

/// Private, link-local, cloud metadata, carrier-grade NAT, NAT64, multicast and reserved addresses.
const INTERNAL: &[&str] = &[
    "169.254.169.254",
    "[fd00:ec2::254]",
    "10.0.0.1",
    "172.16.0.1",
    "192.168.1.1",
    "100.64.0.1",
    "[fc00::1]",
    "[fe80::1]",
    "[::]",
    "[64:ff9b::7f00:1]",
    "192.0.0.1",
    "192.88.99.1",
    "198.18.0.1",
    "224.0.0.1",
    "255.255.255.255",
    "metadata.google.internal",
];

/// A listener on the loopback port the hostile URLs name: it counts every connection the server makes.
struct Trap {
    port: u16,
    hits: Arc<AtomicUsize>,
}

async fn trap() -> Trap {
    let v4 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = v4.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let mut listeners = vec![v4];
    // IPv6 loopback on the same port where the machine has it.
    if let Ok(v6) = tokio::net::TcpListener::bind(("::1", port)).await {
        listeners.push(v6);
    }
    for l in listeners {
        let hits = hits.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                hits.fetch_add(1, Ordering::SeqCst);
                drop(sock);
            }
        });
    }
    Trap { port, hits }
}

impl Trap {
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

/// A server answering every request with a redirect to `to` (and counting the requests).
async fn redirector(to: String) -> (String, Arc<AtomicUsize>) {
    let seen = Arc::new(AtomicUsize::new(0));
    let s = seen.clone();
    let router = axum::Router::new().fallback(move || {
        s.fetch_add(1, Ordering::SeqCst);
        let to = to.clone();
        async move { (StatusCode::FOUND, [("location", to)], "moved") }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

fn hosts() -> impl Iterator<Item = &'static str> {
    LOOPBACK.iter().chain(INTERNAL).copied()
}

/// SMTP and IMAP hosts are names or bare addresses (no brackets).
fn bare(host: &str) -> String {
    host.trim_start_matches('[').trim_end_matches(']').to_string()
}

#[track_caller]
fn refused(what: &str, r: &Res) {
    assert_clean(what, r);
    assert!(r.status.is_client_error() || r.status == StatusCode::BAD_GATEWAY, "{what} → {}: {}", r.status, r.text());
}

// ---------------------------------------------------------------------------------------------------------
// 1. SSRF
// ---------------------------------------------------------------------------------------------------------

/// The e-invoicing provider's endpoint (and the filing provider, the bank bridge and plugins, which share
/// `asp::checked_url` and its client): every internal address is refused before or when it is dialled.
#[tokio::test]
async fn ssrf_einvoicing_endpoint() {
    let Some(w) = world_with(|c| c.allow_insecure_asp = false).await else { return };
    let (mut ceo, cid) = w.owner("Ssrfasp", "Falcon SSRF LLC").await;
    let base = format!("/api/companies/{cid}");
    let t = trap().await;
    for host in hosts() {
        for url in [format!("https://{host}:{}", t.port), format!("http://{host}:{}", t.port)] {
            let body = json!({ "provider": "flick", "endpoint_url": url, "api_key": "k",
                               "account": "0190a1b2-0000-7000-8000-000000000001" });
            let saved = fetch(&ceo, "PUT", &format!("{base}/einvoicing"), Some(&body)).await;
            assert_clean(&url, &saved);
            if saved.status.is_success() {
                let r = fetch(&ceo, "POST", &format!("{base}/einvoicing/test"), None).await;
                refused(&format!("einvoicing/test {url}"), &r);
            } else {
                assert_eq!(saved.status, StatusCode::UNPROCESSABLE_ENTITY, "{url}: {}", saved.text());
            }
        }
    }
    // URL tricks: credentials, a backslash, an encoded host, a fragment hiding the real host.
    for url in [
        format!("https://evil.example@127.0.0.1:{}", t.port),
        format!("https://127.0.0.1:{}\\@good.example", t.port),
        format!("https://%31%32%37.0.0.1:{}", t.port),
        format!("https://127.0.0.1:{}#@good.example", t.port),
        format!("file:///etc/passwd#{}", t.port),
        format!("gopher://127.0.0.1:{}/_x", t.port),
        format!("ftp://127.0.0.1:{}/", t.port),
    ] {
        let body = json!({ "provider": "flick", "endpoint_url": url, "api_key": "k",
                           "account": "0190a1b2-0000-7000-8000-000000000001" });
        if fetch(&ceo, "PUT", &format!("{base}/einvoicing"), Some(&body)).await.status.is_success() {
            refused(&url, &fetch(&ceo, "POST", &format!("{base}/einvoicing/test"), None).await);
        }
    }
    assert_eq!(t.hits(), 0, "the server dialled an internal address");
    // A public endpoint carrying a user name, a query or a fragment is refused when saved: the path would land in
    // the query or the fragment, and a secret there would show in the messages every reader of a document sees.
    for url in [
        "https://user:secret@asp.example",
        "https://:secret@asp.example",
        "https://asp.example/api?code=secret",
        "https://asp.example/api#x",
    ] {
        let body = json!({ "provider": "http", "endpoint_url": url, "api_key": "k" });
        let saved = fetch(&ceo, "PUT", &format!("{base}/einvoicing"), Some(&body)).await;
        assert_eq!(
            (saved.status, saved.json["fields"]["endpoint_url"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_url")),
            "{url}: {}",
            saved.text()
        );
    }
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(json!({ "provider": "none" }))).await;
}

/// Endpoints an admin sets can answer anything: their replies are read with `json_capped` / `body_capped`, never whole.
#[test]
fn admin_set_endpoints_are_read_with_a_limit() {
    for file in ["asp.rs", "bankfeeds.rs", "filings.rs", "fx.rs", "uaepass.rs"] {
        let source = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file)).unwrap();
        for unbounded in [".json().await", ".text().await", ".bytes().await"] {
            assert!(!source.contains(unbounded), "{file} reads a reply of any length ({unbounded})");
        }
    }
}

/// UAE PASS: only its two hosts. A plain http address on this machine (a test double) needs the development
/// switch, so no admin can have the server post the client's secret to a service here.
#[tokio::test]
async fn ssrf_uaepass() {
    let Some(w) = world_with(|c| c.allow_insecure_asp = false).await else { return };
    let (ceo, cid) = w.owner("Ssrfpass", "Falcon Pass LLC").await;
    let settings = format!("/api/companies/{cid}/uaepass/settings");
    let t = trap().await;
    for host in hosts() {
        for url in [format!("https://{host}:{}", t.port), format!("http://{host}:{}", t.port)] {
            let body = json!({ "base_url": url, "client_id": "client", "client_secret": "secret" });
            let saved = fetch(&ceo, "PUT", &settings, Some(&body)).await;
            assert_clean(&url, &saved);
            assert_eq!(
                (saved.status, saved.json["fields"]["base_url"].as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
                "{url}: {}",
                saved.text()
            );
        }
    }
    assert_eq!(t.hits(), 0);
}

/// The company's own bank bridge: literal internal addresses are refused when saved, names that resolve
/// to one when dialled.
#[tokio::test]
async fn ssrf_bank_bridge() {
    let Some(w) = world_with(|c| c.allow_insecure_asp = false).await else { return };
    let (ceo, cid) = w.owner("Ssrfbridge", "Falcon Bridge LLC").await;
    let base = format!("/api/companies/{cid}/bank-feeds/bridge");
    let t = trap().await;
    let mut tested = 0;
    for host in hosts() {
        let url = format!("https://{host}:{}", t.port);
        let saved = fetch(&ceo, "PUT", &base, Some(&json!({ "url": url, "token": "bridge-token" }))).await;
        assert_clean(&url, &saved);
        if saved.status.is_success() && tested < 8 {
            tested += 1; // the test endpoint allows 10 calls per 10 minutes
            refused(&format!("bridge/test {url}"), &fetch(&ceo, "POST", &format!("{base}/test"), None).await);
        } else if !saved.status.is_success() {
            assert_eq!(saved.status, StatusCode::UNPROCESSABLE_ENTITY, "{url}: {}", saved.text());
        }
    }
    assert!(tested > 0, "names (localhost) are saved and refused when dialled");
    assert_eq!(t.hits(), 0, "the bridge client dialled an internal address");
}

/// Webhook endpoints (and REST hooks, which share `check_url`) without `ALLOW_PRIVATE_WEBHOOKS`.
#[tokio::test]
async fn ssrf_webhooks() {
    let Some(w) = world_with(|c| c.webhooks.allow_private = false).await else { return };
    let (ceo, cid) = w.owner("Ssrfhook", "Falcon Hooks LLC").await;
    let t = trap().await;
    for host in hosts() {
        for scheme in ["https", "http"] {
            let url = format!("{scheme}://{host}:{}/hook", t.port);
            let r = fetch(
                &ceo,
                "POST",
                &format!("/api/companies/{cid}/webhooks"),
                Some(&json!({ "url": url, "events": ["invoice.issued"] })),
            )
            .await;
            assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{url}: {}", r.text());
            let code = r.json["fields"]["url"].as_str().unwrap_or_default();
            assert!(
                ["https_required", "private_address", "unresolved", "invalid_url"].contains(&code),
                "{url}: {code}"
            );
        }
    }
    for url in ["file:///etc/passwd", "gopher://127.0.0.1:70/_x", "ftp://127.0.0.1/", "javascript:alert(1)"] {
        let r = fetch(
            &ceo,
            "POST",
            &format!("/api/companies/{cid}/webhooks"),
            Some(&json!({ "url": url, "events": ["invoice.issued"] })),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{url}: {}", r.text());
    }
    assert_eq!(t.hits(), 0);
}

/// The company's SMTP server and the outreach mailbox (IMAP): the host is resolved and every address it
/// resolves to checked, so decimal, hex and octal spellings of loopback are caught too.
#[tokio::test]
async fn ssrf_smtp_and_imap() {
    let Some(w) = world().await else { return };
    let (ceo, cid) = w.owner("Ssrfmail", "Falcon Mail LLC").await;
    let base = format!("/api/companies/{cid}");
    for host in hosts().map(bare) {
        let smtp = json!({ "host": host, "port": 587, "security": "starttls", "from_email": "billing@falcon.ae",
                           "username": "u", "password": "p" });
        let r = fetch(&ceo, "PUT", &format!("{base}/smtp"), Some(&smtp)).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "smtp {host}: {}", r.text());
        let code = r.json["fields"]["host"].as_str().unwrap_or_default();
        assert!(["invalid", "private_address", "unresolved"].contains(&code), "smtp {host}: {code}");
        let imap = json!({ "host": host, "port": 993, "username": "u", "password": "p" });
        let r = fetch(&ceo, "PUT", &format!("{base}/outreach/mailbox"), Some(&imap)).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "imap {host}: {}", r.text());
    }
    // The vetting function itself (the one place both mail clients pass before dialling).
    let cfg = test_config("postgres://unused".into());
    for host in ["2130706433", "0x7f000001", "0177.0.0.1", "127.1", "localhost", "::ffff:127.0.0.1", "0.0.0.0"] {
        assert!(fiscenvo::smtp::check_smtp_host(&cfg, host, 25).await.is_err(), "{host}");
    }
}

/// CRM import hosts are held to each vendor's own domains; Salesforce's instance and Bitrix24's webhook too.
#[tokio::test]
async fn ssrf_crm_import_hosts() {
    let Some(w) = world().await else { return };
    let (ceo, cid) = w.owner("Ssrfcrm", "Falcon CRM LLC").await;
    let path = format!("/api/companies/{cid}/crm/import/connect");
    let evil = [
        "127.0.0.1",
        "localhost",
        "169.254.169.254",
        "evil.example",
        "pipedrive.com.evil.example",
        "evil.example/.pipedrive.com",
        "evil.example#.pipedrive.com",
        "evil.example?.pipedrive.com",
        "x@evil.example",
        "acme.pipedrive.com:8443",
        "acme.pipedrive.com@evil.example",
        "http://acme.pipedrive.com",
    ];
    for host in evil {
        for source in ["pipedrive", "freshsales", "kommo", "salesforce"] {
            let body =
                json!({ "source": source, "token": "tok", "host": host, "client_id": "id", "client_secret": "s" });
            let r = fetch(&ceo, "POST", &path, Some(&body)).await;
            assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{source} {host}: {}", r.text());
            assert_eq!(r.json["fields"]["host"], "invalid", "{source} {host}");
        }
        let hook = format!("https://{host}/rest/1/abc123/");
        let r = fetch(&ceo, "POST", &path, Some(&json!({ "source": "bitrix24", "token": hook }))).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "bitrix24 {hook}: {}", r.text());
    }
}

/// Plugins call only exact public host names they were granted, through the public-only resolver.
#[tokio::test]
async fn ssrf_plugin_hosts_and_resolver() {
    use fiscenvo::plugins::manifest::valid_host;
    for host in [
        "localhost",
        "foo.localhost",
        "127.0.0.1",
        "2130706433",
        "0x7f000001",
        "169.254.169.254",
        "[::1]",
        "::1",
        "metadata.google.internal",
        "printer.local",
        "nas.lan",
        "db.corp",
        "1.1.1.1.in-addr.arpa",
        "evil.example:8080",
        "evil.example/path",
        "user@evil.example",
    ] {
        assert!(!valid_host(host), "{host} must not be grantable");
        assert!(fiscenvo::plugins::manifest::info(&format!("net:{host}")).is_none(), "net:{host}");
    }
    assert!(valid_host("api.stripe.com"));
    // A granted name that resolves to an internal address is refused when dialled (DNS rebinding included:
    // the filtered answer is what gets dialled). The same client serves ASP, bridge, filings and webhooks.
    let t = trap().await;
    let client = fiscenvo::asp::client(false);
    for url in [format!("https://localhost:{}/", t.port), format!("https://localhost.:{}/", t.port)] {
        let err = client.get(&url).send().await.expect_err(&url);
        assert!(format!("{err:?}").contains("non-public"), "{url}: {err:?}");
    }
    assert_eq!(t.hits(), 0);
    for ip in ["127.0.0.1", "0.0.0.0", "::1", "::ffff:127.0.0.1", "64:ff9b::7f00:1", "fe80::1", "fd00::1", "100.64.0.1"]
    {
        assert!(!fiscenvo::asp::is_public(ip.parse().unwrap()), "{ip}");
    }
    assert!(fiscenvo::asp::is_public("1.1.1.1".parse().unwrap()));
}

/// No outbound client follows a redirect: a public endpoint cannot bounce the server to an internal one.
#[tokio::test]
async fn ssrf_redirects_not_followed() {
    let t = trap().await;
    let internal = format!("http://127.0.0.1:{}/latest/meta-data/", t.port);
    let (bounce, seen) = redirector(internal).await;
    // The provider client in its development mode (plain http, no resolver): still no redirects.
    let res = fiscenvo::asp::client(true).get(format!("{bounce}/x")).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::FOUND);
    let Some(w) = world_with(|c| c.fx.url = Some(bounce.clone())).await else { return };
    let (ceo, cid) = w.owner("Ssrfredirect", "Falcon Redirect LLC").await;
    // `AppState::outbound` (exchange rates, AI, Stripe, messengers, migrations): the provider answers 302.
    let r = fetch(&ceo, "POST", &format!("/api/companies/{cid}/fx-settings/test"), None).await;
    refused("fx-settings/test", &r);
    // Webhook deliveries (`ALLOW_PRIVATE_WEBHOOKS` in this config, so the endpoint may be local).
    let hook = fetch(
        &ceo,
        "POST",
        &format!("/api/companies/{cid}/webhooks"),
        Some(&json!({ "url": format!("{bounce}/hook"), "events": ["invoice.issued"] })),
    )
    .await;
    assert_eq!(hook.status, StatusCode::CREATED, "{}", hook.text());
    let id = hook.json["endpoint"]["id"].as_str().unwrap();
    let r = fetch(&ceo, "POST", &format!("/api/companies/{cid}/webhooks/{id}/test"), None).await;
    assert_clean("webhook test", &r);
    assert!(seen.load(Ordering::SeqCst) >= 2, "both providers reached the public endpoint");
    assert_eq!(t.hits(), 0, "a redirect was followed to an internal address");
    // The test event's retry would otherwise wait in the shared test database for `webhooks::deliver_due`.
    let gone = fetch(&ceo, "DELETE", &format!("/api/companies/{cid}/webhooks/{id}"), None).await;
    assert!(gone.status.is_success(), "{}", gone.text());
}

// ---------------------------------------------------------------------------------------------------------
// 2. Open redirects
// ---------------------------------------------------------------------------------------------------------

/// OAuth (the server's only redirect): dynamic registration accepts https or loopback http only, and the
/// authorization redirects to an exactly registered URI with `state` encoded, never to one the request names.
#[tokio::test]
async fn open_redirect_oauth() {
    let Some(w) = world().await else { return };
    let register = async |uris: Value| {
        let body = json!({ "client_name": "Sweep", "redirect_uris": uris }).to_string();
        anon(&w.app, "POST", "/oauth/register", body.as_bytes(), "application/json").await
    };
    for bad in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox(1)",
        "//evil.example/cb",
        "/\\evil.example/cb",
        "http://evil.example/cb",
        "http://localhost.evil.example/cb",
        "http://127.0.0.1.nip.io/cb",
        "http://evil.example@localhost.evil.example/cb",
        "https://good.example/cb#token",
        "ftp://good.example/cb",
        "file:///etc/passwd",
        "https://",
        "not a url",
    ] {
        let r = register(json!([bad])).await;
        assert_eq!(
            (r.status, r.json["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_redirect_uri")),
            "{bad}"
        );
    }
    let good = "https://good.example/cb";
    let r = register(json!([good, "http://127.0.0.1:5000/cb"])).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let client = r.json["client_id"].as_str().unwrap().to_string();
    let ok = async |uri: &str| {
        let q = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", &client)
            .append_pair("redirect_uri", uri)
            .finish();
        anon(&w.app, "GET", &format!("/api/oauth/client?{q}"), b"", "application/json").await.json["redirect_ok"]
            .clone()
    };
    for (uri, expected) in [
        (good, true),
        ("http://127.0.0.1:6000/cb", true), // a loopback redirect may use any port
        ("https://good.example/cb/../../evil", false),
        ("https://good.example/cb?next=https://evil.example", false),
        ("https://good.example.evil.example/cb", false),
        ("https://evil.example@good.example/cb", false),
        ("https://good.example@evil.example/cb", false),
        ("https://good.example/CB", false),
        ("https://good.example/cb#x", false),
        ("http://good.example/cb", false),
        ("http://localhost:5000/cb", false),
        ("http://127.0.0.1:5000/other", false),
        ("//good.example/cb", false),
    ] {
        assert_eq!(ok(uri).await, json!(expected), "{uri}");
    }
    // Approving: an unregistered redirect is refused before anything is made; a registered one gets the
    // code and the caller's `state` as encoded query parameters only.
    let (mut ceo, cid) = w.owner("Redirector", "Falcon OAuth LLC").await;
    ceo.ok("PUT", &format!("/api/companies/{cid}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let authorize = |redirect: &str, state: &str| {
        json!({ "client_id": client, "company_ids": [cid], "redirect_uri": redirect, "scope": "read", "state": state,
                "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "code_challenge_method": "S256" })
    };
    for bad in [
        "https://evil.example/cb",
        "https://good.example/cb/../x",
        "javascript:alert(1)",
        "https://good.example/cb?a=1",
    ] {
        let r = fetch(&ceo, "POST", "/api/oauth/authorize", Some(&authorize(bad, "s"))).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {}", r.text());
        assert_eq!(r.json["fields"]["redirect_uri"], "invalid", "{bad}");
    }
    let state = "x\r\nLocation: https://evil.example/&redirect_uri=https://evil.example#frag";
    let approved = ceo.ok("POST", "/api/oauth/authorize", Some(authorize(good, state))).await;
    let to = url::Url::parse(approved["redirect_to"].as_str().unwrap()).unwrap();
    assert_eq!((to.scheme(), to.host_str(), to.path(), to.fragment()), ("https", Some("good.example"), "/cb", None));
    let q: Vec<(String, String)> = to.query_pairs().into_owned().collect();
    assert_eq!(q.iter().filter(|(k, _)| k == "redirect_uri").count(), 0, "{to}");
    assert!(q.contains(&("state".into(), state.into())), "state round-trips encoded: {to}");
    assert!(!approved["redirect_to"].as_str().unwrap().contains('\n'));
}

/// Migration and CRM-import callbacks take a `state` but redirect nowhere: a forged one is refused.
#[tokio::test]
async fn open_redirect_callbacks() {
    let Some(w) = world().await else { return };
    let (ceo, cid) = w.owner("Callback", "Falcon Callback LLC").await;
    let fake = uuid::Uuid::now_v7();
    for path in [format!("crm/import/jobs/{fake}/callback"), format!("migrate/{fake}/callback")] {
        let body =
            json!({ "state": "forged", "code": "c", "redirect_uri": "https://evil.example", "next": "//evil.example" });
        let r = fetch(&ceo, "POST", &format!("/api/companies/{cid}/{path}"), Some(&body)).await;
        assert_clean(&path, &r);
        assert!(r.status.is_client_error(), "{path} → {}", r.status);
        assert!(r.header("location").is_empty() && !r.text().contains("evil.example"), "{path}: {}", r.text());
    }
    // Salesforce's sign-in starts at its own host, and returns to this server only.
    let r = fetch(
        &ceo,
        "POST",
        &format!("/api/companies/{cid}/crm/import/connect"),
        Some(&json!({ "source": "salesforce", "client_id": "id", "client_secret": "secret" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let to = url::Url::parse(r.json["authorize_url"].as_str().unwrap()).unwrap();
    assert_eq!(to.host_str(), Some("login.salesforce.com"));
    let back = to.query_pairs().find(|(k, _)| k == "redirect_uri").unwrap().1.to_string();
    assert_eq!(back, "https://books.test/crm/import/callback");
}

// ---------------------------------------------------------------------------------------------------------
// 3. Timing-safe comparison of secrets
// ---------------------------------------------------------------------------------------------------------

/// Names of values that are secrets, hashes of secrets or proofs. They are compared with `crypto::ct_eq`
/// (or a MAC's `verify_slice`, or looked up by hash in SQL), never with `==`, whose time depends on how
/// many leading bytes match. (Generic names such as `key`, `hash` or `code` are mostly public keys, content
/// hashes and account codes here: too noisy to list.)
const SECRET_NAMES: &[&str] = &[
    "secret",
    "secret_hash",
    "token",
    "token_hash",
    "proof",
    "proof_hash",
    "code_hash",
    "auth_hash",
    "state_hash",
    "key_fp",
    "signature",
    "sig",
    "mac",
    "hmac",
    "digest",
    "verify_token",
    "app_secret",
    "client_secret",
    "code_challenge",
    "challenge",
    "verifier",
    "password",
    "api_key",
    "secret_key",
    "access_token",
    "refresh_token",
    "auth_token",
    "otp",
    "totp",
    "fingerprint",
    "share_key",
];

/// Calls that only view a value: `token.as_bytes() == x` compares `token`.
const VIEWS: &[&str] =
    &["as_bytes", "as_slice", "as_str", "as_deref", "as_ref", "to_vec", "clone", "to_string", "trim"];

/// The names compared by each `==` / `!=` in a line: the last identifier on the left, the first on the right.
fn compared(line: &str) -> Vec<String> {
    let ident = |s: &str| s.chars().all(|c| c.is_alphanumeric() || c == '_') && !s.is_empty();
    let mut out = Vec::new();
    for op in [" == ", " != "] {
        for (at, _) in line.match_indices(op) {
            let mut left = line[..at].trim_end();
            while let Some(v) = VIEWS.iter().find(|v| left.ends_with(&format!(".{v}()"))) {
                left = &left[..left.len() - v.len() - 3];
            }
            let start = left.rfind(|c: char| !(c.is_alphanumeric() || c == '_')).map_or(0, |i| i + 1);
            out.push(left[start..].to_string());
            let right = line[at + op.len()..].trim_start().trim_start_matches(['&', '*']);
            let right = right.strip_prefix("Some(").unwrap_or(right).trim_start_matches(['&', '*']);
            let chain: String = right.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.').collect();
            if let Some(last) = chain.split('.').rfind(|p| ident(p) && !VIEWS.contains(p)) {
                out.push(last.to_string());
            }
        }
    }
    out
}

#[test]
fn secret_comparisons_are_constant_time() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src];
    let mut found = Vec::new();
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            stack.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        if p.extension().is_none_or(|x| x != "rs") {
            continue;
        }
        let full = std::fs::read_to_string(&p).unwrap();
        let text = &full[..full.find("#[cfg(test)]\nmod tests").unwrap_or(full.len())];
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            if let Some(name) = compared(line).into_iter().find(|i| SECRET_NAMES.contains(&i.as_str())) {
                found.push(format!("{}:{}: `{name}` in `{}`", p.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "compare secrets with crypto::ct_eq:\n{}", found.join("\n"));
    // The scanner itself.
    assert_eq!(compared("if t.token.as_bytes() == given.as_bytes() {"), ["token", "given"]);
    assert_eq!(compared("ok = *sig != Some(&row.signature).unwrap()"), ["sig", "signature"]);
    assert!(compared("if a.len() == 64 {").iter().all(|n| !SECRET_NAMES.contains(&n.as_str())));
}

// ---------------------------------------------------------------------------------------------------------
// 4. Pathological inputs (no regex engine here: the hand-written parsers must stay near-linear)
// ---------------------------------------------------------------------------------------------------------

/// Generous for a debug build on a busy machine (a shared CI runner takes about twice as long as a workstation: 160,000
/// CSV rows took 8.5 s there and 5 s here); a quadratic parser on these sizes takes minutes.
const BUDGET: Duration = Duration::from_secs(20);

#[track_caller]
fn within<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = f();
    assert!(start.elapsed() < BUDGET, "{what} took {:?}", start.elapsed());
    out
}

#[test]
fn redos_validators() {
    use fiscenvo::validate::*;
    let n = 1_000_000 * iterations().min(4);
    let long = |s: &str| s.repeat(n / s.len().max(1));
    for (name, input) in [
        ("@", long("@")),
        ("a@", long("a@")),
        ("dots", format!("a@{}", long("."))),
        ("digits", long("1")),
        ("letters", long("A")),
        ("spaces", long(" -")),
        ("unicode", long("ـٌ")),
        ("braces", long("{")),
    ] {
        within(name, || {
            assert!(!is_email(&input) && !is_iban(&input) && !is_trn(&input) && !is_lei(&input));
            assert!(!is_phone(&input) && !is_https_url(&input) && parse_date(&input).is_none());
            compact_upper(&input);
        });
    }
}

#[test]
fn redos_rule_templates() {
    let rec = json!({ "name": "x", "custom_fields": { "tier": "Gold" } });
    let n = 100_000 * iterations().min(4);
    for (name, template) in [
        ("open braces", "{".repeat(n)),
        ("unclosed placeholders", "{a".repeat(n / 2)),
        ("closing braces", "}".repeat(n)),
        ("long key", format!("{{{}}}", "a".repeat(n))),
        ("nested", "{{{".repeat(n / 3)),
        ("many placeholders", "{name}".repeat(n / 6)),
    ] {
        within(name, || fiscenvo::rules::render(&template, &rec, "Falcon"));
    }
}

/// Inbound e-invoices (`/api/inbound/{token}` is public to suppliers): entity expansion, deep nesting and
/// absurd amounts are refused or parsed without blowing up.
#[test]
fn redos_inbound_xml() {
    let lol = "<!DOCTYPE lolz [<!ENTITY lol \"lol\"><!ENTITY lol1 \"&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;\">\
               <!ENTITY lol2 \"&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;\">]><Invoice>&lol2;</Invoice>";
    assert!(within("billion laughs", || fiscenvo::inbound::parse_ubl(lol)).is_err());
    let xxe = "<!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]><Invoice>&e;</Invoice>";
    assert!(within("external entity", || fiscenvo::inbound::parse_ubl(xxe)).is_err());
    let depth = 200_000;
    let deep = format!("{}{}", "<a>".repeat(depth), "</a>".repeat(depth));
    assert!(within("deep nesting", || fiscenvo::inbound::parse_ubl(&deep)).is_err());
    // roxmltree checks each attribute against the element's earlier ones, and copies the namespaces in scope
    // into every element that declares one: both quadratic.
    let n = 20_000;
    let ns =
        format!("{}{}", (0..n).map(|i| format!("<a xmlns:p{i}=\"urn:{i}\">")).collect::<String>(), "</a>".repeat(n));
    assert!(within("nested namespaces", || fiscenvo::inbound::parse_ubl(&ns)).is_err());
    let attrs = format!("<Invoice {}/>", (0..50_000).map(|i| format!("a{i}=\"x\"")).collect::<Vec<_>>().join(" "));
    assert!(within("many attributes", || fiscenvo::inbound::parse_ubl(&attrs)).is_err());
    // A valid shape with the largest decimals and thousands of lines: no arithmetic overflow (a panic).
    let max = "79228162514264337593543950335";
    let line = format!(
        "<cac:InvoiceLine><cbc:InvoicedQuantity unitCode=\"C62\">{max}</cbc:InvoicedQuantity>\
         <cbc:LineExtensionAmount currencyID=\"AED\">{max}</cbc:LineExtensionAmount><cac:Item><cbc:Name>x</cbc:Name>\
         <cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>{max}</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item>\
         <cac:Price><cbc:PriceAmount currencyID=\"AED\">{max}</cbc:PriceAmount></cac:Price></cac:InvoiceLine>"
    );
    let xml = format!(
        "<Invoice xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:Invoice-2\" \
         xmlns:cac=\"urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2\" \
         xmlns:cbc=\"urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2\">\
         <cbc:ID>INV-1</cbc:ID><cbc:IssueDate>2026-12-01</cbc:IssueDate><cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode>\
         <cac:AccountingSupplierParty><cac:Party><cac:PartyName><cbc:Name>S</cbc:Name></cac:PartyName></cac:Party></cac:AccountingSupplierParty>\
         {}<cac:TaxTotal><cbc:TaxAmount currencyID=\"AED\">{max}</cbc:TaxAmount><cac:TaxSubtotal>\
         <cbc:TaxableAmount currencyID=\"AED\">{max}</cbc:TaxableAmount><cbc:TaxAmount currencyID=\"AED\">{max}</cbc:TaxAmount>\
         <cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>{max}</cbc:Percent></cac:TaxCategory></cac:TaxSubtotal></cac:TaxTotal>\
         <cac:LegalMonetaryTotal><cbc:PayableAmount currencyID=\"AED\">-{max}</cbc:PayableAmount></cac:LegalMonetaryTotal></Invoice>",
        line.repeat(5_000)
    );
    within("huge amounts", || fiscenvo::inbound::parse_ubl(&xml)).expect("parses; the checks flag the totals");
}

/// Bank statements (CSV, MT940, OFX, QIF, CAMT.053) up to the 6 MiB limit, through the preview route: each
/// answers within the budget, without a server error.
#[tokio::test]
async fn redos_bank_statements() {
    let Some(w) = world().await else { return };
    let (mut ceo, cid) = w.owner("Redos", "Falcon Statements LLC").await;
    let base = format!("/api/companies/{cid}/bank/accounts");
    let acc = ceo.ok("POST", &base, Some(json!({ "name": "Current", "opening_balance": "0" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    // 2 MiB: a linear parser reads it in a few seconds in a debug build, a quadratic one takes minutes.
    let size = 2 * 1024 * 1024;
    let fill = |unit: &str| unit.repeat(size / unit.len());
    let max = "79228162514264337593543950335";
    let mt940_head =
        format!(":20:REF\n:25:AE070331234567890123456\n:60F:C261201AED{max},00\n:61:2612011201C{max},00NTRFNONREF\n");
    let cases: Vec<(&str, &str, String)> = vec![
        ("mt940 many :86:", "mt940", format!("{mt940_head}{}", fill(":86:ab\n"))),
        (
            "mt940 many :61:",
            "mt940",
            format!(":20:R\n:60F:C261201AED{max},00\n{}", fill(&format!(":61:2612011201C{max},00NTRFX\n"))),
        ),
        ("mt940 continuation", "mt940", format!("{mt940_head}:86:{}", fill("x\n"))),
        ("csv commas", "csv", fill(",")),
        ("csv quotes", "csv", fill("\"")),
        ("csv escaped quotes", "csv", format!("\"{}", fill("\"\""))),
        ("csv one huge cell", "csv", format!("Date,Amount,Description\n01/12/2026,1,{}", fill("a"))),
        ("csv wide header", "csv", format!("{}\n", fill("date,amount,"))),
        ("csv many rows", "csv", format!("Date,Amount\n{}", fill("01/12/2026,1\n"))),
        ("csv huge amounts", "csv", format!("Date,Amount\n{}", format!("01/12/2026,{max}\n").repeat(10_000))),
        ("ofx blocks", "ofx", format!("<OFX>{}", fill("<STMTTRN>"))),
        ("ofx unclosed fields", "ofx", format!("<OFX><STMTTRN>{}", fill("<TRNAMT"))),
        ("qif records", "qif", format!("!Type:Bank\n{}", fill("D01/12/2026\nT1\n^\n"))),
        ("camt nesting", "camt053", format!("<Document><BkToCstmrStmt>{}", fill("<Stmt>"))),
    ];
    for (name, format, content) in cases {
        let body = json!({ "content": content, "format": format });
        let start = Instant::now();
        let r = fetch(&ceo, "POST", &format!("{base}/{acc}/preview"), Some(&body)).await;
        let took = start.elapsed();
        assert_clean(name, &r);
        assert!(took < BUDGET, "{name} took {took:?}");
        if name == "csv huge amounts" {
            assert_eq!(r.json["lines"], json!([]), "amounts beyond 10^13 are unreadable, not summed");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// 5. Log injection
// ---------------------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The plain-text log (the default format): a CR, LF or ANSI escape in a logged value (a name, a remote
/// server's error text) cannot start a forged record or recolour the terminal. The JSON format escapes them
/// itself.
#[test]
fn log_lines_cannot_be_forged() {
    let buf = Buf::default();
    let out = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || fiscenvo::OneLine(out.clone()))
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    let evil =
        "Mallory\r\n2026-12-12T00:00:00.000000Z  INFO security: action=\"user.login\" forged\x1b[31mred\x1b[0m\n";
    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!("messenger bot check failed: {evil}");
        // `%` (Display) fields are not ANSI-sanitised by tracing-subscriber: the server logs only its own values so.
        tracing::info!(target: "security", action = "user.login", user = %evil.replace('\x1b', ""), ip = evil, "audit");
        tracing::error!("internal error: {}", evil.repeat(3));
    });
    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert_eq!(text.matches('\n').count(), 3, "one line per record:\n{text}");
    assert!(!text.contains('\r') && !text.contains('\x1b'), "{text:?}");
    assert!(text.lines().all(|l| !l.starts_with("2026-12-12T00:00:00.000000Z")), "{text}");
    // The server's text log uses it.
    let main = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs")).unwrap();
    assert!(main.contains("OneLine("), "main.rs writes the text log through fiscenvo::OneLine");
}

/// The audit log keeps attacker-chosen text in JSON `details` only; its action and address columns are the
/// server's own (an unparsable `X-Forwarded-For` is not recorded as the address).
#[tokio::test]
async fn audit_log_injection() {
    let Some(w) = world().await else { return };
    let evil = format!("x\r\n2026-12-12 INFO forged\x1b[31m-{}@sweep.ae", w.run);
    let mut b = Browser::new(&w.app);
    b.ip = "203.0.113.7, not-an-ip\tforged".into();
    let (status, _) = b.login(&evil, "wrong password, long enough", None).await;
    assert!(status.is_client_error(), "{status}");
    let (_, email) = w.user("Logname").await;
    let mut b = Browser::new(&w.app);
    b.ip = "999.1.1.1".into();
    let (status, _) = b.login(&email, "wrong password, long enough", None).await;
    assert!(status.is_client_error(), "{status}");
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT action, details::text, coalesce(ip, '') FROM audit_log WHERE details->>'email' LIKE '%' || $1 || '%'",
    )
    .bind(&w.run)
    .fetch_all(&w.db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "both failed sign-ins are audited: {rows:?}");
    for (action, details, ip) in rows {
        assert!(action.bytes().all(|b| b.is_ascii_lowercase() || b"._".contains(&b)), "{action:?}");
        assert!(serde_json::from_str::<Value>(&details).is_ok_and(|d| d.is_object()), "{details}");
        assert!(ip.is_empty() || ip.parse::<std::net::IpAddr>().is_ok(), "audit ip {ip:?}");
    }
}
