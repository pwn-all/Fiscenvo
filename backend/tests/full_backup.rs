//! Full backup (docs/BACKUP.md): a company with data in every module and its files is exported into several
//! encrypted zip parts and restored into a new company; every table, the trial balance, the VAT return and
//! the files must come back identical. Refusals: wrong password, a missing part, an altered entry, an
//! altered manifest, a company in use. And the guard that keeps the backup complete as the schema grows.
//! `DATABASE_URL_TEST=postgres://… cargo test --test full_backup` (skipped when unset).

mod common;

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::PathBuf;

use axum::http::StatusCode;
use base64::Engine;
use common::*;
use fiscenvo::backup::archive::{self, PartsReader};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use uuid::Uuid;

const PW: &str = "correct horse battery staple";
const ZIP_PW: &str = "Tawny owl over the harbour 2026";
const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
const CSV: &str = "Gulf Trust Bank Account Statement\nAccount;AE070331234567890123456\n\n\
Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
05/12/2026;\"TT FROM OASIS RETAIL INV-00001\";R1;;1,050.00;2,050.00\n\
06/12/2026;DEWA ELECTRICITY;R2;1,050.00;;1,000.00\n\
07/12/2026;SALIK TOPUP;R3;100.00;;900.00\n";

fn profile(name: &str) -> Value {
    json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1234567", "legal_id_authority": "Dubai DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "Sheikh Zayed Road", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    })
}

/// A PDF data URL of `n` pseudo-random (incompressible) bytes, so the export spans several parts.
fn pdf(n: usize, seed: u64) -> String {
    let mut x = seed | 1;
    let mut bytes = b"%PDF-1.4\n".to_vec();
    bytes.extend((0..n).map(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    }));
    format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

async fn bytes(b: &Browser, path: &str) -> (StatusCode, Vec<u8>) {
    let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("GET", path, "", true)).await.unwrap();
    let status = res.status();
    (status, axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec())
}

/// Polls a backup job until it stops running.
async fn wait(b: &mut Browser, base: &str, id: &str) -> Value {
    for _ in 0..600 {
        let j = b.ok("GET", &format!("{base}/backup/jobs/{id}"), None).await;
        if !["running", "checking", "restoring"].contains(&j["status"].as_str().unwrap()) {
            return j;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("backup job {id} did not finish");
}

/// Exports and downloads every part; returns `(name, bytes)` per part.
async fn export(b: &mut Browser, base: &str, part_mb: u64) -> Vec<(String, Vec<u8>)> {
    let job = b
        .ok(
            "POST",
            &format!("{base}/backup/export"),
            Some(json!({ "password": PW, "zip_password": ZIP_PW, "part_size_mb": part_mb })),
        )
        .await;
    let id = job["id"].as_str().unwrap().to_string();
    let done = wait(b, base, &id).await;
    assert_eq!(done["status"], "ready", "{done}");
    let mut out = Vec::new();
    for p in done["info"]["parts"].as_array().unwrap() {
        let (status, body) = bytes(b, &format!("{base}/backup/jobs/{id}/parts/{}", p["n"])).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.len() as u64, p["size"].as_u64().unwrap());
        let received = format!("{base}/backup/jobs/{id}/parts/{}/received", p["n"]);
        b.ok("POST", &received, Some(json!({ "size": body.len() }))).await;
        out.push((p["name"].as_str().unwrap().to_string(), body));
    }
    // Parts said to be here are gone from the server.
    let (status, _) = bytes(b, &format!("{base}/backup/jobs/{id}/parts/1")).await;
    assert_eq!(status, StatusCode::GONE);
    let after = b.ok("GET", &format!("{base}/backup/jobs/{id}"), None).await;
    assert!(after["info"]["parts"].as_array().unwrap().iter().all(|p| p["downloaded"] == true), "{after}");
    out
}

/// Starts a restore and uploads `parts` (in 3 chunks each); returns the job id.
async fn upload(b: &mut Browser, base: &str, parts: &[Vec<u8>]) -> String {
    let job = b.ok("POST", &format!("{base}/backup/restore"), None).await;
    let id = job["id"].as_str().unwrap().to_string();
    for (i, part) in parts.iter().enumerate() {
        let size = part.len().div_ceil(3).max(1);
        for (seq, chunk) in part.chunks(size).enumerate() {
            let data = base64::engine::general_purpose::STANDARD.encode(chunk);
            b.ok(
                "POST",
                &format!("{base}/backup/jobs/{id}/chunks"),
                Some(json!({ "file": i + 1, "seq": seq, "data": data })),
            )
            .await;
        }
    }
    id
}

/// Uploads `parts` (any order) and runs the check or the restore.
async fn restore(b: &mut Browser, base: &str, parts: &[Vec<u8>], password: &str, apply: bool) -> Value {
    let id = upload(b, base, parts).await;
    let run = |dry: bool| json!({ "password": password, "dry_run": dry });
    b.ok("POST", &format!("{base}/backup/jobs/{id}/run"), Some(run(true))).await;
    let checked = wait(b, base, &id).await;
    if !apply || checked["status"] != "checked" {
        return checked;
    }
    b.ok("POST", &format!("{base}/backup/jobs/{id}/run"), Some(run(false))).await;
    wait(b, base, &id).await
}

/// The same request twice at once (a double click): both answers, the successful one first.
async fn twice(b: &Browser, path: &str, body: Value) -> Vec<(StatusCode, Value)> {
    let send = || async {
        let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("POST", path, &body.to_string(), true)).await;
        let res = res.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    };
    let (x, y) = tokio::join!(send(), send());
    let mut out = vec![x, y];
    out.sort_by_key(|(status, _)| *status);
    out
}

/// The name of the first entry of the backup under `prefix`.
fn entry(parts: &[Vec<u8>], prefix: &str) -> String {
    let (dir, paths) = scratch(parts);
    let m = PartsReader::open(&paths, ZIP_PW).unwrap().manifest;
    std::fs::remove_dir_all(dir).unwrap();
    m.entries.into_iter().find(|e| e.name.starts_with(prefix)).unwrap().name
}

fn scratch(parts: &[Vec<u8>]) -> (PathBuf, Vec<PathBuf>) {
    let dir = std::env::temp_dir().join(format!("fiscenvo-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let path = dir.join(format!("{i}.zip"));
            std::fs::write(&path, p).unwrap();
            path
        })
        .collect();
    (dir, paths)
}

/// Every table of a backup with ids replaced by their table and position, and files by their SHA-256:
/// two backups of the same data compare equal whatever ids each company gave its records.
fn canonical(parts: &[Vec<u8>]) -> BTreeMap<String, Vec<String>> {
    let (dir, paths) = scratch(parts);
    let mut r = PartsReader::open(&paths, ZIP_PW).unwrap();
    let m = r.manifest.clone();
    let mut tables: BTreeMap<String, Vec<serde_json::Map<String, Value>>> = BTreeMap::new();
    let mut names: Vec<&archive::Entry> = m.entries.iter().filter(|e| e.name.starts_with("data/")).collect();
    names.sort_by(|a, b| a.name.cmp(&b.name));
    for e in names {
        let table = e.name.split('/').nth(1).unwrap().to_string();
        for line in r.read(&e.name).unwrap().split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            tables.entry(table.clone()).or_default().push(serde_json::from_slice(line).unwrap());
        }
    }
    let mut labels: HashMap<String, String> = HashMap::from([(m.company_id.to_string(), "company".to_string())]);
    for (t, rows) in &tables {
        for (i, row) in rows.iter().enumerate() {
            if let Some(id) = row.get("id").and_then(Value::as_str) {
                labels.insert(id.to_string(), format!("{t}#{i}"));
            }
        }
    }
    fn walk(v: &mut Value, labels: &HashMap<String, String>, r: &mut PartsReader) {
        match v {
            Value::String(s) => {
                if let Some(l) = labels.get(s.as_str()) {
                    *s = l.clone();
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, labels, r)),
            Value::Object(o) => {
                if let Some(Value::String(f)) = o.get("file") {
                    let sha = archive::sha256_hex(&r.read(f).unwrap());
                    *v = json!({ "file_sha256": sha });
                    return;
                }
                *o = std::mem::take(o).into_iter().map(|(k, v)| (labels.get(&k).cloned().unwrap_or(k), v)).collect();
                o.values_mut().for_each(|x| walk(x, labels, r));
            }
            _ => {}
        }
    }
    let mut out = BTreeMap::new();
    for (t, rows) in tables {
        let mut list: Vec<String> = rows
            .into_iter()
            .map(|row| {
                let mut v = Value::Object(row);
                walk(&mut v, &labels, &mut r);
                v.to_string()
            })
            .collect();
        list.sort();
        out.insert(t, list);
    }
    std::fs::remove_dir_all(dir).unwrap();
    out
}

/// A copy of `part` with entry `name` replaced (`None`: the manifest's body edited, its HMAC kept).
fn forge(part: &[u8], name: &str, data: Option<&[u8]>) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(part.to_vec())).unwrap();
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::FileOptions::<'_, '_, ()>::default().with_aes_encryption(zip::AesMode::Aes256, ZIP_PW);
    for i in 0..zip.len() {
        let entry_name = zip.by_index_raw(i).unwrap().name().unwrap().to_string();
        let mut body = Vec::new();
        zip.by_name_decrypt(&entry_name, ZIP_PW.as_bytes()).unwrap().read_to_end(&mut body).unwrap();
        if entry_name == name {
            body = match data {
                Some(d) => d.to_vec(),
                None => String::from_utf8(body).unwrap().replacen("\"files\":", "\"files\":1", 1).into_bytes(),
            };
        }
        out.start_file(entry_name, opts).unwrap();
        out.write_all(&body).unwrap();
    }
    out.finish().unwrap().into_inner()
}

/// Every part rewritten with `edit` applied to entry `name` (added to the first part when the backup has none)
/// and the manifest updated and signed again with the password: an edit by someone who knows the password
/// passes the integrity checks.
fn resign(parts: &[Vec<u8>], name: &str, edit: impl Fn(Vec<u8>) -> Vec<u8>) -> Vec<Vec<u8>> {
    resign_without(parts, name, edit, None)
}

/// `resign` of a backup made before `table` existed: its manifest does not list it.
fn resign_without(
    parts: &[Vec<u8>],
    name: &str,
    edit: impl Fn(Vec<u8>) -> Vec<u8>,
    table: Option<&str>,
) -> Vec<Vec<u8>> {
    let (dir, paths) = scratch(parts);
    let mut r = PartsReader::open(&paths, ZIP_PW).unwrap();
    let mut m = r.manifest.clone();
    if let Some(table) = table {
        m.tables.remove(table).expect("a table of the backup");
        m.entries.retain(|e| !e.name.starts_with(&format!("data/{table}/")));
    }
    let added = !m.entries.iter().any(|e| e.name == name);
    if added {
        m.entries.push(archive::Entry { name: name.into(), part: 1, size: 0, sha256: String::new() });
    }
    let mut contents = Vec::new();
    for e in m.entries.iter_mut() {
        let mut body = if added && e.name == name { Vec::new() } else { r.read(&e.name).unwrap() };
        if e.name == name {
            body = edit(body);
            (e.size, e.sha256) = (body.len() as u64, archive::sha256_hex(&body));
        }
        contents.push((e.part, e.name.clone(), body));
    }
    let signed = archive::sign(&m, ZIP_PW).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let opts = zip::write::FileOptions::<'_, '_, ()>::default().with_aes_encryption(zip::AesMode::Aes256, ZIP_PW);
    (1..=m.parts)
        .map(|p| {
            let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for (_, n, body) in contents.iter().filter(|(part, ..)| *part == p) {
                out.start_file(n.as_str(), opts).unwrap();
                out.write_all(body).unwrap();
            }
            out.start_file(archive::MANIFEST, opts).unwrap();
            out.write_all(&signed).unwrap();
            out.finish().unwrap().into_inner()
        })
        .collect()
}

async fn backup_owner() -> Option<(sqlx::PgPool, Browser)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut b = Browser::new(&app(AppState::new(db.clone(), test_config(url))));
    b.register("Owner", &format!("restore-{}@falcon.ae", Uuid::new_v4()), PW).await;
    Some((db, b))
}

async fn new_company(b: &mut Browser, name: &str) -> String {
    let c = b.ok("POST", "/api/companies", Some(json!({"profile":profile(name)}))).await;
    format!("/api/companies/{}", c["company"]["id"].as_str().unwrap())
}

async fn sample_backup(b: &mut Browser) -> Vec<Vec<u8>> {
    let base = new_company(b, "Falcon Trading LLC").await;
    b.ok("GET", &format!("{base}/stock/locations"), None).await;
    export(b, &base, 1).await.into_iter().map(|(_, b)| b).collect()
}

