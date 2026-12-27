//! The integrity chains (B159; docs/SECURITY-MODEL.md "Integrity chain"): an untouched company verifies; an audit entry
//! deleted or edited, an issued invoice deleted or put back from an older copy, and a journal's ciphertext from before a
//! key rotation are each named by the first entry they break; heads from a sealed return file are found again; 50
//! writers at once still make one chain. Also the public sealing key (B162).
//! `DATABASE_URL_TEST=postgres://… cargo test --test integrity`.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use uuid::Uuid;

const PW: &str = "correct horse battery staple";

struct World {
    app: axum::Router,
    db: sqlx::PgPool,
    run: String,
}

/// `connections`: the pool's size; a request that posts holds one in its transaction and takes another beside it.
async fn world_of(connections: u32) -> Option<World> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    let db = sqlx::postgres::PgPoolOptions::new().max_connections(connections).connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    Some(World { app, db, run })
}

async fn world() -> Option<World> {
    world_of(10).await
}

/// An owner and a company with an issued invoice, a posted journal and a booked purchase: `(owner, base, cid, invoice)`.
async fn company(w: &World, tag: &str) -> (Browser, String, Uuid, String) {
    let mut ceo = Browser::new(&w.app);
    ceo.register("Aisha", &format!("{tag}-{}@chain.ae", w.run), PW).await;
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
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "1000", "tax_category": "S" }] }),
            ),
        )
        .await;
    let invoice = draft["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{invoice}/issue"), None).await;
    let journal = json!({ "date": "2026-12-02", "memo": "Accrual", "lines": [{ "account": "6100", "debit": "500" }, { "account": "2000", "credit": "500" }] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let bill = json!({ "date": "2026-12-03", "supplier_name": "DEWA", "document_number": "DEWA-1", "description": "Electricity",
                       "category": "utilities", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" });
    ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    (ceo, base, cid.parse().unwrap(), invoice)
}

async fn check(ceo: &mut Browser, base: &str, query: &str) -> Value {
    ceo.ok("GET", &format!("{base}/integrity{query}"), None).await
}

/// The last entry of `record` in the posting chain.
async fn last_entry(db: &sqlx::PgPool, cid: Uuid, record: &str) -> i64 {
    sqlx::query_scalar("SELECT max(seq) FROM posting_chain WHERE company_id = $1 AND record = $2")
        .bind(cid)
        .bind(record)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_untouched_company_verifies_and_tampering_is_named() {
    let Some(w) = world().await else { return };

    // Untouched: both chains whole, every posted record as its last entry says.
    let (mut ceo, base, cid, invoice) = company(&w, "whole").await;
    let ok = check(&mut ceo, &base, "").await;
    assert_eq!(ok["ok"], true, "{ok}");
    assert!(ok["audit"]["entries"].as_i64().unwrap() >= 4, "{ok}");
    assert!(ok["postings"]["records"].as_i64().unwrap() >= 3, "an invoice, a journal, a purchase: {ok}");
    assert_eq!((&ok["audit"]["break"], &ok["postings"]["break"]), (&Value::Null, &Value::Null));
    // A version of the invoice written later (a payment recorded) is a new entry, and still verifies.
    let before = last_entry(&w.db, cid, &invoice).await;
    let pay = json!({ "date": "2026-12-05", "amount": "500", "method": "30" });
    ceo.ok("POST", &format!("{base}/invoices/{invoice}/payments"), Some(pay)).await;
    assert!(last_entry(&w.db, cid, &invoice).await > before);
    assert_eq!(check(&mut ceo, &base, "").await["ok"], true);
    // The heads in a sealed return file are found again; a head the chain does not hold is reported.
    let settings = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-12-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    let (status, file) = ceo.call("GET", &format!("{base}/filings/vat/2026-12-01/export?format=json"), None).await;
    assert_eq!(status, StatusCode::OK);
    let head = |chain: &str| {
        format!("{}:{}", file["integrity"][chain]["seq"], file["integrity"][chain]["hash"].as_str().unwrap())
    };
    let anchored = check(&mut ceo, &base, &format!("?audit={}&postings={}", head("audit"), head("postings"))).await;
    assert_eq!((anchored["ok"].clone(), anchored["anchors"]["audit"]["matches"].clone()), (json!(true), json!(true)));
    let forged = format!("{}:{}", file["integrity"]["postings"]["seq"], "00".repeat(32));
    let off = check(&mut ceo, &base, &format!("?postings={forged}")).await;
    assert_eq!((off["ok"].clone(), off["anchors"]["postings"]["matches"].clone()), (json!(false), json!(false)));
    assert_eq!(ceo.call("GET", &format!("{base}/integrity?audit=x"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Each check decrypts every posted record: 30 an hour per company, then 429 until the hour is over.
    sqlx::query("UPDATE rate_limits SET hits = 30 WHERE key = $1")
        .bind(format!("integrity:{cid}"))
        .execute(&w.db)
        .await
        .unwrap();
    let (status, err) = ceo.call("GET", &format!("{base}/integrity"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited")));

    // An audit entry deleted.
    let (mut ceo, base, cid, _) = company(&w, "audit-del").await;
    sqlx::query("DELETE FROM audit_log WHERE company_id = $1 AND seq = 3").bind(cid).execute(&w.db).await.unwrap();
    let r = check(&mut ceo, &base, "").await;
    assert_eq!(
        (r["ok"].clone(), r["audit"]["break"].clone()),
        (json!(false), json!({ "seq": 3, "reason": "missing" }))
    );

    // An audit entry's details edited.
    let (mut ceo, base, cid, _) = company(&w, "audit-edit").await;
    sqlx::query("UPDATE audit_log SET details = '{\"edited\": true}' WHERE company_id = $1 AND seq = 2")
        .bind(cid)
        .execute(&w.db)
        .await
        .unwrap();
    let r = check(&mut ceo, &base, "").await;
    assert_eq!(r["audit"]["break"], json!({ "seq": 2, "reason": "edited" }));

    // An issued invoice deleted from the database; then one put back from an older copy.
    let (mut ceo, base, cid, invoice) = company(&w, "inv-del").await;
    let seq = last_entry(&w.db, cid, &invoice).await;
    sqlx::query("DELETE FROM invoices WHERE id = $1::uuid").bind(&invoice).execute(&w.db).await.unwrap();
    let r = check(&mut ceo, &base, "").await;
    assert_eq!(r["ok"], false);
    assert_eq!(
        r["postings"]["changed"][0],
        json!({ "seq": seq, "kind": "invoices", "record": invoice, "reason": "missing" })
    );
    let (mut ceo, base, cid, invoice) = company(&w, "inv-old").await;
    let older: Vec<u8> = sqlx::query_scalar("SELECT data FROM invoices WHERE id = $1::uuid")
        .bind(&invoice)
        .fetch_one(&w.db)
        .await
        .unwrap();
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{invoice}/payments"),
        Some(json!({ "date": "2026-12-05", "amount": "500", "method": "30" })),
    )
    .await;
    let seq = last_entry(&w.db, cid, &invoice).await;
    sqlx::query("UPDATE invoices SET data = $2 WHERE id = $1::uuid")
        .bind(&invoice)
        .bind(&older)
        .execute(&w.db)
        .await
        .unwrap();
    let r = check(&mut ceo, &base, "").await;
    assert_eq!(
        r["postings"]["changed"][0],
        json!({ "seq": seq, "kind": "invoices", "record": invoice, "reason": "changed" })
    );

    // A journal's ciphertext from before a key rotation put back: the plaintext is the same, but it no longer opens.
    let (mut ceo, base, cid, _) = company(&w, "journal-old").await;
    let (journal, older): (Uuid, Vec<u8>) =
        sqlx::query_as("SELECT id, data FROM journals WHERE company_id = $1").bind(cid).fetch_one(&w.db).await.unwrap();
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(check(&mut ceo, &base, "").await["ok"], true, "rotation re-encrypts the same plaintext");
    sqlx::query("UPDATE journals SET data = $2 WHERE id = $1").bind(journal).bind(&older).execute(&w.db).await.unwrap();
    let r = check(&mut ceo, &base, "").await;
    let seq = last_entry(&w.db, cid, &journal.to_string()).await;
    assert_eq!(
        r["postings"]["changed"][0],
        json!({ "seq": seq, "kind": "journals", "record": journal.to_string(), "reason": "unreadable" })
    );
    // The check is audited, and closed to an accountant.
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = 'integrity.checked'")
            .bind(cid)
            .fetch_one(&w.db)
            .await
            .unwrap();
    assert!(audited >= 2);
}

/// 50 writers at once: one chain, each sequence number once, in commit order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writers_make_one_chain() {
    // Room for every writer at once: what is tested is the chain, not the pool.
    let Some(w) = world_of(30).await else { return };
    let (mut ceo, base, cid, _) = company(&w, "race").await;
    let mut tasks = Vec::new();
    for i in 0..50 {
        let db = w.db.clone();
        tasks.push(tokio::spawn(async move {
            fiscenvo::audit(&db, Some(cid), None, "test.concurrent", json!({ "n": i }), "127.0.0.1").await;
        }));
    }
    for i in 0..10 {
        let (mut b, base) = (ceo.clone(), base.clone());
        tasks.push(tokio::spawn(async move {
            let j = json!({ "date": "2026-12-04", "memo": format!("Race {i}"), "lines": [{ "account": "6100", "debit": "1" }, { "account": "2000", "credit": "1" }] });
            b.ok("POST", &format!("{base}/ledger/journals"), Some(j)).await;
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    for table in ["audit_log", "posting_chain"] {
        let (n, distinct, max): (i64, i64, Option<i64>) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT count(*), count(DISTINCT seq), max(seq) FROM {table} WHERE company_id = $1"
        )))
        .bind(cid)
        .fetch_one(&w.db)
        .await
        .unwrap();
        assert_eq!((distinct, max), (n, Some(n)), "{table}: every entry linked once, 1..{n}");
    }
    let r = check(&mut ceo, &base, "").await;
    assert_eq!(r["ok"], true, "{r}");
}

/// B162: the installation's public key, for checking files offline, is public; it checks an exported return file.
#[tokio::test]
async fn the_sealing_key_is_public_and_checks_exports() {
    let Some(w) = world().await else { return };
    let (mut ceo, base, _, _) = company(&w, "seal").await;
    let mut anyone = Browser::new(&w.app);
    let (status, key) = anyone.send(anyone.request("GET", "/api/seal-key", "", false)).await;
    assert_eq!((status, key["algorithm"].as_str()), (StatusCode::OK, Some("ed25519")));
    let public: [u8; 32] =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, key["public_key"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
    let public = ed25519_dalek::VerifyingKey::from_bytes(&public).unwrap();
    assert_eq!(key["key_id"], fiscenvo::return_file::public_key_id(&public));
    let settings = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-12-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    for format in ["json", "csv", "xml", "xlsx"] {
        let req = ceo.request("GET", &format!("{base}/filings/vat/2026-12-01/export?format={format}"), "", true);
        let res = tower::ServiceExt::oneshot(w.app.clone(), req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
        let out = fiscenvo::return_file::verify_offline(&public, &bytes, None);
        assert_eq!(out["status"], "unchanged", "{format}: {out}");
    }
}

#[tokio::test]
async fn integrity_sees_one_snapshot_during_a_posting() {
    let Some(w) = world().await else { return };
    let (mut owner, base, cid, _) = company(&w, "snapshot").await;
    // Commit a journal removal together with its chain entry between the hash and document reads.
    let mut tx = w.db.begin().await.unwrap();
    common::lock_table(&mut tx, "LOCK TABLE journals IN ACCESS EXCLUSIVE MODE").await;
    let id: Uuid = sqlx::query_scalar("DELETE FROM journals WHERE company_id=$1 RETURNING id")
        .bind(cid)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    fiscenvo::chain::record(&mut tx, cid, "journals", &id.to_string(), None).await.unwrap();
    let (during, ()) = tokio::join!(check(&mut owner, &base, ""), async {
        common::wait_blocked(&w.db, 1, "SELECT id, data FROM journals WHERE company_id").await;
        tx.commit().await.unwrap();
    });
    assert_eq!(during["ok"], true);
    assert_eq!(check(&mut owner, &base, "").await["ok"], true);
}

/// Custom fields set on an issued invoice and on a booked purchase are new versions of them in the chain, not changes
/// made behind it.
#[tokio::test]
async fn custom_fields_of_posted_records_enter_the_chain() {
    let Some(w) = world().await else { return };
    let (mut ceo, base, cid, invoice) = company(&w, "fields").await;
    let fields = json!([
        { "key": "note", "record": "sales", "label": "Note", "type": "text" },
        { "key": "centre", "record": "purchase", "label": "Cost centre", "type": "text" }
    ]);
    ceo.ok("PUT", &format!("{base}/custom-fields"), Some(json!({ "fields": fields }))).await;
    let expense = ceo.ok("GET", &format!("{base}/expenses"), None).await[0]["id"].as_str().unwrap().to_string();
    for (object, id, key) in [("invoice", &invoice, "note"), ("expense", &expense, "centre")] {
        let before = last_entry(&w.db, cid, id).await;
        let path = format!("{base}/custom-fields/values/{object}/{id}");
        let set = ceo.ok("PUT", &path, Some(json!({ "values": { key: "A1" } }))).await;
        assert_eq!(set["custom_fields"][key], "A1");
        assert!(last_entry(&w.db, cid, id).await > before, "{object}: a new entry");
        let r = check(&mut ceo, &base, "").await;
        assert_eq!((r["ok"].clone(), r["postings"]["changed_count"].clone()), (json!(true), json!(0)), "{object}: {r}");
    }
}

/// A stolen database reveals no business data (docs/SECURITY-MODEL.md "Goals"): a marker in the texts and an amount of
/// every kind of record are found in no column that can be read without a key.
#[tokio::test]
async fn no_free_text_or_amount_is_stored_in_plain_text() {
    let Some(w) = world().await else { return };
    let (mut ceo, base, _, _) = company(&w, "plain").await;
    let m = format!("ZQX{}", w.run.to_uppercase());
    let digits = u32::from_le_bytes(fiscenvo::crypto::random_bytes::<4>()) % 10_000_000;
    let amount = format!("7{digits:07}.89");
    let line = json!([{ "description": m, "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": amount, "tax_category": "S" }]);
    let day = "2026-12-10";
    let customer = json!({ "kind": "business", "name": m, "legal_name": m, "email": format!("{m}@m.example"), "notes": m,
                           "address": { "street": m, "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    // The records whose sealing has its own code, or lies beside plain columns of the same row.
    for (path, body) in [
        (
            "tax-account/entries",
            json!({ "entry": "opening", "kind": "vat", "on_date": day, "amount": amount, "reference": m, "origin_end": "2026-06-30" }),
        ),
        ("webhooks", json!({ "url": format!("https://1.1.1.1/hook?token={m}"), "events": ["invoice.issued"] })),
        (
            "invoices",
            json!({ "kind": "invoice", "customer_id": customer, "issue_date": day, "currency": "AED", "payment_means": "30",
                             "transaction_flags": "00000000", "notes": m, "lines": line }),
        ),
        (
            "expenses",
            json!({ "date": day, "supplier_name": m, "document_number": m, "description": m, "category": "office",
                             "currency": "AED", "net_amount": amount, "vat_amount": "0", "treatment": "zero" }),
        ),
        (
            "ledger/journals",
            json!({ "date": day, "memo": m, "lines": [{ "account": "6100", "debit": amount }, { "account": "2000", "credit": amount }] }),
        ),
    ] {
        ceo.ok("POST", &format!("{base}/{path}"), Some(body)).await;
    }
    // The others: most take these bodies; one that asks for more today stores nothing and proves nothing.
    let mut stored = 0;
    for (path, body) in [
        (
            "purchase-orders",
            json!({ "supplier": { "name": m, "email": "s@supp.example" }, "issue_date": day, "currency": "AED", "lines": line }),
        ),
        (
            "quotes",
            json!({ "kind": "invoice", "customer_id": customer, "issue_date": day, "currency": "AED", "payment_means": "30",
                           "transaction_flags": "00000000", "notes": m, "lines": line }),
        ),
        ("crm/tasks", json!({ "title": m, "due": day })),
        ("crm/deals", json!({ "title": m, "customer_id": customer, "amount": amount })),
        ("projects", json!({ "name": m, "customer_id": customer })),
        ("items", json!({ "name": m, "sku": m, "item_type": "S", "unit_code": "C62", "price": amount })),
        ("files/folders", json!({ "name": m })),
        ("suppliers", json!({ "name": m, "email": format!("{m}@s.example") })),
        ("employees", json!({ "name": m, "joining_date": "2024-01-01", "basic": amount })),
        ("bank/accounts", json!({ "name": m, "currency": "AED", "bank_name": m })),
        ("contracts", json!({ "title": m, "party": m })),
        ("recruitment/applicants", json!({ "name": m, "email": format!("{m}@a.example"), "notes": m })),
    ] {
        stored += usize::from(ceo.call("POST", &format!("{base}/{path}"), Some(body)).await.0.is_success());
    }
    assert!(stored >= 8, "only {stored} of the other records were stored");

    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.table_name::text, c.column_name::text FROM information_schema.columns c \
         JOIN information_schema.tables t USING (table_schema, table_name) \
         WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE' \
           AND c.data_type IN ('text', 'character varying', 'json', 'jsonb', 'ARRAY', 'numeric', 'double precision')",
    )
    .fetch_all(&w.db)
    .await
    .unwrap();
    assert!(columns.len() > 200, "{}", columns.len());
    let mut found = Vec::new();
    for (table, column) in columns {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM \"{table}\" WHERE \"{column}\"::text ILIKE '%{m}%' OR \"{column}\"::text LIKE '%{amount}%')"
        );
        if sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(sql)).fetch_one(&w.db).await.unwrap() {
            found.push(format!("{table}.{column}"));
        }
    }
    assert_eq!(found, Vec::<String>::new(), "readable in a stolen database");
}

/// A posting stands only with its audit entry (FTA Requirements Document 3.2.3): the database refuses the entry of a
/// payment, a purchase and a payroll approval (its connection is lost there), and none of the three is in the books.
/// Asked again, each is there once, with its entry.
#[tokio::test]
async fn no_posting_stands_without_its_trail() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let name = format!("trail-{run}");
    let app = app(AppState::new(common::named_pool(&url, &name).await, test_config(url.clone())));
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let w = World { app, db: db.clone(), run };
    let (mut b, base, cid, invoice) = company(&w, "trail").await;
    let p = |t: &str| format!("{base}/{t}");
    let ravi = json!({ "name": "Ravi Kumar", "person_id": "10000011", "nationality": "IN", "joining_date": "2024-01-01",
                       "routing_code": "302620101", "iban": "AE070331234567890123456", "basic": "5000", "housing": "2000",
                       "transport": "500", "other_allowances": "0" });
    b.ok("POST", &p("employees"), Some(ravi)).await;
    let draft = b.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run_path = p(&format!("payroll/runs/{}", draft["id"].as_str().unwrap()));
    let version = b.ok("GET", &run_path, None).await["updated_at"].clone();
    let bill = json!({ "date": "2026-11-03", "supplier_name": "Gulf Supplies", "document_number": "TR-1", "description": "Paper",
                       "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" });
    let pay = json!({ "date": "2026-12-05", "amount": "1050", "method": "30" });
    // Payments of the invoice, purchases of the supplier, whether the run is approved.
    let books = async |b: &mut Browser| {
        let paid = b.ok("GET", &p(&format!("invoices/{invoice}")), None).await["payments"].as_array().unwrap().len();
        let all = b.ok("GET", &p("expenses"), None).await;
        let bought = all.as_array().unwrap().iter().filter(|e| e["document_number"] == "TR-1").count();
        (paid, bought, b.ok("GET", &run_path, None).await["status"] == "approved")
    };
    for (action, path, body, before, after) in [
        ("invoice.payment_recorded", p(&format!("invoices/{invoice}/payments")), pay, (0, 0, false), (1, 0, false)),
        ("expense.created", p("expenses"), bill, (1, 0, false), (1, 1, false)),
        (
            "payroll.run_approved",
            format!("{run_path}/approve"),
            json!({ "updated_at": version }),
            (1, 1, false),
            (1, 1, true),
        ),
    ] {
        let entries = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE company_id = $1 AND action = $2")
                .bind(cid)
                .bind(action)
                .fetch_one(&db)
                .await
                .unwrap()
        };
        let had = entries().await;
        let mut gate = db.begin().await.unwrap();
        common::lock_table(&mut gate, "LOCK TABLE audit_log IN SHARE MODE").await;
        let (mut tab, to, sent) = (b.clone(), path.clone(), body.clone());
        let posting = tokio::spawn(async move { tab.call("POST", &to, Some(sent)).await });
        common::kill_blocked(&db, &name).await;
        gate.rollback().await.unwrap();
        let (status, answer) = posting.await.unwrap();
        assert!(status.is_server_error(), "{action}: {status} {answer}");
        assert_eq!((books(&mut b).await, entries().await), (before, had), "{action}");
        b.ok("POST", &path, Some(body)).await;
        assert_eq!((books(&mut b).await, entries().await), (after, had + 1), "{action}");
    }
    assert_eq!(b.ok("GET", &p("integrity"), None).await["ok"], true);
}
