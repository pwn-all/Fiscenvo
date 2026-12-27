//! The FTA Audit File against the FTA test cases (Certification Guidelines for Tax Accounting Software,
//! Appendix 6). The FTA hands its test data and the expected FAF to applicants; neither is public (the
//! sample the Requirements Document says is "attached below" is not in the published PDF), so this books
//! the closest equivalent through the API: every VAT data element of test case 1 that applies in the UAE
//! (domestic, export and intra-GCC sales, exempt, out-of-scope and deemed supplies; domestic purchases,
//! imported services and goods with their customs permit, zero-rated, blocked, exempt and out-of-scope
//! purchases, partial recovery), the FAF elements of test case 6 (tax agency and agent, permit numbers,
//! foreign currency) and the credit and debit notes of test case 13. The file must equal
//! `tests/fixtures/fta/faf-expected.csv` (worked out by hand from the documents) field by field.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

/// Body field names of each table (Appendix 5), to name the field a difference is in.
const FIELDS: [(&str, &[&str]); 4] = [
    (
        "CompInfoStart",
        &[
            "TaxablePersonNameEn",
            "TaxablePersonNameAr",
            "TRN",
            "TaxAgencyName",
            "TAN",
            "TaxAgentName",
            "TAAN",
            "PeriodStart",
            "PeriodEnd",
            "FAFCreationDate",
            "ProductVersion",
            "FAFVersion",
        ],
    ),
    (
        "PurcDataStart",
        &[
            "SupplierName",
            "SupplierTRN",
            "InvoiceDate",
            "InvoiceNo",
            "PermitNo",
            "LineNo",
            "ProductDescription",
            "PurchaseValueAED",
            "VATValueAED",
            "TaxCode",
            "FCYCode",
            "PurchaseFCY",
            "VATFCY",
        ],
    ),
    (
        "SuppDataStart",
        &[
            "CustomerName",
            "CustomerTRN",
            "InvoiceDate",
            "InvoiceNo",
            "LineNo",
            "ProductDescription",
            "SupplyValueAED",
            "VATValueAED",
            "TaxCode",
            "Country",
            "FCYCode",
            "SupplyFCY",
            "VATFCY",
        ],
    ),
    (
        "GLDataStart",
        &[
            "TransactionDate",
            "AccountID",
            "AccountName",
            "TransactionDescription",
            "Name",
            "TransactionID",
            "SourceDocumentID",
            "SourceType",
            "Debit",
            "Credit",
            "Balance",
        ],
    ),
];

/// Every field that differs, as "line N Field: expected …, got …".
fn differences(expected: &str, got: &str) -> Vec<String> {
    let (want, have): (Vec<&str>, Vec<&str>) = (expected.lines().collect(), got.split("\r\n").collect());
    let have = &have[..have.len() - usize::from(have.last() == Some(&""))];
    let mut out = Vec::new();
    if want.len() != have.len() {
        out.push(format!("{} rows expected, {} generated", want.len(), have.len()));
    }
    let mut names: &[&str] = &[];
    for (n, (w, h)) in want.iter().zip(have).enumerate() {
        if let Some((_, f)) = FIELDS.iter().find(|(start, _)| start == w) {
            names = f;
        }
        let (wc, hc): (Vec<&str>, Vec<&str>) = (w.split(',').collect(), h.split(',').collect());
        if wc.len() != hc.len() {
            out.push(format!("line {}: {} fields expected, {} generated: {h}", n + 1, wc.len(), hc.len()));
            continue;
        }
        let footer = w.ends_with("End") || w.contains("End,");
        for (i, (a, b)) in wc.iter().zip(&hc).enumerate().filter(|(_, (a, b))| a != b) {
            let name =
                if footer { format!("footer field {}", i + 1) } else { names.get(i).unwrap_or(&"?").to_string() };
            out.push(format!("line {} {name}: expected {a:?}, got {b:?}", n + 1));
        }
    }
    out
}