#[tokio::test]
async fn register_retention_survives_a_restore() {
    let Some((_, mut owner)) = backup_owner().await else { return };
    let base = new_company(&mut owner, "Oasis LLC").await;
    let policy = json!({"jurisdiction":"mainland","dissolved_on":"2025-12-31","retention_days":3000});
    owner.ok("PUT", &format!("{base}/registers/settings"), Some(policy.clone())).await;
    let parts: Vec<_> = export(&mut owner, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let target = new_company(&mut owner, "Restored Oasis LLC").await;
    let done = restore(&mut owner, &target, &parts, ZIP_PW, true).await;
    assert_eq!(done["status"], "restored");
    assert_eq!(owner.ok("GET", &format!("{target}/registers/settings"), None).await, policy);
}

#[tokio::test]
async fn restore_excludes_postings_and_invalidates_old_period_checks() {
    let Some((db, mut ceo)) = backup_owner().await else { return };
    let parts = sample_backup(&mut ceo).await;
    let target = new_company(&mut ceo, "Falcon Restored LLC").await;
    ceo.ok("GET", &format!("{target}/stock/locations"), None).await;
    // Pause just after the empty check. The company row must exclude a posting
    // (FOR KEY SHARE), even if no invoice sequence or close date changes.
    let dest: Uuid = target.rsplit('/').next().unwrap().parse().unwrap();
    let seq = "SELECT filed_seq FROM companies WHERE id=$1";
    let before: i64 = sqlx::query_scalar(seq).bind(dest).fetch_one(&db).await.unwrap();
    let mut pause = db.begin().await.unwrap();
    sqlx::query("SELECT id FROM stock_locations WHERE company_id=$1 FOR UPDATE")
        .bind(dest)
        .fetch_one(&mut *pause)
        .await
        .unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *pause).await.unwrap();
    let probe = db.clone();
    let posting = tokio::spawn(async move {
        wait_behind(&probe, holder, 1).await;
        let result =
            sqlx::query("SELECT id FROM companies WHERE id=$1 FOR KEY SHARE NOWAIT").bind(dest).fetch_one(&probe).await;
        pause.commit().await.unwrap();
        matches!(result, Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("55P03"))
    });
    let done = restore(&mut ceo, &target, &parts, ZIP_PW, true).await;
    assert_eq!(done["status"], "restored", "{done}");
    let after: i64 = sqlx::query_scalar(seq).bind(dest).fetch_one(&db).await.unwrap();
    assert_eq!(
        (posting.await.unwrap(), after),
        (true, before + 1),
        "exclude new postings and invalidate earlier period checks"
    );
}

#[tokio::test]
async fn restore_keeps_configured_warehouses() {
    let Some((_, mut ceo)) = backup_owner().await else { return };
    let parts = sample_backup(&mut ceo).await;
    for (name, edit_main) in [("Gulf Warehousing", false), ("Gulf Retail", true)] {
        let dest = new_company(&mut ceo, name).await;
        let path = format!("{dest}/stock/locations");
        let main = ceo.ok("GET", &path, None).await["default_location_id"].as_str().unwrap().to_string();
        let overview = format!("{dest}/backup");
        assert_eq!(ceo.ok("GET", &overview, None).await["empty"], true);
        let warehouse = json!({"name":"Deira", "code":"DR"});
        if edit_main {
            ceo.ok("PUT", &format!("{path}/{main}"), Some(warehouse)).await;
        } else {
            ceo.ok("POST", &path, Some(warehouse)).await;
        }
        assert_eq!(ceo.ok("GET", &overview, None).await["empty"], false, "configured location");
        let job = restore(&mut ceo, &dest, &parts, ZIP_PW, false).await;
        let run = format!("{dest}/backup/jobs/{}/run", job["id"].as_str().unwrap());
        let (status, err) = ceo.call("POST", &run, Some(json!({"password":ZIP_PW,"dry_run":false}))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("company_not_empty")));
        let locations = ceo.ok("GET", &path, None).await;
        assert!(locations["locations"].as_array().unwrap().iter().any(|l| l["name"] == "Deira"));
    }
}

