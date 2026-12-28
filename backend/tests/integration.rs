//! Wave 3 integration: custom fields through sales orders, delivery notes, supplier profiles, files and People
//! (checked where they enter, sealed, carried to the invoice, printed, exported); deliveries that take batches,
//! serials and bins and issue kits, with the invoice and credit note that follow them; the automation rule
//! events of orders, deliveries, stock and People, each once and with the loop guard; and files, the bell and
//! the assistant across areas. `DATABASE_URL_TEST=postgres://… cargo test --test integration`.
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, Inbox, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

async fn setup() -> Option<(sqlx::PgPool, Router, Inbox)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    Some((db.clone(), app(AppState::new(db, cfg)), inbox))
}

fn run_id() -> String {
    fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>())
}

fn day(offset: i64) -> String {
    (fiscenvo::invoices::today() + time::Duration::days(offset)).to_string()
}

fn d(v: &Value) -> Decimal {
    match v {
        Value::String(s) => s.parse().unwrap(),
        Value::Number(n) => n.to_string().parse().unwrap(),
        _ => Decimal::ZERO,
    }
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn field_err(r: &(StatusCode, Value), field: &str) -> Option<String> {
    (r.0 == StatusCode::UNPROCESSABLE_ENTITY).then(|| r.1["fields"][field].as_str().unwrap_or("").to_string())
}

/// An owner with a verified email and a VAT-registered company: (browser, base URL, user id).
async fn owner(app: &Router, inbox: &Inbox) -> (Browser, String, String) {
    let email = format!("ceo-{}@falcon.ae", run_id());
    let mut b = Browser::new(app);
    b.register("Aisha", &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let me = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    (b, format!("/api/companies/{cid}"), me)
}

/// A member invited with `role`, joined; with their user id.
async fn member(
    app: &Router,
    owner: &mut Browser,
    base: &str,
    inbox: &Inbox,
    name: &str,
    role: &str,
) -> (Browser, String) {
    let email = format!("{}-{}@falcon.ae", name.to_lowercase(), run_id());
    let token =
        owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await["token"]
            .as_str()
            .unwrap()
            .to_string();
    let mut b = Browser::new(app);
    b.register(name, &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    let uid = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    (b, uid)
}

async fn customer(b: &mut Browser, base: &str) -> String {
    id(&b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                          "email": "ap@oasis.ae",
                          "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await)
}

async fn item(b: &mut Browser, base: &str, name: &str, extra: Value) -> String {
    let mut body = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "25", "hs_code": "480256",
                           "cost": "10", "track_stock": true });
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    id(&b.ok("POST", &format!("{base}/items"), Some(body)).await)
}

fn goods(item: &str, qty: &str) -> Value {
    json!({ "description": "Goods", "item_type": "G", "hs_code": "480256", "quantity": qty, "unit_code": "H87",
            "unit_price": "25", "tax_category": "S", "item_id": item })
}

fn order(customer: &str, lines: Value, custom: Value) -> Value {
    json!({ "customer_id": customer, "issue_date": day(0), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "lines": lines, "custom_fields": custom })
}

async fn sealed(db: &sqlx::PgPool, sql: &str, id: &str) -> String {
    let id: uuid::Uuid = id.parse().unwrap();
    let data: Vec<u8> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).bind(id).fetch_one(db).await.unwrap();
    String::from_utf8_lossy(&data).to_string()
}

async fn raw(b: &Browser, path: &str) -> (StatusCode, String) {
    let res = b.app.clone().oneshot(b.request("GET", path, "", true)).await.unwrap();
    let status = res.status();
    (status, String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes()).to_string())
}

