//! Scenario 7, two people at once: the same invoice, expense or timesheet edited together, an invoice
//! issued or paid twice, one bank line matched twice or two lines matched to one invoice, the last unit sold
//! at two tills and one offline sale synced from two tabs. Every race ends in one write and a conflict
//! (or the same answer twice), never in a double posting: the books are checked after each round.

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

const ROUNDS: usize = 5;

/// A second tab of the same signed-in member.
fn tab(u: &User) -> User {
    User { b: u.b.clone(), name: format!("{} (2nd tab)", u.name), email: u.email.clone(), id: u.id.clone() }
}

/// Exactly one of two answers succeeded: `(winner, loser)`.
fn one_wins(x: (StatusCode, Value), y: (StatusCode, Value), what: &str) -> ((StatusCode, Value), (StatusCode, Value)) {
    assert!(x.0.is_success() != y.0.is_success(), "{what}: exactly one succeeds: {x:?} / {y:?}");
    if x.0.is_success() { (x, y) } else { (y, x) }
}

async fn company() -> Option<(Co, User)> {
    let mut co = Co::start(
        "ليلى الهاشمي",
        profile("Bayt Al Khaleej Trading LLC", "بيت الخليج للتجارة ذ.م.م", "100123456700003"),
    )
    .await?;
    co.owner
        .put(
            &co.p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    let acc = co.member("Yousef Al Marri", "accountant", None).await;
    Some((co, acc))
}

async fn customer(u: &mut User, co: &Co) -> String {
    id(&u
        .post(
            &co.p("customers"),
            json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "legal_name_ar": "واحة التجزئة ذ.م.م",
                    "trn": "100765432100003",
                    "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
        )
        .await)
}

fn invoice(customer: &str, date: &str, price: &str) -> Value {
    json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000",
            "lines": [{ "description": "Majlis furniture", "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": price, "tax_category": "S" }] })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_people_edit_the_same_invoice_expense_and_timesheet() {
    let Some((mut co, mut acc)) = company().await else { return };
    let base = co.base.clone();
    let now = today().to_string();
    let cust = customer(&mut acc, &co).await;

    for round in 0..ROUNDS {
        // --- The same draft invoice, both read before either saves -----------------------------------------
        let draft = acc.post(&co.p("invoices"), invoice(&cust, "2026-11-03", "1000")).await;
        let path = co.p(&format!("invoices/{}", id(&draft)));
        let (mut mine, mut theirs) = (co.owner.get(&path).await, acc.get(&path).await);
        mine["notes"] = json!(format!("Owner's note {round}"));
        theirs["lines"][0]["unit_price"] = json!("1200");
        let (x, y) =
            tokio::join!(co.owner.call("PUT", &path, Some(mine.clone())), acc.call("PUT", &path, Some(theirs.clone())));
        let (won, lost) = one_wins(x, y, "two saves of one draft");
        assert_eq!((lost.0, lost.1["error"].as_str()), (StatusCode::CONFLICT, Some("invoice_changed")), "{lost:?}");
        // The loser reloads, so a later save keeps the winner's change; a save of the stale copy is refused.
        let stale = if won.1["notes"].is_null() { mine } else { theirs };
        let err = acc.fails(StatusCode::CONFLICT, "PUT", &path, Some(stale)).await;
        assert_eq!(err["error"], "invoice_changed");
        let now_doc = acc.get(&path).await;
        assert_eq!(now_doc["updated_at"], won.1["updated_at"], "the winner's version stands");

        // --- The same purchase -------------------------------------------------------------------------------
        let bill = acc
            .post(
                &co.p("expenses"),
                json!({ "date": "2026-11-04", "supplier_name": "Emirates Office Supplies", "supplier_trn": "100222333444003",
                        "document_number": format!("EOS-{round}"), "description": "Printer paper", "category": "office",
                        "currency": "AED", "net_amount": "400", "vat_amount": "20", "treatment": "standard",
                        "paid_at": "2030-12-31" }),
            )
            .await;
        let path = co.p(&format!("expenses/{}", id(&bill)));
        let (mut mine, mut theirs) = (bill.clone(), bill.clone());
        mine["description"] = json!("Printer paper, 20 boxes");
        theirs["net_amount"] = json!("420");
        theirs["vat_amount"] = json!("21");
        let (x, y) = tokio::join!(co.owner.call("PUT", &path, Some(mine)), acc.call("PUT", &path, Some(theirs)));
        let (_, lost) = one_wins(x, y, "two saves of one purchase");
        assert_eq!((lost.0, lost.1["error"].as_str()), (StatusCode::CONFLICT, Some("expense_changed")), "{lost:?}");
        check_books(&mut co.owner, &base, &now, &format!("edits, round {round}"), Expect::default()).await;
    }

    // --- One day of the timesheet saved from two tabs at once: one entry for the day ------------------------
    let me = co.owner.get(&co.p("projects")).await["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == acc.name.as_str())
        .unwrap()["id"]
        .clone();
    let project = co
        .owner
        .post(
            &co.p("projects"),
            json!({ "name": "Showroom fit-out", "customer_id": cust, "billing": "project_rate", "hourly_rate": "350",
                    "members": [{ "user_id": me, "cost_rate": "120" }] }),
        )
        .await;
    let mut other = tab(&acc);
    for round in 0..ROUNDS {
        let date = format!("2026-11-{:02}", 9 + round);
        let cell = |minutes: u32| json!({ "project_id": project["id"], "date": date, "minutes": minutes });
        let sheet = co.p("timesheet");
        let (x, y) = tokio::join!(acc.call("PUT", &sheet, Some(cell(120))), other.call("PUT", &sheet, Some(cell(180))));
        assert!(x.0.is_success() || y.0.is_success(), "{x:?} / {y:?}");
        for r in [&x, &y] {
            assert!(r.0.is_success() || r.0 == StatusCode::CONFLICT, "{r:?}");
        }
        let entries = acc.get(&co.p(&format!("time-entries?from={date}&to={date}&mine=true"))).await;
        assert_eq!(entries.as_array().unwrap().len(), 1, "one entry for the day: {entries}");
        // The day can still be changed from the timesheet afterwards.
        acc.put(&co.p("timesheet"), cell(240)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn issuing_paying_and_matching_twice_posts_once() {
    let Some((mut co, mut acc)) = company().await else { return };
    let base = co.base.clone();
    let now = today().to_string();
    let cust = customer(&mut acc, &co).await;
    let bank = co.p("bank");
    let account = id(&co
        .owner
        .post(&format!("{bank}/accounts"), json!({ "name": "Emirates NBD current", "opening_balance": "0" }))
        .await);
    let mut numbers = Vec::new();
    let mut statement = Decimal::ZERO;
    let paid = |v: &Value| v["payments"].as_array().unwrap().len();

    for round in 0..ROUNDS {
        let day = 2 + 5 * round;
        // --- Issued twice at once: one number --------------------------------------------------------------
        let mut ids = Vec::new();
        for _ in 0..3 {
            let draft = acc.post(&co.p("invoices"), invoice(&cust, &format!("2026-11-{day:02}"), "1000")).await;
            let issue = co.p(&format!("invoices/{}/issue", id(&draft)));
            let (x, y) = tokio::join!(co.owner.call("POST", &issue, None), acc.call("POST", &issue, None));
            assert!(x.0.is_success() || y.0.is_success(), "{x:?} / {y:?}");
            let doc = acc.get(&co.p(&format!("invoices/{}", id(&draft)))).await;
            for r in [&x, &y].into_iter().filter(|r| r.0.is_success()) {
                assert_eq!(r.1["number"], doc["number"], "both answers name the one number");
            }
            numbers.push(doc["number"].as_str().unwrap().to_string());
            ids.push(id(&draft));
        }
        let [x_id, y_id, z_id] = <[String; 3]>::try_from(ids).unwrap();

        // --- Paid twice at once (the whole 1,050 each): one payment ------------------------------------------
        let pay = co.p(&format!("invoices/{x_id}/payments"));
        let cash = json!({ "date": format!("2026-11-{:02}", day + 1), "amount": "1050", "method": "10" });
        let (x, y) =
            tokio::join!(co.owner.call("POST", &pay, Some(cash.clone())), acc.call("POST", &pay, Some(cash.clone())));
        let (_, lost) = one_wins(x, y, "two payments of the whole invoice");
        assert!(lost.0.is_client_error(), "{lost:?}");
        assert_eq!(paid(&acc.get(&co.p(&format!("invoices/{x_id}"))).await), 1, "one payment");
        check_books(&mut co.owner, &base, &now, &format!("double payment, round {round}"), Expect::default()).await;

        // --- The bank: one line matched twice, two lines matched to one invoice -----------------------------
        let date = |d: usize| format!("{:02}/11/2026", d);
        let mut csv =
            "Account Statement\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n".to_string();
        for (n, inv) in ["Y", "Z1", "Z2"].iter().enumerate() {
            statement += dec("1050");
            csv +=
                &format!("{};TT FROM OASIS RETAIL {inv} R{round};R{round}-{n};;1,050.00;{statement}\n", date(day + 2));
        }
        acc.post(
            &format!("{bank}/accounts/{account}/import"),
            json!({ "content": csv, "format": null, "filename": format!("enbd-{round}.csv") }),
        )
        .await;
        let lines = acc.get(&format!("{bank}/transactions?account_id={account}&status=unmatched")).await;
        let line = |n: usize| {
            lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == format!("R{round}-{n}")).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let to = |inv: &str| json!({ "links": [{ "kind": "invoice", "id": inv }] });
        let m0 = format!("{bank}/transactions/{}/match", line(0));
        let (x, y) = tokio::join!(co.owner.call("POST", &m0, Some(to(&y_id))), acc.call("POST", &m0, Some(to(&y_id))));
        let (_, lost) = one_wins(x, y, "one line matched twice");
        assert_eq!((lost.0, lost.1["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")), "{lost:?}");
        assert_eq!(paid(&acc.get(&co.p(&format!("invoices/{y_id}"))).await), 1, "one payment from one line");
        let (m1, m2) =
            (format!("{bank}/transactions/{}/match", line(1)), format!("{bank}/transactions/{}/match", line(2)));
        let (x, y) = tokio::join!(co.owner.call("POST", &m1, Some(to(&z_id))), acc.call("POST", &m2, Some(to(&z_id))));
        let (won, lost) = one_wins(x, y, "two lines for one invoice");
        assert!(lost.0.is_client_error(), "{lost:?}");
        assert_eq!(paid(&acc.get(&co.p(&format!("invoices/{z_id}"))).await), 1, "one payment for one invoice");
        // The other line was a second invoice's payment after all.
        let other = if won.1["id"] == line(1) { &m2 } else { &m1 };
        let w = acc.post(&co.p("invoices"), invoice(&cust, &format!("2026-11-{day:02}"), "1000")).await;
        acc.post(&co.p(&format!("invoices/{}/issue", id(&w))), json!({})).await;
        acc.post(other, to(&id(&w))).await;
        check_books(&mut co.owner, &base, &now, &format!("bank matches, round {round}"), Expect::default()).await;
        check_bank(&mut co.owner, &base, &account, &now, statement, &format!("bank, round {round}")).await;
    }
    // One number per invoice, in one gapless series.
    let mut sorted = numbers.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), numbers.len(), "{numbers:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_tills_sell_the_last_unit_and_one_sale_syncs_from_two_tabs() {
    let Some((mut co, mut acc)) = company().await else { return };
    let base = co.base.clone();
    let now = today().to_string();
    let pos = co.p("pos");
    co.owner
        .put(&co.p("pos/settings"), json!({ "prefix": "BK-", "cashier_max_discount": "0", "cashier_refunds": false }))
        .await;
    let mut tills = Vec::new();
    for name in ["Hamad Al Shamsi", "Noura Al Ketbi"] {
        let mut u = co.member(name, "cashier", None).await;
        let device = format!("till-{}", tills.len() + 1);
        u.post(&format!("{pos}/sessions"), json!({ "float": "200", "device": device })).await;
        tills.push((u, device));
    }
    let [(mut a, dev_a), (mut b, dev_b)] = <[(User, String); 2]>::try_from(tills).ok().unwrap();
    let sale = |item: &str, device: &str| json!({ "lines": [{ "item_id": item, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "100" }], "device": device });
    let list = co.p("invoices");
    let invoices = async |u: &mut User| u.get(&list).await.as_array().unwrap().len();

    for round in 0..ROUNDS {
        // --- The last oud perfume on the shelf, sold at both tills at once ---------------------------------------
        let oud = acc
            .post(
                &co.p("items"),
                json!({ "name": format!("Oud perfume {round}"), "name_ar": "عطر العود", "item_type": "G", "unit_code": "H87",
                        "price": "80", "currency": "AED", "tax_category": "S", "track_stock": true }),
            )
            .await;
        let oud = id(&oud);
        acc.post(
            &co.p(&format!("items/{oud}/movements")),
            json!({ "kind": "opening", "date": "2026-10-01", "quantity": "1", "unit_cost": "35" }),
        )
        .await;
        let before = invoices(&mut acc).await;
        let s = format!("{pos}/sales");
        let (x, y) =
            tokio::join!(a.call("POST", &s, Some(sale(&oud, &dev_a))), b.call("POST", &s, Some(sale(&oud, &dev_b))));
        // Stock may go negative (ITEMS.md): both receipts stand, each moving one unit, numbered in its own series.
        let sold = [&x, &y].iter().filter(|r| r.0.is_success()).count();
        for r in [&x, &y] {
            assert!(r.0.is_success() || r.0.is_client_error(), "{r:?}");
        }
        assert_eq!(invoices(&mut acc).await, before + sold, "one document per receipt");
        let item = acc.get(&co.p(&format!("items/{oud}"))).await;
        assert_eq!(d(&item["stock"]["on_hand"]), Decimal::ONE - Decimal::from(sold), "{item}");
        check_books(&mut co.owner, &base, &now, &format!("last unit, round {round}"), Expect::default()).await;

        // --- One offline sale synced from two tabs at once: one document --------------------------------------
        let next = a.get(&pos).await["session"]["next_receipt"].as_u64().unwrap();
        let sold_at = fiscenvo::rfc3339(time::OffsetDateTime::now_utc() - time::Duration::seconds(20));
        let mut offline = sale(&oud, &dev_a);
        offline["lines"][0]["unit_price"] = json!("80");
        offline["offline"] = json!({ "seq": next, "sold_at": sold_at });
        offline["client_id"] = json!(format!("0192f000-0000-7000-8000-{:012}", 500 + round));
        let before = invoices(&mut acc).await;
        let mut other = tab(&a);
        let (x, y) =
            tokio::join!(a.call("POST", &s, Some(offline.clone())), other.call("POST", &s, Some(offline.clone())));
        assert!(x.0.is_success() || y.0.is_success(), "{x:?} / {y:?}");
        for r in [&x, &y] {
            assert!(r.0.is_success() || r.0 == StatusCode::CONFLICT, "{r:?}");
        }
        if x.0.is_success() && y.0.is_success() {
            assert_eq!(x.1["document"]["id"], y.1["document"]["id"], "the same receipt twice");
        }
        assert_eq!(invoices(&mut acc).await, before + 1, "one document for one sale");
        let item = acc.get(&co.p(&format!("items/{oud}"))).await;
        assert_eq!(d(&item["stock"]["on_hand"]), -Decimal::from(sold), "{item}");
        check_books(&mut co.owner, &base, &now, &format!("offline sync, round {round}"), Expect::default()).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn invoice_sale_serializes_with_register_and_purchase_changes() {
    let Some((mut co, mut acc)) = company().await else { return };
    let cust = customer(&mut acc, &co).await;
    let assets = co.p("ledger/fixed-assets");
    let base = co.base.clone();
    let now = today().to_string();
    for round in 0..20 {
        for action in ["rename", "reverse", "purchase_reverse", "uncapitalize", "delete"] {
            let manual = matches!(action, "rename" | "reverse");
            let mut body = if manual {
                json!({"name":"Van","cost":"60000","acquired":"2026-01-01","useful_life_months":60})
            } else {
                json!({"date":"2026-01-01","supplier_name":"Emirates Cars","document_number":format!("{round}-{action}"),"description":"Van","category":"other","net_amount":"60000","vat_amount":"0","treatment":"out_of_scope","capitalize":true,"useful_life_months":60})
            };
            let path = if manual { assets.clone() } else { co.p("expenses") };
            let aid = id(&acc.post(&path, body.clone()).await);
            let mut doc = invoice(&cust, "2026-06-15", "50000");
            doc["lines"][0]["asset_id"] = json!(aid);
            let draft = id(&acc.post(&co.p("invoices"), doc).await);
            let issue = co.p(&format!("invoices/{draft}/issue"));
            let edit = format!("{path}/{aid}");
            body["name"] = json!("Van 2");
            body["capitalize"] = json!(false);
            let (method, url, payload) = match action {
                "rename" | "uncapitalize" => ("PUT", edit, Some(body)),
                "delete" => ("DELETE", edit, None),
                _ => ("POST", format!("{edit}/reverse"), Some(json!({}))),
            };
            let (x, y) = tokio::join!(co.owner.call("POST", &issue, None), acc.call(method, &url, payload));
            let sold = x.0.is_success();
            if action == "rename" {
                assert!(sold && (y.0.is_success() || y.0 == StatusCode::CONFLICT), "{x:?} {y:?}");
            } else {
                let (_, lost) = one_wins(x, y, action);
                assert!(lost.0.is_client_error(), "{lost:?}");
            }
            if sold {
                let list = acc.get(&assets).await;
                let asset = list.as_array().unwrap().iter().find(|a| a["id"] == aid).unwrap();
                assert_eq!(asset["sale"]["invoice_id"], draft);
                let mut note = acc.post(&co.p(&format!("invoices/{draft}/credit-note")), json!({})).await;
                note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
                acc.put(&co.p(&format!("invoices/{}", id(&note))), note.clone()).await;
                acc.post(&co.p(&format!("invoices/{}/issue", id(&note))), json!({})).await;
                let list = acc.get(&assets).await;
                assert!(list.as_array().unwrap().iter().any(|a| a["id"] == aid && a["sale"]["returned"].is_string()));
            }
        }
        check_books(&mut co.owner, &base, &now, &format!("asset sales {round}"), Expect::default()).await;
    }
}

#[tokio::test]
async fn journal_and_approval_share_a_snapshot() {
    let Some((mut co, mut accountant)) = company().await else { return };
    co.owner.put(&co.p("approvals/settings"), json!({ "journals": { "enabled": true } })).await;
    let pending = accountant
        .post(
            &co.p("ledger/journals"),
            json!({
                "date": "2026-03-31", "memo": "March rent", "lines": [
                    {"account": "6900", "debit": "100000"}, {"account": "2500", "credit": "100000"}
                ]
            }),
        )
        .await;
    assert_eq!(pending["approval"], "pending");
    let id: uuid::Uuid = id(&pending).parse().unwrap();

    // Replay the commit of the two sealed rows just as the report starts reading journals.
    let mut conn = co.db.acquire().await.unwrap();
    for sql in [
        "CREATE TEMP TABLE saved_journal AS WITH j AS (DELETE FROM journals WHERE id=$1 RETURNING *) SELECT * FROM j",
        "CREATE TEMP TABLE saved_request AS WITH r AS (DELETE FROM approval_requests WHERE record_id=$1 RETURNING *) SELECT * FROM r",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *conn).await.unwrap();
    }
    let mut gate = sqlx::Connection::begin(&mut *conn).await.unwrap();
    sqlx::query("LOCK TABLE journals IN ACCESS EXCLUSIVE MODE").execute(&mut *gate).await.unwrap();
    sqlx::query("INSERT INTO journals SELECT * FROM saved_journal").execute(&mut *gate).await.unwrap();
    sqlx::query("INSERT INTO approval_requests SELECT * FROM saved_request").execute(&mut *gate).await.unwrap();
    let (during, ()) = tokio::join!(tb(&mut co.owner, &co.base, "2026-03-31"), async {
        crate::common::wait_blocked(&co.db, 1, "FROM journals").await;
        gate.commit().await.unwrap();
    });
    assert_eq!(during.get("6900"), Decimal::ZERO);
    co.owner.post(&co.p(&format!("ledger/journals/{id}/approve")), json!({})).await;
    assert_eq!(tb(&mut co.owner, &co.base, "2026-03-31").await.get("6900"), dec("100000"));
}

#[tokio::test]
async fn retention_can_be_released_or_written_off_only_once() {
    let Some((mut co, mut acc)) = company().await else { return };
    let cust = customer(&mut acc, &co).await;
    let now = today().to_string();
    for (vat, action) in
        [("on_release", "release"), ("on_release", "write-off"), ("upfront", "release"), ("upfront", "write-off")]
    {
        let mut input = invoice(&cust, &now, "1000");
        input["retention"] = json!({"vat":vat,"percent":"10"});
        let draft = acc.post(&co.p("invoices"), input).await;
        let path = co.p(&format!("invoices/{}", id(&draft)));
        acc.post(&format!("{path}/issue"), json!({})).await;
        // Hold both requests at their write transaction until both tabs have started.
        let mut gate = co.db.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM companies WHERE id=$1::uuid FOR UPDATE")
            .bind(&co.cid)
            .fetch_one(&mut *gate)
            .await
            .unwrap();
        let release = format!("{path}/retention/release");
        let other = format!("{path}/retention/{action}");
        let (x, y, ()) = tokio::join!(
            co.owner.call("POST", &release, Some(json!({"amount":"100"}))),
            acc.call("POST", &other, Some(json!({"amount":"100"}))),
            async {
                crate::common::wait_behind(&co.db, pid, 2).await;
                gate.commit().await.unwrap();
            }
        );
        let (_, lost) = one_wins(x, y, vat);
        assert_eq!(lost.1["fields"]["amount"], "out_of_range");
        // A release draft reserves what it bills; the retention is held until the release is issued.
        let left = acc.get(&path).await["retention_totals"].clone();
        assert_eq!(d(&left["held"]) - d(&left["being_invoiced"]), Decimal::ZERO, "{left}");
        assert_eq!(left["releasable"], false);
    }
}