#[tokio::test]
async fn faf_matches_the_fta_test_cases() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("fta-{run}@falcon.ae"), PW).await;
    let mut profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_name_ar": "فالكون للتجارة", "legal_form": "llc", "legal_id_type": "TL",
        "legal_id": "1", "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" },
        "tax_agency_name": "Gulf Tax Agency", "tan": "20000123", "tax_agent_name": "Omar Haddad", "taan": "30000456"
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    // A tax agent's name goes with the agent's approval number.
    profile["taan"] = Value::Null;
    let (status, err) = ceo.call("PUT", &base, Some(json!({ "profile": profile }))).await;
    assert_eq!((status, err["fields"]["profile.taan"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;

    // --- Customers --------------------------------------------------------------------------------------
    let oasis = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC",
                "trn": "100765432100003", "legal_id_type": "TL", "legal_id": "CN-123456", "legal_id_authority": "DET",
                "address": { "street": "Main St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let abroad = async |b: &mut Browser, name: &str, country: &str| {
        b.ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": name, "legal_name": name,
                "address": { "street": "Main St", "city": "City", "region": "Region", "country": country } })),
        )
        .await
    };
    let globex = abroad(&mut ceo, "Globex Inc", "US").await;
    let riyadh = abroad(&mut ceo, "Riyadh Foods Co", "SA").await; // intra-GCC: an export while no GCC state applies VAT

    // --- Supplies (test case 1, items 1 and 5-9) --------------------------------------------------------
    let line = |desc: &str, kind: &str, hs: Option<&str>, qty: &str, price: &str, cat: &str| {
        let mut l = json!({ "description": desc, "item_type": kind, "quantity": qty, "unit_code": "C62",
                            "unit_price": price, "tax_category": cat });
        if let Some(h) = hs {
            l["hs_code"] = json!(h);
        }
        l
    };
    let invoice = |c: &Value, date: &str, flags: &str, currency: &str, lines: Value| {
        let mut body = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": date, "currency": currency,
                               "payment_means": "30", "transaction_flags": flags, "lines": lines });
        if currency != "AED" {
            body["exchange_rate"] = json!("3.6725");
        }
        body
    };
    let issue = async |b: &mut Browser, body: Value| {
        let draft = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
        b.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await
    };
    let first = issue(
        &mut ceo,
        invoice(
            &oasis,
            "2026-10-05",
            "00000000",
            "AED",
            json!([
                line("Laptop", "G", Some("847130"), "2", "4000", "S"),
                line("Installation", "S", None, "1", "500", "S")
            ]),
        ),
    )
    .await;
    issue(
        &mut ceo,
        invoice(
            &globex,
            "2026-10-12",
            "00000001",
            "USD",
            json!([line("Consulting abroad", "S", None, "1", "1000", "Z")]),
        ),
    )
    .await;
    issue(
        &mut ceo,
        invoice(
            &riyadh,
            "2026-10-20",
            "00000001",
            "AED",
            json!([line("Dates", "G", Some("080410"), "500", "12.50", "Z")]),
        ),
    )
    .await;
    let mut lease = line("Residential lease", "S", None, "1", "60000", "E");
    lease["exemption_code"] = json!("DL8.46.2");
    issue(
        &mut ceo,
        invoice(
            &oasis,
            "2026-11-02",
            "00000000",
            "AED",
            json!([lease, line("Government fees", "S", None, "1", "300", "O")]),
        ),
    )
    .await;
    let deemed = issue(
        &mut ceo,
        invoice(
            &oasis,
            "2026-11-16",
            "01000000",
            "AED",
            json!([line("Gift hampers", "G", Some("210690"), "2", "600", "S")]),
        ),
    )
    .await;
    assert_eq!(deemed["number"], "INV-00005");

    // --- Test case 13: a credit note and a debit note on the first invoice ------------------------------
    let first_id = first["id"].as_str().unwrap();
    let cn = ceo.ok("POST", &format!("{base}/invoices/{first_id}/credit-note"), None).await;
    let mut input = cn.clone();
    input["issue_date"] = json!("2026-11-20");
    input["lines"] = json!([line("Laptop", "G", Some("847130"), "1", "4000", "S")]);
    input["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    ceo.ok("PUT", &format!("{base}/invoices/{}", cn["id"].as_str().unwrap()), Some(input)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", cn["id"].as_str().unwrap()), None).await;

    let dn = ceo.ok("POST", &format!("{base}/invoices/{first_id}/debit-note"), None).await;
    assert_eq!((dn["kind"].as_str(), dn["status"].as_str()), (Some("invoice"), Some("draft")));
    assert_eq!(dn["debit_note"]["original_number"], "INV-00001");
    assert_eq!(dn["debit_note"]["original_issue_date"], "2026-10-05");
    assert_eq!(dn["debit_note"]["original_invoice_id"], first["id"]);
    assert_eq!(dn["lines"].as_array().unwrap().len(), 2, "the original lines, to cut down to the increase");
    let dn_id = dn["id"].as_str().unwrap().to_string();
    let mut input = dn.clone();
    input["issue_date"] = json!("2026-12-03");
    input["supply_date"] = json!("2026-10-05"); // dropped: the increase is taxed in the debit note's own period
    input["lines"] = json!([line("Installation (additional hours)", "S", None, "2", "250", "S")]);
    input["debit_note"]["reason_code"] = json!("DL8.61.1.A"); // a cancellation never raises the tax
    let (status, err) = ceo.call("PUT", &format!("{base}/invoices/{dn_id}"), Some(input.clone())).await;
    assert_eq!(
        (status, err["fields"]["debit_note.reason_code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    input["debit_note"]["reason_code"] = json!("DL8.61.1.C");
    input["debit_note"]["reason"] = json!("Two more hours on site");
    let saved = ceo.ok("PUT", &format!("{base}/invoices/{dn_id}"), Some(input)).await;
    assert!(saved["supply_date"].is_null());
    let issued = ceo.ok("POST", &format!("{base}/invoices/{dn_id}/issue"), None).await;
    assert_eq!((issued["number"].as_str(), issued["type_code"].as_str()), (Some("INV-00006"), Some("380")));
    assert_eq!(issued["payment_status"], "unpaid", "a debit note is a receivable of its own");
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    let row = list.as_array().unwrap().iter().find(|r| r["id"] == issued["id"]).unwrap();
    assert_eq!(row["debit_note"], true);
    let (status, xml) = {
        let req = ceo.request("GET", &format!("{base}/invoices/{dn_id}/xml"), "", true);
        let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    };
    assert_eq!(status, StatusCode::OK);
    assert!(xml.contains("<cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode>"), "{xml}");
    assert!(xml.contains(
        "<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>INV-00001</cbc:ID><cbc:IssueDate>2026-10-05</cbc:IssueDate>"
    ));
    assert_eq!(ceo.call("GET", &format!("{base}/invoices/{dn_id}/pdf"), None).await.0, StatusCode::OK);
    // Only an issued invoice takes a debit note.
    assert_eq!(
        ceo.call("POST", &format!("{base}/invoices/{}/debit-note", cn["id"].as_str().unwrap()), None).await.0,
        StatusCode::CONFLICT
    );
    // A debit note of another buyer's invoice is refused on issue.
    let other = ceo.ok("POST", &format!("{base}/invoices/{first_id}/debit-note"), None).await;
    let mut moved = other.clone();
    moved["customer_id"] = globex["id"].clone();
    ceo.ok("PUT", &format!("{base}/invoices/{}", other["id"].as_str().unwrap()), Some(moved)).await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{}/issue", other["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (status, err["fields"]["debit_note.original_invoice_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    ceo.ok("DELETE", &format!("{base}/invoices/{}", other["id"].as_str().unwrap()), None).await;

    // What is left on the first invoice after the credit note is paid.
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{first_id}/payments"),
        Some(json!({ "date": "2026-12-10", "amount": "4725", "method": "30" })),
    )
    .await;

    // --- Purchases (test case 1, items 3, 10, 11, 13 and 14) --------------------------------------------
    let expense = |date: &str,
                   supplier: &str,
                   trn: Option<&str>,
                   doc: &str,
                   desc: &str,
                   category: &str,
                   net: &str,
                   vat: &str,
                   treatment: &str,
                   extra: Value| {
        let mut e = json!({ "date": date, "supplier_name": supplier, "supplier_trn": trn, "supplier_country": "AE",
                            "document_number": doc, "description": desc, "category": category, "currency": "AED",
                            "net_amount": net, "vat_amount": vat, "treatment": treatment, "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        e
    };
    let dewa = "Dubai Electricity & Water Authority";
    let (dewa_trn, aff_trn) = (Some("100111222333003"), Some("100600700800003"));
    for e in [
        expense(
            "2026-10-03",
            dewa,
            dewa_trn,
            "DEWA-7781",
            "Electricity October",
            "utilities",
            "1000",
            "50",
            "standard",
            json!({}),
        ),
        expense(
            "2026-10-08",
            "Cloud Co",
            None,
            "CC-2026-10",
            "Cloud hosting",
            "software",
            "100",
            "5",
            "reverse_charge",
            json!({ "supplier_country": "US", "currency": "USD", "exchange_rate": "3.6725" }),
        ),
        expense(
            "2026-10-15",
            "Shenzhen Parts Ltd",
            None,
            "SZP-889",
            "Spare parts",
            "cost_of_sales",
            "20000",
            "1000",
            "import_goods",
            json!({ "supplier_country": "CN", "permit_no": "101-26-0012345" }),
        ),
        expense(
            "2026-10-22",
            "Emirates",
            Some("100300400500003"),
            "EK-445",
            "Flight to London",
            "travel",
            "2500",
            "0",
            "zero",
            json!({ "permit_no": "not an import" }),
        ),
        expense(
            "2026-11-05",
            "Atlantis The Palm",
            Some("100400500600003"),
            "ATL-3321",
            "Client dinner",
            "entertainment",
            "800",
            "40",
            "standard",
            json!({ "recoverable_percent": "0" }),
        ),
        expense(
            "2026-11-12",
            "Ali Carpentry",
            None,
            "AC-17",
            "Shelving",
            "office",
            "1200",
            "0",
            "out_of_scope",
            json!({}),
        ),
        expense(
            "2026-11-18",
            "Gulf Trust Bank",
            Some("100500600700003"),
            "GTB-1101",
            "Loan interest",
            "bank_charges",
            "150",
            "0",
            "exempt",
            json!({}),
        ),
        expense(
            "2026-11-25",
            "Al Futtaim Facilities",
            aff_trn,
            "AFF-5521",
            "Office maintenance",
            "office",
            "3000",
            "150",
            "standard",
            json!({ "recoverable_percent": "60" }),
        ),
        expense(
            "2026-12-05",
            dewa,
            dewa_trn,
            "DEWA-CN-12",
            "Billing correction",
            "utilities",
            "200",
            "10",
            "standard",
            json!({ "credit_note": true, "original_document": "DEWA-7781" }),
        ),
        expense(
            "2026-12-12",
            "Al Futtaim Facilities",
            aff_trn,
            "AFF-5521-D1",
            "Extra maintenance hours",
            "office",
            "500",
            "25",
            "standard",
            json!({ "recoverable_percent": "60", "debit_note": true, "original_document": "AFF-5521" }),
        ),
    ] {
        ceo.ok("POST", &format!("{base}/expenses"), Some(e)).await;
    }
    let expenses = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let find = |doc: &str| expenses.as_array().unwrap().iter().find(|e| e["document_number"] == doc).unwrap().clone();
    assert_eq!(
        (find("AFF-5521-D1")["debit_note"].as_bool(), find("AFF-5521-D1")["original_document"].as_str()),
        (Some(true), Some("AFF-5521"))
    );
    assert!(find("EK-445")["permit_no"].is_null(), "a permit belongs to imported goods only");
    assert!(find("DEWA-7781")["original_document"].is_null());
    // A document is a credit note or a debit note, not both; a permit fits the FAF's 20 characters.
    let both = expense(
        "2026-12-13",
        dewa,
        dewa_trn,
        "X-1",
        "x",
        "utilities",
        "1",
        "0.05",
        "standard",
        json!({ "credit_note": true, "debit_note": true }),
    );
    let (status, err) = ceo.call("POST", &format!("{base}/expenses"), Some(both)).await;
    assert_eq!((status, err["fields"]["debit_note"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let long = expense(
        "2026-12-13",
        "Shenzhen Parts Ltd",
        None,
        "X-2",
        "x",
        "cost_of_sales",
        "1",
        "0.05",
        "import_goods",
        json!({ "permit_no": "1".repeat(21) }),
    );
    let (status, err) = ceo.call("POST", &format!("{base}/expenses"), Some(long)).await;
    assert_eq!((status, err["fields"]["permit_no"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_long")));

    // --- The VAT return of the quarter (test case 1) ----------------------------------------------------
    let filing = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let boxes: Vec<(String, String, String)> = filing["vat"]["boxes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            let s = |k: &str| {
                b[k].as_str().map(|x| x.parse::<Decimal>().unwrap().normalize().to_string()).unwrap_or_default()
            };
            (b["box"].as_str().unwrap().to_string(), s("amount"), s("vat"))
        })
        .collect();
    let get = |b: &str| boxes.iter().find(|x| x.0 == b).map(|x| (x.1.as_str(), x.2.as_str())).unwrap_or(("0", "0"));
    assert_eq!(get("1b"), ("6200", "310"), "Dubai: sales 8500 + deemed 1200 - credit note 4000 + debit note 500");
    assert_eq!(get("3"), ("367.25", "18.36"), "imported services");
    assert_eq!(get("4").0, "9922.5", "exports, intra-GCC included");
    assert_eq!(get("5").0, "60000", "exempt");
    assert_eq!(get("6"), ("20000", "1000"), "imported goods");
    // The full net value of each purchase that recovers VAT (FTA VAT Returns User Guide, box 9): 1000 + 3000 - 200 + 500.
    assert_eq!(get("9"), ("4300", "145"), "recoverable: 50 + 60% of 150 - 10 + 60% of 25");
    assert_eq!(get("10"), ("20367.25", "1018.36"));

    // --- The file, field by field -----------------------------------------------------------------------
    let q = "from=2026-10-01&to=2026-12-31";
    let faf = ceo.ok("GET", &format!("{base}/faf?{q}"), None).await;
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
    assert_eq!(faf["summary"]["file"], json!({ "ok": true, "problems": 0, "errors": [] }));
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let expected = include_str!("fixtures/fta/faf-expected.csv")
        .replace("{FAFCreationDate}", &format!("{:02}-{:02}-{}", today.day(), u8::from(today.month()), today.year()))
        // The build identity (feat/fta3): "Fiscenvo <version> (community build)" unless an official release.
        .replace("{ProductVersion}", &fiscenvo::version::product());
    let content = faf["content"].as_str().unwrap();
    let diff = differences(&expected, content);
    assert!(diff.is_empty(), "the FAF differs from the expected file:\n{}\n\n{content}", diff.join("\n"));

    // --- Test case "notify users when the FAF is not generated correctly" -------------------------------
    // A sale beyond Decimal[14,2] cannot be written in the FTA format: the summary says so and names it.
    issue(
        &mut ceo,
        invoice(&oasis, "2027-02-01", "00000000", "AED", json!([line("Tower", "S", None, "2000", "1000000000", "S")])),
    )
    .await;
    let check = ceo.ok("GET", &format!("{base}/faf/check?from=2027-02-01&to=2027-02-28"), None).await;
    assert_eq!((check["ok"].as_bool(), check["file"]["ok"].as_bool()), (Some(false), Some(false)), "{check}");
    let problems = check["file"]["errors"].as_array().unwrap();
    assert!(
        problems.iter().any(|p| p["field"] == "SupplyValueAED" && p["error"] == "too_long" && p["line"] == 7),
        "{check}"
    );
    let exported = ceo.ok("GET", &format!("{base}/faf?from=2027-02-01&to=2027-02-28"), None).await;
    assert_eq!(exported["summary"]["ok"], false);
    let audited: Value = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE company_id = $1::uuid AND action = 'faf.exported' ORDER BY id DESC LIMIT 1",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited["ok"], false, "the audit log records that the exported file was not correct");
}