async fn bearer(app: &Router, token: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    use base64::Engine;
    format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// (lot, bin, quantity) of a `lots` array.
fn lots(v: &Value) -> Vec<(String, String, String)> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|l| {
                    let s = |k: &str| l[k].as_str().unwrap_or("").to_string();
                    (s("lot"), s("bin"), d(&l["quantity"]).normalize().to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn on_hand(item: &Value) -> Decimal {
    d(&item["stock"]["on_hand"])
}

#[tokio::test]
async fn custom_fields_through_orders_deliveries_suppliers_files_and_people() {
    let Some((db, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let url = |p: &str| format!("{base}/{p}");
    let saved = ceo.ok(
        "PUT",
        &url("custom-fields"),
        Some(json!({ "fields": [
            { "key": "po_ref", "record": "sales", "label": "PO reference", "label_ar": "مرجع أمر الشراء", "type": "text", "required": true, "print": true },
            { "key": "channel", "record": "sales", "label": "Channel", "type": "choice", "options": ["Showroom", "Online"] },
            { "key": "vehicle", "record": "delivery", "label": "Vehicle", "type": "text", "required": true, "print": true },
            { "key": "rating", "record": "supplier", "label": "Rating", "type": "choice", "options": ["A", "B"] },
            { "key": "confidential", "record": "file", "label": "Confidential", "type": "yes_no", "default": false },
            { "key": "badge", "record": "employee", "label": "Badge", "type": "text", "required": true }
        ] })),
    )
    .await;
    let r = ceo
        .call(
            "PUT",
            &url("custom-fields"),
            Some(json!({ "updated_at":saved["updated_at"], "fields": [{ "key": "x", "record": "supplier", "label": "X", "type": "text", "print": true }] })),
        )
        .await;
    assert_eq!(field_err(&r, "fields.0.print"), Some("not_supported".into()), "suppliers print nothing");
    let cust = customer(&mut ceo, &base).await;
    let paper = item(&mut ceo, &base, "Paper", json!({})).await;
    ceo.ok(
        "POST",
        &url(&format!("items/{paper}/movements")),
        Some(json!({ "kind": "opening", "date": day(-30), "quantity": "50", "unit_cost": "10" })),
    )
    .await;

    // --- Sales orders: checked like quotes, wherever they enter --------------------------------------------
    let lines = json!([goods(&paper, "3")]);
    let r = ceo.call("POST", &url("sales-orders"), Some(order(&cust, lines.clone(), json!({})))).await;
    assert_eq!(field_err(&r, "custom_fields.po_ref"), Some("required".into()));
    for (bad, key, code) in [
        (json!({ "po_ref": "PO-1", "channel": "Fax" }), "channel", "invalid_choice"),
        (json!({ "po_ref": "PO-1", "ghost": "x" }), "ghost", "invalid"),
        (json!({ "po_ref": "PO-1", "channel": { "nested": 1 } }), "channel", "invalid"),
    ] {
        let r = ceo.call("POST", &url("sales-orders"), Some(order(&cust, lines.clone(), bad))).await;
        assert_eq!(field_err(&r, &format!("custom_fields.{key}")), Some(code.into()), "{key}");
    }
    let so = ceo
        .ok(
            "POST",
            &url("sales-orders"),
            Some(order(&cust, lines.clone(), json!({ "po_ref": " PO-7781 ", "channel": "Showroom" }))),
        )
        .await;
    let so_id = id(&so);
    assert_eq!(so["custom_fields"], json!({ "po_ref": "PO-7781", "channel": "Showroom" }));
    assert!(!sealed(&db, "SELECT data FROM sales_orders WHERE id = $1", &so_id).await.contains("PO-7781"), "sealed");
    let o = url(&format!("sales-orders/{so_id}"));
    let r =
        ceo.call("PUT", &o, Some(order(&cust, lines.clone(), json!({ "po_ref": "PO-7781", "channel": "Fax" })))).await;
    assert_eq!(field_err(&r, "custom_fields.channel"), Some("invalid_choice".into()), "edits are checked too");
    ceo.ok("PUT", &o, Some(order(&cust, lines.clone(), json!({ "po_ref": "PO-7781", "channel": "Online" })))).await;
    // The assistant's tool is checked the same way.
    ceo.ok("PUT", &url("ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &url("tokens"), Some(json!({ "name": "Zap", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let rpc = |name: &str, args: Value| json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
    let tool_lines = json!([{ "description": "Paper", "item_type": "G", "quantity": "1", "unit_price": "25" }]);
    let (_, r) = bearer(
        &app,
        &token,
        "POST",
        "/mcp",
        Some(rpc("create_sales_order", json!({ "customer_id": cust, "lines": tool_lines }))),
    )
    .await;
    assert_eq!(r["result"]["isError"], true, "a required sales field: {r}");
    let (_, r) = bearer(
        &app,
        &token,
        "POST",
        "/mcp",
        Some(rpc(
            "create_sales_order",
            json!({ "customer_id": cust, "lines": tool_lines, "custom_fields": { "po_ref": "PO-9" } }),
        )),
    )
    .await;
    assert_eq!(r["result"]["isError"], false, "{r}");

    // --- Delivery notes: their own fields, required when people make one --------------------------------------
    ceo.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    let r = ceo.call("POST", &format!("{o}/deliver"), Some(json!({ "deliver": true }))).await;
    assert_eq!(field_err(&r, "custom_fields.vehicle"), Some("required".into()));
    let note = ceo
        .ok(
            "POST",
            &format!("{o}/deliver"),
            Some(json!({ "deliver": true, "custom_fields": { "vehicle": "Truck 7" } })),
        )
        .await;
    let note_id = id(&note);
    assert_eq!(note["custom_fields"], json!({ "vehicle": "Truck 7" }));
    let r = ceo
        .call(
            "POST",
            &url("delivery-notes"),
            Some(json!({ "customer_id": cust, "lines": [{ "description": "Samples", "quantity": "1" }] })),
        )
        .await;
    assert_eq!(field_err(&r, "custom_fields.vehicle"), Some("required".into()), "standalone notes too");
    let draft = ceo
        .ok(
            "POST",
            &url("delivery-notes"),
            Some(json!({ "customer_id": cust, "lines": [{ "description": "Samples", "quantity": "1" }],
                          "custom_fields": { "vehicle": "Van 2" } })),
        )
        .await;
    let r = ceo
        .call(
            "PUT",
            &url(&format!("delivery-notes/{}", id(&draft))),
            Some(json!({ "customer_id": cust, "lines": [{ "description": "Samples", "quantity": "1" }], "custom_fields": { "vehicle": "" } })),
        )
        .await;
    assert_eq!(field_err(&r, "custom_fields.vehicle"), Some("required".into()));
    // One write path for any record; objects without fields take none.
    let set = ceo
        .ok(
            "PUT",
            &url(&format!("custom-fields/values/delivery_note/{note_id}")),
            Some(json!({ "values": { "vehicle": "Truck 8" } })),
        )
        .await;
    assert_eq!(set["custom_fields"]["vehicle"], "Truck 8");
    let r =
        ceo.call("PUT", &url(&format!("custom-fields/values/leave/{note_id}")), Some(json!({ "values": {} }))).await;
    assert_eq!(r.0, StatusCode::NOT_FOUND);
    // Printed on the PDFs (rendered with them) and in exports.
    assert_eq!(raw(&ceo, &format!("{o}/pdf")).await.0, StatusCode::OK);
    assert_eq!(raw(&ceo, &url(&format!("delivery-notes/{note_id}/pdf"))).await.0, StatusCode::OK);
    let (status, csv) = raw(&ceo, &url("sales-orders/report?view=open&format=csv")).await;
    assert!(status == StatusCode::OK && csv.contains("PO reference") && csv.contains("PO-7781"), "{csv}");
    let (_, csv) = raw(&ceo, &url("sales-orders/report?view=uninvoiced&format=csv")).await;
    assert!(csv.contains("Vehicle") && csv.contains("Truck 8"), "{csv}");

    // --- The invoice made from the order carries its (still defined) sales fields -------------------------------
    let mut defs = ceo.ok("GET", &url("custom-fields"), None).await;
    defs["fields"].as_array_mut().unwrap().retain(|f| f["key"] != "channel");
    ceo.ok("PUT", &url("custom-fields"), Some(defs)).await;
    let inv = ceo.ok("POST", &format!("{o}/invoice"), None).await["invoice_id"].as_str().unwrap().to_string();
    let inv = ceo.ok("GET", &url(&format!("invoices/{inv}")), None).await;
    assert_eq!(inv["custom_fields"], json!({ "po_ref": "PO-7781" }), "a deleted field is not carried");
    let issued = ceo.ok("POST", &url(&format!("invoices/{}/issue", id(&inv))), None).await;
    assert_eq!(issued["printed"][0]["value"], "PO-7781");

    // --- Supplier profiles and files ----------------------------------------------------------------------------
    let r = ceo
        .call("POST", &url("suppliers"), Some(json!({ "name": "Gulf Paper", "custom_fields": { "rating": "Z" } })))
        .await;
    assert_eq!(field_err(&r, "custom_fields.rating"), Some("invalid_choice".into()));
    let sup = ceo
        .ok("POST", &url("suppliers"), Some(json!({ "name": "Gulf Paper", "custom_fields": { "rating": "A" } })))
        .await;
    assert_eq!(sup["custom_fields"]["rating"], "A");
    let sup_url = url(&format!("suppliers/{}", id(&sup)));
    let r = ceo.call("PUT", &sup_url, Some(json!({ "name": "Gulf Paper", "custom_fields": { "rating": "C" } }))).await;
    assert_eq!(field_err(&r, "custom_fields.rating"), Some("invalid_choice".into()));
    assert_eq!(ceo.ok("GET", &sup_url, None).await["supplier"]["custom_fields"]["rating"], "A");
    let pdf = data_url("application/pdf", b"%PDF-1.7\n1 0 obj<<>>endobj\n%%EOF");
    let r = ceo
        .call(
            "POST",
            &url("files"),
            Some(json!({ "filename": "a.pdf", "file": pdf, "custom_fields": { "confidential": "maybe" } })),
        )
        .await;
    assert_eq!(field_err(&r, "custom_fields.confidential"), Some("invalid".into()));
    let file = ceo.ok("POST", &url("files"), Some(json!({ "filename": "a.pdf", "file": pdf }))).await;
    assert_eq!(file["custom_fields"], json!({ "confidential": false }), "defaults on new files");

    // --- People shows and enforces the employee fields; Payroll sees the same values ---------------------------
    let person = json!({ "name": "Ravi Kumar", "nationality": "IN", "joining_date": "2026-01-04" });
    let r = ceo.call("POST", &url("people"), Some(person.clone())).await;
    assert_eq!(field_err(&r, "custom_fields.badge"), Some("required".into()));
    let mut with = person.clone();
    with["custom_fields"] = json!({ "badge": "B-17" });
    let p = ceo.ok("POST", &url("people"), Some(with)).await;
    assert_eq!(p["custom_fields"]["badge"], "B-17");
    let pid = id(&p);
    let r = ceo.call("PUT", &url(&format!("people/{pid}")), Some(person)).await;
    assert_eq!(field_err(&r, "custom_fields.badge"), Some("required".into()), "edits keep it required");
    assert_eq!(ceo.ok("GET", &url(&format!("employees/{pid}")), None).await["custom_fields"]["badge"], "B-17");
    let set = ceo
        .ok("PUT", &url(&format!("custom-fields/values/person/{pid}")), Some(json!({ "values": { "badge": "B-18" } })))
        .await;
    assert_eq!(set["custom_fields"]["badge"], "B-18");
}

#[tokio::test]
async fn deliveries_take_batches_serials_bins_and_kits() {
    let Some((_, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let url = |p: &str| format!("{base}/{p}");
    let cust = customer(&mut ceo, &base).await;
    let main = ceo.ok("GET", &url("stock/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    ceo.ok("PUT", &url(&format!("stock/locations/{main}")), Some(json!({ "name": "Warehouse", "bins": ["A1", "B2"] })))
        .await;
    let milk = item(&mut ceo, &base, "Milk", json!({ "tracking": "batch", "hs_code": "040120" })).await;
    let laptop = item(&mut ceo, &base, "Laptop", json!({ "tracking": "serial", "hs_code": "847130" })).await;
    let cup = item(&mut ceo, &base, "Cup", json!({})).await;
    let saucer = item(&mut ceo, &base, "Saucer", json!({})).await;
    let gift = item(
        &mut ceo,
        &base,
        "Gift box",
        json!({ "track_stock": false, "components": [{ "item_id": cup, "quantity": "2" }, { "item_id": saucer, "quantity": "1" }] }),
    )
    .await;
    let receive = |qty: &str, lots: Value| json!({ "kind": "receipt", "date": day(-30), "quantity": qty, "unit_cost": "2", "location_id": main, "lots": lots });
    let mv = |i: &str| url(&format!("items/{i}/movements"));
    ceo.ok(
        "POST",
        &mv(&milk),
        Some(receive(
            "25",
            json!([
                { "lot": "M-OLD", "quantity": "5", "expiry": day(-3), "bin": "A1" },
                { "lot": "M-SOON", "quantity": "10", "expiry": day(10), "bin": "A1" },
                { "lot": "M-LATE", "quantity": "10", "expiry": day(100), "bin": "B2" }
            ]),
        )),
    )
    .await;
    ceo.ok(
        "POST",
        &mv(&laptop),
        Some(receive("3", json!([{ "lot": "S1", "quantity": "1" }, { "lot": "S2", "quantity": "1" }, { "lot": "S3", "quantity": "1" }]))),
    )
    .await;
    for i in [&cup, &saucer] {
        ceo.ok("POST", &mv(i), Some(receive("20", json!([])))).await;
    }
    let get = |i: &str| url(&format!("items/{i}"));

    // A confirmed order of batch goods, serial goods and a kit: the kit reserves its components.
    let so = ceo
        .ok(
            "POST",
            &url("sales-orders"),
            Some(order(&cust, json!([goods(&milk, "12"), goods(&laptop, "2"), goods(&gift, "3")]), json!({}))),
        )
        .await;
    let o = url(&format!("sales-orders/{}", id(&so)));
    ceo.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    assert_eq!(d(&ceo.ok("GET", &get(&cup), None).await["stock"]["reserved"]), Decimal::from(6));

    // A draft names two milk units from bin B2; serial goods must name each unit when they leave.
    let note = ceo
        .ok(
            "POST",
            &format!("{o}/deliver"),
            Some(json!({ "lines": [{ "line": 0, "quantity": "12", "lots": [{ "bin": "B2", "quantity": "2" }] },
                                   { "line": 1, "quantity": "2" }, { "line": 2, "quantity": "3" }] })),
        )
        .await;
    let n = url(&format!("delivery-notes/{}", id(&note)));
    let r = ceo.call("POST", &format!("{n}/deliver"), Some(json!({}))).await;
    assert_eq!(field_err(&r, "lines.1.lots"), Some("required".into()), "{r:?}");
    let r = ceo
        .call(
            "PUT",
            &n,
            Some(json!({ "lines": [{ "line": 0, "quantity": "12", "lots": [{ "bin": "Z9", "quantity": "2" }] },
                                   { "line": 1, "quantity": "2", "lots": [{ "lot": "S1", "quantity": "1" }, { "lot": "S9", "quantity": "1" }] },
                                   { "line": 2, "quantity": "3" }] })),
        )
        .await;
    assert_eq!(r.0, StatusCode::OK, "bins and serials are checked when the goods leave");
    let r = ceo.call("POST", &format!("{n}/deliver"), Some(json!({}))).await;
    assert_eq!(field_err(&r, "lines.0.lots.0.bin"), Some("invalid".into()));
    ceo.ok(
        "PUT",
        &n,
        Some(json!({ "lines": [{ "line": 0, "quantity": "12", "lots": [{ "bin": "B2", "quantity": "2" }] },
                               { "line": 1, "quantity": "2", "lots": [{ "lot": "S1", "quantity": "1" }, { "lot": "S9", "quantity": "1" }] },
                               { "line": 2, "quantity": "3" }] })),
    )
    .await;
    let r = ceo.call("POST", &format!("{n}/deliver"), Some(json!({}))).await;
    assert_eq!(field_err(&r, "lines.1.lots.1.lot"), Some("not_in_stock".into()));
    ceo.ok(
        "PUT",
        &n,
        Some(json!({ "lines": [{ "line": 0, "quantity": "12", "lots": [{ "bin": "B2", "quantity": "2" }] },
                               { "line": 1, "quantity": "2", "lots": [{ "lot": "S1", "quantity": "1" }, { "lot": "S2", "quantity": "1" }] },
                               { "line": 2, "quantity": "3" }] })),
    )
    .await;
    let done = ceo.ok("POST", &format!("{n}/deliver"), Some(json!({}))).await;
    // First expiry first out after the named bin; the expired batch is never taken.
    assert_eq!(
        lots(&done["lines"][0]["lots"]),
        vec![("M-LATE".into(), "B2".into(), "2".into()), ("M-SOON".into(), "A1".into(), "10".into())]
    );
    assert_eq!(
        lots(&done["lines"][1]["lots"]),
        vec![("S1".into(), "".into(), "1".into()), ("S2".into(), "".into(), "1".into())]
    );
    assert_eq!(done["lines"][2]["components"].as_array().map(Vec::len), Some(2), "the kit froze its components");
    let stock = |v: Value| on_hand(&v);
    assert_eq!(stock(ceo.ok("GET", &get(&milk), None).await), Decimal::from(13));
    assert_eq!(stock(ceo.ok("GET", &get(&laptop), None).await), Decimal::from(1));
    assert_eq!(stock(ceo.ok("GET", &get(&cup), None).await), Decimal::from(14), "a kit issues its components");
    assert_eq!(stock(ceo.ok("GET", &get(&saucer), None).await), Decimal::from(17));
    let trace = |lot: &str, i: &str| url(&format!("stock/lots/trace?item_id={i}&lot={lot}"));
    assert_eq!(d(&ceo.ok("GET", &trace("S1", &laptop), None).await["on_hand"]), Decimal::ZERO);
    assert_eq!(d(&ceo.ok("GET", &trace("M-SOON", &milk), None).await["on_hand"]), Decimal::ZERO);
    assert_eq!(raw(&ceo, &format!("{n}/pdf")).await.0, StatusCode::OK);

    // The invoice of the delivered goods moves nothing; it names what left.
    let inv = ceo.ok("POST", &format!("{o}/invoice"), None).await["invoice_id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &url(&format!("invoices/{inv}/issue")), None).await;
    let line = |i: usize| issued["lines"][i].clone();
    assert_eq!(lots(&line(0)["lots"]), lots(&done["lines"][0]["lots"]));
    assert_eq!(lots(&line(1)["lots"]), lots(&done["lines"][1]["lots"]));
    assert_eq!(line(2)["components"], done["lines"][2]["components"]);
    assert_eq!(issued["location_id"], main.as_str());
    assert_eq!(stock(ceo.ok("GET", &get(&milk), None).await), Decimal::from(13), "no second issue");
    assert_eq!(stock(ceo.ok("GET", &get(&cup), None).await), Decimal::from(14));

    // A credit note for the returned goods takes back the same batches, serials and components.
    let cn = ceo.ok("POST", &url(&format!("invoices/{inv}/credit-note")), None).await;
    let mut input = cn.clone();
    input["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    let cn_url = url(&format!("invoices/{}", id(&cn)));
    ceo.ok("PUT", &cn_url, Some(input)).await;
    let back = ceo.ok("POST", &format!("{cn_url}/issue"), None).await;
    assert_eq!(lots(&back["lines"][1]["lots"]), lots(&done["lines"][1]["lots"]));
    assert_eq!(stock(ceo.ok("GET", &get(&milk), None).await), Decimal::from(25));
    assert_eq!(stock(ceo.ok("GET", &get(&laptop), None).await), Decimal::from(3));
    assert_eq!(stock(ceo.ok("GET", &get(&cup), None).await), Decimal::from(20));
    assert_eq!(d(&ceo.ok("GET", &trace("S1", &laptop), None).await["on_hand"]), Decimal::ONE, "S1 is back");
    assert_eq!(d(&ceo.ok("GET", &trace("M-SOON", &milk), None).await["on_hand"]), Decimal::from(10));
}

async fn notify_rule(b: &mut Browser, base: &str, me: &str, object: &str, event: &str, extra: Value) -> String {
    let mut rule = json!({ "name": format!("{object} {event}"), "object": object, "event": event, "conditions": [],
                           "actions": [{ "kind": "notify", "members": [me], "text": format!("{object} {event} {{number}}") }] });
    rule.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    id(&b.ok("POST", &format!("{base}/automation-rules"), Some(rule)).await)
}

async fn runs(b: &mut Browser, base: &str, rule: &str) -> Vec<(String, Option<String>)> {
    b.ok("GET", &format!("{base}/automation-rules/{rule}"), None).await["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["status"].as_str().unwrap().to_string(), r["error"].as_str().map(str::to_string)))
        .collect()
}

#[tokio::test]
async fn rule_events_of_orders_deliveries_stock_and_people() {
    let Some((_, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, me) = owner(&app, &inbox).await;
    let url = |p: &str| format!("{base}/{p}");
    ceo.ok(
        "PUT",
        &url("custom-fields"),
        Some(json!({ "fields": [{ "key": "vehicle", "record": "delivery", "label": "Vehicle", "type": "text" }] })),
    )
    .await;
    let mut rules = Vec::new();
    for (object, event, extra) in [
        ("sales_order", "confirmed", json!({})),
        ("delivery_note", "delivered", json!({})),
        ("delivery_note", "invoice_due", json!({ "days": 14 })),
        ("item", "batch_expiring", json!({})),
        ("person", "created", json!({})),
        ("employee", "created", json!({})),
        ("person", "document_expiring", json!({})),
        ("applicant", "stage_changed", json!({})),
    ] {
        rules.push(notify_rule(&mut ceo, &base, &me, object, event, extra).await);
    }
    let r = ceo
        .call(
            "POST",
            &url("automation-rules"),
            Some(json!({ "name": "x", "object": "delivery_note", "event": "invoice_due", "days": 15,
                          "actions": [{ "kind": "notify", "members": [me], "text": "x" }] })),
        )
        .await;
    assert_eq!(field_err(&r, "days"), Some("out_of_range".into()), "at most the 14 days of Art. 67(1)");
    // The loop guard: a rule that changes the field it listens to never runs on its own change.
    let looped = id(&ceo
        .ok(
            "POST",
            &url("automation-rules"),
            Some(json!({ "name": "Stamp", "object": "delivery_note", "event": "field_changed",
                          "actions": [{ "kind": "set_field", "field": "vehicle", "value": "Checked" }] })),
        )
        .await);

    // Orders and deliveries.
    let cust = customer(&mut ceo, &base).await;
    let milk = item(&mut ceo, &base, "Milk", json!({ "tracking": "batch", "hs_code": "040120" })).await;
    ceo.ok(
        "POST",
        &url(&format!("items/{milk}/movements")),
        Some(json!({ "kind": "receipt", "date": day(-5), "quantity": "10", "unit_cost": "2",
                      "lots": [{ "lot": "M1", "quantity": "10", "expiry": day(5) }] })),
    )
    .await;
    let so = ceo.ok("POST", &url("sales-orders"), Some(order(&cust, json!([goods(&milk, "4")]), json!({})))).await;
    let o = url(&format!("sales-orders/{}", id(&so)));
    ceo.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    let note = ceo.ok("POST", &format!("{o}/deliver"), Some(json!({ "deliver": true }))).await;
    ceo.ok(
        "PUT",
        &url(&format!("custom-fields/values/delivery_note/{}", id(&note))),
        Some(json!({ "values": { "vehicle": "Truck 1" } })),
    )
    .await;

    // People and recruitment.
    let p = ceo
        .ok(
            "POST",
            &url("people"),
            Some(json!({ "name": "Ravi Kumar", "nationality": "IN", "joining_date": "2026-01-04" })),
        )
        .await;
    ceo.ok(
        "POST",
        &url(&format!("people/{}/documents", id(&p))),
        Some(json!({ "kind": "residence_visa", "number": "784-1", "issued_on": day(-700), "expires_on": day(20) })),
    )
    .await;
    let a = ceo
        .ok("POST", &url("recruitment/applicants"), Some(json!({ "name": "Lina Haddad", "email": "lina@example.ae" })))
        .await;
    let a_url = url(&format!("recruitment/applicants/{}", id(&a)));
    ceo.ok("PUT", &a_url, Some(json!({ "name": "Lina Haddad", "email": "lina@example.ae", "stage": "screening" })))
        .await;
    ceo.ok(
        "PUT",
        &a_url,
        Some(json!({ "name": "Lina Haddad", "email": "lina@example.ae", "stage": "screening", "rating": 4 })),
    )
    .await;

    for _ in 0..3 {
        ceo.ok("POST", &url("automation/run"), None).await;
    }
    for r in &rules {
        assert_eq!(runs(&mut ceo, &base, r).await, vec![("ok".into(), None)], "rule {r} ran once");
    }
    let mut stamp = runs(&mut ceo, &base, &looped).await;
    stamp.sort();
    assert_eq!(stamp, vec![("ok".into(), None), ("skipped".into(), Some("loop".into()))]);
    let alerts = ceo.ok("GET", &url("notifications"), None).await["alerts"].clone();
    let texts: Vec<&str> = alerts.as_array().unwrap().iter().filter_map(|a| a["text"].as_str()).collect();
    assert!(texts.iter().any(|t| t.starts_with("sales_order confirmed SO-")), "{texts:?}");
    assert!(texts.iter().any(|t| t.starts_with("delivery_note delivered DN-")), "{texts:?}");
}

#[tokio::test]
async fn files_bell_and_assistant_across_areas() {
    let Some((_, app, inbox)) = setup().await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let url = |p: &str| format!("{base}/{p}");
    let (mut omar, omar_id) = member(&app, &mut ceo, &base, &inbox, "Omar", "accountant").await;
    let (mut sara, sara_id) = member(&app, &mut ceo, &base, &inbox, "Sara", "admin").await;
    let (mut rami, rami_id) = member(&app, &mut ceo, &base, &inbox, "Rami", "admin").await;
    let (mut cash, _) = member(&app, &mut ceo, &base, &inbox, "Cash", "cashier").await;
    let access = |uid: &str| url(&format!("members/{uid}/access"));
    // Sara: HR without pay; Rami: pay without HR.
    ceo.ok("PUT", &access(&sara_id), Some(json!({ "access": { "payroll": "none" } }))).await;
    ceo.ok("PUT", &access(&rami_id), Some(json!({ "access": { "people": "none" } }))).await;

    let cust = customer(&mut ceo, &base).await;
    let paper = item(&mut ceo, &base, "Paper", json!({})).await;
    ceo.ok(
        "POST",
        &url(&format!("items/{paper}/movements")),
        Some(json!({ "kind": "opening", "date": day(-30), "quantity": "50", "unit_cost": "10" })),
    )
    .await;
    let so = ceo.ok("POST", &url("sales-orders"), Some(order(&cust, json!([goods(&paper, "3")]), json!({})))).await;
    let o = url(&format!("sales-orders/{}", id(&so)));
    ceo.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    let first = json!({ "deliver": true, "lines": [{ "line": 0, "quantity": "2" }] });
    let note = id(&ceo.ok("POST", &format!("{o}/deliver"), Some(first)).await);
    let emp = id(&ceo
        .ok(
            "POST",
            &url("people"),
            Some(json!({ "name": "Ravi Kumar", "nationality": "IN", "joining_date": "2026-01-04" })),
        )
        .await);
    let png = data_url("image/png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xff\xff?\0\x05\xfe\x02\xfe\xa7\x35\x81\x84\0\0\0\0IEND\xaeB`\x82");
    ceo.ok(
        "POST",
        &url(&format!("people/{emp}/documents")),
        Some(json!({ "kind": "passport", "number": "P123", "issued_on": day(-100), "expires_on": day(900), "file": png, "filename": "passport.png" })),
    )
    .await;
    let pdf = data_url("application/pdf", b"%PDF-1.7\n1 0 obj<<>>endobj\n%%EOF");
    let upload = |name: &str, links: Value| json!({ "filename": name, "file": pdf, "links": links });
    let passport = id(&ceo
        .ok("POST", &url("files"), Some(upload("passport.pdf", json!([{ "kind": "employee", "id": emp }]))))
        .await);
    let pod = id(&ceo
        .ok(
            "POST",
            &url("files"),
            Some(upload(
                "pod.pdf",
                json!([{ "kind": "delivery_note", "id": note }, { "kind": "sales_order", "id": id(&so) }]),
            )),
        )
        .await);
    let listed = |v: &Value| -> Vec<String> { v.as_array().unwrap().iter().map(id).collect() };
    // Supplier profiles and applicants are records files link to, each in its own area.
    let sup = id(&ceo.ok("POST", &url("suppliers"), Some(json!({ "name": "Gulf Paper" }))).await);
    let lina = id(&ceo.ok("POST", &url("recruitment/applicants"), Some(json!({ "name": "Lina Haddad" }))).await);
    let quote =
        id(&ceo.ok("POST", &url("files"), Some(upload("quote.pdf", json!([{ "kind": "supplier", "id": sup }])))).await);
    let cv =
        id(&ceo.ok("POST", &url("files"), Some(upload("cv.pdf", json!([{ "kind": "applicant", "id": lina }])))).await);
    let on =
        |v: &Value| (v[0]["id"].as_str().map(str::to_string), v[0]["links"][0]["label"].as_str().map(str::to_string));
    assert_eq!(
        on(&ceo.ok("GET", &url(&format!("files?link=supplier:{sup}")), None).await),
        (Some(quote.clone()), Some("Gulf Paper".into()))
    );
    assert_eq!(
        on(&ceo.ok("GET", &url(&format!("files?link=applicant:{lina}")), None).await),
        (Some(cv.clone()), Some("Lina Haddad".into()))
    );
    assert_eq!(omar.ok("GET", &url(&format!("files?link=supplier:{sup}")), None).await[0]["id"], quote.as_str());
    assert_eq!(
        omar.call("GET", &url(&format!("files/{cv}")), None).await.0,
        StatusCode::NOT_FOUND,
        "an applicant's CV is People's"
    );

    // A file linked to an employee is People's: hidden from an accountant and from an admin without People.
    for (who, b) in [("omar", &mut omar), ("rami", &mut rami)] {
        let all = b.ok("GET", &url("files?all=true"), None).await;
        assert!(!listed(&all).contains(&passport) && listed(&all).contains(&pod), "{who}");
        assert_eq!(b.call("GET", &url(&format!("files/{passport}")), None).await.0, StatusCode::NOT_FOUND, "{who}");
        assert_eq!(b.ok("GET", &url(&format!("files?link=employee:{emp}")), None).await, json!([]), "{who}");
    }
    assert!(listed(&sara.ok("GET", &url("files?all=true"), None).await).contains(&passport));
    let r = omar.call("POST", &url("files"), Some(upload("x.pdf", json!([{ "kind": "employee", "id": emp }])))).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    // HR documents in Files "From records", for People only, opened through People.
    let from = |v: &Value| v.as_array().unwrap().iter().filter(|x| x["source"] == "employee_document").count();
    assert_eq!(from(&sara.ok("GET", &url("files/attachments"), None).await), 1);
    assert_eq!(from(&rami.ok("GET", &url("files/attachments"), None).await), 0);
    assert_eq!(from(&omar.ok("GET", &url("files/attachments"), None).await), 0);

    // A link to a record the member cannot see is left out, and stays when they save the file.
    ceo.ok("PUT", &access(&omar_id), Some(json!({ "access": { "inventory": "none" } }))).await;
    let f = omar.ok("GET", &url(&format!("files/{pod}")), None).await;
    let kinds: Vec<&str> = f["links"].as_array().unwrap().iter().filter_map(|l| l["kind"].as_str()).collect();
    assert_eq!(kinds, vec!["sales_order"]);
    let mut edit = f.clone();
    edit["name"] = json!("Proof of delivery.pdf");
    edit["links"] = json!([{ "kind": "sales_order", "id": id(&so) }]);
    omar.ok("PUT", &url(&format!("files/{pod}")), Some(edit)).await;
    assert_eq!(ceo.ok("GET", &url(&format!("files/{pod}")), None).await["links"].as_array().map(Vec::len), Some(2));
    assert_eq!(omar.ok("GET", &url(&format!("files?link=delivery_note:{note}")), None).await, json!([]));

    // The bell: delivered goods to invoice need sales and inventory, and never reach a cashier.
    let bell = |v: &Value| v["to_invoice"]["count"].as_u64();
    assert_eq!(bell(&ceo.ok("GET", &url("notifications?notices=true"), None).await), Some(1));
    assert_eq!(bell(&omar.ok("GET", &url("notifications?notices=true"), None).await), None);
    assert_eq!(bell(&cash.ok("GET", &url("notifications?notices=true"), None).await), None);
    // A rule's notice about a delivery leaves the bell of a member who lost inventory.
    notify_rule(&mut ceo, &base, &sara_id, "delivery_note", "delivered", json!({})).await;
    ceo.ok("POST", &format!("{o}/deliver"), Some(json!({ "deliver": true }))).await;
    ceo.ok("POST", &url("automation/run"), None).await;
    let alerts = |v: &Value| v["alerts"].as_array().unwrap().len();
    assert_eq!(alerts(&sara.ok("GET", &url("notifications"), None).await), 1);
    ceo.ok("PUT", &access(&sara_id), Some(json!({ "access": { "payroll": "none", "inventory": "none" } }))).await;
    assert_eq!(alerts(&sara.ok("GET", &url("notifications"), None).await), 0);

    // The assistant: each tool within its areas and the member's role.
    ceo.ok("PUT", &url("ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = omar
        .ok("POST", &url("tokens"), Some(json!({ "name": "Omar's", "scope": "read", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, tools) =
        bearer(&app, &token, "POST", "/mcp", Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))).await;
    let names: Vec<&str> =
        tools["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"list_sales_orders") && names.contains(&"find_documents"), "{names:?}");
    // The list is per connection (it may reach several companies): by role; each call checks the company's areas.
    for hidden in ["list_people", "list_applicants", "get_timesheets", "list_employees"] {
        assert!(!names.contains(&hidden), "{hidden} for an accountant");
    }
    let rpc = |name: &str| json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": {} } });
    let (_, r) = bearer(&app, &token, "POST", "/mcp", Some(rpc("list_deliveries_to_invoice"))).await;
    assert!(r["result"]["isError"] == true || !r["error"].is_null(), "{r}");
    let (_, r) = bearer(&app, &token, "POST", "/mcp", Some(rpc("list_people"))).await;
    assert!(r["result"]["isError"] == true || !r["error"].is_null(), "{r}");
}

/// A draft invoice is checked field by field (one change from a valid draft each), and a credit note credits only this
/// customer's own issued invoices: another company's invoice is not found to it.
#[tokio::test]
async fn invoice_drafts_are_checked_and_credit_only_their_own_invoices() {
    let Some((_db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let cust = customer(&mut ceo, &base).await;
    let line = json!({ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" });
    let draft = json!({ "kind": "invoice", "customer_id": cust, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                        "transaction_flags": "00000000", "lines": [line] });
    let with = |k: &str, v: Value| {
        let mut x = draft.clone();
        x[k] = v;
        x
    };
    let with_line = |k: &str, v: Value| {
        let mut x = draft.clone();
        x["lines"][0][k] = v;
        x
    };
    let retention = |r: Value| with("retention", r);
    let allowance = json!({ "amount": "1", "reason": "Loyalty", "tax_category": "S" });
    let mut reverse_charged = with("kind", json!("self_billed"));
    reverse_charged["adjustments"] = json!([{ "amount": "1", "reason": "Loyalty", "tax_category": "AE" }]);
    let cases = [
        (with("einvoice_excluded", json!("whim")), "einvoice_excluded", "invalid"),
        (with("billing_frequency", json!("MTH")), "period_start", "required"),
        (
            {
                let mut x = with_line("retention_of", json!(uuid::Uuid::now_v7()));
                x["lines"][0]["asset_id"] = json!(uuid::Uuid::now_v7());
                x
            },
            "lines.0.retention_of",
            "invalid",
        ),
        (with_line("origin_country", json!("XX")), "lines.0.origin_country", "invalid"),
        (with_line("tax_category", json!("E")), "lines.0.exemption_code", "required"),
        (with_line("account", json!("1010")), "lines.0.account", "invalid"),
        (retention(json!({ "vat": "never", "percent": "5" })), "retention.vat", "invalid"),
        (retention(json!({ "vat": "upfront", "percent": "5", "cap": "0" })), "retention.cap", "out_of_range"),
        (
            retention(json!({ "vat": "upfront", "percent": "5", "schedule": [{ "date": "soon", "percent": "50" }] })),
            "retention.schedule.0.date",
            "invalid_date",
        ),
        (
            retention(json!({ "vat": "upfront", "percent": "5",
                              "schedule": [{ "date": day(30), "percent": "60" }, { "date": day(60), "percent": "50" }] })),
            "retention.schedule",
            "out_of_range",
        ),
        (with("adjustments", json!(vec![allowance; 21])), "adjustments", "too_long"),
        (reverse_charged, "adjustments.0.tax_category", "not_for_self_billing"),
    ];
    for (body, f, code) in cases {
        let r = ceo.call("POST", &format!("{base}/invoices"), Some(body.clone())).await;
        assert_eq!(field_err(&r, f).as_deref(), Some(code), "{f}: {}", r.1);
    }
    // Retention left off until released (on_release) is taken per tax category in proportion to the work certified
    // there: 10% of 1,000 standard-rated (two lines) and 333.33 zero-rated is 133.33, 100.00 and the rest 33.33.
    let work = |price: &str, category: &str| json!({ "description": "Works", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": category });
    let mut retained = retention(json!({ "vat": "on_release", "percent": "10" }));
    retained["lines"] = json!([work("600", "S"), work("400", "S"), work("333.33", "Z")]);
    let r = ceo.ok("POST", &format!("{base}/invoices"), Some(retained)).await;
    let held: Vec<(String, String)> = r["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["retention"] == true)
        .map(|l| (l["tax_category"].as_str().unwrap().to_string(), l["unit_price"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(held, [("S".to_string(), "100.00".to_string()), ("Z".to_string(), "33.33".to_string())], "{r}");
    assert_eq!(
        (d(&r["totals"]["tax_exclusive"]), d(&r["totals"]["tax_total"])),
        (Decimal::new(120000, 2), Decimal::new(4500, 2))
    );

    let first = ceo.ok("POST", &format!("{base}/invoices"), Some(draft.clone())).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", id(&first)), None).await;

    // Another company's invoice, named on this company's credit note.
    let (mut other, other_base, _) = owner(&app, &inbox).await;
    let their_cust = customer(&mut other, &other_base).await;
    let mut theirs = draft.clone();
    theirs["customer_id"] = json!(their_cust);
    let theirs = other.ok("POST", &format!("{other_base}/invoices"), Some(theirs)).await;
    other.ok("POST", &format!("{other_base}/invoices/{}/issue", id(&theirs)), None).await;
    let mut cn = ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&first)), None).await;
    let cn_url = format!("{base}/invoices/{}", id(&cn));
    cn["credit_note"]["references"] = json!([{ "number": "INV-1" }]);
    let r = ceo.call("PUT", &cn_url, Some(cn.clone())).await;
    assert_eq!(field_err(&r, "credit_note.references.0.invoice_id").as_deref(), Some("required"), "{}", r.1);
    cn["credit_note"]["references"] = json!(vec![json!({ "invoice_id": theirs["id"] }); 51]);
    let r = ceo.call("PUT", &cn_url, Some(cn.clone())).await;
    assert_eq!(field_err(&r, "credit_note.references").as_deref(), Some("too_long"), "{}", r.1);
    cn["credit_note"]["references"] = json!([{ "invoice_id": theirs["id"] }]);
    ceo.ok("PUT", &cn_url, Some(cn)).await;
    let r = ceo.call("POST", &format!("{cn_url}/issue"), None).await;
    assert_eq!(field_err(&r, "credit_note.references.0.invoice_id").as_deref(), Some("invalid"), "{}", r.1);
    assert_eq!(ceo.ok("GET", &cn_url, None).await["status"], "draft", "nothing was issued");
}

/// A payment entered by two people is questioned: AED 1,260 less 400 is 860 due, not 460. One beyond what is due says so.
#[tokio::test]
async fn a_repeated_payment_is_questioned() {
    let Some((_db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let cust = customer(&mut ceo, &base).await;
    let line = json!({ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1200", "tax_category": "S" });
    let draft = json!({ "kind": "invoice", "customer_id": cust, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                        "transaction_flags": "00000000", "lines": [line] });
    let inv = id(&ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await);
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let bill = json!({ "date": day(0), "supplier_name": "Gulf Paper", "description": "Paper", "category": "office",
                       "currency": "AED", "net_amount": "1200", "vat_amount": "60", "treatment": "standard", "due_date": day(30) });
    let bill = id(&ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await);
    for (path, method, left) in [
        (format!("{base}/invoices/{inv}"), "30", "/totals/due"),
        (format!("{base}/expenses/{bill}"), "bank_transfer", "/open_balance"),
    ] {
        let pay = format!("{path}/payments");
        let body = |reference: Value, amount: &str| json!({ "date": day(0), "amount": amount, "method": method, "reference": reference });
        ceo.ok("POST", &pay, Some(body(json!("FT2612281"), "400"))).await;
        let (status, err) = ceo.call("POST", &pay, Some(body(json!(" ft2612281 "), "400.00"))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")), "{err}");
        assert_eq!(d(ceo.ok("GET", &path, None).await.pointer(left).unwrap()), Decimal::from(860), "{path}");
        // Another reference is another payment; so is the same one once confirmed, and one without a reference.
        ceo.ok("POST", &pay, Some(body(json!("FT2612282"), "400"))).await;
        let mut confirmed = body(json!("FT2612281"), "400");
        confirmed["allow_duplicate"] = json!(true);
        ceo.ok("POST", &pay, Some(confirmed)).await;
        for _ in 0..2 {
            ceo.ok("POST", &pay, Some(body(Value::Null, "10"))).await;
        }
        assert_eq!(d(ceo.ok("GET", &path, None).await.pointer(left).unwrap()), Decimal::from(40), "{path}");
        // Paid by a colleague meanwhile: more than is due, even when it also repeats a payment.
        let r = ceo.call("POST", &pay, Some(body(json!("FT2612281"), "400"))).await;
        assert_eq!(field_err(&r, "amount").as_deref(), Some("amount_exceeds_due"), "{}", r.1);
    }
}

/// One TRN is one customer unless the user says otherwise: created, edited, restored or imported twice at once.
#[tokio::test]
async fn a_customer_with_a_known_trn_is_questioned() {
    let Some((_db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let url = format!("{base}/customers");
    let body = |name: &str, trn: &str| {
        json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })
    };
    let duplicate = |r: &(StatusCode, Value)| {
        assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")), "{}", r.1);
    };
    let mut tab = ceo.clone();
    let new = body("Oasis", "100222333400003");
    let (a, b) = tokio::join!(ceo.call("POST", &url, Some(new.clone())), tab.call("POST", &url, Some(new.clone())));
    let (saved, refused) = if a.0 == StatusCode::CREATED { (a, b) } else { (b, a) };
    assert_eq!(saved.0, StatusCode::CREATED, "{}", saved.1);
    duplicate(&refused);
    assert!(refused.1["message"].as_str().unwrap().contains("Oasis"), "names the other one: {}", refused.1);
    let mut branch = body("Oasis Dubai", "100222333400003");
    branch["allow_duplicate"] = json!(true);
    let branch = ceo.ok("POST", &url, Some(branch)).await;
    assert!(branch.get("allow_duplicate").is_none(), "not stored");
    // Members of a VAT group share its TRN and have a TIN each.
    let mut member = body("Oasis East", "100222333400003");
    member["tin"] = json!("1005555555");
    ceo.ok("POST", &url, Some(member)).await;

    let mut mirage = ceo.ok("POST", &url, Some(body("Mirage", "100333444500003"))).await;
    let path = format!("{url}/{}", id(&mirage));
    mirage["phone"] = json!("+971501234567");
    mirage = ceo.ok("PUT", &path, Some(mirage)).await;
    let mut taken = mirage.clone();
    (taken["trn"], taken["tin"]) = (json!("100222333400003"), Value::Null);
    duplicate(&ceo.call("PUT", &path, Some(taken)).await);

    // Deleted, entered again, then restored.
    ceo.ok("DELETE", &path, None).await;
    ceo.ok("POST", &url, Some(body("Mirage again", "100333444500003"))).await;
    let restore = format!("{base}/trash/customer/{}/restore", id(&mirage));
    duplicate(&ceo.call("POST", &restore, None).await);
    ceo.ok("POST", &restore, Some(json!({ "allow_duplicate": true }))).await;

    // The same file imported by two people at once.
    let rows = json!({ "rows": [body("Par A", "100444555600003"), body("Par B", "100555666700003")] });
    let import = format!("{base}/import/customers");
    let (a, b) =
        tokio::join!(ceo.call("POST", &import, Some(rows.clone())), tab.call("POST", &import, Some(rows.clone())));
    let mut made = [&a, &b].map(|r| (r.1["created"]["customers"].as_u64(), r.1["skipped"].as_u64()));
    made.sort();
    assert_eq!(made, [(Some(0), Some(2)), (Some(2), Some(0))], "{} {}", a.1, b.1);
    let all = ceo.ok("GET", &url, None).await;
    assert_eq!(all.as_array().unwrap().iter().filter(|c| c["name"] == "Par A").count(), 1);
}

/// A deleted customer: the question before deleting counts what still uses it, and issuing, converting and invoicing say
/// that it is in the trash.
#[tokio::test]
async fn a_document_of_a_deleted_customer_says_so() {
    let Some((_db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let cust = customer(&mut ceo, &base).await;
    let line = json!({ "description": "Advice", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" });
    let doc = |kind: &str| {
        json!({ "kind": kind, "customer_id": cust, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [line] })
    };
    let inv = id(&ceo.ok("POST", &format!("{base}/invoices"), Some(doc("invoice"))).await);
    let quote = id(&ceo.ok("POST", &format!("{base}/quotes"), Some(doc("quote"))).await);
    let order = id(&ceo.ok("POST", &format!("{base}/sales-orders"), Some(doc("invoice"))).await);
    ceo.ok("POST", &format!("{base}/sales-orders/{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let path = format!("{base}/customers/{cust}");
    assert_eq!(ceo.ok("GET", &path, None).await["open_documents"], 3);
    ceo.ok("DELETE", &path, None).await;
    let stopped = [
        format!("{base}/invoices/{inv}/issue"),
        format!("{base}/quotes/{quote}/convert"),
        format!("{base}/sales-orders/{order}/invoice"),
    ];
    for action in &stopped {
        let r = ceo.call("POST", action, None).await;
        assert_eq!(field_err(&r, "customer_id").as_deref(), Some("in_trash"), "{action}: {}", r.1);
    }
    let mut unknown = doc("invoice");
    unknown["customer_id"] = json!(uuid::Uuid::now_v7());
    let r = ceo.call("POST", &format!("{base}/invoices"), Some(unknown)).await;
    assert_eq!(field_err(&r, "customer_id").as_deref(), Some("invalid"), "{}", r.1);
    ceo.ok("POST", &format!("{base}/trash/customer/{cust}/restore"), None).await;
    for action in &stopped {
        ceo.ok("POST", action, None).await;
    }
}

/// UAE VAT applies from 1 January 2018 (Federal Decree-Law 8/2017 Art. 85): a tax invoice for an earlier supply is a
/// mistyped year. A purchase dated after today, in no return for years, is listed by the VAT return.
#[tokio::test]
async fn a_mistyped_year_is_refused_or_listed() {
    let Some((_db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let cust = customer(&mut ceo, &base).await;
    let line = json!({ "description": "Advice", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" });
    for (issue, supply, field) in [
        ("2016-12-27", None, Some("issue_date")),
        ("2017-12-31", None, Some("issue_date")),
        ("2018-01-10", Some("2017-12-31"), Some("supply_date")),
        ("2018-01-01", None, None),
    ] {
        let doc = json!({ "kind": "invoice", "customer_id": cust, "issue_date": issue, "supply_date": supply, "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
        let inv = id(&ceo.ok("POST", &format!("{base}/invoices"), Some(doc)).await);
        let r = ceo.call("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
        match field {
            Some(f) => assert_eq!(field_err(&r, f).as_deref(), Some("before_vat"), "{issue}: {}", r.1),
            None => assert!(r.0.is_success(), "{issue}: {}", r.1),
        }
    }

    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let bill = |date: &str| {
        json!({ "date": date, "supplier_name": "Gulf Paper", "supplier_trn": "100222333444003", "description": "Paper",
                "category": "office", "currency": "AED", "net_amount": "20000", "vat_amount": "1000", "treatment": "standard" })
    };
    ceo.ok("POST", &format!("{base}/expenses"), Some(bill(&day(0)))).await;
    let ret = format!("{base}/filings/vat/2026-01-01");
    let ahead = async |b: &mut Browser| {
        let r = b.ok("GET", &ret, None).await;
        r["checks"].as_array().unwrap().iter().find(|c| c["code"] == "expense_dated_ahead").cloned()
    };
    assert_eq!(ahead(&mut ceo).await, None, "today is not ahead");
    let wrong = id(&ceo.ok("POST", &format!("{base}/expenses"), Some(bill("2062-12-20"))).await);
    let check = ahead(&mut ceo).await.expect("listed");
    assert_eq!((check["severity"].as_str(), &check["refs"]), (Some("warning"), &json!([wrong])), "{check}");
    ceo.ok("DELETE", &format!("{base}/expenses/{wrong}"), None).await;
    assert_eq!(ahead(&mut ceo).await, None);
}

// ---------------------------------------------------------------------------
// The same write sent twice (`Idempotency-Key`)
// ---------------------------------------------------------------------------

fn new_key() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn keyed(b: &Browser, key: &str, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
    let mut req = b.request(method, path, &body.to_string(), true);
    req.headers_mut().insert("idempotency-key", key.parse().unwrap());
    b.clone().send(req).await
}

/// Sends a write, then again under the same key: the same answer. Returns it.
async fn twice(b: &Browser, path: &str, body: &Value) -> Value {
    let key = new_key();
    let first = keyed(b, &key, "POST", path, body).await;
    assert!(first.0.is_success(), "{path}: {} {}", first.0, first.1);
    assert_eq!(keyed(b, &key, "POST", path, body).await, first, "{path}");
    first.1
}

async fn rows(db: &sqlx::PgPool, table: &str, base: &str) -> i64 {
    let cid: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let sql = format!("SELECT count(*) FROM {table} WHERE company_id = $1");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(cid).fetch_one(db).await.unwrap()
}

/// The row a user's key has.
fn row_id(user: &str, key: &str) -> Vec<u8> {
    let (user, key): (uuid::Uuid, uuid::Uuid) = (user.parse().unwrap(), key.parse().unwrap());
    fiscenvo::crypto::hkdf32(key.as_bytes(), user.as_bytes(), b"einv/idempotency-id/v1").to_vec()
}

#[tokio::test]
async fn a_write_repeated_under_its_key_is_done_once() {
    let Some((db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, _) = owner(&app, &inbox).await;
    let buyer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                        "email": "ap@oasis.ae",
                        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let buyer = id(&twice(&ceo, &format!("{base}/customers"), &buyer).await);
    let line = json!({ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" });
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": day(0), "currency": "AED",
                        "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
    let inv = id(&twice(&ceo, &format!("{base}/invoices"), &draft).await);
    let inv = format!("{base}/invoices/{inv}");
    // Issued once, and the repeated request learns the number instead of a conflict.
    let issued = twice(&ceo, &format!("{inv}/issue"), &json!({})).await;
    assert_eq!(issued["number"], "INV-00001");
    // 1,000 + 5 % = 1,050; two part payments of 300 on purpose leave 450, whatever was sent twice.
    let pay = json!({ "date": day(0), "amount": "300.00", "method": "30" });
    for due in ["750.00", "450.00"] {
        twice(&ceo, &format!("{inv}/payments"), &pay).await;
        assert_eq!(ceo.ok("GET", &inv, None).await["totals"]["due"], due);
    }
    let journal = json!({ "date": day(0), "memo": "Capital", "lines": [
        { "account": "1010", "debit": "200" }, { "account": "3000", "credit": "200" } ] });
    twice(&ceo, &format!("{base}/ledger/journals"), &journal).await;
    let bill = json!({ "date": day(0), "supplier_name": "Gulf Paper", "description": "Paper", "category": "office",
                       "currency": "AED", "net_amount": "1200", "vat_amount": "60", "treatment": "standard", "due_date": day(30) });
    twice(&ceo, &format!("{base}/expenses"), &bill).await;
    for table in ["customers", "invoices", "journals", "expenses"] {
        assert_eq!(rows(&db, table, &base).await, 1, "{table}");
    }
    let letters = || {
        let mails = inbox.lock().unwrap();
        mails.iter().filter(|m| m.contains("ap@oasis.ae")).count()
    };
    assert_eq!(letters(), 0);
    twice(&ceo, &format!("{inv}/email"), &json!({ "language": "en" })).await;
    assert_eq!(letters(), 1);
    // A deletion answers 204 again, and without a key each request is its own.
    let extra = id(&ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await);
    let (key, extra) = (new_key(), format!("{base}/invoices/{extra}"));
    for _ in 0..2 {
        assert_eq!(keyed(&ceo, &key, "DELETE", &extra, &json!({})).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(ceo.call("DELETE", &extra, None).await.0, StatusCode::NOT_FOUND);
}

/// What frees a key is not the kind of the answer but whether anything was saved: work that saved something is never done
/// again under its key.
#[tokio::test]
async fn a_key_is_free_again_only_when_nothing_was_saved() {
    use axum::http::Method;
    use axum::response::{IntoResponse, Response};
    let Some((db, _, _)) = setup().await else { return };
    let state = AppState::new(db.clone(), test_config(std::env::var("DATABASE_URL_TEST").unwrap()));
    let user = uuid::Uuid::now_v7();
    enum Saves {
        Nothing,
        /// A transaction of its own, with a turn, as every posting.
        Commits,
        RollsBack,
        /// One statement on the pool, with its audit entry.
        Statement,
    }
    // Answers twice under one key: both answers, and how often the work ran.
    let twice = async |saves: Saves, status: u16, code: &str| {
        let key = axum::http::HeaderValue::from_str(&new_key()).unwrap();
        let runs = std::cell::Cell::new(0);
        let send = async || -> (u16, String) {
            let work = async {
                runs.set(runs.get() + 1);
                match saves {
                    Saves::Nothing => {}
                    Saves::Commits => state.begin(None).await.unwrap().commit().await.unwrap(),
                    Saves::RollsBack => drop(state.begin(None).await.unwrap()),
                    Saves::Statement => {
                        fiscenvo::audit(&db, None, None, "webhook.updated", json!({}), "10.0.0.1").await;
                    }
                }
                let body = axum::Json(json!({ "error": code, "run": runs.get() }));
                (StatusCode::from_u16(status).unwrap(), body).into_response()
            };
            let request = (&Method::POST, "/api/x", &b"{}"[..]);
            let res: Response = fiscenvo::idempotency::once(&db, user, &key, request, work)
                .await
                .unwrap_or_else(IntoResponse::into_response);
            let status = res.status().as_u16();
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let body: Value = serde_json::from_slice(&body).unwrap();
            (status, format!("{} {}", body["error"].as_str().unwrap(), body["run"]))
        };
        let answers = (send().await, send().await);
        (answers, runs.get())
    };
    let answer = |status: u16, said: &str| (status, said.to_string());
    // Nothing saved: the work runs again, whatever it said.
    for (saves, status, code) in [
        (Saves::Nothing, 422, "validation_failed"),
        (Saves::Nothing, 500, "internal"),
        (Saves::RollsBack, 500, "internal"),
        (Saves::RollsBack, 409, "confirmation_required"),
    ] {
        let (first, again) = (answer(status, &format!("{code} 1")), answer(status, &format!("{code} 2")));
        assert_eq!(twice(saves, status, code).await, ((first, again), 2));
    }
    // Saved, and a clear refusal: the same one again.
    for saves in [Saves::Commits, Saves::Statement] {
        let said = answer(409, "confirmation_required 1");
        assert_eq!(twice(saves, 409, "confirmation_required").await, ((said.clone(), said), 1));
    }
    // Saved, and a failure or "try again": it was done, whatever the answer was.
    for (status, code) in [(500, "internal"), (503, "busy"), (409, "busy")] {
        let said = (answer(status, &format!("{code} 1")), answer(409, "request_done null"));
        assert_eq!(twice(Saves::Commits, status, code).await, (said, 1));
    }
}

#[tokio::test]
async fn a_key_belongs_to_one_request_of_one_user() {
    let Some((db, app, inbox)) = setup().await else { return };
    let (mut ceo, base, me) = owner(&app, &inbox).await;
    let (other, other_base, _) = owner(&app, &inbox).await;
    let path = format!("{base}/customers");
    let body = |name: &str| {
        json!({ "kind": "individual", "name": name,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })
    };
    let code = |r: &(StatusCode, Value)| (r.0.as_u16(), r.1["error"].as_str().unwrap_or("").to_string());

    // Two at once, as two server processes would take them: one works, the other waits for its answer.
    let key = new_key();
    let oasis = body("Oasis Garden");
    let (a, b) = tokio::join!(keyed(&ceo, &key, "POST", &path, &oasis), keyed(&ceo, &key, "POST", &path, &oasis));
    assert_eq!((a.0, &a), (StatusCode::CREATED, &b));
    assert_eq!(rows(&db, "customers", &base).await, 1);

    // The key of another body or path is refused; another user's equal key is their own.
    let reused = (422, "idempotency_key_reused".to_string());
    assert_eq!(code(&keyed(&ceo, &key, "POST", &path, &body("Palm Garden")).await), reused);
    assert_eq!(code(&keyed(&ceo, &key, "POST", &format!("{path}?x=1"), &oasis).await), reused);
    let theirs = keyed(&other, &key, "POST", &format!("{other_base}/customers"), &body("Palm Garden")).await;
    assert_eq!((theirs.0, theirs.1["name"].as_str()), (StatusCode::CREATED, Some("Palm Garden")));
    assert_eq!(rows(&db, "customers", &base).await, 1);

    // What is kept is not readable, and neither the key nor a plain hash of the request is there.
    let row: (Vec<u8>, Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT id, request, answer FROM idempotency_keys WHERE id = $1")
            .bind(row_id(&me, &key))
            .fetch_one(&db)
            .await
            .unwrap();
    let raw_key = key.parse::<uuid::Uuid>().unwrap();
    for column in [&row.0, &row.1, &row.2] {
        let text = String::from_utf8_lossy(column);
        assert!(!text.contains("Oasis") && !text.contains(&key));
        assert!(!column.windows(16).any(|w| w == raw_key.as_bytes()));
    }
    let digest = fiscenvo::crypto::sha256(format!("POST\n{path}\n{oasis}").as_bytes());
    assert_ne!(row.1, digest);
    assert_ne!(row.1, fiscenvo::crypto::sha256(oasis.to_string().as_bytes()));

    // A refused request frees its key: the corrected one runs under it.
    let key = new_key();
    assert_eq!(keyed(&ceo, &key, "POST", &path, &body("")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(keyed(&ceo, &key, "POST", &path, &body("Palm Garden")).await.0, StatusCode::CREATED);
    assert_eq!(rows(&db, "customers", &base).await, 2);

    // The very same signed request again (a browser's own retry) is told so and never gets the kept answer; the session
    // lives and a freshly signed one gets it.
    let signed = |req: &Request<Body>| {
        let mut copy = Request::builder().method("POST").uri(&path);
        *copy.headers_mut().unwrap() = req.headers().clone();
        copy.body(Body::from(body("Palm Garden").to_string())).unwrap()
    };
    let mut first = ceo.request("POST", &path, &body("Palm Garden").to_string(), true);
    first.headers_mut().insert("idempotency-key", key.parse().unwrap());
    let copy = signed(&first);
    let answer = ceo.send(first).await;
    assert_eq!(answer.0, StatusCode::CREATED);
    assert_eq!(code(&ceo.send(copy).await), (409, "request_repeated".into()));
    assert_eq!(keyed(&ceo, &key, "POST", &path, &body("Palm Garden")).await, answer);
    assert_eq!(rows(&db, "customers", &base).await, 2);

    // A server that stopped before it could keep the answer, one still working, and an answer too large to keep.
    let state = async |set: &str| {
        let sql = format!("UPDATE idempotency_keys SET {set} WHERE id = $1");
        sqlx::query(sqlx::AssertSqlSafe(sql)).bind(row_id(&me, &key)).execute(&db).await.unwrap();
    };
    state("answer = NULL").await;
    let again = async || code(&keyed(&ceo, &key, "POST", &path, &body("Palm Garden")).await);
    assert_eq!(again().await, (409, "request_done".into()));
    state("done = false, beat_at = now() - interval '5 minutes'").await;
    assert_eq!(again().await, (409, "request_interrupted".into()));
    // Alive now, and silent from its next missed sign on: the repeated request waits its 30 seconds first.
    state("beat_at = now()").await;
    assert_eq!(again().await, (409, "request_running".into()));
    assert_eq!(rows(&db, "customers", &base).await, 2);

    // After a day the row goes.
    state("created_at = now() - interval '25 hours'").await;
    fiscenvo::idempotency::purge(&db).await;
    assert_eq!(keyed(&ceo, &key, "POST", &path, &body("Palm Garden")).await.0, StatusCode::CREATED);
    assert_eq!(rows(&db, "customers", &base).await, 3);

    // Any visible characters are a key, for the same promise; more than 255 of them, or a space, are none.
    let order = keyed(&ceo, "order-1001", "POST", &path, &oasis).await;
    assert_eq!(order.0, StatusCode::CREATED);
    assert_eq!(keyed(&ceo, "order-1001", "POST", &path, &oasis).await, order);
    assert_eq!(code(&keyed(&ceo, "order-1001", "POST", &path, &body("Palm Garden")).await), reused);
    assert_eq!(rows(&db, "customers", &base).await, 4);
    for bad in ["order 1001", &"k".repeat(256)] {
        assert_eq!(code(&keyed(&ceo, bad, "POST", &path, &oasis).await), (400, "bad_idempotency_key".into()));
    }
}

/// What became of a write whose answer was lost: only the state, and only to the user who sent it.
#[tokio::test]
async fn a_user_can_ask_what_became_of_a_write() {
    let Some((db, app, inbox)) = setup().await else { return };
    let (ceo, base, me) = owner(&app, &inbox).await;
    let (other, ..) = owner(&app, &inbox).await;
    let state = async |who: &Browser, key: &str| who.clone().ok("GET", &format!("/api/idempotency/{key}"), None).await;
    let is = |state: &str| json!({ "state": state });
    let path = format!("{base}/customers");
    let buyer = json!({ "kind": "individual", "name": "Oasis Garden",
                        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });

    let key = new_key();
    assert_eq!(state(&ceo, &key).await, is("unknown"), "never sent");
    assert_eq!(keyed(&ceo, &key, "POST", &path, &json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(state(&ceo, &key).await, is("unknown"), "refused: nothing was saved");
    assert_eq!(keyed(&ceo, &key, "POST", &path, &buyer).await.0, StatusCode::CREATED);
    assert_eq!(state(&ceo, &key).await, is("done"));
    assert_eq!(state(&other, &key).await, is("unknown"), "another user's key");
    let set = async |set: &str| {
        let sql = format!("UPDATE idempotency_keys SET {set} WHERE id = $1");
        sqlx::query(sqlx::AssertSqlSafe(sql)).bind(row_id(&me, &key)).execute(&db).await.unwrap();
    };
    set("done = false, beat_at = now()").await;
    assert_eq!(state(&ceo, &key).await, is("running"));
    set("beat_at = now() - interval '5 minutes'").await;
    assert_eq!(state(&ceo, &key).await, is("interrupted"));

    assert_eq!(keyed(&ceo, "order/1001", "POST", &path, &buyer).await.0, StatusCode::CREATED);
    assert_eq!(state(&ceo, "order%2F1001").await, is("done"));
    let signed_out = Browser::new(&app).call("GET", &format!("/api/idempotency/{key}"), None).await;
    assert_eq!(signed_out.0, StatusCode::UNAUTHORIZED);
}
