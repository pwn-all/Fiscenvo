//! Files (docs/FILES.md): folders with access per area and per member, uploads checked for size and type, versions,
//! links to records shown on the records, search, retention blocking deletion, the trash, share links (expiry,
//! password, revocation), signature requests and their audit trail, document requests with reminders and the
//! bell, the inbox path to an expense, the view of other modules' files, and the assistant's tools.
//! `DATABASE_URL_TEST=postgres://… cargo test --test files` (skipped when unset).
mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use common::*;
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const PW: &str = "correct horse battery staple";
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8,
    4, 0, 0, 0, 0xB5, 0x1C, 0x0C, 0x02, 0, 0, 0, 0x0B, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0x64, 0x60, 0, 0, 0,
    0x06, 0, 0x02, 0x30, 0x81, 0xD0, 0x2F, 0, 0, 0, 0, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// A public link from its URL: id, key, and the proof the page sends.
struct Link {
    id: String,
    key: [u8; 32],
    proof: String,
}

fn link_of(url: &str) -> Link {
    let (path, fragment) = url.split_once('#').unwrap();
    assert!(path.starts_with("https://books.test/f/"), "{url}");
    let key: [u8; 32] = crypto::b64u_decode(fragment).unwrap().try_into().unwrap();
    Link {
        id: path.rsplit('/').next().unwrap().to_string(),
        key,
        proof: crypto::b64u(&fiscenvo::files::links::proof(&key)),
    }
}

/// A visitor's request to a public link endpoint (no session).
async fn public(
    b: &mut Browser,
    method: &str,
    path: &str,
    proof: &str,
    password: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("user-agent", "Visitor/1.0")
        .header("x-forwarded-for", &b.ip)
        .header("x-link-proof", proof);
    if let Some(p) = password {
        req = req.header("x-link-password", p);
    }
    b.send(req.body(Body::from(body.map(|b| b.to_string()).unwrap_or_default())).unwrap()).await
}

/// What the visitor's browser sends: AES-256-GCM with the link key.
fn seal(l: &Link, aad: &str, plain: &[u8]) -> Value {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let nonce: [u8; 12] = crypto::random_bytes();
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &l.key).unwrap());
    let mut buf = plain.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut buf).unwrap();
    json!({ "nonce": crypto::b64u(&nonce), "data": crypto::b64u(&buf) })
}

fn open(l: &Link, aad: &str, body: &Value) -> Vec<u8> {
    let b = |k: &str| crypto::b64u_decode(body[k].as_str().unwrap()).unwrap();
    fiscenvo::files::links::open(&l.key, &b("nonce"), aad, &b("data")).expect("opens with the link key")
}

async fn bytes(b: &Browser, path: &str) -> (StatusCode, Vec<u8>) {
    let res = b.app.clone().oneshot(b.request("GET", path, "", true)).await.unwrap();
    let status = res.status();
    (status, axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec())
}

fn names(list: &Value) -> Vec<String> {
    let mut out: Vec<String> =
        list.as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap_or_default().to_string()).collect();
    out.sort();
    out
}

fn sid(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

async fn file_store() -> Option<(sqlx::PgPool, Browser, String)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("folders-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let company=b.ok("POST","/api/companies",Some(json!({"profile":{
        "legal_name":"Falcon Trading LLC","legal_form":"llc","legal_id_type":"TL","legal_id":"1","legal_id_authority":"DET",
        "vat_registered":true,"trn":"100123456700003","address":{"street":"SZR","city":"Dubai","emirate":"DXB","country":"AE"}
    }}))).await;
    Some((db, b, format!("/api/companies/{}/files", sid(&company["company"]))))
}

#[tokio::test]
async fn trash_and_upload_cannot_both_claim_the_folder() {
    let Some((db, mut owner, base)) = file_store().await else { return };
    let id =
        sid(&owner.ok("POST", &format!("{base}/folders"), Some(json!({"name":"Archives","retention_years":7}))).await);
    let mut hold = db.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM file_folders WHERE id=$1 FOR UPDATE")
        .bind(id.parse::<Uuid>().unwrap())
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let (mut tab, path) = (owner.clone(), format!("{base}/folders/{id}"));
    let remove = tokio::spawn(async move { tab.call("DELETE", &path, None).await });
    wait_behind(&db, pid, 1).await;
    let upload =
        json!({"filename":"report.csv","file":data_url("text/csv",b"item,total\nOffice,105\n"),"folder_id":id});
    let (mut second, path) = (owner.clone(), format!("{base}/requests"));
    let link = tokio::spawn(async move {
        second.call("POST", &path, Some(json!({"name":"Aisha","title":"Receipts","folder_id":id}))).await
    });
    let put = tokio::spawn(async move { owner.call("POST", &base, Some(upload)).await });
    wait_behind(&db, pid, 3).await;
    hold.commit().await.unwrap();
    assert_eq!(remove.await.unwrap().0, StatusCode::NO_CONTENT);
    let (status, err) = link.await.unwrap();
    assert_eq!((status, err["fields"]["folder_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_found")));
    let (status, err) = put.await.unwrap();
    assert_eq!((status, err["fields"]["folder_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_found")));
}

#[tokio::test]
async fn purge_preserves_a_live_file_and_its_ancestors() {
    let Some((db, mut owner, base)) = file_store().await else { return };
    let path = format!("{base}/folders");
    let outer = sid(&owner.ok("POST", &path, Some(json!({"name":"Archives","retention_years":7}))).await);
    let inner = sid(&owner.ok("POST", &path, Some(json!({"name":"Year end","parent_id":outer}))).await);
    let file=owner.ok("POST",&base,Some(json!({"filename":"report.csv","file":data_url("text/csv",b"item,total\nOffice,105\n"),"folder_id":inner}))).await;
    // A folder trashed while the file was being uploaded in an older version.
    sqlx::query("UPDATE file_folders SET deleted_at=now()-interval '31 days' WHERE id IN ($1,$2)")
        .bind(outer.parse::<Uuid>().unwrap())
        .bind(inner.parse::<Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let kept:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM files f JOIN file_versions v ON v.file_id=f.id WHERE f.id=$1 AND f.deleted_at IS NULL)")
        .bind(sid(&file).parse::<Uuid>().unwrap()).fetch_one(&db).await.unwrap();
    assert!(kept);
}

#[tokio::test]
async fn pending_upload_keeps_its_folder_and_retention() {
    let Some((db, mut owner, base)) = file_store().await else { return };
    let folder =
        sid(&owner.ok("POST", &format!("{base}/folders"), Some(json!({"name":"Receipts","retention_years":7}))).await);
    let request = owner
        .ok("POST", &format!("{base}/requests"), Some(json!({"name":"Maya","title":"Receipts","folder_id":folder})))
        .await;
    let link = link_of(request["url"].as_str().unwrap());
    let contents =
        seal(&link, &format!("files-link-upload:{}", link.id), b"{\"name\":\"june.csv\"}\nitem,total\nOffice,105\n");
    let (status, _) = public(
        &mut Browser::new(&owner.app),
        "POST",
        &format!("/api/file-links/{}/upload", link.id),
        &link.proof,
        None,
        Some(contents),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    owner.ok("DELETE", &format!("{base}/folders/{folder}"), None).await;
    sqlx::query("UPDATE file_folders SET deleted_at=now()-interval '31 days' WHERE id=$1")
        .bind(folder.parse::<Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let top = owner.ok("GET", &base, None).await;
    assert!(names(&top).is_empty(), "a retained upload cannot fall back to the top level");
    let company = base.strip_suffix("/files").unwrap();
    owner.ok("POST", &format!("{company}/trash/folder/{folder}/restore"), None).await;
    let files = owner.ok("GET", &format!("{base}?folder={folder}"), None).await;
    assert_eq!(names(&files), ["june.csv"]);
    assert_eq!(files[0]["keep_until"], format!("{}-12-31", fiscenvo::invoices::today().year() + 7));
}

#[tokio::test]
async fn opposing_folder_moves_cannot_make_a_cycle() {
    let Some((db, mut owner, base)) = file_store().await else { return };
    let path = format!("{base}/folders");
    let a = sid(&owner.ok("POST", &path, Some(json!({"name":"A"}))).await);
    let b = sid(&owner.ok("POST", &path, Some(json!({"name":"B"}))).await);
    let mut hold = db.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM file_folders WHERE id IN ($1,$2) FOR UPDATE")
        .bind(a.parse::<Uuid>().unwrap())
        .bind(b.parse::<Uuid>().unwrap())
        .fetch_all(&mut *hold)
        .await
        .unwrap()[0];
    let moves = [(&a, &b, "A"), (&b, &a, "B")].map(|(id, parent, name)| {
        let (mut tab, url) = (owner.clone(), format!("{path}/{id}"));
        let body = json!({"name":name,"parent_id":parent});
        tokio::spawn(async move { tab.call("PUT", &url, Some(body)).await })
    });
    wait_behind(&db, pid, 2).await;
    hold.commit().await.unwrap();
    let mut statuses = Vec::new();
    for action in moves {
        statuses.push(action.await.unwrap().0.as_u16());
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 422]);
    assert_eq!(names(&owner.ok("GET", &path, None).await), ["A", "B"]);
}

#[tokio::test]
async fn retention_follows_the_latest_version_in_uae_time() {
    let Some((db, mut owner, base)) = file_store().await else { return };
    let folder =
        sid(&owner.ok("POST", &format!("{base}/folders"), Some(json!({"name":"Receipts","retention_years":5}))).await);
    let file = data_url("text/csv", b"item,total\nOffice,105\n");
    let doc = owner.ok("POST", &base, Some(json!({"filename":"report.csv","file":file,"folder_id":folder}))).await;
    let id = sid(&doc).parse::<Uuid>().unwrap();
    let path = format!("{base}/{id}");
    let mut dates = Vec::new();
    for time in ["2019-12-31 19:59:59+00", "2019-12-31 20:00:00+00"] {
        sqlx::query("UPDATE files SET created_at=$2::text::timestamptz WHERE id=$1")
            .bind(id)
            .bind(time)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("UPDATE file_versions SET created_at=$2::text::timestamptz WHERE file_id=$1")
            .bind(id)
            .bind(time)
            .execute(&db)
            .await
            .unwrap();
        dates.push(owner.ok("GET", &path, None).await["keep_until"].clone());
    }
    let latest = owner.ok("POST", &format!("{path}/versions"), Some(json!({"filename":"new.csv","file":file}))).await;
    dates.push(latest["keep_until"].clone());
    let renewed = format!("{}-12-31", fiscenvo::invoices::today().year() + 5);
    assert_eq!(dates, ["2024-12-31", "2025-12-31", renewed.as_str()]);
    for (method, body) in [("PUT", Some(json!({"name":"report.csv","folder_id":null}))), ("DELETE", None)] {
        let (status, err) = owner.call(method, &path, body).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("retention")));
    }
}