#[tokio::test]
async fn full_backup_round_trip() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();

    // --- The backup accounts for every table and company column of the schema -------------------------
    let problems = fiscenvo::backup::tables::coverage_problems(&db).await.unwrap();
    assert!(problems.is_empty(), "{problems:#?}");

    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true; // the e-invoicing provider below is a local stand-in
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("backup-{run}@falcon.ae"), PW).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon Trading LLC") }))).await["company"]
        ["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].clone();

    // --- A company with data in every module -----------------------------------------------------------
    let put = |path: &str| format!("{base}/{path}");
    ceo.ok("PUT", &put("logo"), Some(json!({ "logo": PNG }))).await;
    ceo.ok(
        "PUT",
        &put("tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    ceo.ok("PUT", &put("ct-profile"), Some(json!({ "qualifying_free_zone": true }))).await;
    let oasis = ceo
        .ok(
            "POST",
            &put("customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .clone();
    let paper = ceo
        .ok(
            "POST",
            &put("items"),
            Some(json!({ "name": "Paper A4", "sku": "PA4", "item_type": "G", "unit_code": "H87", "price": "25",
                         "hs_code": "480256", "cost": "10", "track_stock": true, "tax_category": "S" })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok(
        "POST",
        &put(&format!("items/{paper}/movements")),
        Some(json!({ "kind": "opening", "date": "2026-10-01", "quantity": "100", "unit_cost": "10" })),
    )
    .await;
    ceo.ok("POST", &put("stock/locations"), Some(json!({ "name": "Dubai Mall shop", "code": "DXB" }))).await;

    let line = json!([{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }]);
    let invoice = json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2026-12-01", "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000", "lines": line });
    let draft = ceo.ok("POST", &put("invoices"), Some(invoice.clone())).await;
    let inv1 = draft["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &put(&format!("invoices/{inv1}/issue")), None).await;
    // Its e-invoice, handed to a provider (a local stand-in) and kept byte for byte (docs/E-INVOICING.md "Records").
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let asp = format!("http://{}", listener.local_addr().unwrap());
    let stand_in = axum::Router::new().route(
        "/documents",
        axum::routing::post(|| async { axum::Json(json!({ "id": "ASP-1", "status": "accepted" })) }),
    );
    tokio::spawn(async move { axum::serve(listener, stand_in).await.unwrap() });
    ceo.ok("PUT", &put("einvoicing"), Some(json!({ "provider": "http", "endpoint_url": asp }))).await;
    ceo.ok("POST", &put(&format!("invoices/{inv1}/submit")), None).await;
    let sent_xml = bytes(&ceo, &put(&format!("invoices/{inv1}/xml"))).await.1;
    let draft2 = ceo.ok("POST", &put("invoices"), Some(invoice.clone())).await;
    let inv2 = draft2["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &put(&format!("invoices/{inv2}/issue")), None).await;
    let cn = ceo.ok("POST", &put(&format!("invoices/{inv2}/credit-note")), None).await;
    ceo.ok("POST", &put(&format!("invoices/{}/issue", cn["id"].as_str().unwrap())), None).await;
    ceo.ok(
        "POST",
        &put(&format!("invoices/{inv1}/payments")),
        Some(json!({ "date": "2026-12-05", "amount": issued["totals"]["tax_inclusive"], "method": "30" })),
    )
    .await;
    ceo.ok("POST", &put("invoices"), Some(invoice.clone())).await; // a draft
    // An issued invoice whose customer was deleted since: both come back (the customer in the trash).
    let gone = ceo
        .ok(
            "POST",
            &put("customers"),
            Some(json!({ "kind": "business", "name": "Gone Trading", "legal_name": "Gone Trading LLC", "trn": "100222333444003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .clone();
    let mut for_gone = invoice.clone();
    for_gone["customer_id"] = gone.clone();
    let g = ceo.ok("POST", &put("invoices"), Some(for_gone)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &put(&format!("invoices/{g}/issue")), None).await;
    ceo.ok("DELETE", &put(&format!("customers/{}", gone.as_str().unwrap())), None).await;
    ceo.ok("POST", &put("quotes"), Some(invoice.clone())).await;
    ceo.ok(
        "POST",
        &put("recurring"),
        Some(json!({ "template": invoice, "frequency": "monthly", "start_date": "2026-12-01" })),
    )
    .await;
    ceo.ok("POST", &put("automation/run"), None).await; // the recurring invoice's first run
    ceo.ok("POST", &put("inbound"), Some(json!({ "xml": "<nope/>", "filename": "junk.xml" }))).await;

    let expense = |n: &str| {
        json!({ "date": "2026-11-20", "supplier_name": "DEWA", "document_number": n, "description": "Electricity",
                "category": "utilities", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" })
    };
    let mut expense_ids = Vec::new();
    for (i, n) in ["DW-1", "DW-2"].iter().enumerate() {
        let id = ceo.ok("POST", &put("expenses"), Some(expense(n))).await["id"].as_str().unwrap().to_string();
        ceo.ok("PUT", &put(&format!("expenses/{id}/attachment")), Some(json!({ "file": pdf(600_000, i as u64 + 7) })))
            .await;
        expense_ids.push(id);
    }
    // DW-1's file replaced: the first stays as version 1 (docs/FILES.md "Purchase files").
    ceo.ok("PUT", &put(&format!("expenses/{}/attachment", expense_ids[0])), Some(json!({ "file": pdf(1000, 21) })))
        .await;
    // The same supplier document on another date, confirmed as another bill (FTA checklist 2.17).
    let again = json!({ "date": "2026-10-20", "supplier_name": "DEWA", "document_number": "DW-1", "description": "Water",
                        "category": "utilities", "currency": "AED", "net_amount": "200", "vat_amount": "10",
                        "treatment": "standard", "allow_duplicate": true });
    ceo.ok("POST", &put("expenses"), Some(again)).await;
    ceo.ok(
        "POST",
        &put("purchase-orders"),
        Some(json!({ "supplier": { "name": "Gulf Office Supplies LLC", "trn": "100222333444003", "email": "po@gulf.ae" },
                     "issue_date": "2026-12-01", "expected_date": "2026-12-15", "currency": "AED",
                     "lines": [{ "item_id": paper, "description": "Paper", "quantity": "10", "unit_code": "H87", "unit_price": "10", "tax_category": "S" }] })),
    )
    .await;
    // The supplier's profile with its address and an office, a check of it (FTA Decision 13/2026) and the documented
    // policy; its history comes back too.
    let gulf = ceo
        .ok(
            "POST",
            &put("suppliers"),
            Some(json!({ "name": "Gulf Office Supplies LLC", "trn": "100222333444003",
                         "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" },
                         "offices": [{ "label": "Musaffah",
                                       "address": { "street": "M-26", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }] })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok(
        "POST",
        &put(&format!("suppliers/{gulf}/checks")),
        Some(
            json!({ "performed_on": "2026-10-01", "person": "legal", "incorporation": true, "identity_document": true,
                     "premises": "visit", "premises_fit": true }),
        ),
    )
    .await;
    ceo.ok(
        "PUT",
        &put("tax-settings/verification"),
        Some(json!({ "implementer": me, "responsibilities": "The CFO checks new suppliers" })),
    )
    .await;
    ceo.ok("POST", &put("documents"), Some(json!({ "filename": "dewa.png", "file": PNG }))).await;
    // Files: a folder tree with access rules and retention, a file linked to a customer, with two versions.
    let folder = ceo.ok("POST", &put("files/folders"), Some(json!({ "name": "Finance", "retention_years": 5 }))).await;
    let sub = ceo
        .ok(
            "POST",
            &put("files/folders"),
            Some(json!({ "name": "Leases", "parent_id": folder["id"], "area": "accounting" })),
        )
        .await;
    let file = ceo
        .ok(
            "POST",
            &put("files"),
            Some(json!({ "folder_id": sub["id"], "filename": "lease.pdf", "file": pdf(300_000, 11), "tags": ["lease"],
                         "links": [{ "kind": "customer", "id": oasis }] })),
        )
        .await;
    ceo.ok(
        "POST",
        &put(&format!("files/{}/versions", file["id"].as_str().unwrap())),
        Some(json!({ "filename": "lease-signed.pdf", "file": pdf(300_000, 12) })),
    )
    .await;
    ceo.ok(
        "POST",
        &put("contracts"),
        Some(json!({ "file": pdf(600_000, 3), "filename": "oasis.pdf", "customer_id": oasis })),
    )
    .await;

    let ledger = put("ledger");
    ceo.ok(
        "POST",
        &format!("{ledger}/journals"),
        Some(json!({ "date": "2026-10-01", "memo": "Opening balance",
                     "lines": [{ "account": "1010", "debit": "200000" }, { "account": "3000", "credit": "200000" }] })),
    )
    .await;
    ceo.ok(
        "POST",
        &format!("{ledger}/fixed-assets"),
        Some(json!({ "name": "Van", "acquired": "2026-10-10", "cost": "60000", "residual": "0", "useful_life_months": 60 })),
    )
    .await;
    ceo.ok(
        "POST",
        &put("budgets"),
        Some(json!({ "name": "2026 plan", "start": "2026-01-01", "from_actuals_percent": "10" })),
    )
    .await;

    let bank = put("bank");
    let acc = ceo
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current", "opening_balance": "1000" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{bank}/rules"), Some(json!({ "contains": "salik", "account": "6600", "auto": true })))
        .await;
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{acc}/import"),
        Some(json!({ "content": CSV, "format": null, "filename": "statement" })),
    )
    .await;
    // A cheque book and a post-dated cheque settling the open invoice (docs/BANK.md "Cheques"): its payment on the
    // invoice names the cheque, the cheque names the invoice; both come back under their new ids.
    let book = json!({ "account_id": acc, "first": "000300", "last": "000349" });
    ceo.ok("POST", &format!("{bank}/cheque-books"), Some(book)).await;
    let pdc = json!({ "direction": "in", "number": "004001", "bank": "FAB", "party": "Gone Trading LLC", "amount": "1050",
                      "date": "2026-12-06", "cheque_date": "2027-01-15", "links": [{ "id": g }] });
    let received = ceo.ok("POST", &put("cheques"), Some(pdc)).await;
    ceo.ok(
        "POST",
        &put(&format!("cheques/{}/bounce", received["id"].as_str().unwrap())),
        Some(json!({"date":"2027-01-16", "reason":"Insufficient funds"})),
    )
    .await;

    let ravi = ceo
        .ok(
            "POST",
            &put("employees"),
            Some(json!({ "name": "Ravi Kumar", "person_id": "12345678", "nationality": "IN", "designation": "Clerk",
                     "joining_date": "2023-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
                     "basic": "6000", "housing": "2000", "transport": "500", "other_allowances": "0" })),
        )
        .await;
    ceo.ok("POST", &put("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    ceo.ok(
        "POST",
        &put("payroll/loans"),
        Some(json!({ "employee_id": ravi["id"], "kind": "advance", "date": "2026-11-20", "amount": "1500",
                     "instalment": "500", "start_month": "2026-12" })),
    )
    .await;
    // People (HR) and recruitment: a profile with a document and its file, the settings, a position and an
    // applicant with a CV (docs/PEOPLE.md).
    let mona = ceo
        .ok(
            "POST",
            &put("people"),
            Some(
                json!({ "name": "Mona Saeed", "nationality": "EG", "joining_date": "2027-02-01", "department": "Sales",
                         "manager_id": null, "work_email": "mona@falcon.ae" }),
            ),
        )
        .await;
    ceo.ok(
        "POST",
        &put(&format!("people/{}/documents", mona["id"].as_str().unwrap())),
        Some(json!({ "kind": "passport", "number": "A1234567", "expires_on": "2030-01-01", "file": pdf(2000, 7) })),
    )
    .await;
    let people_settings = ceo.ok("GET", &put("people/settings"), None).await;
    ceo.ok("PUT", &put("people/settings"), Some(people_settings)).await;
    let job =
        ceo.ok("POST", &put("recruitment/jobs"), Some(json!({ "title": "Sales executive", "status": "open" }))).await;
    ceo.ok(
        "POST",
        &put("recruitment/applicants"),
        Some(json!({ "name": "Hassan Ali", "job_id": job["id"], "cv": pdf(1500, 9), "cv_name": "cv.pdf" })),
    )
    .await;
    let claim = ceo.ok("POST", &put("claims"), Some(json!({ "title": "Client visit" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok(
        "POST",
        &put(&format!("claims/{claim}/receipts")),
        Some(json!({ "date": "2026-12-02", "supplier_name": "Taxi", "amount": "105", "vat_amount": "5",
                     "vat_document": "simplified", "category": "travel", "file": PNG })),
    )
    .await;

    let deal = ceo
        .ok(
            "POST",
            &put("crm/deals"),
            Some(json!({ "title": "Annual contract", "customer_id": oasis, "value": "48000" })),
        )
        .await["id"]
        .clone();
    ceo.ok("POST", &put("crm/notes"), Some(json!({ "deal_id": deal, "text": "Called the buyer" }))).await;
    ceo.ok(
        "POST",
        &put("crm/tasks"),
        Some(json!({ "title": "Send proposal", "due_date": "2026-12-20", "customer_id": oasis, "deal_id": deal })),
    )
    .await;
    ceo.ok("POST", &put("do-not-call"), Some(json!({ "phone": "+971 50 999 0000" }))).await;
    let member = ceo.ok("GET", &put("projects"), None).await["members"][0]["id"].clone();
    let project = ceo
        .ok(
            "POST",
            &put("projects"),
            Some(json!({ "name": "Website", "customer_id": oasis, "billing": "project_rate", "hourly_rate": "400",
                         "members": [{ "user_id": member, "cost_rate": "150" }] })),
        )
        .await["id"]
        .clone();
    ceo.ok(
        "POST",
        &put("time-entries"),
        Some(json!({ "project_id": project, "date": "2026-12-07", "minutes": 120, "task": "Design", "description": "Work" })),
    )
    .await;
    ceo.ok("POST", &put("pos/sessions"), Some(json!({ "float": "100", "device": "dev-A" }))).await;
    let receipt = ceo.ok(
        "POST",
        &put("pos/sales"),
        Some(json!({ "lines": [{ "item_id": paper, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "26.25" }], "device": "dev-A" })),
    )
    .await;
    // Between the till's draft commit and issue, payments exist on an unissued document.
    let sale = receipt["document"]["id"].as_str().unwrap();
    sqlx::query("UPDATE invoices SET status='draft', number=NULL WHERE id=$1::uuid")
        .bind(sale)
        .execute(&db)
        .await
        .unwrap();
    let pending = ceo
        .ok("POST", &put("backup/export"), Some(json!({"password":PW,"zip_password":ZIP_PW,"part_size_mb":1})))
        .await;
    let job = pending["id"].as_str().unwrap();
    let stopped = wait(&mut ceo, &base, job).await;
    assert_eq!(stopped["status"], "failed");
    assert_eq!(stopped["info"]["error"], "pos_pending");
    ceo.ok("DELETE", &put(&format!("backup/jobs/{job}")), None).await;
    sqlx::query("UPDATE invoices SET status='issued', number=$2 WHERE id=$1::uuid")
        .bind(sale)
        .bind(receipt["document"]["number"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    ceo.ok(
        "PUT",
        &put("excise/settings"),
        Some(json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01", "activities": ["importer"] })),
    )
    .await;
    ceo.ok(
        "POST",
        &put("marketplaces/import"),
        Some(json!({ "marketplace": "other", "supplier_name": "Souk Online FZ LLC",
                     "rows": [{ "date": "2026-12-02", "order": "S-1", "kind": "sale", "amount": "52.50" },
                              { "date": "2026-12-02", "kind": "fee", "amount": "-5.00" }] })),
    )
    .await;
    ceo.ok(
        "POST",
        &put("custom-reports"),
        Some(json!({ "name": "By customer", "source": "invoices", "group_by": "customer", "aggregates": [{ "func": "sum", "field": "net_aed" }] })),
    )
    .await;
    // Custom fields (a sealed setting, values in the record) and an automation rule.
    ceo.ok(
        "PUT",
        &put("custom-fields"),
        Some(json!({ "fields": [{ "key": "tier", "record": "customer", "label": "Tier", "label_ar": "الفئة",
                                  "type": "choice", "options": ["Gold", "Silver"] }] })),
    )
    .await;
    ceo.ok(
        "PUT",
        &put(&format!("custom-fields/values/customer/{}", oasis.as_str().unwrap())),
        Some(json!({ "values": { "tier": "Gold" } })),
    )
    .await;
    ceo.ok(
        "POST",
        &put("automation-rules"),
        Some(json!({ "name": "Gold customers", "object": "customer", "event": "created",
                     "conditions": [{ "field": "cf.tier", "op": "eq", "value": "Gold" }],
                     "actions": [{ "kind": "notify", "members": [me], "text": "New Gold customer {name}" }] })),
    )
    .await;
    ceo.ok(
        "POST",
        &put("report-packs"),
        Some(json!({ "name": "Weekly", "standard": ["vat_summary"], "period": "last_month",
                     "schedule": { "every": "week", "weekday": 1 }, "members": [me], "formats": ["xlsx"] })),
    )
    .await;

    // A filed (nil) VAT return: filings are sealed under their period, not a row id.
    let q3 = put("filings/vat/2026-07-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q3}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{q3}/approve"), None).await;
    ceo.ok("POST", &format!("{q3}/mark-filed"), Some(json!({ "reference": "FTA-VAT-Q3", "filed_at": "2026-10-20" })))
        .await;

    let tb_path = |b: &str| format!("{b}/ledger/reports/trial-balance?as_of=2026-12-31");
    let vat_path = |b: &str| format!("{b}/filings/vat/2026-10-01");
    let tb = ceo.ok("GET", &tb_path(&base), None).await;
    let vat = ceo.ok("GET", &vat_path(&base), None).await;
    assert_ne!(tb["total_debit"], "0.00", "{tb}");

    // --- Export: three incompressible files in 1 MB parts make several independent parts ----------------
    let (status, err) = ceo
        .call(
            "POST",
            &put("backup/export"),
            Some(json!({ "password": PW, "zip_password": "short", "part_size_mb": 1 })),
        )
        .await;
    assert_eq!((status, err["fields"]["zip_password"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_short")));
    let (status, _) = ceo
        .call(
            "POST",
            &put("backup/export"),
            Some(json!({ "password": "wrong password!!", "zip_password": ZIP_PW, "part_size_mb": 1 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "the account password confirms the export");
    // The PINT AE release chosen (docs/E-INVOICING.md "PINT AE versions") comes back with the e-invoicing profile.
    ceo.ok("PUT", &put("einvoicing/profile"), Some(json!({ "phase": "auto", "pint_rules": "legacy" }))).await;
    let parts = export(&mut ceo, &base, 1).await;
    assert!(parts.len() >= 3, "{} parts", parts.len());
    assert!(
        parts[0].0.starts_with("falcon-trading-llc-")
            && parts[0].0.ends_with(&format!("-part-01-of-{:02}.zip", parts.len()))
    );
    let parts: Vec<Vec<u8>> = parts.into_iter().map(|(_, b)| b).collect();
    for p in &parts {
        assert!(p.len() <= 1024 * 1024 + 64 * 1024, "a part stays near the chosen size: {}", p.len());
        assert!(
            !p.windows(9).any(|w| w == b"DEWA-DW-1") && !p.windows(5).any(|w| w == b"Oasis"),
            "entries are encrypted"
        );
    }
    // Each part opens on its own and carries the whole manifest.
    let (dir, paths) = scratch(&parts[1..2]);
    let lone = zip::ZipArchive::new(std::fs::File::open(&paths[0]).unwrap()).unwrap();
    assert!(lone.file_names().any(|n| n.unwrap() == archive::MANIFEST));
    std::fs::remove_dir_all(dir).unwrap();
    let original = canonical(&parts);
    for t in [
        "filings",
        "recurring_runs",
        "inbound_invoices",
        "customers",
        "invoices",
        "einvoice_archive",
        "expenses",
        "journals",
        "bank_transactions",
        "employees",
        "employee_loans",
        "crm_deals",
        "time_entries",
        "pos_sales",
        "marketplace_settlements",
        "contracts",
        "expense_claim_receipts",
        "documents",
        "employee_documents",
        "people_settings",
        "job_positions",
        "applicants",
        "file_folders",
        "files",
        "file_versions",
    ] {
        assert!(original.get(t).is_some_and(|rows| !rows.is_empty()), "{t} is in the backup");
    }

    // --- Refusals ------------------------------------------------------------------------------------------
    let fresh = async |b: &mut Browser, name: &str| {
        let id = b.ok("POST", "/api/companies", Some(json!({ "profile": profile(name) }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        format!("/api/companies/{id}")
    };
    let target = fresh(&mut ceo, "Falcon Restored LLC").await;
    let refused =
        |j: &Value| (j["status"].as_str().unwrap().to_string(), j["info"]["error"].as_str().unwrap_or("").to_string());
    let j = restore(&mut ceo, &target, &parts, "not the backup password", false).await;
    assert_eq!(refused(&j), ("failed".into(), "wrong_password".into()), "{j}");
    let without_second: Vec<Vec<u8>> =
        parts.iter().enumerate().filter(|(i, _)| *i != 1).map(|(_, p)| p.clone()).collect();
    let j = restore(&mut ceo, &target, &without_second, ZIP_PW, false).await;
    assert_eq!((refused(&j).1.as_str(), j["info"]["detail"].as_str()), ("missing_part", Some("2")), "{j}");
    let mut altered = parts.clone();
    altered[0] = forge(&parts[0], "data/companies/000001.jsonl", Some(b"{\"setup\":{}}\n"));
    let j = restore(&mut ceo, &target, &altered, ZIP_PW, false).await;
    assert_eq!(refused(&j).1, "entry_altered", "{j}");
    let mut altered = parts.clone();
    altered[0] = forge(&parts[0], archive::MANIFEST, None);
    let j = restore(&mut ceo, &target, &altered, ZIP_PW, false).await;
    assert_eq!(refused(&j).1, "manifest_altered", "{j}");
    // Re-signed with the password, the file passes the integrity checks, but records are still checked:
    // an invoice row holding a credit note's document is refused.
    let first = entry(&parts, "data/invoices/");
    let invalid = resign(&parts, &first, |b| {
        String::from_utf8(b).unwrap().replacen("\"kind\":\"invoice\"", "\"kind\":\"credit_note\"", 1).into_bytes()
    });
    let j = restore(&mut ceo, &target, &invalid, ZIP_PW, false).await;
    assert_eq!((refused(&j).1.as_str(), j["info"]["detail"].as_str()), ("invalid_record", Some(first.as_str())), "{j}");
    // A company in use is never overwritten.
    let j = restore(&mut ceo, &base, &parts, ZIP_PW, false).await;
    assert_eq!(j["status"], "checked", "checking works anywhere: {j}");
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/backup/jobs/{}/run", j["id"].as_str().unwrap()),
            Some(json!({ "password": ZIP_PW })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("company_not_empty")));
    let audit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = 'data.import_refused'")
            .bind(target.rsplit('/').next().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(audit, 5, "refusals are audited");

    // A file re-signed with the password lands in the restoring company only: rows naming another company
    // are brought in, references to another company's records refused, people the member shares no company
    // with cleared (an existence oracle otherwise, and their name would show in the history).
    let company = |base: &str| base.rsplit('/').next().unwrap().parse::<Uuid>().unwrap();
    let victim = fresh(&mut ceo, "Victim Trading LLC").await;
    let mut stranger = Browser::new(&app);
    stranger.register("Omar", &format!("backup-other-{run}@falcon.ae"), PW).await;
    let stranger_id = stranger.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let crafted = resign(&parts, &entry(&parts, "data/customers/"), |b| {
        let rows = String::from_utf8(b).unwrap();
        let (own, deleter) = (format!("\"company_id\":\"{cid}\""), format!("\"deleted_by\":{me}"));
        assert!(rows.contains(&own) && rows.contains(&deleter), "{rows}");
        rows.replace(&own, &format!("\"company_id\":\"{}\"", company(&victim)))
            .replace(&deleter, &format!("\"deleted_by\":\"{stranger_id}\""))
            .into_bytes()
    });
    let copy = fresh(&mut ceo, "Falcon Copy LLC").await;
    let j = restore(&mut ceo, &copy, &crafted, ZIP_PW, true).await;
    assert_eq!(j["status"], "restored", "{j}");
    let count = |sql: &'static str, company: Uuid| {
        let db = db.clone();
        async move { sqlx::query_scalar::<_, i64>(sql).bind(company).fetch_one(&db).await.unwrap() }
    };
    assert_eq!(count("SELECT count(*) FROM customers WHERE company_id = $1", company(&victim)).await, 0);
    assert!(count("SELECT count(*) FROM customers WHERE company_id = $1", company(&copy)).await >= 2);
    assert_eq!(count("SELECT count(deleted_by) FROM customers WHERE company_id = $1", company(&copy)).await, 0);
    let item = json!({ "name": "Their paper", "sku": "TP1", "item_type": "G", "unit_code": "H87", "price": "1",
                       "hs_code": "480256", "cost": "1", "track_stock": true, "tax_category": "S" });
    let theirs = ceo.ok("POST", &format!("{victim}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let movements = entry(&parts, "data/stock_movements/");
    let crafted = resign(&parts, &movements, |b| {
        let rows = String::from_utf8(b).unwrap();
        let ours = format!("\"item_id\":\"{paper}\"");
        assert!(rows.contains(&ours), "{rows}");
        rows.replace(&ours, &format!("\"item_id\":\"{theirs}\"")).into_bytes()
    });
    let copy = fresh(&mut ceo, "Falcon Copy Two LLC").await;
    let j = restore(&mut ceo, &copy, &crafted, ZIP_PW, true).await;
    assert_eq!((refused(&j).1.as_str(), j["info"]["detail"].as_str()), ("invalid_record", Some(movements.as_str())));
    let attached: i64 = sqlx::query_scalar("SELECT count(*) FROM stock_movements WHERE item_id = $1")
        .bind(theirs.parse::<Uuid>().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(attached, 0);
    // A reminder log names its invoice or quote without a foreign key, and each reminder stage is sent once
    // per document across companies: a log naming another company's record would silence its reminder.
    let emails = "data/sales_emails/000001.jsonl";
    let crafted = resign(&parts, emails, |_| {
        let row = json!({ "id": Uuid::new_v4(), "company_id": cid, "doc_kind": "invoice", "doc_id": theirs,
                          "stage": "overdue_7", "data": { "json": {} } });
        format!("{row}\n").into_bytes()
    });
    let copy = fresh(&mut ceo, "Falcon Copy Three LLC").await;
    let j = restore(&mut ceo, &copy, &crafted, ZIP_PW, true).await;
    assert_eq!((refused(&j).1.as_str(), j["info"]["detail"].as_str()), ("invalid_record", Some(emails)), "{j}");
    // The customer whose timeline it is: one of the backup's, else none (one purged after the send, in backups made
    // before the purge cleared it), never another company's record.
    let crafted = resign(&parts, emails, |_| {
        let row = json!({ "id": Uuid::new_v4(), "company_id": cid, "doc_kind": "invoice", "doc_id": cid,
                          "customer_id": theirs, "data": { "json": {} } });
        format!("{row}\n").into_bytes()
    });
    let copy = fresh(&mut ceo, "Falcon Copy Four LLC").await;
    let j = restore(&mut ceo, &copy, &crafted, ZIP_PW, true).await;
    assert_eq!(j["status"], "restored", "{j}");
    let named: i64 = sqlx::query_scalar("SELECT count(*) FROM sales_emails WHERE customer_id = $1")
        .bind(theirs.parse::<Uuid>().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(named, 0, "another company's customer is not named");

    // One job runs per company, also when two requests start one at once (a double click).
    let started =
        twice(&ceo, &put("backup/export"), json!({ "password": PW, "zip_password": ZIP_PW, "part_size_mb": 1 })).await;
    assert_eq!((started[0].0, started[1].0), (StatusCode::ACCEPTED, StatusCode::CONFLICT), "{started:?}");
    assert_eq!(started[1].1["error"], "backup_running");
    let id = started[0].1["id"].as_str().unwrap().to_string();
    assert_eq!(wait(&mut ceo, &base, &id).await["status"], "ready");
    ceo.ok("DELETE", &format!("{base}/backup/jobs/{id}"), None).await;
    let id = upload(&mut ceo, &target, &parts).await;
    let checks =
        twice(&ceo, &format!("{target}/backup/jobs/{id}/run"), json!({ "password": ZIP_PW, "dry_run": true })).await;
    assert_eq!((checks[0].0, checks[1].0), (StatusCode::ACCEPTED, StatusCode::CONFLICT), "{checks:?}");
    assert_eq!(wait(&mut ceo, &target, &id).await["status"], "checked");
    ceo.ok("DELETE", &format!("{target}/backup/jobs/{id}"), None).await;

    // --- Dry run, then restore into the new, empty company (parts in reverse order) -----------------------
    ceo.ok("GET", &format!("{target}/stock/locations"), None).await; // a default row a new company gets on first use
    let reversed: Vec<Vec<u8>> = parts.iter().rev().cloned().collect();
    let overview = ceo.ok("GET", &format!("{target}/backup"), None).await;
    assert_eq!(overview["empty"], true);
    let done = restore(&mut ceo, &target, &reversed, ZIP_PW, true).await;
    assert_eq!(done["status"], "restored", "{done}");
    let summary = &done["info"]["summary"];
    assert_eq!(summary["company"], "Falcon Trading LLC");
    assert!(summary["modules"]["sales"].as_u64().unwrap() >= 5, "{summary}");
    assert!(summary["excluded"]["secrets"].as_array().unwrap().len() > 5, "{summary}");
    assert_eq!(ceo.ok("GET", &format!("{target}/backup"), None).await["empty"], false);

    // Every table, file and number is the same; only the ids are new.
    let restored = canonical(&export(&mut ceo, &target, 1).await.into_iter().map(|(_, b)| b).collect::<Vec<_>>());
    assert_eq!(original.keys().collect::<Vec<_>>(), restored.keys().collect::<Vec<_>>());
    for (t, rows) in &original {
        assert_eq!(rows, &restored[t], "table {t} differs after the restore");
    }
    assert_eq!(ceo.ok("GET", &tb_path(&target), None).await, tb, "trial balance");
    assert_eq!(ceo.ok("GET", &vat_path(&target), None).await["vat"], vat["vat"], "VAT return");
    let filed = ceo.ok("GET", &format!("{target}/filings/vat/2026-07-01"), None).await;
    assert_eq!(filed["status"], "filed", "the filed return and its lock come back: {filed}");
    let copy = ceo.ok("GET", &format!("{target}/invoices"), None).await;
    let copy = copy.as_array().unwrap().iter().find(|i| i["number"] == issued["number"]).unwrap()["id"].clone();
    let restored_xml = bytes(&ceo, &format!("{target}/invoices/{}/xml", copy.as_str().unwrap())).await.1;
    assert_eq!(restored_xml, sent_xml, "the e-invoice handed over comes back byte for byte");
    let rules = ceo.ok("GET", &format!("{target}/einvoicing/profile"), None).await["profile"]["pint_rules"].clone();
    assert_eq!(rules, "legacy", "the PINT AE release");
    let (_, logo) = bytes(&ceo, &format!("{target}/logo")).await;
    assert_eq!(logo, bytes(&ceo, &format!("{base}/logo")).await.1, "logo");
    let list = ceo.ok("GET", &format!("{target}/expenses"), None).await;
    let dw1s = list.as_array().unwrap().iter().filter(|e| e["document_number"] == "DW-1").count();
    assert_eq!(dw1s, 2, "both purchases with supplier document DW-1 come back");
    let dw1 = list.as_array().unwrap().iter().find(|e| e["document_number"] == "DW-1").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(dw1, expense_ids[0], "new ids");
    assert_eq!(
        bytes(&ceo, &format!("{target}/expenses/{dw1}/attachment")).await.1,
        bytes(&ceo, &format!("{base}/expenses/{}/attachment", expense_ids[0])).await.1,
        "attachments byte for byte"
    );
    // Every version of a purchase's file comes back, byte for byte.
    let hashes = |v: &Value| v.as_array().unwrap().iter().map(|x| x["sha256"].clone()).collect::<Vec<_>>();
    let (before, after) = (
        ceo.ok("GET", &format!("{base}/expenses/{}/attachments", expense_ids[0]), None).await,
        ceo.ok("GET", &format!("{target}/expenses/{dw1}/attachments"), None).await,
    );
    assert_eq!((hashes(&after), hashes(&before).len()), (hashes(&before), 2), "{after}");
    assert_eq!(
        bytes(&ceo, &format!("{target}/expenses/{dw1}/attachments/1")).await.1,
        bytes(&ceo, &format!("{base}/expenses/{}/attachments/1", expense_ids[0])).await.1,
        "the replaced file, byte for byte"
    );
    let suppliers = ceo.ok("GET", &format!("{target}/suppliers"), None).await;
    let gulf2 = suppliers.as_array().unwrap().iter().find(|s| s["name"] == "Gulf Office Supplies LLC").unwrap();
    assert_eq!(
        (
            gulf2["address"]["emirate"].as_str(),
            gulf2["offices"][0]["label"].as_str(),
            gulf2["verification"]["valid_until"].as_str()
        ),
        (Some("DXB"), Some("Musaffah"), Some("2027-09-30")),
        "the supplier's address, office and check come back: {gulf2}"
    );
    let found = ceo.ok("GET", &format!("{target}/files?q=lease"), None).await;
    let lease = &found[0];
    assert_eq!((lease["versions"].as_i64(), lease["folder"].as_str()), (Some(2), Some("Finance / Leases")), "{found}");
    assert!(
        lease["links"][0]["id"] != oasis && lease["links"][0]["label"] == "Oasis Retail",
        "linked to the restored contact"
    );
    assert_eq!(
        bytes(&ceo, &format!("{target}/files/{}/content", lease["id"].as_str().unwrap())).await.1,
        bytes(&ceo, &format!("{base}/files/{}/content", file["id"].as_str().unwrap())).await.1,
        "files byte for byte"
    );
    let cheques = ceo.ok("GET", &format!("{target}/cheques"), None).await;
    let pdc = &cheques["items"][0];
    let linked = pdc["links"][0]["id"].as_str().unwrap().to_string();
    assert_ne!(linked, g, "the cheque names the restored invoice");
    let restored = ceo.ok("GET", &format!("{target}/invoices/{linked}"), None).await;
    let payments = restored["payments"].as_array().unwrap();
    assert_eq!(payments.iter().filter(|p| p["cheque"] == pdc["id"]).count(), 2);
    assert_eq!(restored["totals"]["due"], "1050.00");
    assert_eq!(ceo.ok("GET", &format!("{target}/bank/cheque-books"), None).await["items"][0]["next"], "000300");
    // Numbering continues after the restored documents.
    let next = ceo.ok("POST", &format!("{target}/invoices"), Some(invoice_for(&ceo, &target).await)).await;
    let next = ceo.ok("POST", &format!("{target}/invoices/{}/issue", next["id"].as_str().unwrap()), None).await;
    let numbers = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    let highest = numbers
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["number"].as_str())
        .filter(|n| n.starts_with("INV"))
        .max()
        .unwrap()
        .to_string();
    assert!(next["number"].as_str().unwrap() > highest.as_str(), "{} after {highest}", next["number"]);

    // The finished restore stays listed for the member until it expires.
    let page = ceo.ok("GET", &format!("{target}/backup"), None).await;
    assert!(page["jobs"].as_array().unwrap().iter().any(|j| j["status"] == "restored"));

    // A member's uploads waiting for a restore hold at most 4096 chunks (16 GiB) of the shared database, also
    // when two restores each send a chunk at once.
    let id = upload(&mut ceo, &target, &parts[..1]).await;
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM backup_chunks c JOIN backup_jobs j ON j.id = c.job_id \
         WHERE j.user_id = $1 AND j.kind = 'restore' AND j.expires_at > now()",
    )
    .bind(me.as_str().unwrap().parse::<Uuid>().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO backup_chunks (job_id, part, seq, bytes) SELECT $1, 2, s, '\\x00' FROM generate_series(1, $2) s",
    )
    .bind(id.parse::<Uuid>().unwrap())
    .bind(4095 - held)
    .execute(&db)
    .await
    .unwrap();
    let other = ceo.ok("POST", &format!("{target}/backup/restore"), None).await["id"].as_str().unwrap().to_string();
    let chunks = |job: &str| format!("{target}/backup/jobs/{job}/chunks");
    let chunk = |file: i32| json!({ "file": file, "seq": 0, "data": "AA==" });
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("backup_uploads:{}", me.as_str().unwrap()))
        .execute(&mut *hold)
        .await
        .unwrap();
    let sends = [(chunks(&id), chunk(3)), (chunks(&other), chunk(1))].map(|(path, body)| {
        let mut tab = ceo.clone();
        tokio::spawn(async move { tab.call("POST", &path, Some(body)).await })
    });
    common::wait_blocked(&db, 2, "pg_advisory_xact_lock").await;
    hold.commit().await.unwrap();
    let mut got = Vec::new();
    for send in sends {
        let (status, err) = send.await.unwrap();
        got.push((status.as_u16(), err["error"].as_str().map(str::to_string)));
    }
    got.sort();
    assert_eq!(got, [(204, None), (413, Some("backup_too_large".to_string()))]);
    ceo.ok("POST", &chunks(&id), Some(chunk(1))).await; // a chunk sent again replaces itself
    for job in [&id, &other] {
        ceo.ok("DELETE", &format!("{target}/backup/jobs/{job}"), None).await;
    }
    let id = upload(&mut ceo, &target, &parts[..1]).await;
    ceo.ok("DELETE", &format!("{target}/backup/jobs/{id}"), None).await;
}

#[tokio::test]
async fn restored_interrupted_bank_match_can_be_reset() {
    let Some((_, mut b)) = backup_owner().await else { return };
    let base = new_company(&mut b, "Falcon Trading LLC").await;
    b.ok(
        "POST",
        &format!("{base}/customers"),
        Some(json!({"kind":"individual","name":"Maryam",
        "address":{"street":"Al Wasl","city":"Dubai","emirate":"DXB","country":"AE"}})),
    )
    .await;
    let doc = invoice_for(&b, &base).await;
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(doc)).await;
    let id = draft["id"].as_str().unwrap();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let account = b.ok("POST", &format!("{base}/bank/accounts"), Some(json!({"name":"Current"}))).await;
    let csv = "Transaction Date;Description;Ref No.;Debit;Credit\n11/12/2026;Transfer;R100;;50.00\n";
    b.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", account["id"].as_str().unwrap()),
        Some(json!({"content":csv,"filename":"statement"})),
    )
    .await;
    let line = b.ok("GET", &format!("{base}/bank/transactions"), None).await["items"][0]["id"].clone();
    let link = |id: &str| json!({"links":[{"kind":"invoice","id":id,"amount":"50"}]});
    b.ok("POST", &format!("{base}/bank/transactions/{}/match", line.as_str().unwrap()), Some(link(id))).await;
    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    // The receipt committed, but the statement still holds the planned link.
    let interrupted = resign(&parts, &entry(&parts, "data/bank_transactions/"), |bytes| {
        let mut row: Value = serde_json::from_slice(&bytes).unwrap();
        let pid = &mut row["data"]["json"]["links"][0]["payment_id"];
        assert!(pid.is_string());
        *pid = Value::Null;
        assert_eq!(row["status"], "matched");
        format!("{row}\n").into_bytes()
    });
    let dest = new_company(&mut b, "Restored LLC").await;
    let j = restore(&mut b, &dest, &interrupted, ZIP_PW, true).await;
    assert_eq!(j["status"], "restored", "{j}");
    let tx = b.ok("GET", &format!("{dest}/bank/transactions"), None).await["items"][0].clone();
    let path = format!("{dest}/bank/transactions/{}", tx["id"].as_str().unwrap());
    let copy = b.ok("GET", &format!("{dest}/invoices"), None).await[0]["id"].as_str().unwrap().to_string();
    let invoice = format!("{dest}/invoices/{copy}");
    b.ok("POST", &format!("{path}/reset"), None).await;
    assert_eq!(b.ok("GET", &invoice, None).await["payments"], json!([]));
    b.ok("POST", &format!("{path}/match"), Some(link(&copy))).await;
    let saved = b.ok("GET", &invoice, None).await;
    assert_eq!(saved["payments"].as_array().unwrap().len(), 1);
    assert_eq!(saved["totals"]["due"], "55.00");
}

#[tokio::test]
async fn restored_profile_rejects_an_earlier_settings_form() {
    let Some((_, mut ceo)) = backup_owner().await else { return };
    let parts = sample_backup(&mut ceo).await;
    let target = new_company(&mut ceo, "Falcon Restored LLC").await;
    let before_restore = ceo.ok("GET", &target, None).await;
    let done = restore(&mut ceo, &target, &parts, ZIP_PW, true).await;
    assert_eq!(done["status"], "restored", "{done}");
    // Another tab still has the empty company's profile open.
    let mut stale = before_restore["profile"].clone();
    stale["trade_name"] = json!("New branding");
    let change = json!({"profile":stale,"profile_version":before_restore["profile_version"]});
    let (status, response) = ceo.call("PUT", &target, Some(change)).await;
    assert_eq!((status, response["error"].as_str()), (StatusCode::CONFLICT, Some("profile_changed")));
    let saved = ceo.ok("GET", &target, None).await;
    assert_ne!(before_restore["profile_version"], saved["profile_version"]);
    assert_eq!(saved["profile"]["legal_name"], "Falcon Trading LLC");
}

/// A new invoice for the first customer of a company.
async fn invoice_for(b: &Browser, base: &str) -> Value {
    let mut b = b.clone();
    let customer = b.ok("GET", &format!("{base}/customers"), None).await;
    let customer = customer.as_array().map(|a| a[0].clone()).unwrap_or_else(|| customer["items"][0].clone());
    json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-10", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "More work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] })
}

/// The JSON backup of earlier versions (`POST /import/backup`): an issued document whose customer was
/// deleted comes back with its frozen buyer; a row whose kind disagrees with its document, payments on a
/// draft or inside a filed VAT period are refused; expenses without a document number are told apart by
/// amount and description.
#[tokio::test]
async fn legacy_json_backup_rules() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("legacy-{run}@falcon.ae"), PW).await;
    let company = async |b: &mut Browser, name: &str| {
        let id = b.ok("POST", "/api/companies", Some(json!({ "profile": profile(name) }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let base = format!("/api/companies/{id}");
        let tax = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
        b.ok("PUT", &format!("{base}/tax-settings"), Some(tax)).await;
        base
    };
    let a = company(&mut ceo, "Falcon Trading LLC").await;
    let customer = async |b: &mut Browser, name: &str, trn: &str| {
        b.ok(
            "POST",
            &format!("{a}/customers"),
            Some(json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn,
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let gone = customer(&mut ceo, "Gone Trading", "100765432100003").await;
    let stays = customer(&mut ceo, "Stays Trading", "100222333444003").await;
    let invoice = |c: &str| {
        json!({ "kind": "invoice", "customer_id": c, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000",
                "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })
    };
    let issued =
        ceo.ok("POST", &format!("{a}/invoices"), Some(invoice(&gone))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{a}/invoices/{issued}/issue"), None).await;
    ceo.ok("DELETE", &format!("{a}/customers/{gone}"), None).await;
    ceo.ok("POST", &format!("{a}/invoices"), Some(invoice(&stays))).await;
    for amount in ["50", "70"] {
        let e = json!({ "date": "2026-12-02", "supplier_name": "City Taxi", "description": format!("Ride {amount}"),
                        "category": "travel", "currency": "AED", "net_amount": amount, "vat_amount": "0", "treatment": "out_of_scope" });
        ceo.ok("POST", &format!("{a}/expenses"), Some(e)).await;
    }
    let mut backup = ceo.ok("POST", &format!("{a}/export"), Some(json!({ "password": PW }))).await;
    assert!(
        backup["customers"].as_array().unwrap().iter().all(|c| c["id"] != gone.as_str()),
        "deleted customers are not exported"
    );

    // Rows only a hand-edited file has.
    let rows = backup["invoices"].as_array().unwrap().clone();
    let issued_row = rows.iter().find(|r| r["status"] == "issued").unwrap().clone();
    let mut draft_row = rows.iter().find(|r| r["status"] == "draft").unwrap().clone();
    // Two drafts may be identical. Their source IDs stay distinct even if a row repeats or a draft is issued here.
    let target = company(&mut ceo, "Drafts LLC").await;
    let path = format!("{target}/import/backup");
    let mut second = draft_row.clone();
    second["id"] = json!(Uuid::new_v4());
    let mut draft_backup = backup.clone();
    draft_backup["invoices"] = json!([draft_row, second, draft_row]);
    let send = |dry_run: bool| Some(json!({"backup": draft_backup, "dry_run":dry_run}));
    let preview = ceo.ok("POST", &path, send(true)).await;
    assert_eq!(preview["created"]["invoices"], 2);
    let mut tab = ceo.clone();
    let (left, right) = tokio::join!(ceo.ok("POST", &path, send(false)), tab.ok("POST", &path, send(false)));
    let count = |r: &Value| r["created"]["invoices"].as_u64().unwrap();
    assert_eq!(count(&left) + count(&right), 2);
    let drafts = ceo.ok("GET", &format!("{target}/invoices"), None).await;
    assert_eq!(drafts.as_array().unwrap().len(), 2);
    let first = drafts[0]["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{target}/invoices/{first}/issue"), None).await;
    assert_eq!(count(&ceo.ok("POST", &path, send(false)).await), 0);
    assert_eq!(count(&ceo.ok("POST", &format!("{a}/import/backup"), send(true)).await), 1);
    let payment = |date: &str| json!({ "id": Uuid::new_v4(), "date": date, "amount": "10", "method": "10" });
    draft_row["doc"]["payments"] = json!([payment("2026-12-03")]);
    let mut wrong_kind = issued_row.clone();
    (wrong_kind["id"], wrong_kind["kind"], wrong_kind["number"]) =
        (json!(Uuid::new_v4()), json!("credit_note"), json!("CN-X1"));
    let mut locked = issued_row.clone();
    (locked["id"], locked["number"]) = (json!(Uuid::new_v4()), json!("INV-X2"));
    locked["doc"]["payments"] = json!([payment("2026-08-15")]);
    backup["invoices"] = json!([issued_row, draft_row, wrong_kind, locked]);

    // The target has a filed VAT return for July to September 2026.
    let b = company(&mut ceo, "Falcon Restored LLC").await;
    let q3 = format!("{b}/filings/vat/2026-07-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q3}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{q3}/approve"), None).await;
    ceo.ok("POST", &format!("{q3}/mark-filed"), Some(json!({ "reference": "FTA-VAT-Q3", "filed_at": "2026-10-20" })))
        .await;

    let r = ceo.ok("POST", &format!("{b}/import/backup"), Some(json!({ "backup": backup }))).await;
    let errors: Vec<(u64, Value)> = r["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["section"] == "invoices")
        .map(|e| (e["row"].as_u64().unwrap(), e["fields"].clone()))
        .collect();
    assert_eq!(
        errors,
        [
            (1, json!({ "payments": "invalid" })),
            (2, json!({ "kind": "invalid" })),
            (3, json!({ "payments": "period_locked" }))
        ],
        "{r}"
    );
    assert_eq!(r["created"]["invoices"], 1, "the issued invoice of a deleted customer is restored: {r}");
    assert_eq!(r["created"]["expenses"], 2, "same supplier and day without a number, different amounts: {r}");
    // A scheduled purchase stays outside the books. Old JSON cannot restore the VAT
    // evidence of a write-off or both sides of a supplier application.
    let bill = |n: &str| {
        json!({"id":Uuid::new_v4(),"date":"2026-01-01","due_date":"2026-04-01",
        "supplier_name":"City Taxi","document_number":n,"category":"travel","description":"Trips",
        "currency":"AED","net_amount":"1000","vat_amount":"0","treatment":"out_of_scope"})
    };
    let taxable = |n: &str| {
        let mut d = bill(n);
        d["supplier_trn"] = json!("100765432100003");
        d["treatment"] = json!("standard");
        d["vat_amount"] = json!("50");
        d["recoverable_percent"] = json!("100");
        d
    };
    let mut expected = taxable("EXPECTED");
    expected["approval"] = json!("expected");
    let mut noticed = taxable("NOTICE");
    noticed["bad_debt_notice"] = json!({"date":"2026-07-10","amount":"1050"});
    let mut advance = bill("ADV");
    let mut settled = bill("APPLIED");
    advance["category"] = json!("supplier_advance");
    advance["due_date"] = Value::Null;
    let pid = Uuid::new_v4();
    let apply = |method: &str, other: &Value| json!([{"id":pid,"method":method,"amount":"1000","date":"2026-02-02","applied_with":other["id"]}]);
    advance["payments"] = apply("applied", &settled);
    settled["payments"] = apply("advance", &advance);
    let mut offset = bill("BATCH");
    offset["payments"] = json!([{"id":Uuid::new_v4(),"method":"set_off","amount":"1000","date":"2026-02-02"}]);
    let mut paid = bill("SETTLED");
    paid["payments"] = json!([{"id":Uuid::new_v4(),"method":"bank_transfer","amount":"1000.000","date":"2026-02-02"}]);
    let mut invalid = bill("FRACTIONAL");
    invalid["payments"] =
        json!([{"id":Uuid::new_v4(),"method":"bank_transfer","amount":"500.001","date":"2026-02-02"}]);
    let partial = json!({"format":"fiscenvo/backup","version":1,"expenses":[expected,noticed,advance,settled,offset,paid,invalid]});
    for dry_run in [true, false] {
        let report =
            ceo.ok("POST", &format!("{b}/import/backup"), Some(json!({"backup":partial,"dry_run":dry_run}))).await;
        assert_eq!(report["created"]["expenses"], 2, "{report}");
        let fields: Vec<_> = report["errors"].as_array().unwrap().iter().map(|e| e["fields"].clone()).collect();
        assert_eq!(
            fields,
            [
                json!({"bad_debt_notice":"full_backup_required"}),
                json!({"payments":"full_backup_required"}),
                json!({"payments":"full_backup_required"}),
                json!({"payments":"full_backup_required"}),
                json!({"payments":"invalid"})
            ]
        );
    }
    let target: Uuid = b.rsplit('/').next().unwrap().parse().unwrap();
    let expected_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM expenses WHERE company_id=$1 AND approval='expected'")
            .bind(target)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(expected_count, 1);
    let saved = ceo.ok("GET", &format!("{b}/expenses"), None).await;
    let payment = saved.as_array().unwrap().iter().find(|e| e["document_number"] == "SETTLED").unwrap();
    assert_eq!(payment["paid_at"], "2026-02-02");
    let list = ceo.ok("GET", &format!("{b}/invoices"), None).await;
    let restored = list.as_array().unwrap().iter().find(|i| i["status"] == "issued").unwrap();
    assert_eq!(
        (restored["customer_name"].as_str(), restored["customer_id"].as_str()),
        (Some("Gone Trading"), None),
        "{restored}"
    );
}

#[tokio::test]
async fn concurrent_legacy_merges_record_one_purchase() {
    let Some((db, mut ceo)) = backup_owner().await else { return };
    let b = new_company(&mut ceo, "Falcon Trading LLC").await;
    let target: Uuid = b.rsplit('/').next().unwrap().parse().unwrap();
    let bill = json!({"date":"2026-01-01","supplier_name":"Falcon Paper","supplier_trn":"100765432100003",
        "document_number":"B-1","category":"office","description":"Office supplies","currency":"AED",
        "net_amount":"1000","vat_amount":"50","treatment":"standard"});
    // Both merges reach their company transaction before either is allowed to insert.
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM companies WHERE id=$1 FOR UPDATE")
        .bind(target)
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let merges = [0, 1].map(|_| {
        let mut tab = ceo.clone();
        let path = format!("{b}/import/backup");
        let body = json!({"backup":{"format":"fiscenvo/backup","version":1,"expenses":[bill]}});
        tokio::spawn(async move { tab.ok("POST", &path, Some(body)).await })
    });
    common::wait_behind(&db, holder, 2).await;
    hold.commit().await.unwrap();
    let mut created = 0;
    for merge in merges {
        created += merge.await.unwrap()["created"]["expenses"].as_u64().unwrap();
    }
    assert_eq!(created, 1);
    assert_eq!(ceo.ok("GET", &format!("{b}/expenses"), None).await.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn backup_before_recorded_bill_payments() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut b = Browser::new(&app(AppState::new(db.clone(), test_config(url))));
    b.register("Aisha", &format!("old-bills-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let company = async |b: &mut Browser, name: &str| {
        let c = b.ok("POST", "/api/companies", Some(json!({"profile":profile(name)}))).await;
        format!("/api/companies/{}", c["company"]["id"].as_str().unwrap())
    };
    let base = company(&mut b, "Falcon Trading LLC").await;
    b.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(json!({"date":"2025-01-01","supplier_name":"DEWA",
        "description":"Electricity","category":"utilities","currency":"AED","net_amount":"100",
        "vat_amount":"5","treatment":"standard","payment_method":"bank_transfer"})),
    )
    .await;
    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let parts = resign(&parts, &entry(&parts, "data/companies/"), |bytes| {
        let mut row: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(row.as_object_mut().unwrap().remove("bills_open_from"), Some(Value::Null));
        for rules in ["ledger_rules_from", "ledger_rules2_from"] {
            assert_eq!(row.as_object_mut().unwrap().remove(rules), Some(Value::Null));
        }
        // A backup made before 0097 also predates both Excise cutover fields.
        row.as_object_mut().unwrap().remove("excise_half_up_from");
        row.as_object_mut().unwrap().remove("excise_movements_from");
        row["books_closed_until"] = json!("2026-03-31");
        serde_json::to_vec(&row).unwrap()
    });
    let due = (fiscenvo::invoices::today() + time::Duration::days(1)).to_string();
    let parts = resign(&parts, &entry(&parts, "data/expenses/"), |bytes| {
        let mut row: Value = serde_json::from_slice(&bytes).unwrap();
        let data = &mut row["data"]["json"];
        data.as_object_mut().unwrap().remove("payments");
        data["paid_at"] = json!(due);
        serde_json::to_vec(&row).unwrap()
    });
    let target = company(&mut b, "Restored Bills LLC").await;
    let result = restore(&mut b, &target, &parts, ZIP_PW, true).await;
    assert_eq!(result["status"], "restored");
    let rules_from: (Option<time::Date>, Option<time::Date>) =
        sqlx::query_as("SELECT ledger_rules_from, ledger_rules2_from FROM companies WHERE id = $1::text::uuid")
            .bind(target.rsplit('/').next().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    let open = Some(time::macros::date!(2026 - 04 - 01));
    assert_eq!(rules_from, (open, open), "keep the old ledger through the restored close");
    let list = b.ok("GET", &format!("{target}/expenses"), None).await;
    assert_eq!(list[0]["due_date"], due);
    assert_eq!(list[0]["open_balance"], "105.00");
    assert!(list[0]["paid_at"].is_null());
    let from: Option<String> = sqlx::query_scalar("SELECT excise_half_up_from::text FROM companies WHERE id=$1")
        .bind(target.trim_start_matches("/api/companies/").parse::<Uuid>().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(from.as_deref(), Some("2026-04-01"));
}

/// An invoice's reminder names its customer too (its timeline): the customer purged from the trash, the reminder stays
/// with the invoice and names it no more, and a backup made before purges did that still restores.
#[tokio::test]
async fn backup_after_a_customer_purge() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut b = Browser::new(&app(AppState::new(db.clone(), test_config(url))));
    b.register("Aisha", &format!("purged-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let company = async |b: &mut Browser, name: &str| {
        let c = b.ok("POST", "/api/companies", Some(json!({ "profile": profile(name) }))).await;
        format!("/api/companies/{}", c["company"]["id"].as_str().unwrap())
    };
    let base = company(&mut b, "Falcon Trading LLC").await;
    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Maryam",
                         "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let draft = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Beans", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "100", "tax_category": "S" }] })),
        )
        .await;
    let inv = draft["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    b.ok("POST", &format!("{base}/invoices/{inv}/whatsapp"), None).await;
    assert_eq!(b.call("DELETE", &format!("{base}/customers/{customer}"), None).await.0, StatusCode::NO_CONTENT);
    sqlx::query("UPDATE customers SET deleted_at = now() - interval '31 days' WHERE id = $1::uuid")
        .bind(&customer)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let named: Vec<Option<Uuid>> = sqlx::query_scalar("SELECT customer_id FROM sales_emails WHERE doc_id = $1::uuid")
        .bind(&inv)
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(named, [None], "the send stays, without the purged customer");
    let target = company(&mut b, "Restored Falcon LLC").await;
    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    assert_eq!(restore(&mut b, &target, &parts, ZIP_PW, true).await["status"], "restored");
    // Purged before purges cleared it: the backup names a customer it does not hold, and restores all the same.
    sqlx::query("UPDATE sales_emails SET customer_id = $2::uuid WHERE doc_id = $1::uuid")
        .bind(&inv)
        .bind(&customer)
        .execute(&db)
        .await
        .unwrap();
    let older = company(&mut b, "Older Falcon LLC").await;
    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let result = restore(&mut b, &older, &parts, ZIP_PW, true).await;
    assert_eq!(result["status"], "restored", "{result}");
    let invoices = b.ok("GET", &format!("{older}/invoices"), None).await;
    let copy = invoices.as_array().unwrap().iter().find(|i| i["status"] == "issued").unwrap()["id"].clone();
    let card = b.ok("GET", &format!("{older}/invoices/{}/sales", copy.as_str().unwrap()), None).await;
    assert_eq!(card["emails"][0]["origin"], "whatsapp", "the send came along: {card}");
}

/// A backup made before mandates kept their signed form's id beside the sealed record (migration 0316): restored, the
/// form is read out of the record at the next visit, and nothing in that company's trash is purged before that.
#[tokio::test]
async fn backup_before_mandate_forms_were_indexed() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut b = Browser::new(&app(AppState::new(db.clone(), test_config(url))));
    b.register("Aisha", &format!("old-forms-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon Trading LLC") }))).await;
    let cid: Uuid = made["company"]["id"].as_str().unwrap().parse().unwrap();
    let base = format!("/api/companies/{cid}");
    let customer: Uuid = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Maryam",
                         "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let form = b.ok("POST", &format!("{base}/files"), Some(json!({ "filename": "mandate.png", "file": PNG }))).await;
    let form: Uuid = form["id"].as_str().unwrap().parse().unwrap();
    // A signed mandate as recorded then: its form named in the sealed record only.
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = fiscenvo::crypto::parse_recovery_key(made["recovery_key"].as_str().unwrap()).unwrap();
    let aad = fiscenvo::company::recovery_aad(cid, 1);
    let dek = fiscenvo::crypto::open_sealed_key(&fiscenvo::crypto::recovery_secret(&raw), &aad, &wrapped).unwrap();
    let mid = Uuid::now_v7();
    let data = json!({ "currency": "AED", "frequency": "monthly", "form_file_id": form });
    sqlx::query(
        "INSERT INTO dd_mandates (id, company_id, customer_id, status, data, form_file_id) \
         VALUES ($1, $2, $3, 'active', $4, $5)",
    )
    .bind(mid)
    .bind(cid)
    .bind(customer)
    .bind(fiscenvo::company::seal_doc(&dek, "dd_mandates", mid, &data))
    .bind(form)
    .execute(&db)
    .await
    .unwrap();
    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let parts = resign(&parts, &entry(&parts, "data/dd_mandates/"), |bytes| {
        let mut row: Value = serde_json::from_slice(&bytes).unwrap();
        let row = row.as_object_mut().unwrap();
        assert!(row.remove("form_file_id").is_some() && row.remove("form_indexed").is_some(), "{row:?}");
        serde_json::to_vec(&row).unwrap()
    });
    let target = b.ok("POST", "/api/companies", Some(json!({ "profile": profile("Restored Falcon LLC") }))).await;
    let tid: Uuid = target["company"]["id"].as_str().unwrap().parse().unwrap();
    let target = format!("/api/companies/{tid}");
    assert_eq!(restore(&mut b, &target, &parts, ZIP_PW, true).await["status"], "restored");
    // Its copy of the form trashed long ago: kept, the mandate's form not known yet.
    let copy: Uuid =
        sqlx::query_scalar("SELECT id FROM files WHERE company_id = $1").bind(tid).fetch_one(&db).await.unwrap();
    sqlx::query("UPDATE files SET deleted_at = now() - interval '31 days' WHERE id = $1")
        .bind(copy)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let left = async || -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM files WHERE id = $1)").bind(copy).fetch_one(&db).await.unwrap()
    };
    assert!(left().await, "the payer's signed form stays");
    // A visit reads it out of the record: it stays for good.
    b.ok("POST", &format!("{target}/automation/run"), None).await;
    let (indexed, named): (bool, Option<Uuid>) =
        sqlx::query_as("SELECT form_indexed, form_file_id FROM dd_mandates WHERE company_id = $1")
            .bind(tid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((indexed, named), (true, Some(copy)));
    fiscenvo::trash::purge(&db).await.unwrap();
    assert!(left().await);
}

/// A VAT-registered company `name` with its own TRN, quarterly from 2025 (the representative deferring unverified input
/// VAT when `defer`): its path.
async fn vat_company(b: &mut Browser, name: &str, trn: &str, defer: bool) -> String {
    let mut p = profile(name);
    p["trn"] = json!(trn);
    let c = b.ok("POST", "/api/companies", Some(json!({ "profile": p }))).await;
    let base = format!("/api/companies/{}", c["company"]["id"].as_str().unwrap());
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                           "defer_unverified_vat": defer });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    base
}

/// Registers the VAT group of `rep` and `members` (path, first day, last day, a day the FTA set); its path.
async fn vat_group(b: &mut Browser, rep: &str, members: &[(&str, &str, Option<&str>, bool)]) -> String {
    let id = |base: &str| base.rsplit('/').next().unwrap().to_string();
    let ids: Vec<String> = members.iter().map(|m| id(m.0)).collect();
    let g = b.ok("POST", "/api/groups", Some(json!({ "name": "Trading", "companies": ids }))).await;
    let path = format!("/api/groups/{}/vat-group", g["id"].as_str().unwrap());
    vat_members(b, &path, rep, members).await;
    path
}

async fn vat_members(b: &mut Browser, group: &str, rep: &str, members: &[(&str, &str, Option<&str>, bool)]) {
    let id = |base: &str| base.rsplit('/').next().unwrap().to_string();
    let members: Vec<Value> = members
        .iter()
        .map(|(c, joined, left, fta)| json!({ "company": id(c), "joined": joined, "left": left, "fta_set": fta }))
        .collect();
    let registration = json!({ "trn": "100444444400003", "representative": id(rep), "members": members });
    b.ok("PUT", group, Some(registration)).await;
}

/// Confirms the checklist of the VAT return at `path` and approves it.
async fn approve(b: &mut Browser, path: &str) {
    let r = b.ok("GET", path, None).await;
    for item in r["checklist"].as_array().unwrap() {
        let confirm = json!({ "item": item["item"], "confirmed": true, "note": "Reviewed" });
        b.ok("POST", &format!("{path}/confirm"), Some(confirm)).await;
    }
    b.ok("POST", &format!("{path}/approve"), None).await;
}

fn purchase(date: &str, net: &str, vat: &str, attribution: &str, supplier: (&str, &str)) -> Value {
    json!({ "date": date, "supplier_name": supplier.0, "supplier_trn": supplier.1, "supplier_country": "AE",
            "description": "Purchase", "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat,
            "treatment": "standard", "recoverable_percent": "100", "attribution": attribution,
            "document_number": format!("P-{date}"), "due_date": "2026-12-31" })
}

/// A VAT group member restored from its backup into a new company, without the group's registration (docs/BACKUP.md),
/// has the books it had. The share of a group return reopened since stays without effect (Falcon East's residual bill
/// takes its own recovery, not the group's 50% approved then); the input tax the group's filed return deferred until its
/// supplier is verified (FTA Decision 13/2026) stays in 1310 to the end of the period and is released when East's own
/// return of the next would release it (its own setting is off).
#[tokio::test]
async fn a_restored_vat_group_member_keeps_its_books() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut b = Browser::new(&app(common::later_filings(AppState::new(db.clone(), test_config(url)))));
    b.register("Aisha", &format!("vg-restore-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let rep = vat_company(&mut b, "Falcon Trading LLC", "100123456700003", true).await;
    let east = vat_company(&mut b, "Falcon East LLC", "100765432100003", false).await;
    b.ok("PUT", &format!("{rep}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let group = vat_group(&mut b, &rep, &[(&rep, "2026-07-01", None, false), (&east, "2026-07-01", None, false)]).await;
    let gulf = ("Gulf Supplies LLC", "100999888700003");
    b.ok("POST", &format!("{rep}/expenses"), Some(purchase("2026-07-10", "2000", "100", "taxable", gulf))).await;
    b.ok("POST", &format!("{east}/expenses"), Some(purchase("2026-07-11", "2000", "100", "exempt", gulf))).await;
    b.ok("POST", &format!("{east}/expenses"), Some(purchase("2026-08-02", "4000", "200", "residual", gulf))).await;
    let tb = async |b: &mut Browser, base: &str, as_of: &str| {
        b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}&basis=accrual"), None).await["rows"]
            .clone()
    };
    let own = tb(&mut b, &east, "2026-09-30").await;
    let q3 = format!("{rep}/filings/vat/2026-07-01");
    approve(&mut b, &q3).await;
    assert_ne!(tb(&mut b, &east, "2026-09-30").await, own, "the group's 50% of the residual bill");
    b.ok("POST", &format!("{q3}/reopen"), None).await;
    assert_eq!(tb(&mut b, &east, "2026-09-30").await, own);
    // Bought from a supplier not verified: the group's filed Q4 return defers its 600.
    let echo = purchase("2026-10-05", "12000", "600", "taxable", ("Echo Trading", "100000000005003"));
    b.ok("POST", &format!("{east}/expenses"), Some(echo)).await;
    let q4 = format!("{rep}/filings/vat/2026-10-01");
    approve(&mut b, &q4).await;
    b.ok("POST", &format!("{q4}/mark-filed"), Some(json!({ "reference": "VAT-G", "filed_at": "2027-01-20" }))).await;
    vat_members(
        &mut b,
        &group,
        &rep,
        &[(&rep, "2026-07-01", None, false), (&east, "2026-07-01", Some("2026-12-31"), false)],
    )
    .await;
    let days = ["2026-09-30", "2026-12-31", "2027-03-31"];
    let mut before = Vec::new();
    for day in days {
        before.push(tb(&mut b, &east, day).await);
    }
    let suspended = |rows: &Value| {
        let row = rows.as_array().unwrap().iter().find(|r| r["code"] == "1310").cloned().unwrap_or_default();
        let n = |v: &Value| v.as_str().unwrap_or("0").parse::<rust_decimal::Decimal>().unwrap();
        format!("{:.2}", n(&row["debit"]) - n(&row["credit"]))
    };
    assert_eq!((suspended(&before[1]).as_str(), suspended(&before[2]).as_str()), ("600.00", "0.00"));
    let target = b.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon East Restored LLC") }))).await;
    let target = format!("/api/companies/{}", target["company"]["id"].as_str().unwrap());
    let parts: Vec<_> = export(&mut b, &east, 1).await.into_iter().map(|(_, b)| b).collect();
    assert_eq!(restore(&mut b, &target, &parts, ZIP_PW, true).await["status"], "restored");
    let mut differ = Vec::new();
    for (day, rows) in days.iter().zip(&before) {
        let restored = tb(&mut b, &target, day).await;
        if &restored != rows {
            differ.push((day, suspended(&restored), restored));
        }
    }
    assert!(differ.is_empty(), "trial balances differ: {differ:#?}");
}

/// A member that joined its VAT group on 15 November, a day the FTA set, filed its own return of the days before
/// (Executive Regulation Art. 11(2)(b)): restored without the registration, that return closes those days only.
#[tokio::test]
async fn a_restored_members_own_return_closes_its_days_only() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut b = Browser::new(&app(common::later_filings(AppState::new(db.clone(), test_config(url)))));
    b.register("Aisha", &format!("vg-days-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let rep = vat_company(&mut b, "Falcon Trading LLC", "100123456700003", false).await;
    let east = vat_company(&mut b, "Falcon East LLC", "100765432100003", false).await;
    vat_group(&mut b, &rep, &[(&rep, "2026-04-01", None, false), (&east, "2026-11-15", None, true)]).await;
    let own = format!("{east}/filings/vat/2026-10-01");
    approve(&mut b, &own).await;
    b.ok("POST", &format!("{own}/mark-filed"), Some(json!({ "reference": "VAT-E", "filed_at": "2027-01-20" }))).await;
    let target = b.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon East Restored LLC") }))).await;
    let target = format!("/api/companies/{}", target["company"]["id"].as_str().unwrap());
    let parts: Vec<_> = export(&mut b, &east, 1).await.into_iter().map(|(_, b)| b).collect();
    assert_eq!(restore(&mut b, &target, &parts, ZIP_PW, true).await["status"], "restored");
    for base in [&east, &target] {
        let id: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
        let locked = |day| fiscenvo::filings::is_locked(&db, id, Some(day));
        assert!(locked(time::macros::date!(2026 - 11 - 14)).await.unwrap(), "{base}");
        assert!(!locked(time::macros::date!(2026 - 11 - 15)).await.unwrap(), "{base}: the group's days");
    }
}

#[tokio::test]
async fn restored_tax_credits_keep_their_refund_deadlines_and_references() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut b = Browser::new(&app(AppState::new(db.clone(), test_config(url))));
    b.register("Aisha", &format!("refund-{}@falcon.ae", Uuid::new_v4()), PW).await;
    let company = vat_company(&mut b, "Falcon Trading LLC", "100123456700003", false).await;
    let entries = format!("{company}/tax-account/entries");
    let opening = json!({"entry":"opening","kind":"vat","on_date":"2026-11-20","amount":"500",
        "origin_end":"2021-12-31","arose_on":"2026-11-20","authority_decision":true});
    b.ok("POST", &entries, Some(opening)).await;
    let request = json!({"entry":"refund_requested","kind":"vat","on_date":"2026-11-21","amount":"250"});
    let id = b.ok("POST", &entries, Some(request)).await["refunds"][0]["id"].clone();
    let paid = json!({"entry":"refund_paid","kind":"vat","on_date":"2026-11-22","amount":"250","refund_id":id});
    b.ok("POST", &entries, Some(paid)).await;
    let target = b.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon Restored LLC") }))).await;
    let target = format!("/api/companies/{}", target["company"]["id"].as_str().unwrap());
    let parts: Vec<_> = export(&mut b, &company, 1).await.into_iter().map(|(_, b)| b).collect();
    assert_eq!(restore(&mut b, &target, &parts, ZIP_PW, true).await["status"], "restored");
    let acc = b.ok("GET", &format!("{target}/tax-account"), None).await;
    assert_ne!(acc["refunds"][0]["id"], id);
    assert_eq!(acc["refunds"][0]["status"], "paid");
    assert_eq!(acc["lots"][0]["refund_by"], "2027-11-20");
    assert_eq!(acc["lots"][0]["remaining"], "250.00");
    // A backup of before the account was sealed holds its amounts in columns of their own: sealed as it is restored.
    let old = resign(&parts, &entry(&parts, "data/tax_account_entries/"), |bytes| {
        let rows = String::from_utf8(bytes).unwrap();
        let rows = rows.lines().map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            let sealed = row["data"]["json"].clone();
            (row["amount"], row["reference"]) =
                (json!(sealed["amount"].as_str().unwrap().parse::<f64>().unwrap()), json!("OLD-1"));
            for column in ["data", "settled_on", "credit_until", "settled_changes"] {
                assert!(row.as_object_mut().unwrap().remove(column).is_some(), "{column}");
            }
            row.to_string() + "\n"
        });
        rows.collect::<String>().into_bytes()
    });
    let target = new_company(&mut b, "Falcon Older LLC").await;
    assert_eq!(restore(&mut b, &target, &old, ZIP_PW, true).await["status"], "restored");
    let acc = b.ok("GET", &format!("{target}/tax-account"), None).await;
    assert_eq!(
        (acc["lots"][0]["remaining"].as_str(), acc["entries"][0]["reference"].as_str()),
        (Some("250.00"), Some("OLD-1"))
    );
    let (rows, plain, marked): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE amount IS NOT NULL OR reference IS NOT NULL), count(credit_until) \
         FROM tax_account_entries WHERE company_id = $1::uuid",
    )
    .bind(target.rsplit('/').next().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((rows, plain, marked), (3, 0, 1));
}

/// A backup of schema 81 has no Excise cutoffs for laboratory evidence and paid duty. A filed return of drinks whose sugar
/// was recorded without a report keeps its band (under 5 g: nothing due), not the top one (0.33 l × 1.09 × 20,000 =
/// AED 7,194.00), and so do the books of its month.
#[tokio::test]
async fn an_old_backup_keeps_its_filed_excise() {
    let Some((db, mut b)) = backup_owner().await else { return };
    let base = new_company(&mut b, "Falcon Drinks LLC").await;
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01", "activities": ["producer"] });
    b.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    // The report gives the live company the band that the backup below, which has none, must keep.
    let report = json!({ "filename": "laboratory.png", "file": PNG });
    let report = b.ok("POST", &format!("{base}/files"), Some(report)).await;
    let report = json!({ "file_id": report["id"], "version_id": report["version_id"], "accepted_on": "2026-11-01", "accredited": true });
    let drink = json!({ "name": "Mango Nectar 330 ml", "sku": "MN330", "item_type": "G", "unit_code": "H87", "price": "3",
                        "hs_code": "220299", "track_stock": true,
                        "excise": { "category": "sweetened", "retail_price": "3", "volume_l": "0.33", "sugar_g": "4", "lab_report": report } });
    let drink = b.ok("POST", &format!("{base}/items"), Some(drink)).await["id"].as_str().unwrap().to_string();
    // As the upgrade left the live company: the days up to the filed return keep the recorded sugar.
    sqlx::query(
        "UPDATE companies SET excise_evidence_from = '2026-12-01', excise_paid_from = '2026-12-01' WHERE id = $1::uuid",
    )
    .bind(base.rsplit('/').next().unwrap())
    .execute(&db)
    .await
    .unwrap();
    let made = json!({ "kind": "receipt", "date": "2026-11-05", "quantity": "20000", "unit_cost": "1", "excise": "production" });
    b.ok("POST", &format!("{base}/items/{drink}/movements"), Some(made)).await;
    approve(&mut b, &format!("{base}/filings/excise/2026-11-01")).await;
    let books = async |b: &mut Browser, base: &str| {
        b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30"), None).await["rows"].clone()
    };
    let before = books(&mut b, &base).await;
    assert!(before.to_string().contains("20000.00") && !before.to_string().contains("7194"), "{before}");

    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let parts = resign(&parts, &entry(&parts, "data/companies/"), |bytes| {
        let mut row: Value = serde_json::from_slice(&bytes).unwrap();
        for column in ["excise_evidence_from", "excise_paid_from"] {
            assert_eq!(row.as_object_mut().unwrap().remove(column), Some(json!("2026-12-01")));
        }
        serde_json::to_vec(&row).unwrap()
    });
    let parts = resign(&parts, &entry(&parts, "data/items/"), |bytes| {
        let mut row: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(row["data"]["json"]["excise"].as_object_mut().unwrap().remove("lab_report").is_some());
        serde_json::to_vec(&row).unwrap()
    });
    let target = new_company(&mut b, "Restored Drinks LLC").await;
    let done = restore(&mut b, &target, &parts, ZIP_PW, true).await;
    assert_eq!(done["status"], "restored", "{done}");
    let cutoffs: (Option<time::Date>, Option<time::Date>) =
        sqlx::query_as("SELECT excise_evidence_from, excise_paid_from FROM companies WHERE id = $1::uuid")
            .bind(target.rsplit('/').next().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    let day = Some(time::macros::date!(2026 - 12 - 01));
    assert_eq!(cutoffs, (day, day), "the day after the approved return, as an upgrade in place sets them");
    assert_eq!(books(&mut b, &target).await, before);
}

/// The time a draft invoice bills is known in an older backup by the entries' own link only (migration 0582): the
/// restored draft holds it all the same, so an edit of the time stops the draft from being issued.
#[tokio::test]
async fn an_old_backup_keeps_the_time_its_drafts_bill() {
    let Some((db, mut b)) = backup_owner().await else { return };
    let base = new_company(&mut b, "Studio LLC").await;
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = b.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let project =
        json!({ "name": "Website", "customer_id": customer, "billing": "project_rate", "hourly_rate": "400" });
    let project = b.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    let time = json!({ "project_id": project, "date": "2026-12-07", "minutes": 120, "description": "Design" });
    let time = b.ok("POST", &format!("{base}/time-entries"), Some(time)).await;
    b.ok("POST", &format!("{base}/projects/{project}/invoice"), Some(json!({ "entry_ids": [time["id"]] }))).await;
    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let parts = resign_without(&parts, &entry(&parts, "data/companies/"), |bytes| bytes, Some("project_time_billings"));
    let target = new_company(&mut b, "Restored Studio LLC").await;
    assert_eq!(restore(&mut b, &target, &parts, ZIP_PW, true).await["status"], "restored");
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_time_billings p JOIN time_entries t ON t.id = p.entry_id \
         AND t.invoice_id = p.invoice_id AND t.updated_at = p.entry_version WHERE p.company_id = $1::uuid",
    )
    .bind(target.rsplit('/').next().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(held, 1);
}

/// A restored company may be a copy of one still in use: its due invoice and overdue reminder wait, whoever opens it,
/// until an owner or admin resumes its automatic work. The company the backup came from carries on.
#[tokio::test]
async fn a_restored_company_sends_nothing_until_it_is_resumed() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    let email = format!("copy-{run}@falcon.ae");
    b.register("Owner", &email, PW).await;
    verify_email(&mut b, &inbox, &email).await;
    let base = new_company(&mut b, "Falcon Trading LLC").await;
    let buyer = format!("buyer-{run}@oasis.ae");
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003", "email": buyer,
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = b.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let day = |n: i64| (fiscenvo::invoices::today() + time::Duration::days(n)).to_string();
    let doc = |issue: i64, due: i64| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": day(issue), "due_date": day(due), "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000",
                "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })
    };
    let late = b.ok("POST", &format!("{base}/invoices"), Some(doc(-20, -17))).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{late}/issue"), None).await;
    let schedule = json!({ "template": doc(0, 0), "frequency": "monthly", "start_date": day(0), "auto_issue": true, "auto_send": true });
    b.ok("POST", &format!("{base}/recurring"), Some(schedule)).await;
    b.ok("PUT", &format!("{base}/sales/settings"), Some(json!({ "reminders": { "enabled": true, "offsets": [14] } })))
        .await;

    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let copy = new_company(&mut b, "Copy of Falcon LLC").await;
    assert_eq!(restore(&mut b, &copy, &parts, ZIP_PW, true).await["status"], "restored");
    let mails = || inbox.lock().unwrap().iter().filter(|m| m.contains(&buyer)).count();
    let issued = async |b: &mut Browser, base: &str| {
        let all = b.ok("GET", &format!("{base}/invoices"), None).await;
        all.as_array().unwrap().iter().filter(|i| i["status"] == "issued").count()
    };
    assert_eq!(b.ok("GET", &copy, None).await["automation_paused"], true);
    assert_eq!(b.ok("POST", &format!("{copy}/automation/run"), None).await["skipped"], "restored");
    assert_eq!((issued(&mut b, &copy).await, mails()), (1, 0), "only the invoice of the backup");
    // The live company is not held.
    assert!(b.ok("GET", &base, None).await["automation_paused"].is_null());
    let ran = b.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(
        (&ran["sales"]["recurring"]["sent"], &ran["sales"]["reminders"]["sent"]),
        (&json!(1), &json!(1)),
        "{ran}"
    );
    assert_eq!((issued(&mut b, &base).await, mails()), (2, 2));

    // Resumed by an admin, never by an accountant, the copy does its own due work.
    let mate = format!("acc-{run}@falcon.ae");
    let invite =
        b.ok("POST", &format!("{copy}/invitations"), Some(json!({ "email": mate, "role": "accountant" }))).await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &mate, PW).await;
    verify_email(&mut acc, &inbox, &mate).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(acc.call("POST", &format!("{copy}/automation/resume"), None).await.0, StatusCode::FORBIDDEN);
    b.ok("POST", &format!("{copy}/automation/resume"), None).await;
    let ran = b.ok("POST", &format!("{copy}/automation/run"), None).await;
    assert_eq!(
        (&ran["sales"]["recurring"]["sent"], &ran["sales"]["reminders"]["sent"]),
        (&json!(1), &json!(1)),
        "{ran}"
    );
    let resumed = b.ok("GET", &format!("{copy}/audit?action=automation.resumed"), None).await;
    assert_eq!(resumed.as_array().unwrap().len(), 1);
}

/// What a rule already did for an invoice comes back with the backup: the overdue invoice whose collection task was made
/// before the backup gets no second one when the restored company's automatic work resumes.
#[tokio::test]
async fn a_restored_rule_does_not_repeat_its_task() {
    let Some((db, mut b)) = backup_owner().await else { return };
    let base = new_company(&mut b, "Falcon Trading LLC").await;
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = b.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let day = |n: i64| (fiscenvo::invoices::today() + time::Duration::days(n)).to_string();
    let late = json!({ "kind": "invoice", "customer_id": customer, "issue_date": day(-40), "due_date": day(-30), "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] });
    let late = b.ok("POST", &format!("{base}/invoices"), Some(late)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{late}/issue"), None).await;
    let rule = json!({ "name": "Collect", "object": "invoice", "event": "overdue", "days": 5,
                       "actions": [{ "kind": "task", "text": "Collect {number}" }] });
    b.ok("POST", &format!("{base}/automation-rules"), Some(rule)).await;
    let tasks = async |b: &mut Browser, base: &str| {
        let all = b.ok("GET", &format!("{base}/crm/tasks?scope=all"), None).await;
        all.as_array().unwrap().iter().filter(|t| t["title"].as_str().unwrap().starts_with("Collect")).count()
    };
    b.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(tasks(&mut b, &base).await, 1);
    let parts: Vec<_> = export(&mut b, &base, 1).await.into_iter().map(|(_, b)| b).collect();
    let copy = new_company(&mut b, "Copy of Falcon LLC").await;
    assert_eq!(restore(&mut b, &copy, &parts, ZIP_PW, true).await["status"], "restored");
    b.ok("POST", &format!("{copy}/automation/resume"), None).await;
    let dest: Uuid = copy.rsplit('/').next().unwrap().parse().unwrap();
    let due = "UPDATE automation_rules SET next_run = current_date - 1 WHERE company_id = $1";
    assert_eq!(sqlx::query(due).bind(dest).execute(&db).await.unwrap().rows_affected(), 1, "the rule came back");
    b.ok("POST", &format!("{copy}/automation/run"), None).await;
    let ran: bool =
        sqlx::query_scalar("SELECT bool_and(next_run > current_date - 1) FROM automation_rules WHERE company_id = $1")
            .bind(dest)
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(ran, "the rule ran");
    assert_eq!(tasks(&mut b, &copy).await, 1);
}

/// The readiness check counts a full backup only when every part of it arrived, not one that failed or was left: a part
/// whose download broke off, at its first bytes too, is still there to be downloaded again.
#[tokio::test]
async fn a_backup_counts_once_every_part_is_downloaded() {
    let Some((db, mut b)) = backup_owner().await else { return };
    let base = new_company(&mut b, "Falcon Trading LLC").await;
    // Three incompressible receipts in 1 MB parts: several parts.
    for n in 0..3 {
        let file = json!({ "filename": format!("scan-{n}.pdf"), "file": pdf(900_000, n + 1) });
        b.ok("POST", &format!("{base}/files"), Some(file)).await;
    }
    let counted = async |b: &mut Browser| {
        let r = b.ok("GET", &format!("{base}/certification"), None).await;
        r["items"].as_array().unwrap().iter().find(|i| i["key"] == "recent_backup").unwrap()["ok"].clone()
    };
    let body = json!({ "password": PW, "zip_password": ZIP_PW, "part_size_mb": 1 });
    let job = b.ok("POST", &format!("{base}/backup/export"), Some(body)).await["id"].as_str().unwrap().to_string();
    let done = wait(&mut b, &base, &job).await;
    let parts = done["info"]["parts"].as_array().unwrap().clone();
    assert!(parts.len() > 1, "{done}");
    assert_eq!(counted(&mut b).await, false, "made, not downloaded");
    // The job is kept an hour from its last activity: a part read or confirmed in its last minute starts the hour again.
    let last_minute = async || {
        sqlx::query("UPDATE backup_jobs SET expires_at = now() + interval '1 minute' WHERE id = $1::uuid")
            .bind(&job)
            .execute(&db)
            .await
            .unwrap();
    };
    let an_hour_left = async || -> bool {
        sqlx::query_scalar("SELECT expires_at > now() + interval '59 minutes' FROM backup_jobs WHERE id = $1::uuid")
            .bind(&job)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    for (i, p) in parts.iter().enumerate() {
        assert_eq!(counted(&mut b).await, false, "{i} of {} parts downloaded", parts.len());
        let path = format!("{base}/backup/jobs/{job}/parts/{}", p["n"]);
        // The connection closes once the server has prepared the first bytes: a part under 4 MiB is a single chunk.
        let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("GET", &path, "", true)).await.unwrap();
        let mut body = res.into_body();
        assert!(http_body_util::BodyExt::frame(&mut body).await.unwrap().is_ok());
        drop(body);
        last_minute().await;
        let (status, part) = bytes(&b, &path).await;
        assert_eq!((status, part.len() as u64), (StatusCode::OK, p["size"].as_u64().unwrap()));
        assert!(an_hour_left().await, "downloaded");
        assert_eq!(counted(&mut b).await, false, "nobody said it arrived");
        let received = format!("{path}/received");
        let (status, e) = b.call("POST", &received, Some(json!({ "size": part.len() - 1 }))).await;
        assert_eq!((status, &e["fields"]["size"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid")));
        last_minute().await;
        for _ in 0..2 {
            b.ok("POST", &received, Some(json!({ "size": part.len() }))).await;
        }
        assert!(an_hour_left().await, "confirmed");
        assert_eq!(bytes(&b, &path).await.0, StatusCode::GONE);
    }
    assert_eq!(counted(&mut b).await, true);
    let audit = b.ok("GET", &format!("{base}/audit?action=data."), None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["data.exported", "data.export_started"]);
}

/// A restore whose server died is failed for everyone by the same test once it has been silent for ten minutes: the
/// uploads can be checked again, more can be uploaded, and it does not hold up the company's next job.
#[tokio::test]
async fn an_interrupted_restore_can_be_checked_again() {
    let Some((db, mut b)) = backup_owner().await else { return };
    let parts = sample_backup(&mut b).await;
    let target = new_company(&mut b, "Falcon Restored LLC").await;
    let id = upload(&mut b, &target, &parts).await;
    let path = format!("{target}/backup/jobs/{id}");
    let silent = async |minutes: i32| {
        let sql = "UPDATE backup_jobs SET status = 'restoring', updated_at = now() - make_interval(mins => $2) WHERE id = $1::uuid";
        sqlx::query(sql).bind(&id).bind(minutes).execute(&db).await.unwrap();
    };
    let run = |dry: bool| json!({ "password": ZIP_PW, "dry_run": dry });
    // Nine minutes: it may still be at work.
    silent(9).await;
    assert_eq!(b.ok("GET", &path, None).await["status"], "restoring");
    let (status, err) = b.call("POST", &format!("{path}/run"), Some(run(true))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_checked")));
    silent(11).await;
    let j = b.ok("GET", &path, None).await;
    assert_eq!((j["status"].as_str(), j["info"]["error"].as_str()), (Some("failed"), Some("interrupted")), "{j}");
    let (status, err) = b.call("POST", &format!("{path}/run"), Some(run(false))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_checked")), "checked first");
    b.ok("POST", &format!("{path}/run"), Some(run(true))).await;
    assert_eq!(wait(&mut b, &target, &id).await["status"], "checked");
    silent(11).await;
    let chunk = json!({ "file": 1, "seq": 4000, "data": "AA==" });
    b.ok("POST", &format!("{path}/chunks"), Some(chunk)).await;
    assert_eq!(b.ok("GET", &path, None).await["status"], "uploading");
    // Nothing lies between the restored records and the job's end that a server could stop in: one transaction wrote both.
    let target = new_company(&mut b, "Falcon Whole LLC").await;
    let whole = restore(&mut b, &target, &parts, ZIP_PW, true).await;
    assert!(whole["status"] == "restored" && whole["info"]["restored"].as_u64() > Some(0), "{whole}");
    let together: bool = sqlx::query_scalar(
        "SELECT j.xmin = a.xmin FROM backup_jobs j JOIN audit_log a ON a.company_id = j.company_id \
         AND a.action = 'data.imported' WHERE j.id = $1::uuid",
    )
    .bind(whole["id"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(together);
}