#[tokio::test]
async fn only_proven_unfulfilled_requests_reopen_on_upgrade() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    // In order: all refused, incomplete log, accepted file, queued upload, revoked link, different company.
    sqlx::raw_sql(
        r#"
        CREATE TEMP TABLE file_links (
            id int, company_id int, kind text DEFAULT 'request', status text DEFAULT 'received',
            uses int, done_at timestamptz DEFAULT now(), revoked_at timestamptz, expires_at timestamptz
        ) ON COMMIT DROP;
        CREATE TEMP TABLE file_link_items(link_id int, incoming bool) ON COMMIT DROP;
        CREATE TEMP TABLE audit_log (company_id int, action text, details jsonb) ON COMMIT DROP;
        INSERT INTO file_links (id,company_id,uses) VALUES (1,1,1),(2,1,2),(3,1,1),(4,1,1),(5,1,1),(6,2,1);
        UPDATE file_links SET revoked_at=now() WHERE id=5;
        INSERT INTO audit_log
            SELECT 1, 'file.request_upload_refused', jsonb_build_object('link_id', id) FROM file_links;
        INSERT INTO audit_log VALUES (1, 'file.received', '{"link_id":"3"}');
        INSERT INTO file_link_items VALUES (4,true);
        "#,
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!("../migrations/0584_reopen_rejected_requests.sql")).execute(&mut *tx).await.unwrap();
    let opened: Vec<i32> =
        sqlx::query_scalar("SELECT id FROM file_links WHERE status='open' AND done_at IS NULL AND uses=0 ORDER BY id")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    assert_eq!(opened, [1]);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn files_workspace() {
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
    let ceo_email = format!("files-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "bank": { "iban": "AE070331234567890123456" },
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let at = |p: &str| format!("{base}/{p}");
    let mut people = Vec::new();
    for (name, role) in [("Omar", "accountant"), ("Vera", "viewer")] {
        let email = format!("{}-files-{run}@falcon.ae", name.to_lowercase());
        let invite = ceo.ok("POST", &at("invitations"), Some(json!({ "email": email, "role": role }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &email, PW).await;
        verify_email(&mut b, &inbox, &email).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        people.push(b);
    }
    let [mut omar, mut vera] = people.try_into().ok().unwrap();
    let members = ceo.ok("GET", &at("members"), None).await;
    let uid = |name: &str| {
        members["members"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap()["user_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (ceo_id, omar_id) = (uid("Aisha"), uid("Omar"));

    // --- Folders: access per area and per member, set by owners and admins --------------------------------
    let finance =
        sid(&ceo.ok("POST", &at("files/folders"), Some(json!({ "name": "Finance", "retention_years": 5 }))).await);
    let hr = sid(&ceo.ok("POST", &at("files/folders"), Some(json!({ "name": "HR", "area": "payroll" }))).await);
    let board = sid(&ceo.ok("POST", &at("files/folders"), Some(json!({ "name": "Board", "members": [ceo_id] }))).await);
    let (status, _) =
        omar.call("POST", &at("files/folders"), Some(json!({ "name": "Secret", "members": [omar_id] }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "access rules are an owner's or an admin's");
    let receipts =
        omar.ok("POST", &at("files/folders"), Some(json!({ "name": "Receipts", "parent_id": finance }))).await;
    assert_eq!((receipts["path"].as_str(), receipts["keep_years"].as_i64()), (Some("Finance / Receipts"), Some(5)));
    let receipts = sid(&receipts);
    assert_eq!(names(&ceo.ok("GET", &at("files/folders"), None).await), ["Board", "Finance", "HR", "Receipts"]);
    assert_eq!(
        names(&omar.ok("GET", &at("files/folders"), None).await),
        ["Finance", "Receipts"],
        "payroll is closed to an accountant's role, Board names only the owner"
    );
    assert_eq!(omar.call("GET", &format!("{}?folder={hr}", at("files")), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(names(&vera.ok("GET", &at("files/folders"), None).await), ["Finance", "Receipts"]);
    let (status, _) = ceo
        .call(
            "PUT",
            &at(&format!("files/folders/{finance}")),
            Some(json!({ "name": "Finance", "parent_id": receipts, "retention_years": 5 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "a folder cannot move into itself");

    // --- Uploads: size and type checked from the bytes, stored encrypted ----------------------------------
    let csv = b"date;amount\n2026-12-01;100\n";
    let upload = |folder: &str, name: &str, bytes: &[u8], mime: &str| json!({ "folder_id": folder, "filename": name, "file": data_url(mime, bytes), "tags": ["Rates", "rates", " 2026 "] });
    let rates = omar.ok("POST", &at("files"), Some(upload(&finance, "C:\\exports\\rates.csv", csv, "text/csv"))).await;
    assert_eq!(
        (rates["name"].as_str(), rates["mime"].as_str(), rates["tags"].clone(), rates["keep_until"].is_string()),
        (Some("rates.csv"), Some("text/csv"), json!(["Rates", "2026"]), true)
    );
    let rates_id = sid(&rates);
    for (name, bytes, code) in [
        ("page.html", b"<html><script>x</script>".as_slice(), "file_type"),
        ("invoice.pdf", b"MZ\x90\x00 an executable".as_slice(), "file_type"),
        ("offer.docx", b"PK\x03\x04 not a word file".as_slice(), "file_type"),
    ] {
        let (status, err) =
            omar.call("POST", &at("files"), Some(upload(&finance, name, bytes, "application/pdf"))).await;
        assert_eq!((status, err["fields"]["file"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{name}");
    }
    let big = vec![b'a'; 5 * 1024 * 1024 + 1];
    let (status, err) = omar.call("POST", &at("files"), Some(upload(&finance, "big.txt", &big, "text/plain"))).await;
    assert_eq!((status, err["fields"]["file"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("file_too_large")));
    assert_eq!(
        vera.call("POST", &at("files"), Some(upload(&finance, "v.csv", csv, "text/csv"))).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, _) = omar.call("POST", &at("files"), Some(upload(&hr, "hr.csv", csv, "text/csv"))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "a folder the member cannot see does not exist for them");
    let enc: Vec<u8> = sqlx::query_scalar("SELECT file_enc FROM file_versions WHERE file_id = $1")
        .bind(Uuid::parse_str(&rates_id).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!enc.windows(11).any(|w| w == b"date;amount"), "the file is encrypted at rest");
    assert_eq!(bytes(&vera, &at(&format!("files/{rates_id}/content"))).await, (StatusCode::OK, csv.to_vec()));
    // A member whose files access is view only reads but does not upload.
    ceo.ok("PUT", &at(&format!("members/{omar_id}/access")), Some(json!({ "access": { "files": "view" } }))).await;
    let (status, err) = omar.call("POST", &at("files"), Some(upload(&finance, "x.csv", csv, "text/csv"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    assert_eq!(omar.call("GET", &at("files/folders"), None).await.0, StatusCode::OK);
    ceo.ok("PUT", &at(&format!("members/{omar_id}/access")), Some(json!({ "access": {} }))).await;

    // --- Versions: a replacement keeps the history ------------------------------------------------------------
    let csv2 = b"date;amount\n2026-12-01;100\n2026-12-02;250\n";
    let v2 = omar
        .ok(
            "POST",
            &at(&format!("files/{rates_id}/versions")),
            Some(json!({ "filename": "rates-v2.csv", "file": data_url("text/csv", csv2) })),
        )
        .await;
    assert_eq!((v2["versions"].as_i64(), v2["name"].as_str()), (Some(2), Some("rates.csv")));
    let history = v2["history"].as_array().unwrap();
    assert_eq!(
        (history[0]["filename"].as_str(), history[1]["filename"].as_str()),
        (Some("rates-v2.csv"), Some("rates.csv"))
    );
    assert_eq!(bytes(&omar, &at(&format!("files/{rates_id}/content"))).await.1, csv2.to_vec());
    let first = history[1]["id"].as_str().unwrap();
    assert_eq!(bytes(&omar, &at(&format!("files/{rates_id}/content?version={first}"))).await.1, csv.to_vec());

    // --- Links to records, shown on the record; search by name, tag, linked record and date ------------------
    let oasis = sid(
        &ceo.ok(
            "POST",
            &at("customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await,
    );
    let offer = omar
        .ok(
            "POST",
            &at("files"),
            Some(json!({ "filename": "offer.png", "file": data_url("image/png", PNG), "date": "2026-11-03", "tags": ["offer"],
                         "links": [{ "kind": "customer", "id": oasis }] })),
        )
        .await;
    let offer_id = sid(&offer);
    assert_eq!(offer["links"], json!([{ "kind": "customer", "id": oasis, "label": "Oasis Retail" }]));
    let (status, err) = omar
        .call(
            "PUT",
            &at(&format!("files/{offer_id}")),
            Some(json!({ "name": "offer.png", "links": [{ "kind": "invoice", "id": Uuid::now_v7() }] })),
        )
        .await;
    assert_eq!((status, err["fields"]["links.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_found")));
    let (status, err) = omar
        .call(
            "PUT",
            &at(&format!("files/{offer_id}")),
            Some(json!({ "name": "offer.png", "links": [{ "kind": "employee", "id": Uuid::now_v7() }] })),
        )
        .await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("area_restricted")),
        "payroll is not an accountant's"
    );
    let on_record = omar.ok("GET", &format!("{}?link=customer:{oasis}", at("files")), None).await;
    assert_eq!(names(&on_record), ["offer.png"], "the record shows its files");
    for q in ["q=oasis", "q=OFFER", "tag=Offer", "from=2026-11-01&to=2026-11-30", "link=customer"] {
        assert_eq!(names(&omar.ok("GET", &format!("{}?{q}", at("files")), None).await), ["offer.png"], "{q}");
    }
    assert_eq!(
        names(&omar.ok("GET", &format!("{}?q=rates", at("files")), None).await),
        ["rates.csv"],
        "search spans folders"
    );
    assert_eq!(names(&omar.ok("GET", &at("files"), None).await), ["offer.png"], "the top level lists its own files");
    // A member who cannot see sales keeps an existing customer link (without seeing it) but cannot add one.
    ceo.ok("PUT", &at(&format!("members/{omar_id}/access")), Some(json!({ "access": { "sales": "none" } }))).await;
    let kept = omar
        .ok(
            "PUT",
            &at(&format!("files/{offer_id}")),
            Some(
                json!({ "name": "Offer Oasis.png", "tags": ["offer"], "links": [{ "kind": "customer", "id": oasis }] }),
            ),
        )
        .await;
    // The link stays on the file, out of sight of a member who cannot see the customer (its name is sales data).
    assert_eq!(kept["links"], json!([]));
    assert_eq!(ceo.ok("GET", &at(&format!("files/{offer_id}")), None).await["links"][0]["label"], "Oasis Retail");
    let other = sid(
        &ceo.ok(
            "POST",
            &at("customers"),
            Some(json!({ "kind": "individual", "name": "Walk-in", "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await,
    );
    let (status, err) = omar
        .call(
            "PUT",
            &at(&format!("files/{offer_id}")),
            Some(json!({ "name": "Offer Oasis.png", "links": [{ "kind": "customer", "id": other }] })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    ceo.ok("PUT", &at(&format!("members/{omar_id}/access")), Some(json!({ "access": {} }))).await;

    // --- Retention blocks deletion and moves out of the folder ------------------------------------------------
    let (status, err) = omar.call("DELETE", &at(&format!("files/{rates_id}")), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("retention")));
    let (status, err) = omar
        .call("PUT", &at(&format!("files/{rates_id}")), Some(json!({ "name": "rates.csv", "folder_id": null })))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("retention")));
    omar.ok("PUT", &at(&format!("files/{rates_id}")), Some(json!({ "name": "rates.csv", "folder_id": receipts })))
        .await;
    let (status, err) = omar
        .call("PUT", &at(&format!("files/folders/{finance}")), Some(json!({ "name": "Finance", "retention_years": 5 })))
        .await;
    assert_eq!(
        (status, err.get("error").cloned()),
        (StatusCode::OK, None),
        "renaming with the same rules is fine: {err}"
    );
    let (status, _) =
        omar.call("PUT", &at(&format!("files/folders/{finance}")), Some(json!({ "name": "Finance" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "removing the retention is not an accountant's");
    sqlx::query("UPDATE files SET created_at = '2019-06-01' WHERE id = $1")
        .bind(Uuid::parse_str(&rates_id).unwrap())
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE file_versions SET created_at = '2019-06-01' WHERE file_id = $1")
        .bind(Uuid::parse_str(&rates_id).unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        omar.call("DELETE", &at(&format!("files/{rates_id}")), None).await.0,
        StatusCode::NO_CONTENT,
        "kept 2019 + 5 years"
    );

    // --- The trash: files and folders, as far as the member may see them --------------------------------------
    let secret = sid(&ceo
        .ok(
            "POST",
            &at("files"),
            Some(json!({ "folder_id": board, "filename": "minutes.csv", "file": data_url("text/csv", csv) })),
        )
        .await);
    ceo.ok("DELETE", &at(&format!("files/{secret}")), None).await;
    let labels = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .filter(|i| i["type"] == "file" || i["type"] == "folder")
            .map(|i| i["label"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(labels(&omar.ok("GET", &at("trash"), None).await), ["Finance / Receipts / rates.csv"]);
    assert_eq!(labels(&ceo.ok("GET", &at("trash"), None).await).len(), 2);
    let (status, err) = ceo.call("DELETE", &at(&format!("files/folders/{finance}")), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("folder_not_empty")));
    ceo.ok("DELETE", &at(&format!("files/folders/{board}")), None).await;
    let (status, err) = ceo.call("POST", &at(&format!("trash/file/{secret}/restore")), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("folder_in_trash")));
    assert_eq!(omar.call("POST", &at(&format!("trash/folder/{board}/restore")), None).await.0, StatusCode::NOT_FOUND);
    ceo.ok("POST", &at(&format!("trash/folder/{board}/restore")), None).await;
    ceo.ok("POST", &at(&format!("trash/file/{secret}/restore")), None).await;
    assert_eq!(names(&ceo.ok("GET", &format!("{}?folder={board}", at("files")), None).await), ["minutes.csv"]);

    // --- Share links: password, downloads, expiry, revocation --------------------------------------------------
    let (status, _) =
        omar.call("POST", &at(&format!("files/{offer_id}/share")), Some(json!({ "password": "short" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let share = omar
        .ok("POST", &at(&format!("files/{offer_id}/share")), Some(json!({ "days": 7, "password": "harbour-2026" })))
        .await;
    let l = link_of(share["url"].as_str().unwrap());
    let path = format!("/api/file-links/{}", l.id);
    let mut visitor = Browser::new(&app);
    assert_eq!(public(&mut visitor, "GET", &path, "nope", None, None).await.0, StatusCode::NOT_FOUND);
    let (status, err) = public(&mut visitor, "GET", &path, &l.proof, None, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("password_required")));
    let (status, err) = public(&mut visitor, "GET", &path, &l.proof, Some("wrong one"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("wrong_password")));
    let (status, page) = public(&mut visitor, "GET", &path, &l.proof, Some("harbour-2026"), None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let snapshot: Value = serde_json::from_slice(&open(&l, &format!("files-link:{}", l.id), &page)).unwrap();
    assert_eq!((snapshot["kind"].as_str(), snapshot["name"].as_str()), (Some("share"), Some("Offer Oasis.png")));
    let item = snapshot["files"][0]["item"].as_str().unwrap();
    let (status, sent) =
        public(&mut visitor, "GET", &format!("{path}/items/{item}"), &l.proof, Some("harbour-2026"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(open(&l, &format!("files-link-item:{}:{item}", l.id), &sent), PNG);
    let mine = omar.ok("GET", &at(&format!("files/{offer_id}")), None).await;
    assert_eq!(
        (mine["public_links"][0]["uses"].as_i64(), mine["public_links"][0]["has_password"].as_bool()),
        (Some(1), Some(true))
    );
    let raw: Vec<u8> = sqlx::query_scalar("SELECT blob FROM file_link_items WHERE id = $1")
        .bind(Uuid::parse_str(item).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!raw.windows(4).any(|w| w == &PNG[1..5]), "the server stores the shared file encrypted with the link key");
    sqlx::query("UPDATE file_links SET expires_at = now() - interval '1 minute' WHERE id = $1")
        .bind(Uuid::parse_str(&l.id).unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(public(&mut visitor, "GET", &path, &l.proof, Some("harbour-2026"), None).await.0, StatusCode::GONE);
    let (status, err) = omar.call("POST", &at(&format!("files/folders/{receipts}/share")), Some(json!({}))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("folder_empty")),
        "the trashed rates.csv is not shared"
    );
    // Guessing the password: one IPv6 network has ten tries an hour, whichever of its addresses it uses; the recipient
    // elsewhere still gets in, until many networks together used up the link's own day.
    let share = omar
        .ok("POST", &at(&format!("files/{offer_id}/share")), Some(json!({ "days": 7, "password": "harbour-2026" })))
        .await;
    let gl = link_of(share["url"].as_str().unwrap());
    let guessed = format!("/api/file-links/{}", gl.id);
    let mut guesser = Browser::new(&app);
    let net = u16::from_le_bytes(crypto::random_bytes());
    for host in 1..=12 {
        guesser.ip = format!("2001:db8:{net:x}:7::{host:x}");
        let (status, err) = public(&mut guesser, "GET", &guessed, &gl.proof, Some("wrong one"), None).await;
        let want = if host <= 10 { (401, Some("wrong_password")) } else { (429, Some("rate_limited")) };
        assert_eq!((status.as_u16(), err["error"].as_str()), want, "guess {host}");
    }
    assert_eq!(
        public(&mut guesser, "GET", &guessed, &gl.proof, Some("harbour-2026"), None).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let mut recipient = Browser::new(&app);
    assert_eq!(public(&mut recipient, "GET", &guessed, &gl.proof, Some("harbour-2026"), None).await.0, StatusCode::OK);
    sqlx::query(
        "INSERT INTO rate_limits (key, hits, expires_at) VALUES ($1, 200, now() + interval '1 day') \
         ON CONFLICT (key) DO UPDATE SET hits = 200",
    )
    .bind(format!("file-link-pw:{}", gl.id))
    .execute(&db)
    .await
    .unwrap();
    let mut other = Browser::new(&app);
    assert_eq!(
        public(&mut other, "GET", &guessed, &gl.proof, Some("wrong one"), None).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let folder_share = ceo.ok("POST", &at(&format!("files/folders/{board}/share")), Some(json!({}))).await;
    let fl = link_of(folder_share["url"].as_str().unwrap());
    let (status, page) =
        public(&mut visitor, "GET", &format!("/api/file-links/{}", fl.id), &fl.proof, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let snapshot: Value = serde_json::from_slice(&open(&fl, &format!("files-link:{}", fl.id), &page)).unwrap();
    assert_eq!(
        (snapshot["name"].as_str(), snapshot["files"][0]["name"].as_str()),
        (Some("Board"), Some("minutes.csv"))
    );
    let ids = |list: &Value| {
        list.as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert!(!ids(&omar.ok("GET", &at("files/links"), None).await).contains(&fl.id), "a link of a folder closed to him");
    assert_eq!(omar.call("DELETE", &at(&format!("files/links/{}", fl.id)), None).await.0, StatusCode::NOT_FOUND);
    ceo.ok("DELETE", &at(&format!("files/links/{}", fl.id)), None).await;
    assert_eq!(
        public(&mut visitor, "GET", &format!("/api/file-links/{}", fl.id), &fl.proof, None, None).await.0,
        StatusCode::GONE
    );
    assert_eq!(
        vera.call("POST", &at(&format!("files/{offer_id}/share")), Some(json!({}))).await.0,
        StatusCode::FORBIDDEN
    );

    // --- A signature: the signer accepts once; a member's next visit stores the signed copy and its trail -------
    let (status, err) = omar
        .call(
            "POST",
            &at(&format!("files/{offer_id}/signature")),
            Some(json!({ "name": "Khalid Nasser", "send": true })),
        )
        .await;
    assert_eq!((status, err["fields"]["email"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let sign = omar
        .ok(
            "POST",
            &at(&format!("files/{offer_id}/signature")),
            Some(json!({ "name": "Khalid Nasser", "email": "khalid@oasis.ae", "message": "Please accept our offer", "send": true, "version_id":offer["version_id"] })),
        )
        .await;
    assert_eq!(sign["emailed"], true);
    let mail = wait_mail(&inbox, "asks you to read and accept").await;
    let sl = link_of(sign["url"].as_str().unwrap());
    assert!(mail.contains(&sl.id), "the email carries the link");
    // The signer answers the company: without an address of its own, whoever sent the document.
    let sent = inbox.lock().unwrap().iter().find(|m| m.contains("To: khalid@oasis.ae")).unwrap().clone();
    let reply = format!("Reply-To: omar-files-{run}@falcon.ae");
    assert!(sent.contains("From: \"Falcon Trading LLC\"") && sent.contains(&reply), "{sent}");
    let spath = format!("/api/file-links/{}", sl.id);
    let (_, page) = public(&mut visitor, "GET", &spath, &sl.proof, None, None).await;
    let snapshot: Value = serde_json::from_slice(&open(&sl, &format!("files-link:{}", sl.id), &page)).unwrap();
    assert_eq!((snapshot["kind"].as_str(), snapshot["signer"].as_str()), (Some("signature"), Some("Khalid Nasser")));
    let item = snapshot["files"][0]["item"].as_str().unwrap();
    let (_, sent) = public(&mut visitor, "GET", &format!("{spath}/items/{item}"), &sl.proof, None, None).await;
    let doc = open(&sl, &format!("files-link-item:{}:{item}", sl.id), &sent);
    let hash = crypto::hex(&crypto::sha256(&doc));
    assert_eq!(snapshot["sha256"].as_str(), Some(hash.as_str()));
    let answer = json!({ "typed_name": "Khalid A. Nasser", "accepted": true, "sha256": hash });
    let sealed = seal(&sl, &format!("files-link-answer:{}", sl.id), answer.to_string().as_bytes());
    let (status, done) =
        public(&mut visitor, "POST", &format!("{spath}/accept"), &sl.proof, None, Some(sealed.clone())).await;
    assert_eq!((status, done["status"].as_str()), (StatusCode::OK, Some("accepted")), "{done}");
    let (status, err) = public(&mut visitor, "POST", &format!("{spath}/accept"), &sl.proof, None, Some(sealed)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_signed")));
    let audited: String = sqlx::query_scalar(
        "SELECT ip FROM audit_log WHERE company_id = $1 AND action = 'file.signature_accepted' ORDER BY id DESC LIMIT 1",
    )
    .bind(Uuid::parse_str(&cid).unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, visitor.ip);
    omar.ok("GET", &at("files/links"), None).await; // a member's visit turns the acceptance into a signed copy
    let signed = omar.ok("GET", &at(&format!("files/{offer_id}")), None).await;
    let newest = &signed["history"][0];
    assert_eq!((signed["versions"].as_i64(), newest["mime"].as_str()), (Some(2), Some("application/pdf")));
    assert_eq!(newest["filename"], "offer (signed by Khalid Nasser).pdf", "named after the version and its signer");
    let e = &newest["signature"];
    assert_eq!(
        (
            e["typed_name"].as_str(),
            e["signer"].as_str(),
            e["ip"].as_str(),
            e["sha256"].as_str(),
            e["user_agent"].as_str()
        ),
        (
            Some("Khalid A. Nasser"),
            Some("Khalid Nasser"),
            Some(visitor.ip.as_str()),
            Some(hash.as_str()),
            Some("Visitor/1.0")
        )
    );
    let copy = bytes(&omar, &at(&format!("files/{offer_id}/content"))).await.1;
    assert!(copy.starts_with(b"%PDF"), "the signed copy is a PDF: the audit trail, then the document");
    assert_eq!(
        signed["public_links"].as_array().unwrap().iter().find(|x| x["kind"] == "signature").unwrap()["status"],
        "signed"
    );
    let plain: Option<String> = sqlx::query_scalar("SELECT answer_ip FROM file_links WHERE id = $1")
        .bind(Uuid::parse_str(&sl.id).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(plain, None, "the evidence is sealed with the company key once stored");
    let (status, _) = omar
        .call("POST", &at("files"), Some(json!({ "filename": "list.csv", "file": data_url("text/csv", csv) })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let list_id = sid(&omar.ok("GET", &format!("{}?q=list.csv", at("files")), None).await[0]);
    let (status, err) =
        omar.call("POST", &at(&format!("files/{list_id}/signature")), Some(json!({ "name": "K" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("file_type")), "only PDFs and images");

    // --- Requests: a member and a contact are asked; uploads arrive encrypted; reminders; the bell ---------------
    let tomorrow = (fiscenvo::invoices::today() + time::Duration::days(1)).to_string();
    let to_omar = ceo
        .ok(
            "POST",
            &at("files/requests"),
            Some(json!({ "title": "Signed timesheet November", "due_date": tomorrow, "member_id": omar_id, "folder_id": finance, "send": true })),
        )
        .await;
    assert_eq!(to_omar["emailed"], true);
    let bell = omar.ok("GET", &format!("{}?notices=true", at("notifications")), None).await;
    let notice = bell["notices"].as_array().unwrap().iter().find(|n| n["code"] == "file_request_due").cloned().unwrap();
    assert_eq!(
        (notice["title"].as_str(), notice["href"].as_str()),
        (Some("Signed timesheet November"), to_omar["url"].as_str())
    );
    let (status, err) = ceo
        .call("POST", &at("files/requests"), Some(json!({ "title": "Licence", "due_date": "2020-01-01", "name": "X" })))
        .await;
    assert_eq!((status, err["fields"]["due_date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("in_past")));
    let to_oasis = ceo
        .ok(
            "POST",
            &at("files/requests"),
            Some(json!({ "title": "Trade licence 2027", "due_date": tomorrow, "customer_id": oasis, "email": "docs@oasis.ae",
                         "folder_id": receipts, "send": true })),
        )
        .await;
    wait_mail(&inbox, "Trade licence 2027").await;
    // Automation rules hear once that a request was fulfilled, on its first file.
    let rule = json!({ "name": "Fulfilled", "object": "file", "event": "request_fulfilled",
                       "actions": [{ "kind": "notify", "members": [ceo_id], "text": "{name} arrived" }] });
    let rule = sid(&ceo.ok("POST", &at("automation-rules"), Some(rule)).await);
    let mails = || inbox.lock().unwrap().iter().map(|m| decode_mail(m)).filter(|m| m.contains("Reminder:")).count();
    assert_eq!(mails(), 0);
    let auto = ceo.ok("POST", &at("automation/run"), None).await;
    assert_eq!(auto["files"]["reminded"], 2, "{auto}");
    wait_mail(&inbox, "Reminder: Falcon Trading LLC asks you to upload: Trade licence 2027").await;
    wait_mail(&inbox, "Reminder: Falcon Trading LLC asks you to upload: Signed timesheet November").await;
    assert_eq!(ceo.ok("POST", &at("automation/run"), None).await["files"]["reminded"], 0, "at most every three days");
    let rl = link_of(to_oasis["url"].as_str().unwrap());
    let rpath = format!("/api/file-links/{}", rl.id);
    let (_, page) = public(&mut visitor, "GET", &rpath, &rl.proof, None, None).await;
    let snapshot: Value = serde_json::from_slice(&open(&rl, &format!("files-link:{}", rl.id), &page)).unwrap();
    assert_eq!(
        (snapshot["title"].as_str(), snapshot["recipient"].as_str()),
        (Some("Trade licence 2027"), Some("Oasis Retail"))
    );
    let aad = format!("files-link-upload:{}", rl.id);
    // Receiving an envelope does not mean the requested file passed acceptance.
    let rejected = br#"{"name":"licence.pdf"}
%PDF-1.7
<< /Names << /EmbeddedFiles 3 0 R >> >>
%%EOF"#;
    let (status, _) =
        public(&mut visitor, "POST", &format!("{rpath}/upload"), &rl.proof, None, Some(seal(&rl, &aad, rejected)))
            .await;
    assert_eq!(status, StatusCode::OK);
    let links = ceo.ok("GET", &at("files/links"), None).await;
    let pending = links.as_array().unwrap().iter().find(|x| x["id"] == to_oasis["id"]).unwrap();
    assert_eq!(pending["status"], "open");
    assert!(pending["done_at"].is_null());
    sqlx::query("UPDATE file_links SET reminded_at=NULL WHERE id=$1::uuid").bind(&rl.id).execute(&db).await.unwrap();
    assert_eq!(ceo.ok("POST", &at("automation/run"), None).await["files"]["reminded"], 1);
    let mut good = b"{\"name\":\"licence.png\"}\n".to_vec();
    good.extend_from_slice(PNG);
    let (status, up) =
        public(&mut visitor, "POST", &format!("{rpath}/upload"), &rl.proof, None, Some(seal(&rl, &aad, &good))).await;
    assert_eq!((status, up["uploads"].as_i64()), (StatusCode::OK, Some(1)), "{up}");
    let bad = b"{\"name\":\"run.exe\"}\nMZ\x90\x00".to_vec();
    public(&mut visitor, "POST", &format!("{rpath}/upload"), &rl.proof, None, Some(seal(&rl, &aad, &bad))).await;
    // A PDF with a script is refused like on the careers page and the supplier portal.
    let active =
        b"{\"name\":\"form.pdf\"}\n%PDF-1.7\n<< /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >>\n%%EOF".to_vec();
    public(&mut visitor, "POST", &format!("{rpath}/upload"), &rl.proof, None, Some(seal(&rl, &aad, &active))).await;
    let stored: Vec<Vec<u8>> = sqlx::query_scalar("SELECT blob FROM file_link_items WHERE link_id = $1 AND incoming")
        .bind(Uuid::parse_str(&rl.id).unwrap())
        .fetch_all(&db)
        .await
        .unwrap();
    assert!(stored.iter().all(|b| !b.windows(9).any(|w| w == b"licence.p")), "uploads are encrypted by the browser");
    let received = ceo.ok("GET", &format!("{}?folder={receipts}", at("files")), None).await;
    assert_eq!(names(&received), ["licence.png"], "the junk upload is dropped");
    assert_eq!(received[0]["links"][0]["id"].as_str(), Some(oasis.as_str()), "linked to the contact asked");
    assert_eq!(received[0]["uploaded_by"], "Oasis Retail (upload link)");
    for _ in 0..2 {
        ceo.ok("POST", &at("automation/run"), None).await;
    }
    let runs = ceo.ok("GET", &at(&format!("automation-rules/{rule}")), None).await["runs"].clone();
    assert_eq!(runs.as_array().map(Vec::len), Some(1), "{runs}");
    assert_eq!((runs[0]["status"].as_str(), runs[0]["record_id"].as_str()), (Some("ok"), received[0]["id"].as_str()));
    let refused: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = 'file.request_upload_refused'",
    )
    .bind(Uuid::parse_str(&cid).unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(refused, 3, "the attachment, executable and active PDF");
    let mine = ceo.ok("GET", &at("files/links"), None).await;
    let req = mine.as_array().unwrap().iter().find(|x| x["id"] == to_oasis["id"]).unwrap();
    assert_eq!(
        (req["status"].as_str(), req["uses"].as_i64()),
        (Some("received"), Some(3)),
        "three uploads arrived, two refused"
    );
    sqlx::query("UPDATE file_links SET due_date = current_date - 3 WHERE id = $1")
        .bind(Uuid::parse_str(to_omar["id"].as_str().unwrap()).unwrap())
        .execute(&db)
        .await
        .unwrap();
    let bell = ceo.ok("GET", &format!("{}?notices=true", at("notifications")), None).await;
    let codes: Vec<&str> = bell["notices"].as_array().unwrap().iter().filter_map(|n| n["code"].as_str()).collect();
    assert!(codes.contains(&"file_requests_overdue") && codes.contains(&"file_links_answered"), "{codes:?}");
    sqlx::query("UPDATE file_links SET uses = 10 WHERE id = $1")
        .bind(Uuid::parse_str(&rl.id).unwrap())
        .execute(&db)
        .await
        .unwrap();
    let (status, err) =
        public(&mut visitor, "POST", &format!("{rpath}/upload"), &rl.proof, None, Some(seal(&rl, &aad, &good))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("too_many_uploads")));

    // --- From a file to an expense, through the document inbox; other modules' files in view ----------------------
    let png_file = sid(&omar
        .ok("POST", &at("files"), Some(json!({ "filename": "dewa.png", "file": data_url("image/png", PNG) })))
        .await);
    let doc = omar.ok("POST", &at(&format!("files/{png_file}/expense")), None).await;
    assert_eq!(doc["file_id"].as_str(), Some(png_file.as_str()));
    assert_eq!(omar.call("POST", &at(&format!("files/{list_id}/expense")), None).await.1["error"], "file_type");
    let expense = json!({ "date": "2026-11-20", "supplier_name": "DEWA", "document_number": "DW-9", "description": "Electricity",
                          "category": "utilities", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard" });
    let converted =
        omar.ok("POST", &at(&format!("documents/{}/convert", sid(&doc))), Some(json!({ "expense": expense }))).await;
    let linked = omar.ok("GET", &at(&format!("files/{png_file}")), None).await;
    assert_eq!(linked["links"][0]["id"], converted["expense"]["id"], "the expense is linked back to the file");
    let view = omar.ok("GET", &at("files/attachments"), None).await;
    let sources: Vec<&str> = view.as_array().unwrap().iter().filter_map(|a| a["source"].as_str()).collect();
    assert!(sources.contains(&"expense") && sources.contains(&"inbox"), "{sources:?}");
    let receipt = view.as_array().unwrap().iter().find(|a| a["source"] == "expense").unwrap();
    assert_eq!(bytes(&omar, receipt["content"].as_str().unwrap()).await, (StatusCode::OK, PNG.to_vec()));

    // --- The assistant's tools through MCP, with the member's access ----------------------------------------------
    ceo.ok("PUT", &at("ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = omar
        .ok("POST", &at("tokens"), Some(json!({ "name": "Claude", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let found = mcp(&app, &token, "find_documents", json!({ "query": "dewa" })).await;
    assert!(found.contains("dewa.png"), "{found}");
    let invoice = ceo
        .ok(
            "POST",
            &at("invoices"),
            Some(json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                         "transaction_flags": "00000000", "lines": [{ "description": "Fit-out", "item_type": "S", "quantity": "1",
                         "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })),
        )
        .await;
    let linked = mcp(
        &app,
        &token,
        "link_document",
        json!({ "file_id": png_file, "kind": "invoice", "record_id": invoice["id"] }),
    )
    .await;
    assert!(linked.contains("\"ok\":true"), "{linked}");
    let on_invoice = omar.ok("GET", &format!("{}?link=invoice:{}", at("files"), sid(&invoice)), None).await;
    assert_eq!(names(&on_invoice), ["dewa.png"]);
    let (status, _) = bearer(&app, &token, "POST", &at(&format!("files/{png_file}/share")), json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a share link needs a full-scope token");
}

async fn bearer(app: &axum::Router, token: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", random_ip())
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn mcp(app: &axum::Router, token: &str, tool: &str, args: Value) -> String {
    let rpc =
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let (status, v) = bearer(app, token, "POST", "/mcp", rpc).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["result"]["isError"], false, "{v}");
    v["result"]["content"][0]["text"].as_str().unwrap().to_string()
}

/// Who may hold a link's key and what a link takes along: HR files stay out of folder links, read-only members
/// get no keys, trashing revokes, a password does not lock out its holder, a signature binds the document.
#[tokio::test]
async fn links_follow_access_and_the_trash() {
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
    let ceo_email = format!("links-{run}@falcon.ae");
    ceo.register("Aisha", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let at = |p: &str| format!("/api/companies/{cid}/{p}");
    let mut people = Vec::new();
    for (name, role) in [("Omar", "accountant"), ("Vera", "viewer")] {
        let email = format!("{}-links-{run}@falcon.ae", name.to_lowercase());
        let invite = ceo.ok("POST", &at("invitations"), Some(json!({ "email": email, "role": role }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &email, PW).await;
        verify_email(&mut b, &inbox, &email).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        people.push(b);
    }
    let [mut omar, mut vera] = people.try_into().ok().unwrap();
    let members = ceo.ok("GET", &at("members"), None).await;
    let uid = |name: &str| {
        members["members"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap()["user_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (ceo_id, omar_id) = (uid("Aisha"), uid("Omar"));
    let access = async |b: &mut Browser, a: Value| {
        b.ok("PUT", &at(&format!("members/{omar_id}/access")), Some(json!({ "access": a }))).await;
    };
    let csv = b"date;amount\n2026-12-01;100\n";
    let upload = |folder: &str, name: &str, links: Value| json!({ "folder_id": folder, "filename": name, "file": data_url("text/csv", csv), "links": links });
    let ids = |list: &Value| {
        list.as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let mut visitor = Browser::new(&app);

    // --- A folder link leaves out files linked to an employee (People data), whoever makes it -----------------
    let shared = sid(&ceo.ok("POST", &at("files/folders"), Some(json!({ "name": "Shared" }))).await);
    let employee = sid(&ceo
        .ok(
            "POST",
            &at("people"),
            Some(json!({ "name": "Ravi Kumar", "nationality": "IN", "joining_date": "2024-01-07" })),
        )
        .await);
    let plain = sid(&omar.ok("POST", &at("files"), Some(upload(&shared, "plain.csv", json!([])))).await);
    ceo.ok(
        "POST",
        &at("files"),
        Some(upload(&shared, "contract.csv", json!([{ "kind": "employee", "id": employee }]))),
    )
    .await;
    assert_eq!(names(&omar.ok("GET", &format!("{}?folder={shared}", at("files")), None).await), ["plain.csv"]);
    for b in [&mut omar, &mut ceo] {
        let fl = link_of(
            b.ok("POST", &at(&format!("files/folders/{shared}/share")), Some(json!({}))).await["url"].as_str().unwrap(),
        );
        let (_, page) = public(&mut visitor, "GET", &format!("/api/file-links/{}", fl.id), &fl.proof, None, None).await;
        let snapshot: Value = serde_json::from_slice(&open(&fl, &format!("files-link:{}", fl.id), &page)).unwrap();
        assert_eq!(names(&snapshot["files"]), ["plain.csv"], "the employee's contract is not in a folder link");
    }

    // --- The key (the URL) only for members who may change the file or folder -----------------------------------
    let share = omar.ok("POST", &at(&format!("files/{plain}/share")), Some(json!({}))).await;
    assert!(share["url"].is_string() && share["can_write"] == true);
    let seen = vera.ok("GET", &at("files/links"), None).await;
    let theirs = seen.as_array().unwrap().iter().find(|l| l["id"] == share["id"]).expect("a viewer sees the link");
    assert_eq!((theirs["url"].clone(), theirs["can_write"].clone()), (Value::Null, json!(false)), "{theirs}");
    let detail = vera.ok("GET", &at(&format!("files/{plain}")), None).await;
    assert_eq!((detail["can_write"].clone(), detail["public_links"][0]["url"].clone()), (json!(false), Value::Null));
    assert_eq!(vera.ok("GET", &at("files/folders"), None).await[0]["can_write"], false, "a viewer changes no folder");
    access(&mut ceo, json!({ "files": "view" })).await;
    let seen = omar.ok("GET", &at("files/links"), None).await;
    assert!(seen.as_array().unwrap().iter().all(|l| l["url"].is_null()), "files: view holds no keys");
    let (status, err) = omar.call("DELETE", &at(&format!("files/links/{}", sid(&share))), None).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("area_restricted")),
        "revoking needs full"
    );
    access(&mut ceo, json!({})).await;

    // --- A folder this member only reads: no custom field changes either; a request asked of them is theirs -----
    ceo.ok(
        "PUT",
        &at("custom-fields"),
        Some(json!({ "fields": [{ "key": "ref", "record": "file", "label": "Reference", "type": "text" }] })),
    )
    .await;
    let sales = sid(&ceo.ok("POST", &at("files/folders"), Some(json!({ "name": "Sales", "area": "sales" }))).await);
    let quote = sid(&ceo.ok("POST", &at("files"), Some(upload(&sales, "quote.csv", json!([])))).await);
    access(&mut ceo, json!({ "sales": "view" })).await;
    assert_eq!(omar.ok("GET", &at(&format!("files/{quote}")), None).await["can_write"], false);
    let (status, err) = omar
        .call("PUT", &at(&format!("custom-fields/values/file/{quote}")), Some(json!({ "values": { "ref": "Q-1" } })))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    omar.ok("PUT", &at(&format!("custom-fields/values/file/{plain}")), Some(json!({ "values": { "ref": "P-1" } })))
        .await;
    let asked = ceo
        .ok(
            "POST",
            &at("files/requests"),
            Some(json!({ "title": "Signed quote", "member_id": omar_id, "folder_id": sales })),
        )
        .await;
    let mine = omar.ok("GET", &at("files/links"), None).await;
    let req = mine.as_array().unwrap().iter().find(|l| l["id"] == asked["id"]).unwrap();
    assert!(req["url"].is_string() && req["for_me"] == true && req["can_write"] == false, "{req}");
    let (status, _) = omar.call("DELETE", &at(&format!("files/links/{}", sid(&asked))), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the member asked uploads, the folder's members revoke");
    access(&mut ceo, json!({})).await;

    // --- Record links on a link as the member may see them; a request about an employee only through People -----
    let oasis = sid(
        &ceo.ok(
            "POST",
            &at("customers"),
            Some(json!({ "kind": "individual", "name": "Oasis", "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await,
    );
    let for_oasis = ceo
        .ok(
            "POST",
            &at("files/requests"),
            Some(json!({ "title": "Licence", "customer_id": oasis, "folder_id": shared })),
        )
        .await;
    let for_hr = ceo
        .ok(
            "POST",
            &at("files/requests"),
            Some(json!({ "title": "Visa copy", "name": "Ravi", "folder_id": shared, "links": [{ "kind": "employee", "id": employee }] })),
        )
        .await;
    access(&mut ceo, json!({ "sales": "none" })).await;
    let seen = omar.ok("GET", &at("files/links"), None).await;
    let req = seen.as_array().unwrap().iter().find(|l| l["id"] == for_oasis["id"]).unwrap();
    assert_eq!(req["links"], json!([]), "the customer's name is sales data");
    assert!(!ids(&seen).contains(&sid(&for_hr)), "a request about an employee is People's");
    access(&mut ceo, json!({})).await;

    // --- The trash revokes; a restricted folder's uploads wait for it; restricted names stay hidden -------------
    let sl = link_of(share["url"].as_str().unwrap());
    omar.ok("DELETE", &at(&format!("files/{plain}")), None).await;
    let (status, _) = public(&mut visitor, "GET", &format!("/api/file-links/{}", sl.id), &sl.proof, None, None).await;
    assert_eq!(status, StatusCode::GONE, "a trashed file's link stops at once");
    ceo.ok("POST", &at(&format!("trash/file/{plain}/restore")), None).await;
    let back = omar.ok("GET", &at(&format!("files/{plain}")), None).await;
    assert_eq!(back["public_links"][0]["revoked"], true, "and stays revoked once the file is back");
    let board =
        sid(&ceo.ok("POST", &at("files/folders"), Some(json!({ "name": "Board minutes", "members": [ceo_id] }))).await);
    let to_board = ceo
        .ok("POST", &at("files/requests"), Some(json!({ "title": "Minutes", "name": "Secretary", "folder_id": board })))
        .await;
    let rl = link_of(to_board["url"].as_str().unwrap());
    let mut minutes = b"{\"name\":\"minutes.csv\"}\n".to_vec();
    minutes.extend_from_slice(csv);
    let up = seal(&rl, &format!("files-link-upload:{}", rl.id), &minutes);
    let rpath = format!("/api/file-links/{}", rl.id);
    assert_eq!(
        public(&mut visitor, "POST", &format!("{rpath}/upload"), &rl.proof, None, Some(up.clone())).await.0,
        StatusCode::OK
    );
    ceo.ok("DELETE", &at(&format!("files/folders/{board}")), None).await;
    let (status, _) = public(&mut visitor, "POST", &format!("{rpath}/upload"), &rl.proof, None, Some(up)).await;
    assert_eq!(status, StatusCode::GONE, "the trashed folder's request is revoked");
    assert!(
        !names(&ceo.ok("GET", &format!("{}?all=true", at("files")), None).await).contains(&"minutes.csv".to_string())
    );
    assert!(
        !names(&omar.ok("GET", &format!("{}?all=true", at("files")), None).await).contains(&"minutes.csv".to_string()),
        "an upload for a restricted folder never lands at the top level"
    );
    assert!(!ceo.ok("GET", &at("trash"), None).await.to_string().contains("minutes.csv"));
    let labels = omar.ok("GET", &at("trash"), None).await.to_string();
    assert!(!labels.contains("Board minutes"), "a restricted folder's name: {labels}");
    ceo.ok("POST", &at(&format!("trash/folder/{board}/restore")), None).await;
    assert_eq!(names(&ceo.ok("GET", &format!("{}?folder={board}", at("files")), None).await), ["minutes.csv"]);

    // --- A password holder fetches every file of the link without being locked out ------------------------------
    let shared_pw = ceo
        .ok("POST", &at(&format!("files/folders/{shared}/share")), Some(json!({ "password": "harbour-2026" })))
        .await;
    let pl = link_of(shared_pw["url"].as_str().unwrap());
    for _ in 0..12 {
        let (status, _) =
            public(&mut visitor, "GET", &format!("/api/file-links/{}", pl.id), &pl.proof, Some("harbour-2026"), None)
                .await;
        assert_eq!(status, StatusCode::OK);
    }
    let long = "x".repeat(5000);
    let (status, _) =
        public(&mut visitor, "GET", &format!("/api/file-links/{}", pl.id), &pl.proof, Some(&long), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    for _ in 0..10 {
        public(&mut visitor, "GET", &format!("/api/file-links/{}", pl.id), &pl.proof, Some("wrong one"), None).await;
    }
    let (status, _) =
        public(&mut visitor, "GET", &format!("/api/file-links/{}", pl.id), &pl.proof, Some("harbour-2026"), None).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "ten wrong guesses still stop the address");

    // --- A signature: only for the document the signer's page hashed, a one-line name; an unreadable PDF is refused
    let png = sid(&omar
        .ok("POST", &at("files"), Some(json!({ "filename": "offer.png", "file": data_url("image/png", PNG) })))
        .await);
    let broken = sid(&omar
        .ok(
            "POST",
            &at("files"),
            Some(json!({ "filename": "scan.pdf", "file": data_url("application/pdf", b"%PDF-1.7 not really") })),
        )
        .await);
    // Nesting the PDF reader would recurse through until the stack overflows (it stopped the server).
    let deep = format!(
        "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Deep {}{} >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n",
        "[".repeat(200_000),
        "]".repeat(200_000)
    );
    let nested = sid(&omar
        .ok(
            "POST",
            &at("files"),
            Some(json!({ "filename": "deep.pdf", "file": data_url("application/pdf", deep.as_bytes()) })),
        )
        .await);
    // A page tree 2,000 deep: the guard passes it, the probe (the reader in a child process) does not.
    let tree: String =
        (2..2_002).map(|i| format!("{i} 0 obj\n<< /Type /Pages /Kids [{} 0 R] /Count 1 >>\nendobj\n", i + 1)).collect();
    let tree = format!(
        "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n{tree}trailer\n<< /Root 1 0 R >>\n%%EOF\n"
    );
    let tree = sid(&omar
        .ok(
            "POST",
            &at("files"),
            Some(json!({ "filename": "tree.pdf", "file": data_url("application/pdf", tree.as_bytes()) })),
        )
        .await);
    for id in [&broken, &nested, &tree] {
        let (status, err) =
            omar.call("POST", &at(&format!("files/{id}/signature")), Some(json!({ "name": "Khalid" }))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("file_type")));
    }
    let current = omar.ok("GET", &at(&format!("files/{png}")), None).await;
    let sign = omar
        .ok(
            "POST",
            &at(&format!("files/{png}/signature")),
            Some(json!({ "name": "Khalid","version_id":current["version_id"] })),
        )
        .await;
    let sl = link_of(sign["url"].as_str().unwrap());
    let spath = format!("/api/file-links/{}", sl.id);
    let hash = crypto::hex(&crypto::sha256(PNG));
    for answer in [
        json!({ "typed_name": "Khalid", "accepted": true, "sha256": "0".repeat(64) }),
        json!({ "typed_name": "Khalid\nAccepted on 2020-01-01", "accepted": true, "sha256": hash }),
    ] {
        let sealed = seal(&sl, &format!("files-link-answer:{}", sl.id), answer.to_string().as_bytes());
        assert_eq!(
            public(&mut visitor, "POST", &format!("{spath}/accept"), &sl.proof, None, Some(sealed)).await.0,
            StatusCode::OK
        );
        omar.ok("GET", &at("files/links"), None).await;
        let f = omar.ok("GET", &at(&format!("files/{png}")), None).await;
        assert_eq!(
            (f["versions"].as_i64(), f["public_links"][0]["status"].as_str()),
            (Some(1), Some("open")),
            "{answer}"
        );
    }
    let sealed = seal(
        &sl,
        &format!("files-link-answer:{}", sl.id),
        json!({ "typed_name": "Khalid", "accepted": true, "sha256": hash }).to_string().as_bytes(),
    );
    public(&mut visitor, "POST", &format!("{spath}/accept"), &sl.proof, None, Some(sealed)).await;
    // The acceptance is evidence even in the gap before it becomes a version.
    omar.ok("DELETE", &at(&format!("files/{png}")), None).await;
    sqlx::query("UPDATE files SET deleted_at=now()-interval '31 days' WHERE id=$1")
        .bind(png.parse::<Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    ceo.ok("POST", &at(&format!("trash/file/{png}/restore")), None).await;
    omar.ok("GET", &at("files/links"), None).await;
    let current = omar.ok("GET", &at(&format!("files/{png}")), None).await;
    assert_eq!(current["versions"], 2);
    // A replacement appeared after the requester read the first version.
    let path = at(&format!("files/{png}/signature"));
    for method in ["simple", "uaepass"] {
        let request = json!({"name":"Khalid","version_id":current["history"][1]["id"],"method":method});
        let (status, err) = omar.call("POST", &path, Some(request)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("version_changed")));
    }
    let (status, err) = omar.call("POST", &path, Some(json!({"name":"Khalid"}))).await;
    assert_eq!((status, err["fields"]["version_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
}

/// B081: supporting documents on a journal, a bank line, a fixed asset, a purchase order, a pay run, a payment batch and
/// a bank facility: linked like any record, listed on it, labelled; a member who cannot see payroll neither sees a pay
/// run's link nor makes one.
#[tokio::test]
async fn evidence_links_to_entries_and_runs() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("evidence-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let at = |p: &str| format!("/api/companies/{cid}/{p}");
    let journal = sid(&ceo
        .ok("POST", &at("ledger/journals"), Some(json!({ "date": "2026-12-01", "memo": "Accrued audit fee", "lines": [{ "account": "6700", "debit": "5000" }, { "account": "2500", "credit": "5000" }] })))
        .await);
    let asset = sid(&ceo
        .ok("POST", &at("ledger/fixed-assets"), Some(json!({ "name": "Delivery van", "acquired": "2026-10-10", "cost": "60000", "residual": "0", "useful_life_months": 60 })))
        .await);
    let facility = sid(&ceo
        .ok("POST", &at("bank/facilities"), Some(json!({ "kind": "line", "name": "Overdraft", "bank": "Mashreq", "amount": "100000", "start": "2026-01-01" })))
        .await);
    ceo.ok("PUT", &at("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    ceo.ok(
        "POST",
        &at("employees"),
        Some(json!({ "name": "Ravi", "person_id": "104", "nationality": "IN", "designation": "Driver", "joining_date": "2025-01-01",
                     "routing_code": "803320101", "iban": "AE070331234567890123456", "basic": "3000", "housing": "0", "transport": "0", "other_allowances": "0" })),
    )
    .await;
    let pay_run = sid(&ceo.ok("POST", &at("payroll/runs"), Some(json!({ "month": "2026-11" }))).await);
    let upload = |name: &str, kind: &str, id: &str| json!({ "filename": name, "file": data_url("image/png", PNG), "links": [{ "kind": kind, "id": id }] });
    let f = ceo.ok("POST", &at("files"), Some(upload("audit-quote.png", "journal", &journal))).await;
    assert_eq!(f["links"][0]["label"], "2026-12-01 · Accrued audit fee");
    let listed = ceo.ok("GET", &at(&format!("files?link=journal:{journal}")), None).await;
    assert_eq!(names(&listed), ["audit-quote.png"]);
    for (name, kind, id, label) in [
        ("van.png", "fixed_asset", &asset, "Delivery van"),
        ("facility.png", "bank_facility", &facility, "Overdraft"),
        ("wps.png", "payroll_run", &pay_run, "Payroll 2026-11"),
    ] {
        let f = ceo.ok("POST", &at("files"), Some(upload(name, kind, id))).await;
        assert_eq!(f["links"][0]["label"], label, "{kind}");
    }
    let (status, err) = ceo.call("POST", &at("files"), Some(upload("x.png", "purchase_order", &journal))).await;
    assert_eq!((status, err["fields"]["links.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_found")));
    // An accountant reaches no payroll: the pay run's file shows without its link, and no new link to a run is made.
    let email = format!("acc-evidence-{run}@falcon.ae");
    let invite = ceo.ok("POST", &at("invitations"), Some(json!({ "email": email, "role": "accountant" }))).await;
    let mut omar = Browser::new(&app);
    omar.register("Omar", &email, PW).await;
    omar.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let wps = ceo.ok("GET", &at(&format!("files?link=payroll_run:{pay_run}")), None).await;
    let wps_id = wps[0]["id"].as_str().unwrap().to_string();
    assert_eq!(omar.ok("GET", &at(&format!("files/{wps_id}")), None).await["links"], json!([]));
    let (status, _) = omar.call("POST", &at("files"), Some(upload("y.png", "payroll_run", &pay_run))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(names(&omar.ok("GET", &at(&format!("files?link=journal:{journal}")), None).await), ["audit-quote.png"]);
}

/// A one-page PDF with a correct cross-reference table (the PDF reader's probe takes it).
fn tiny_pdf() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend(b"xref\n0 4\n0000000000 65535 f \n");
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend(format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

/// What the fake UAE PASS saw and serves: the PDF it was given, whether it hands back another document, how many
/// processes were deleted (a deleted process's document is gone until the next one), and a pause in handing the
/// signed document over (`arrived`, then `go`).
#[derive(Default)]
struct UaePass {
    document: Vec<u8>,
    tamper: bool,
    deleted: usize,
    gone: bool,
    hold: Option<(std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>)>,
}

/// UAE PASS's signing API as docs.uaepass.ae describes it: a client-credentials token, a signer process created
/// with the PDF (multipart `process` and `document`), the signed document's content, the process deleted.
fn uaepass_fake(base: String, state: std::sync::Arc<std::sync::Mutex<UaePass>>) -> axum::Router {
    use axum::response::IntoResponse;
    use axum::routing::{delete, get, post};
    let (s1, s2, s3) = (state.clone(), state.clone(), state);
    axum::Router::new()
        .route(
            "/trustedx-authserver/oauth/main-as/token",
            post(|h: axum::http::HeaderMap, body: String| async move {
                let basic = base64::engine::general_purpose::STANDARD.encode("client:secret-value");
                let ok = h.get("authorization").is_some_and(|v| v == format!("Basic {basic}").as_str())
                    && body.contains("grant_type=client_credentials")
                    && body.contains("scope=urn%3Asafelayer%3Aeidas%3Asign%3Aprocess%3Adocument");
                if ok {
                    axum::Json(json!({ "access_token": "t-1", "token_type": "Bearer", "expires_in": 600 })).into_response()
                } else {
                    StatusCode::UNAUTHORIZED.into_response()
                }
            }),
        )
        .route(
            "/trustedx-resources/esignsp/v2/signer_processes",
            post(move |h: axum::http::HeaderMap, body: axum::body::Bytes| {
                let (state, base) = (s1.clone(), base.clone());
                async move {
                    assert_eq!(h.get("authorization").unwrap(), "Bearer t-1");
                    assert!(h.get("content-type").unwrap().to_str().unwrap().starts_with("multipart/form-data; boundary="));
                    let text = String::from_utf8_lossy(&body);
                    assert!(text.contains("name=\"process\"") && text.contains("urn:safelayer:eidas:processes:document:sign:esigp"));
                    assert!(text.contains("\"finish_callback_url\":\"https://books.test/f/"), "{text}");
                    let start = text.find("%PDF").unwrap();
                    let end = text.rfind("%%EOF\n").unwrap() + 6;
                    let mut s = state.lock().unwrap();
                    (s.document, s.gone) = (body[start..end].to_vec(), false);
                    let out = json!({ "id": "sp_c4eed0a1", "type": "SignerProcess",
                        "tasks": { "pending": [{ "type": "UserBrowserTask", "url": format!("{base}/trustedx-resources/esignsp/v2/ui?signerProcessId=sp_c4eed0a1") }] },
                        "documents": [{ "url": format!("{base}/trustedx-resources/esignsp/v2/documents/dc_1") }] });
                    (StatusCode::CREATED, axum::Json(out))
                }
            }),
        )
        .route(
            "/trustedx-resources/esignsp/v2/documents/dc_1/content",
            get(move |h: axum::http::HeaderMap| {
                let state = s2.clone();
                async move {
                    assert_eq!(h.get("authorization").unwrap(), "Bearer t-1");
                    let hold = state.lock().unwrap().hold.take();
                    if let Some((arrived, go)) = hold {
                        arrived.notify_one();
                        go.notified().await;
                    }
                    let s = state.lock().unwrap();
                    if s.gone {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    // Tampered: another document (a larger page).
                    let other = || String::from_utf8(tiny_pdf()).unwrap().replace("200 200", "300 300").into_bytes();
                    let sent = if s.tamper { other() } else { s.document.clone() };
                    let pdf = common::pades::pades(&sent, "KHALID NASSER", "20261214093000Z");
                    ([("content-type", "application/pdf")], pdf).into_response()
                }
            }),
        )
        .route(
            "/trustedx-resources/esignsp/v2/signer_processes/sp_c4eed0a1",
            delete(move || {
                let state = s3.clone();
                async move {
                    let mut s = state.lock().unwrap();
                    (s.deleted, s.gone) = (s.deleted + 1, true);
                    StatusCode::NO_CONTENT
                }
            }),
        )
}

/// A PDF signed with UAE PASS (docs/COMPLIANCE.md "UAE PASS signatures"): the signer process is created with the
/// document when a member asks; the signer comes back with UAE PASS's status, which only this link's process may
/// carry; a member's next visit fetches the signed PDF, keeps it only when it is the document sent with a signature
/// added, and deletes the process only once that version is stored. Not configured, or not a PDF: refused. Only
/// UAE PASS's hosts (a local one needs the development switch), its secret only with the client it was given for,
/// and saved under the company lock.
#[tokio::test]
async fn uaepass_signs_a_pdf_through_its_signer_process() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let state = std::sync::Arc::new(std::sync::Mutex::new(UaePass::default()));
    let router = uaepass_fake(fake_url.clone(), state.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url.clone());
    cfg.allow_insecure_asp = true; // UAE PASS below is a local stand-in
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Nora", &format!("pass-{run}@falcon.ae"), PW).await;
    let profile = json!({ "legal_name": "Sign LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let at = |p: &str| format!("/api/companies/{cid}/{p}");
    let pdf = tiny_pdf();
    let deed = sid(&ceo
        .ok("POST", &at("files"), Some(json!({ "filename": "deed.pdf", "file": data_url("application/pdf", &pdf) })))
        .await);
    let photo = sid(&ceo
        .ok("POST", &at("files"), Some(json!({ "filename": "photo.png", "file": data_url("image/png", PNG) })))
        .await);
    let mut ask = json!({ "name": "Khalid Nasser", "method": "uaepass" });
    ask["version_id"] = ceo.ok("GET", &at(&format!("files/{deed}")), None).await["version_id"].clone();
    let (status, err) = ceo.call("POST", &at(&format!("files/{deed}/signature")), Some(ask.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_configured")));
    let (status, err) =
        ceo.call("PUT", &at("uaepass/settings"), Some(json!({ "base_url": "https://uaepass.example", "client_id": "client", "client_secret": "secret-value" }))).await;
    assert_eq!(
        (status, err["fields"]["base_url"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "only UAE PASS's hosts"
    );
    ceo.ok(
        "PUT",
        &at("uaepass/settings"),
        Some(json!({ "base_url": fake_url, "client_id": "client", "client_secret": "secret-value" })),
    )
    .await;
    ask["version_id"] = ceo.ok("GET", &at(&format!("files/{photo}")), None).await["version_id"].clone();
    let (status, err) = ceo.call("POST", &at(&format!("files/{photo}/signature")), Some(ask.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("file_type")));

    ask["version_id"] = ceo.ok("GET", &at(&format!("files/{deed}")), None).await["version_id"].clone();
    let sign = ceo.ok("POST", &at(&format!("files/{deed}/signature")), Some(ask.clone())).await;
    assert_eq!(sign["method"], "uaepass");
    assert_eq!(state.lock().unwrap().document, pdf, "UAE PASS got the document itself");
    let sl = link_of(sign["url"].as_str().unwrap());
    let spath = format!("/api/file-links/{}", sl.id);
    let mut visitor = Browser::new(&app);
    let (_, page) = public(&mut visitor, "GET", &spath, &sl.proof, None, None).await;
    let snapshot: Value = serde_json::from_slice(&open(&sl, &format!("files-link:{}", sl.id), &page)).unwrap();
    assert_eq!(
        snapshot["uaepass_url"].as_str(),
        Some(format!("{fake_url}/trustedx-resources/esignsp/v2/ui?signerProcessId=sp_c4eed0a1").as_str())
    );
    let back = |status: &str, process: &str| json!({ "status": status, "signer_process_id": process });
    let uae = format!("{spath}/uaepass");
    let (status, _) = public(&mut visitor, "POST", &uae, &sl.proof, None, Some(back("finished", "sp_other"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another process");
    let (status, _) = public(&mut visitor, "POST", &uae, "AAAA", None, Some(back("finished", "sp_c4eed0a1"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "without the link's key");
    let (_, r) = public(&mut visitor, "POST", &uae, &sl.proof, None, Some(back("canceled", "sp_c4eed0a1"))).await;
    assert_eq!(r["status"], "canceled");
    let (_, r) = public(&mut visitor, "POST", &uae, &sl.proof, None, Some(back("finished", "sp_c4eed0a1"))).await;
    assert_eq!(r["status"], "accepted", "{r}");
    let (status, _) = public(&mut visitor, "POST", &uae, &sl.proof, None, Some(back("finished", "sp_c4eed0a1"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "once");

    // The company key rotates while UAE PASS hands the signed PDF over: nothing is stored with the retired key, and
    // the process stays at UAE PASS for the next visit.
    let (arrived, go) =
        (std::sync::Arc::new(tokio::sync::Notify::new()), std::sync::Arc::new(tokio::sync::Notify::new()));
    state.lock().unwrap().hold = Some((arrived.clone(), go.clone()));
    let (mut member, links) = (ceo.clone(), at("files/links"));
    let visit = tokio::spawn(async move { member.call("GET", &links, None).await.0 });
    tokio::time::timeout(std::time::Duration::from_secs(60), arrived.notified()).await.expect("the visit fetches");
    ceo.ok("POST", &at("rotate-key"), None).await;
    go.notify_one();
    visit.await.unwrap(); // the rest of that visit reads with the retired key too
    assert_eq!(state.lock().unwrap().deleted, 0, "kept at UAE PASS until the signed version is stored");
    assert_eq!(ceo.ok("GET", &at(&format!("files/{deed}")), None).await["versions"], 1);

    ceo.ok("GET", &at("files/links"), None).await; // the next member's visit fetches the signed PDF
    let signed = ceo.ok("GET", &at(&format!("files/{deed}")), None).await;
    let newest = &signed["history"][0];
    assert_eq!(
        (signed["versions"].as_i64(), newest["filename"].as_str()),
        (Some(2), Some("deed (signed by Khalid Nasser with UAE PASS).pdf"))
    );
    let e = &newest["signature"];
    assert_eq!(
        (e["method"].as_str(), e["level"].as_str(), e["environment"].as_str(), e["sha256"].as_str()),
        (Some("uaepass"), Some("qualified"), Some("staging"), Some(crypto::hex(&crypto::sha256(&pdf)).as_str()))
    );
    assert_eq!(
        (e["certificate_name"].as_str(), e["timestamp"].as_str(), e["signer"].as_str()),
        (Some("KHALID NASSER"), Some("2026-12-14T09:30:00Z"), Some("Khalid Nasser")),
        "the name on UAE PASS's certificate and its timestamp, next to the signer as asked"
    );
    let copy = bytes(&ceo, &at(&format!("files/{deed}/content"))).await.1;
    assert!(copy.starts_with(&pdf) && copy.len() > pdf.len(), "the document sent, with the signature added");
    assert_eq!(state.lock().unwrap().deleted, 1, "the process is deleted at UAE PASS");

    // UAE PASS hands back another document (or the one sent, unsigned, after an early `finished`): not kept, the link
    // opens for signing again, and its process stays for the signer to finish.
    state.lock().unwrap().tamper = true;
    ask["version_id"] = ceo.ok("GET", &at(&format!("files/{deed}")), None).await["version_id"].clone();
    let sign = ceo.ok("POST", &at(&format!("files/{deed}/signature")), Some(ask.clone())).await;
    let sl = link_of(sign["url"].as_str().unwrap());
    let uae = format!("/api/file-links/{}/uaepass", sl.id);
    public(&mut visitor, "POST", &uae, &sl.proof, None, Some(back("finished", "sp_c4eed0a1"))).await;
    ceo.ok("GET", &at("files/links"), None).await;
    assert_eq!(ceo.ok("GET", &at(&format!("files/{deed}")), None).await["versions"], 2);
    let reopened: String = sqlx::query_scalar("SELECT status FROM file_links WHERE id = $1")
        .bind(Uuid::parse_str(&sl.id).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!((reopened.as_str(), state.lock().unwrap().deleted), ("open", 1));
    state.lock().unwrap().tamper = false;
    let (_, r) = public(&mut visitor, "POST", &uae, &sl.proof, None, Some(back("finished", "sp_c4eed0a1"))).await;
    assert_eq!(r["status"], "accepted", "{r}");
    ceo.ok("GET", &at("files/links"), None).await;
    assert_eq!(ceo.ok("GET", &at(&format!("files/{deed}")), None).await["versions"], 3);
    assert_eq!(state.lock().unwrap().deleted, 2);

    // Two members' visits at once: one stores it; the other, finding the process gone after that, leaves the link
    // signed and records nothing invalid.
    ask["version_id"] = ceo.ok("GET", &at(&format!("files/{deed}")), None).await["version_id"].clone();
    let sign = ceo.ok("POST", &at(&format!("files/{deed}/signature")), Some(ask.clone())).await;
    let sl = link_of(sign["url"].as_str().unwrap());
    let uae = format!("/api/file-links/{}/uaepass", sl.id);
    public(&mut visitor, "POST", &uae, &sl.proof, None, Some(back("finished", "sp_c4eed0a1"))).await;
    let (arrived, go) =
        (std::sync::Arc::new(tokio::sync::Notify::new()), std::sync::Arc::new(tokio::sync::Notify::new()));
    state.lock().unwrap().hold = Some((arrived.clone(), go.clone()));
    let (mut member, links) = (ceo.clone(), at("files/links"));
    let slow = tokio::spawn(async move { member.call("GET", &links, None).await.0 });
    tokio::time::timeout(std::time::Duration::from_secs(60), arrived.notified()).await.expect("the visit fetches");
    ceo.ok("GET", &at("files/links"), None).await;
    go.notify_one();
    assert_eq!(slow.await.unwrap(), StatusCode::OK);
    let (status, invalid): (String, i64) = sqlx::query_as(
        "SELECT status, (SELECT count(*) FROM audit_log WHERE action = 'file.signature_invalid' \
         AND details->>'link_id' = l.id::text) FROM file_links l WHERE id = $1",
    )
    .bind(Uuid::parse_str(&sl.id).unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((status.as_str(), invalid, state.lock().unwrap().deleted), ("signed", 0, 3));
    assert_eq!(ceo.ok("GET", &at(&format!("files/{deed}")), None).await["versions"], 4);

    // The saved secret stays only with the environment and client it was given for.
    let settings = at("uaepass/settings");
    for other in [
        json!({ "base_url": "https://stg-id.uaepass.ae", "client_id": "client" }),
        json!({ "base_url": fake_url, "client_id": "client-2" }),
    ] {
        let (status, err) = ceo.call("PUT", &settings, Some(other)).await;
        assert_eq!(
            (status, err["fields"]["client_secret"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
            "{err}"
        );
    }
    ceo.ok("PUT", &settings, Some(json!({ "base_url": fake_url, "client_id": "client" }))).await;

    // Saved while a key rotation re-seals the settings: refused once the rotation commits, never sealed with the
    // retired key over the new one.
    let mut held = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM uaepass_settings WHERE company_id = $1::uuid FOR UPDATE")
        .bind(&cid)
        .execute(&mut *held)
        .await
        .unwrap();
    let (mut owner, rotate) = (ceo.clone(), at("rotate-key"));
    let rotation = tokio::spawn(async move { owner.call("POST", &rotate, None).await.0 });
    wait_blocked(&db, 1, "UPDATE uaepass_settings SET data").await;
    let (mut admin, path) = (ceo.clone(), settings.clone());
    let body = json!({ "base_url": fake_url, "client_id": "client", "client_secret": "secret-value" });
    let saving = tokio::spawn(async move { admin.call("PUT", &path, Some(body)).await });
    wait_any_blocked(&db, &["INSERT INTO uaepass_settings", "FROM companies WHERE id = $1 FOR KEY SHARE"]).await;
    held.commit().await.unwrap();
    assert_eq!(rotation.await.unwrap(), StatusCode::OK);
    let (status, err) = saving.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("key_rotated")), "{err}");
    assert_eq!(ceo.ok("GET", &settings, None).await["client_id"], "client", "readable with the new key");
    ceo.ok("POST", &at("rotate-key"), None).await;

    // Without the development switch a local address is not saved, and one saved before is never sent the secret.
    ceo.app = fiscenvo::app(AppState::new(db.clone(), test_config(url)));
    let (status, err) = ceo.call("PUT", &settings, Some(json!({ "base_url": fake_url, "client_id": "client" }))).await;
    assert_eq!((status, err["fields"]["base_url"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    ask["version_id"] = ceo.ok("GET", &at(&format!("files/{deed}")), None).await["version_id"].clone();
    let (status, err) = ceo.call("POST", &at(&format!("files/{deed}/signature")), Some(ask)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_configured")), "{err}");
}

/// An upload into a folder going to the trash at the same time: no file ends up hidden in the trashed folder (and
/// purged with it).
#[tokio::test]
async fn uploads_and_the_trash_take_turns_on_a_folder() {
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
    let email = format!("files-tree-{run}@falcon.ae");
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "bank": { "iban": "AE070331234567890123456" },
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = sid(&ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]);
    let at = |p: &str| format!("/api/companies/{cid}/{p}");
    let folder = |name: &str| json!({ "name": name, "retention_years": 7 });
    let png = data_url("image/png", PNG);

    // The upload has read the tree (the folder is there) and waits on the folder while it goes to the trash, empty.
    let leases = sid(&ceo.ok("POST", &at("files/folders"), Some(folder("Leases"))).await);
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM file_folders WHERE id = $1::uuid FOR UPDATE")
        .bind(&leases)
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut tab, path) = (ceo.clone(), at("files"));
    let body = json!({ "filename": "lease.png", "file": png, "folder_id": leases });
    let uploading = tokio::spawn(async move { tab.call("POST", &path, Some(body)).await });
    common::wait_behind(&db, holder, 1).await;
    sqlx::query("UPDATE file_folders SET deleted_at = now() WHERE id = $1::uuid")
        .bind(&leases)
        .execute(&mut *hold)
        .await
        .unwrap();
    hold.commit().await.unwrap();
    let (status, err) = uploading.await.unwrap();
    assert_eq!((status, err["fields"]["folder_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_found")));
    let hidden: i64 =
        sqlx::query_scalar("SELECT count(*) FROM files WHERE folder_id = $1::uuid AND deleted_at IS NULL")
            .bind(&leases)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(hidden, 0, "no live file in a trashed folder");

    // One already there (left by an older version) keeps the folder from being purged: restoring it brings both back.
    let deeds = sid(&ceo.ok("POST", &at("files/folders"), Some(folder("Deeds"))).await);
    let body = json!({ "filename": "deed.png", "file": png, "folder_id": deeds });
    let deed = sid(&ceo.ok("POST", &at("files"), Some(body)).await);
    sqlx::query("UPDATE file_folders SET deleted_at = now() - interval '31 days' WHERE id = $1::uuid")
        .bind(&deeds)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    ceo.ok("POST", &at(&format!("trash/folder/{deeds}/restore")), None).await;
    assert_eq!(ceo.ok("GET", &at(&format!("files/{deed}")), None).await["name"], "deed.png");
}

/// Two folders moved into each other at the same time: the second move sees the first, no loop no one can open.
#[tokio::test]
async fn folder_moves_take_turns() {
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
    let email = format!("files-tree-{run}@falcon.ae");
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "bank": { "iban": "AE070331234567890123456" },
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = sid(&ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]);
    let at = |p: &str| format!("/api/companies/{cid}/{p}");
    let folder = |name: &str| json!({ "name": name, "retention_years": 7 });

    // Two folders moved into each other at once: both had read the tree before either was saved.
    let a = sid(&ceo.ok("POST", &at("files/folders"), Some(folder("Alpha"))).await);
    let b = sid(&ceo.ok("POST", &at("files/folders"), Some(folder("Beta"))).await);
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM file_folders WHERE id IN ($1::uuid, $2::uuid) FOR UPDATE")
        .bind(&a)
        .bind(&b)
        .execute(&mut *hold)
        .await
        .unwrap();
    let mut moving = Vec::new();
    for (n, (id, name, parent)) in [(&a, "Alpha", &b), (&b, "Beta", &a)].into_iter().enumerate() {
        let (mut tab, path) = (ceo.clone(), at(&format!("files/folders/{id}")));
        let body = json!({ "name": name, "retention_years": 7, "parent_id": parent });
        moving.push(tokio::spawn(async move { tab.call("PUT", &path, Some(body)).await }));
        common::wait_behind(&db, holder, n as i64 + 1).await;
    }
    hold.commit().await.unwrap();
    let mut statuses = Vec::new();
    for m in moving {
        statuses.push(m.await.unwrap().0);
    }
    assert_eq!(statuses, [StatusCode::OK, StatusCode::UNPROCESSABLE_ENTITY], "the second move sees the first");
    let shown = names(&ceo.ok("GET", &at("files/folders"), None).await);
    assert!(shown.contains(&"Alpha".to_string()) && shown.contains(&"Beta".to_string()), "{shown:?}");
}

/// The assistant links a file while a colleague renames it: both the new name and the link stay.
#[tokio::test]
async fn an_assistants_link_keeps_a_colleagues_rename() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("link-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                          "legal_id_authority": "DET", "vat_registered": false, "address": address });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", sid(&made["company"]));
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Maryam", "address": address })),
        )
        .await;
    let file = json!({ "filename": "scan.png", "file": data_url("image/png", PNG) });
    let file = sid(&ceo.ok("POST", &format!("{base}/files"), Some(file)).await);
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = json!({ "name": "Assistant", "scope": "write", "expires_days": 30 });
    let token = ceo.ok("POST", &format!("{base}/tokens"), Some(token)).await["token"].as_str().unwrap().to_string();

    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM files WHERE id = $1::uuid FOR UPDATE")
        .bind(&file)
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let path = format!("{base}/files/{file}");
    let mut colleague = ceo.clone();
    let link = json!({ "file_id": file, "kind": "customer", "record_id": customer["id"] });
    let (renamed, linked, ()) = tokio::join!(
        colleague.call("PUT", &path, Some(json!({ "name": "Passport of Maryam" }))),
        async {
            common::wait_behind(&db, holder, 1).await;
            mcp(&app, &token, "link_document", link).await
        },
        async {
            common::wait_behind(&db, holder, 2).await;
            hold.commit().await.unwrap();
        }
    );
    assert_eq!(renamed.0, StatusCode::OK, "{}", renamed.1);
    assert!(linked.contains("\"ok\":true"), "{linked}");
    let now = ceo.ok("GET", &path, None).await;
    assert_eq!((now["name"].as_str(), &now["links"][0]["id"]), (Some("Passport of Maryam"), &customer["id"]), "{now}");
}

/// The assistant's link is added to the file as it is when it is written: two at once never pass the limit of 20, and a
/// file moved out of the member's reach or deleted since it was read gets none.
#[tokio::test]
async fn an_assistants_link_keeps_to_the_limit_and_the_folders() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let mut ceo = Browser::new(&app);
    let owner = format!("limit-{}@falcon.ae", Uuid::new_v4());
    ceo.register("Aisha", &owner, PW).await;
    verify_email(&mut ceo, &inbox, &owner).await;
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                          "legal_id_authority": "DET", "vat_registered": false, "address": address });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let cid = sid(&made["company"]);
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    // An admin who does not reach payroll, and his assistant.
    let email = format!("limit-admin-{}@falcon.ae", Uuid::new_v4());
    let invite = json!({ "email": email, "role": "admin" });
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(invite)).await;
    let mut omar = Browser::new(&app);
    omar.register("Omar", &email, PW).await;
    verify_email(&mut omar, &inbox, &email).await;
    omar.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let id = omar.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let access = json!({ "access": { "payroll": "none" } });
    ceo.ok("PUT", &format!("{base}/members/{id}/access"), Some(access)).await;
    let token = json!({ "name": "Assistant", "scope": "write", "expires_days": 30 });
    let token = omar.ok("POST", &format!("{base}/tokens"), Some(token)).await["token"].as_str().unwrap().to_string();
    let mut customers = Vec::new();
    for n in 0..21 {
        let c = json!({ "kind": "individual", "name": format!("Customer {n}"), "address": address });
        customers.push(ceo.ok("POST", &format!("{base}/customers"), Some(c)).await["id"].clone());
    }
    let upload = async |b: &mut Browser, links: &[Value]| {
        let links: Vec<Value> = links.iter().map(|id| json!({ "kind": "customer", "id": id })).collect();
        let body = json!({ "filename": "scan.png", "file": data_url("image/png", PNG), "links": links });
        sid(&b.ok("POST", &format!("{base}/files"), Some(body)).await)
    };
    let link = async |file: &str, customer: &Value| {
        let args = json!({ "file_id": file, "kind": "customer", "record_id": customer });
        let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": { "name": "link_document", "arguments": args } });
        bearer(&app, &token, "POST", "/mcp", rpc).await.1.to_string()
    };
    let reader = ceo.clone();
    let links = async |file: &str| -> usize {
        let sql = "UPDATE files SET deleted_at = NULL, folder_id = NULL WHERE id = $1::uuid";
        sqlx::query(sql).bind(file).execute(&db).await.unwrap();
        reader.clone().ok("GET", &format!("{base}/files/{file}"), None).await["links"].as_array().unwrap().len()
    };

    // Both checked at 19 links, the last two wait for the file together.
    let full = upload(&mut ceo, &customers[..19]).await;
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM files WHERE id = $1::uuid FOR UPDATE")
        .bind(&full)
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let (a, b, ()) = tokio::join!(link(&full, &customers[19]), link(&full, &customers[20]), async {
        common::wait_behind(&db, holder, 2).await;
        hold.commit().await.unwrap();
    });
    let added = [&a, &b].iter().filter(|r| r.contains("linked_to")).count();
    assert_eq!((added, links(&full).await), (1, 20), "{a} {b}");

    let pay = json!({ "name": "Pay disputes", "area": "payroll" });
    let pay = sid(&ceo.ok("POST", &format!("{base}/files/folders"), Some(pay)).await);
    for change in ["folder_id = $2::uuid", "deleted_at = now(), folder_id = nullif($2::uuid, $2::uuid)"] {
        let file = upload(&mut ceo, &[]).await;
        // The folder tree's lock, as a move or a deletion holds it (`files::lock_hierarchy`).
        let mut hold = db.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("tax-archive:{cid}"))
            .execute(&mut *hold)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
        let (answer, ()) = tokio::join!(link(&file, &customers[0]), async {
            common::wait_behind(&db, holder, 1).await;
            sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE files SET {change} WHERE id = $1::uuid")))
                .bind(&file)
                .bind(&pay)
                .execute(&mut *hold)
                .await
                .unwrap();
            hold.commit().await.unwrap();
        });
        assert!(!answer.contains("linked_to"), "{answer}");
        assert_eq!(links(&file).await, 0, "{change}");
    }
}

/// Ann accepts the agreement she was sent after its price was corrected: her signed copy stays with the version it signs,
/// under the current file. Two signers of one version get a copy each; ending the open requests closes their links.
#[tokio::test]
async fn a_signature_on_a_replaced_version_never_becomes_the_file() {
    let Some((db, mut owner, base)) = file_store().await else { return };
    let (first, mut second) = (tiny_pdf(), tiny_pdf());
    second.extend(b"% price corrected\n");
    let pdf = |name: &str, bytes: &[u8]| json!({ "filename": name, "file": data_url("application/pdf", bytes) });
    let links = format!("{base}/links");
    let ask = async |b: &mut Browser, file: &Value, name: &str| {
        let path = format!("{base}/{}", sid(file));
        let version = b.ok("GET", &path, None).await["version_id"].clone();
        let body = json!({ "version_id": version, "name": name, "send": false });
        link_of(b.ok("POST", &format!("{path}/signature"), Some(body)).await["url"].as_str().unwrap())
    };
    let accept = async |b: &Browser, l: &Link, name: &str, read: &[u8]| {
        let answer = json!({ "typed_name": name, "accepted": true, "sha256": crypto::hex(&crypto::sha256(read)) });
        let body = seal(l, &format!("files-link-answer:{}", l.id), answer.to_string().as_bytes());
        let path = format!("/api/file-links/{}/accept", l.id);
        public(&mut Browser::new(&b.app), "POST", &path, &l.proof, None, Some(body)).await.0
    };
    let history = |f: &Value| -> Vec<String> {
        f["history"].as_array().unwrap().iter().map(|v| v["filename"].as_str().unwrap().to_string()).collect()
    };

    let file = owner.ok("POST", &base, Some(pdf("agreement.pdf", &first))).await;
    let path = format!("{base}/{}", sid(&file));
    let ann = ask(&mut owner, &file, "Ann").await;
    owner.ok("POST", &format!("{path}/versions"), Some(pdf("agreement v2.pdf", &second))).await;
    assert_eq!(accept(&owner, &ann, "Ann Buyer", &first).await, StatusCode::OK);
    owner.ok("GET", &links, None).await;
    let f = owner.ok("GET", &path, None).await;
    assert_eq!(history(&f), ["agreement v2.pdf", "agreement (signed by Ann).pdf", "agreement.pdf"]);
    assert_eq!(f["history"][1]["signature"]["version_id"], f["history"][2]["id"], "it names the version it signs");
    assert_eq!(bytes(&owner, &format!("{path}/content")).await.1, second, "the file is still the corrected one");

    // Bob is asked about the corrected text; a third version ends his request.
    let bob = ask(&mut owner, &file, "Bob").await;
    let mut third = pdf("agreement v3.pdf", &first);
    third["end_signatures"] = json!(true);
    let f = owner.ok("POST", &format!("{path}/versions"), Some(third)).await;
    let asked = f["public_links"].as_array().unwrap().iter().find(|l| l["recipient"] == "Bob").unwrap();
    assert_eq!(asked["revoked"], true);
    assert_eq!(accept(&owner, &bob, "Bob", &second).await, StatusCode::GONE);

    // Two signers of the version that is still the current one.
    let nda = owner.ok("POST", &base, Some(pdf("nda.pdf", &first))).await;
    let (one, two) = (ask(&mut owner, &nda, "One").await, ask(&mut owner, &nda, "Two").await);
    for (l, name) in [(&one, "One"), (&two, "Two")] {
        assert_eq!(accept(&owner, l, name, &first).await, StatusCode::OK);
        owner.ok("GET", &links, None).await;
    }
    let f = owner.ok("GET", &format!("{base}/{}", sid(&nda)), None).await;
    assert_eq!(history(&f), ["nda (signed by Two).pdf", "nda (signed by One).pdf", "nda.pdf"]);

    // Both versions of a lease are six years old and kept for five; the first is signed today: kept five more years, also
    // in a company restored from its backup, where the signature link is not.
    let years = json!({ "name": "Leases", "retention_years": 5 });
    let folder = sid(&owner.ok("POST", &format!("{base}/folders"), Some(years)).await);
    let mut lease = pdf("lease.pdf", &first);
    lease["folder_id"] = json!(folder);
    let lease = owner.ok("POST", &base, Some(lease)).await;
    let path = format!("{base}/{}", sid(&lease));
    let ann = ask(&mut owner, &lease, "Ann").await;
    owner.ok("POST", &format!("{path}/versions"), Some(pdf("lease v2.pdf", &second))).await;
    for old in [
        "UPDATE files SET created_at = created_at - interval '6 years' WHERE id = $1::uuid",
        "UPDATE file_versions SET created_at = created_at - interval '6 years' WHERE file_id = $1::uuid",
    ] {
        sqlx::query(old).bind(sid(&lease)).execute(&db).await.unwrap();
    }
    assert_eq!(accept(&owner, &ann, "Ann", &first).await, StatusCode::OK);
    owner.ok("GET", &links, None).await;
    let until = json!(format!("{}-12-31", fiscenvo::invoices::today().year() + 5));
    let f = owner.ok("GET", &path, None).await;
    assert_eq!((history(&f)[0].as_str(), &f["keep_until"]), ("lease v2.pdf", &until));
    let profile = json!({ "legal_name": "Falcon Copy LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2",
        "legal_id_authority": "DET", "vat_registered": false,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let copy = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let copy = format!("/api/companies/{}", sid(&copy["company"]));
    common::backup_into(&mut owner, base.trim_end_matches("/files"), &copy, PW).await;
    let restored = owner.ok("GET", &format!("{copy}/files"), None).await;
    let list = restored.as_array().or(restored["files"].as_array()).unwrap();
    let lease = list.iter().find(|f| f["name"] == "lease.pdf").unwrap();
    assert_eq!(lease["keep_until"], until, "{lease}");
}

/// The file is replaced while a signature request on it is being made: the text somebody read is asked for no more.
#[tokio::test]
async fn a_request_overtaken_by_a_new_version_is_refused() {
    let Some((db, mut owner, base)) = file_store().await else { return };
    let deed = json!({ "filename": "deed.pdf", "file": data_url("application/pdf", &tiny_pdf()) });
    let deed = owner.ok("POST", &base, Some(deed)).await;
    let path = format!("{base}/{}", sid(&deed));
    let ask = json!({ "version_id": deed["version_id"], "name": "Ann", "send": false });
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("tax-archive:{}", base.split('/').nth(3).unwrap()))
        .execute(&mut *hold)
        .await
        .unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    let request = format!("{path}/signature");
    let ((status, e), ()) = tokio::join!(owner.call("POST", &request, Some(ask)), async {
        common::wait_behind(&db, holder, 1).await;
        sqlx::query(
            "INSERT INTO file_versions (id, file_id, company_id, mime, size, file_enc, data, created_at) \
             SELECT gen_random_uuid(), file_id, company_id, mime, size, file_enc, data, now() + interval '1 second' \
             FROM file_versions WHERE file_id = $1::uuid",
        )
        .bind(sid(&deed))
        .execute(&mut *hold)
        .await
        .unwrap();
        hold.commit().await.unwrap();
    });
    assert_eq!((status, e["error"].as_str()), (StatusCode::CONFLICT, Some("version_changed")), "{e}");
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM file_links WHERE file_id = $1::uuid")
        .bind(sid(&deed))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(open, 0);
}

/// Two people open one receipt of AED 100 and both make a purchase of it: there is one document in the inbox and one
/// purchase, also after the document was in the trash. A new version of the file is another receipt.
#[tokio::test]
async fn a_version_of_a_file_becomes_one_purchase() {
    let Some((db, mut b, files)) = file_store().await else { return };
    let base = files.trim_end_matches("/files").to_string();
    let at = |path: &str| format!("{base}/{path}");
    let png = json!({ "filename": "oasis.png", "file": data_url("image/png", PNG) });
    let file = sid(&b.ok("POST", &at("files"), Some(png.clone())).await);
    let ask = at(&format!("files/{file}/expense"));
    let mut other = b.clone();
    let (one, two) = tokio::join!(b.call("POST", &ask, None), other.call("POST", &ask, None));
    assert_eq!((one.0, two.0), (StatusCode::OK, StatusCode::OK), "{} / {}", one.1, two.1);
    let doc = sid(&one.1);
    assert_eq!(sid(&two.1), doc, "both have the same document");

    let bought = json!({ "expense": { "date": fiscenvo::invoices::today().to_string(), "supplier_name": "Oasis",
        "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "0",
        "treatment": "exempt", "payment_method": "cash" } });
    let convert = at(&format!("documents/{doc}/convert"));
    let (one, two) = tokio::join!(
        b.call("POST", &convert, Some(bought.clone())),
        other.call("POST", &convert, Some(bought.clone()))
    );
    let mut outcomes = [one.0, two.0];
    outcomes.sort();
    assert_eq!(outcomes, [StatusCode::OK, StatusCode::CONFLICT], "{} / {}", one.1, two.1);
    let all = b.ok("GET", &at("expenses"), None).await;
    let all = all.as_array().unwrap();
    let spent = |e: &Value| e["net_amount"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    assert_eq!(all.iter().map(spent).collect::<Vec<_>>(), [rust_decimal::Decimal::from(100)], "{all:?}");
    // Asked again, the purchase is shown.
    let again = b.ok("POST", &ask, None).await;
    assert_eq!(
        (sid(&again), &again["status"], &again["expense_id"]),
        (doc.clone(), &json!("converted"), &all[0]["id"])
    );
    b.ok("DELETE", &at(&format!("documents/{doc}")), None).await;
    let again = b.ok("POST", &ask, None).await;
    assert_eq!((sid(&again), &again["expense_id"]), (doc.clone(), &all[0]["id"]));
    b.ok("GET", &at(&format!("documents/{doc}")), None).await;

    let next = b.ok("POST", &at(&format!("files/{file}/versions")), Some(png)).await;
    assert_eq!(next["versions"], 2, "{next}");
    let new = b.ok("POST", &ask, None).await;
    assert_ne!(sid(&new), doc);
    assert_eq!((new["status"].as_str(), &new["expense_id"]), (Some("new"), &Value::Null));
    let documents: i64 = sqlx::query_scalar("SELECT count(*) FROM documents WHERE company_id = $1")
        .bind(base.rsplit('/').next().unwrap().parse::<Uuid>().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(documents, 2);
}
