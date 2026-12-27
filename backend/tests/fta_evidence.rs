//! Evidence for the FTA Tax Accounting Software certification (docs/fta/test-cases.md). Books a sample
//! company through the API, as its users would, and writes the files the self-review checklist and the
//! test cases ask for (Certification Guidelines, Appendices 2 and 6) to `FTA_EVIDENCE_DIR`, with a
//! `manifest.md`. Not run by default:
//! `DATABASE_URL_TEST=postgres://… FTA_EVIDENCE_DIR=/path cargo test --test it -- --ignored fta_evidence::`
mod common;

use std::path::PathBuf;

use axum::Router;
use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

/// The output directory and the manifest rows: file, test case, what it shows.
struct Pack {
    dir: PathBuf,
    rows: Vec<(String, &'static str, String)>,
}

impl Pack {
    fn file(&mut self, name: &str, bytes: &[u8], case: &'static str, what: &str) {
        let path = self.dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let sum = crypto::hex(&crypto::sha256(bytes));
        self.rows.push((name.to_string(), case, format!("{what} (SHA-256 `{}…`)", &sum[..16])));
    }

    fn json(&mut self, name: &str, v: &Value, case: &'static str, what: &str) {
        self.file(name, serde_json::to_string_pretty(v).unwrap().as_bytes(), case, what);
    }
}

/// Requests and answers, as the rows of a Markdown table, for the controls a file cannot show.
struct Log {
    base: String,
    rows: Vec<String>,
}

impl Log {
    /// Sends a request that must be refused and records who tried what and the answer.
    async fn refused(&mut self, b: &mut Browser, who: &str, what: &str, method: &str, rel: &str, body: Option<Value>) {
        let (status, res) = b.call(method, &format!("{}{rel}", self.base), body).await;
        assert!(status.is_client_error(), "{what}: {status} {res}");
        let why = if res["fields"].is_object() {
            format!("`{}`", res["fields"])
        } else {
            format!("`{}`: {}", res["error"], res["message"].as_str().unwrap_or_default().replace('|', "/"))
        };
        self.rows.push(format!("| {who} | {what} | `{method} …{rel}` | Refused: {} {why} |", status.as_u16()));
    }

    fn note(&mut self, who: &str, what: &str, request: &str, result: &str) {
        self.rows.push(format!("| {who} | {what} | `{request}` | {result} |"));
    }

    fn markdown(&self, title: &str, intro: &str) -> Vec<u8> {
        let head = "| User | Attempt | Request | Result |\n| --- | --- | --- | --- |";
        format!("# {title}\n\n{intro}\n\n{head}\n{}\n", self.rows.join("\n")).into_bytes()
    }
}

/// The body of a download (PDF, XML, CSV), which `Browser::call` would turn into lossy text.
async fn download(b: &Browser, method: &str, path: &str, body: Option<Value>) -> Vec<u8> {
    let body = body.map(|v| v.to_string()).unwrap_or_default();
    let res = tower::ServiceExt::oneshot(b.app.clone(), b.request(method, path, &body, true)).await.unwrap();
    assert!(res.status().is_success(), "{method} {path} → {}", res.status());
    axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()
}

/// Invites `email` with `role`; the person registers (with a second factor) and accepts.
async fn member(app: &Router, owner: &mut Browser, base: &str, role: &str, name: &str, email: &str) -> Browser {
    let invite = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register(name, email, PW).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    b
}

#[tokio::test]
#[ignore = "writes the FTA evidence set: set DATABASE_URL_TEST and FTA_EVIDENCE_DIR"]
async fn fta_evidence_pack() {
    let url = std::env::var("DATABASE_URL_TEST").expect("DATABASE_URL_TEST");
    let mut pack = Pack { dir: std::env::var("FTA_EVIDENCE_DIR").expect("FTA_EVIDENCE_DIR").into(), rows: vec![] };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true; // the e-invoicing provider below is a local stand-in
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let email = |who: &str| format!("{who}-{run}@falcon.ae");

    // --- The company and its users (checklist "System Access") --------------------------------------
    let mut owner = Browser::new(&app);
    owner.register("Aisha Al Mansoori", &email("owner"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_name_ar": "فالكون للتجارة ذ.م.م", "legal_form": "llc",
        "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" },
        "tax_agency_name": "Gulf Tax Agency", "tan": "20000123", "tax_agent_name": "Omar Haddad", "taan": "30000456"
    });
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let mut admin = member(&app, &mut owner, &base, "admin", "Sara Admin", &email("admin")).await;
    let mut acc = member(&app, &mut owner, &base, "accountant", "Omar Accountant", &email("accountant")).await;
    let mut viewer = member(&app, &mut owner, &base, "viewer", "Lina Auditor", &email("viewer")).await;

    let mut access = Log { base: base.clone(), rows: vec![] };
    let expense_body = |date: &str, doc: &str, net: &str, vat: &str| {
        json!({ "date": date, "supplier_name": "Dubai Electricity & Water Authority", "supplier_trn": "100111222333003",
                "supplier_country": "AE", "document_number": doc, "description": "Electricity", "category": "utilities",
                "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard", "recoverable_percent": "100" })
    };
    access
        .refused(
            &mut viewer,
            "Viewer",
            "Record an expense",
            "POST",
            "/expenses",
            Some(expense_body("2026-10-01", "X", "1", "0.05")),
        )
        .await;
    access.refused(&mut viewer, "Viewer", "Export the FAF", "GET", "/faf?from=2026-10-01&to=2026-12-31", None).await;
    access
        .refused(&mut acc, "Accountant", "Approve the VAT return", "POST", "/filings/vat/2026-10-01/approve", None)
        .await;
    access
        .refused(&mut acc, "Accountant", "Download a full backup", "POST", "/export", Some(json!({ "password": PW })))
        .await;
    access.refused(&mut acc, "Accountant", "Read the audit log", "GET", "/audit", None).await;
    access
        .refused(
            &mut acc,
            "Accountant",
            "Invite a user",
            "POST",
            "/invitations",
            Some(json!({ "email": "x@falcon.ae", "role": "admin" })),
        )
        .await;
    let mut no_mfa = Browser::new(&app);
    no_mfa.register_raw("New User", &email("nomfa"), PW).await;
    access.refused(&mut no_mfa, "New account, no second factor yet", "Open the company", "GET", "", None).await;
    for (what, password) in
        [("Register with a short password", "Short1!pass"), ("Register with a common password", "Password2026!")]
    {
        let mut b = Browser::new(&app);
        let mut body = b.device();
        body["name"] = json!("Weak");
        body["email"] = json!(email("weak"));
        body["password"] = json!(password);
        let (status, res) = b.send(b.request("POST", "/api/auth/register", &body.to_string(), false)).await;
        assert_eq!(status.as_u16(), 422, "{res}");
        access.note("Anyone", what, "POST /api/auth/register", &format!("Refused: 422 `{}`", res["fields"]));
    }

    // --- Customers --------------------------------------------------------------------------------------
    let customer = async |b: &mut Browser, body: Value| b.ok("POST", &format!("{base}/customers"), Some(body)).await;
    let oasis = customer(
        &mut owner,
        json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                "legal_id_type": "TL", "legal_id": "CN-123456", "legal_id_authority": "DET",
                "address": { "street": "Main St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
    )
    .await;
    let abroad = |name: &str, country: &str| {
        json!({ "kind": "business", "name": name, "legal_name": name,
                "address": { "street": "Main St", "city": "City", "region": "Region", "country": country } })
    };
    let globex = customer(&mut owner, abroad("Globex Inc", "US")).await;
    let riyadh = customer(&mut owner, abroad("Riyadh Foods Co", "SA")).await;
    let walk_in = customer(
        &mut owner,
        json!({ "kind": "individual", "name": "Walk-in customer", "legal_name": "Walk-in customer",
                "address": { "street": "Mall", "city": "Dubai", "emirate": "DXB", "country": "AE" } }),
    )
    .await;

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
    // Issued documents whose PDF (and PINT AE XML, for e-invoices) go into the pack.
    let mut documents: Vec<(Value, &str)> = Vec::new();

    // --- Q3 2026: booked, approved and filed, then locked (checklist "Data Security Controls") ---------
    let q3_sale = issue(
        &mut owner,
        invoice(&oasis, "2026-09-15", "00000000", "AED", json!([line("Consulting", "S", None, "1", "2000", "S")])),
    )
    .await;
    let q3_cost =
        acc.ok("POST", &format!("{base}/expenses"), Some(expense_body("2026-09-10", "DEWA-6610", "800", "40"))).await;
    let q3 = format!("{base}/filings/vat/2026-07-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        acc.ok("POST", &format!("{q3}/confirm"), Some(json!({ "item": item, "confirmed": true }))).await;
    }
    admin.ok("POST", &format!("{q3}/approve"), None).await;
    admin
        .ok(
            "POST",
            &format!("{q3}/mark-filed"),
            Some(json!({ "reference": "FTA-VAT-2026Q3", "filed_at": "2026-10-20" })),
        )
        .await;
    pack.json(
        "vat-return/2026Q3-filed.json",
        &owner.ok("GET", &q3, None).await,
        "A2 Data Security Controls",
        "The Q3 2026 VAT return: checklist confirmed by the accountant, approved by the admin, marked filed (the period is now locked)",
    );
    let mut lock = Log { base: base.clone(), rows: vec![] };
    let q3_cost_id = q3_cost["id"].as_str().unwrap();
    lock.refused(
        &mut acc,
        "Accountant",
        "Change the amount of an expense in the filed period",
        "PUT",
        &format!("/expenses/{q3_cost_id}"),
        Some(expense_body("2026-09-10", "DEWA-6610", "900", "45")),
    )
    .await;
    lock.refused(
        &mut acc,
        "Accountant",
        "Move that expense out of the filed period",
        "PUT",
        &format!("/expenses/{q3_cost_id}"),
        Some(expense_body("2026-10-10", "DEWA-6610", "800", "40")),
    )
    .await;
    lock.refused(
        &mut owner,
        "Owner",
        "Delete an expense in the filed period",
        "DELETE",
        &format!("/expenses/{q3_cost_id}"),
        None,
    )
    .await;
    lock.refused(
        &mut acc,
        "Accountant",
        "Record a new expense dated in the filed period",
        "POST",
        "/expenses",
        Some(expense_body("2026-09-20", "DEWA-6620", "100", "5")),
    )
    .await;
    let journal = |date: &str, memo: &str, account: &str| json!({ "date": date, "memo": memo, "lines": [{ "account": account, "debit": "5000" }, { "account": "2500", "credit": "5000" }] });
    lock.refused(
        &mut acc,
        "Accountant",
        "Post a journal dated in the filed period",
        "POST",
        "/ledger/journals",
        Some(journal("2026-09-30", "Late accrual", "6100")),
    )
    .await;
    let late = owner
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(invoice(
                &oasis,
                "2026-09-25",
                "00000000",
                "AED",
                json!([line("Late sale", "S", None, "1", "100", "S")]),
            )),
        )
        .await;
    let late_id = late["id"].as_str().unwrap().to_string();
    lock.refused(
        &mut owner,
        "Owner",
        "Issue an invoice dated in the filed period",
        "POST",
        &format!("/invoices/{late_id}/issue"),
        None,
    )
    .await;
    owner.ok("DELETE", &format!("{base}/invoices/{late_id}"), None).await;
    lock.refused(
        &mut owner,
        "Owner",
        "Edit an issued invoice",
        "PUT",
        &format!("/invoices/{}", q3_sale["id"].as_str().unwrap()),
        Some(invoice(&oasis, "2026-09-15", "00000000", "AED", json!([line("Consulting", "S", None, "1", "1", "S")]))),
    )
    .await;
    lock.refused(&mut admin, "Admin", "Reopen the filed VAT return", "POST", "/filings/vat/2026-07-01/reopen", None)
        .await;
    lock.refused(
        &mut owner,
        "Owner",
        "Mark the filed return filed again",
        "POST",
        "/filings/vat/2026-07-01/mark-filed",
        Some(json!({ "reference": "X", "filed_at": "2026-10-21" })),
    )
    .await;
    let van = json!({ "name": "Delivery van", "acquired": "2026-09-01", "cost": "60000", "residual": "0", "useful_life_months": 60 });
    lock.refused(
        &mut acc,
        "Accountant",
        "Add a fixed asset acquired in the filed period",
        "POST",
        "/ledger/fixed-assets",
        Some(van),
    )
    .await;
    lock.refused(
        &mut admin,
        "Admin",
        "Run payroll for September 2026",
        "POST",
        "/payroll/runs",
        Some(json!({ "month": "2026-09" })),
    )
    .await;
    // Closing the books inside the open Q4 quarter (no return filed for it yet), then reopening them.
    let settings = "/ledger/settings";
    admin.ok("PUT", &format!("{base}{settings}"), Some(json!({ "books_closed_until": "2026-10-31" }))).await;
    lock.note(
        "Admin",
        "Close the books up to 31 October 2026 (inside the open Q4 VAT quarter)",
        "PUT …/ledger/settings",
        "Accepted",
    );
    lock.refused(
        &mut acc,
        "Accountant",
        "Record an expense dated in the closed books",
        "POST",
        "/expenses",
        Some(expense_body("2026-10-15", "DEWA-6630", "100", "5")),
    )
    .await;
    lock.refused(
        &mut acc,
        "Accountant",
        "Post a journal dated in the closed books",
        "POST",
        "/ledger/journals",
        Some(journal("2026-10-31", "Late accrual", "6100")),
    )
    .await;
    let reopen = json!({ "books_closed_until": null, "reason": "Late supplier invoices for October" });
    lock.refused(&mut admin, "Admin", "Reopen the closed books", "PUT", settings, Some(reopen.clone())).await;
    lock.refused(
        &mut owner,
        "Owner",
        "Reopen the closed books without a reason",
        "PUT",
        settings,
        Some(json!({ "books_closed_until": null })),
    )
    .await;
    owner.ok("PUT", &format!("{base}{settings}"), Some(reopen)).await;
    lock.note(
        "Owner",
        "Reopen the closed books with a reason",
        "PUT …/ledger/settings",
        "Accepted: the reason is kept in the accounting settings' history, the change in the audit log (`ledger.books_reopened`)",
    );
    pack.file(
        "period-lock.md",
        &lock.markdown(
            "Closed period: attempted changes",
            "The Q3 2026 VAT return (1 July to 30 September 2026) was marked filed, which closes the period. Every attempt \
             below was made afterwards through the API the web app uses, and each was refused. The last rows close the books \
             up to 31 October 2026, inside the open Q4 quarter, and reopen them.",
        ),
        "A2 Data Security Controls",
        "Changes to a closed (filed) period, to closed books and to issued documents, each refused; reopening closed books by the owner only",
    );

    // --- Q4 2026 supplies (test case 1: items 1, 5-9; test cases 12, 13) -------------------------------
    let first = issue(
        &mut owner,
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
    documents.push((first.clone(), "Tax invoice, standard rated, UAE business buyer"));
    let export = issue(
        &mut owner,
        invoice(
            &globex,
            "2026-10-12",
            "00000001",
            "USD",
            json!([line("Consulting abroad", "S", None, "1", "1000", "Z")]),
        ),
    )
    .await;
    documents.push((export, "Tax invoice, zero-rated export of services, in USD with the AED equivalent"));
    let gcc = issue(
        &mut owner,
        invoice(
            &riyadh,
            "2026-10-20",
            "00000001",
            "AED",
            json!([line("Dates", "G", Some("080410"), "500", "12.50", "Z")]),
        ),
    )
    .await;
    documents.push((gcc, "Tax invoice, zero-rated export of goods to Saudi Arabia (GCC)"));
    let mut lease = line("Residential lease", "S", None, "1", "60000", "E");
    lease["exemption_code"] = json!("DL8.46.2");
    let exempt = issue(
        &mut owner,
        invoice(
            &oasis,
            "2026-11-02",
            "00000000",
            "AED",
            json!([lease, line("Government fees", "S", None, "1", "300", "O")]),
        ),
    )
    .await;
    documents.push((exempt, "Tax invoice with an exempt line and an out-of-scope line"));
    let deemed = issue(
        &mut owner,
        invoice(
            &oasis,
            "2026-11-16",
            "01000000",
            "AED",
            json!([line("Gift hampers", "G", Some("210690"), "2", "600", "S")]),
        ),
    )
    .await;
    documents.push((deemed, "Deemed supply (transaction flag), standard rated"));
    let simplified = owner
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": walk_in["id"], "issue_date": "2026-11-20", "currency": "AED",
                         "lines": [{ "description": "T-shirt", "item_type": "G", "hs_code": "61091000", "quantity": "2",
                                     "unit_code": "H87", "unit_price": "50", "tax_category": "S" }] }),
            ),
        )
        .await;
    let simplified =
        owner.ok("POST", &format!("{base}/invoices/{}/issue", simplified["id"].as_str().unwrap()), None).await;
    assert_eq!(simplified["b2c"], true);
    documents.push((simplified, "Simplified tax invoice to a consumer (not an e-invoice, so no XML)"));

    let first_id = first["id"].as_str().unwrap().to_string();
    let cn = owner.ok("POST", &format!("{base}/invoices/{first_id}/credit-note"), None).await;
    let mut input = cn.clone();
    input["issue_date"] = json!("2026-11-25");
    input["lines"] = json!([line("Laptop", "G", Some("847130"), "1", "4000", "S")]);
    input["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    owner.ok("PUT", &format!("{base}/invoices/{}", cn["id"].as_str().unwrap()), Some(input)).await;
    let cn = owner.ok("POST", &format!("{base}/invoices/{}/issue", cn["id"].as_str().unwrap()), None).await;
    documents.push((cn, "Tax credit note on the first invoice (one laptop returned)"));
    let dn = owner.ok("POST", &format!("{base}/invoices/{first_id}/debit-note"), None).await;
    let mut input = dn.clone();
    input["issue_date"] = json!("2026-12-03");
    input["lines"] = json!([line("Installation (additional hours)", "S", None, "2", "250", "S")]);
    input["debit_note"]["reason_code"] = json!("DL8.61.1.C");
    input["debit_note"]["reason"] = json!("Two more hours on site");
    owner.ok("PUT", &format!("{base}/invoices/{}", dn["id"].as_str().unwrap()), Some(input)).await;
    let dn = owner.ok("POST", &format!("{base}/invoices/{}/issue", dn["id"].as_str().unwrap()), None).await;
    documents.push((dn, "Debit note (additional tax invoice) on the first invoice"));
    owner
        .ok(
            "POST",
            &format!("{base}/invoices/{first_id}/payments"),
            Some(json!({ "date": "2026-12-10", "amount": "4725", "method": "30" })),
        )
        .await;

    // --- Q4 purchases (test case 1: items 3, 10, 11, 13, 14), booked by the accountant ------------------
    let expense = |date: &str,
                   supplier: &str,
                   trn: Option<&str>,
                   doc: &str,
                   desc: &str,
                   category: &str,
                   amounts: (&str, &str),
                   treatment: &str,
                   extra: Value| {
        let mut e = json!({ "date": date, "supplier_name": supplier, "supplier_trn": trn, "supplier_country": "AE",
                            "document_number": doc, "description": desc, "category": category, "currency": "AED",
                            "net_amount": amounts.0, "vat_amount": amounts.1, "treatment": treatment, "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        e
    };
    let dewa = "Dubai Electricity & Water Authority";
    let (dewa_trn, aff_trn) = (Some("100111222333003"), Some("100600700800003"));
    let mut booked = Vec::new();
    for e in [
        expense(
            "2026-10-03",
            dewa,
            dewa_trn,
            "DEWA-7781",
            "Electricity October",
            "utilities",
            ("1000", "50"),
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
            ("100", "5"),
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
            ("20000", "1000"),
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
            ("2500", "0"),
            "zero",
            json!({}),
        ),
        expense(
            "2026-11-05",
            "Atlantis The Palm",
            Some("100400500600003"),
            "ATL-3321",
            "Client dinner",
            "entertainment",
            ("800", "40"),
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
            ("1200", "0"),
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
            ("150", "0"),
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
            ("3000", "150"),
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
            ("200", "10"),
            "standard",
            json!({ "credit_note": true, "original_document": "DEWA-7781" }),
        ),
        expense(
            "2026-12-08",
            "Al Futtaim Facilities",
            aff_trn,
            "AFF-5521-D1",
            "Extra maintenance hours",
            "office",
            ("500", "25"),
            "standard",
            json!({ "recoverable_percent": "60", "debit_note": true, "original_document": "AFF-5521" }),
        ),
    ] {
        booked.push(acc.ok("POST", &format!("{base}/expenses"), Some(e)).await);
    }

    // --- An amendment in an open period: who, when, before and after (checklist "Data Security") ------
    let dewa_oct = booked[0].clone();
    let dewa_id = dewa_oct["id"].as_str().unwrap().to_string();
    let mut fixed = dewa_oct.clone();
    fixed["description"] = json!("Electricity October (meter 2 included)");
    fixed["net_amount"] = json!("1100");
    fixed["vat_amount"] = json!("55");
    admin.ok("PUT", &format!("{base}/expenses/{dewa_id}"), Some(fixed)).await;
    pack.json(
        "amendments/expense-history.json",
        &owner.ok("GET", &format!("{base}/history/expenses/{dewa_id}"), None).await,
        "A2 Data Security Controls",
        "History of an expense amended in an open period: the person, the date and time, and the previous and the new value of each field",
    );

    // --- A wrong journal corrected by an adjusting entry (checklist "Data Security") --------------------
    let l = format!("{base}/ledger");
    let wrong =
        acc.ok("POST", &format!("{l}/journals"), Some(journal("2026-11-30", "Accrued rent November", "6900"))).await;
    acc.ok(
        "POST",
        &format!("{l}/journals/{}/reverse", wrong["id"].as_str().unwrap()),
        Some(json!({ "date": "2026-11-30" })),
    )
    .await;
    acc.ok("POST", &format!("{l}/journals"), Some(journal("2026-11-30", "Accrued rent November (corrected)", "6100")))
        .await;
    pack.json(
        "amendments/journals.json",
        &viewer.ok("GET", &format!("{l}/journals"), None).await,
        "A2 Data Security Controls",
        "A journal posted to the wrong account (6900), its reversal (`reverses` names it) and the corrected journal (6100); journals cannot be edited or deleted",
    );

    // --- Input validation (checklist "Data Capture") ---------------------------------------------------
    let mut capture = Log { base: base.clone(), rows: vec![] };
    let mut bad = expense_body("2026-12-01", "DEWA-8001", "12a", "five");
    capture.refused(&mut acc, "Accountant", "Non-numeric amounts", "POST", "/expenses", Some(bad.clone())).await;
    bad["net_amount"] = json!("100");
    bad["vat_amount"] = json!("5");
    bad["date"] = json!("2026-02-30");
    capture.refused(&mut acc, "Accountant", "An impossible date", "POST", "/expenses", Some(bad)).await;
    capture
        .refused(
            &mut acc,
            "Accountant",
            "A customer with an invalid TRN",
            "POST",
            "/customers",
            Some(json!({ "kind": "business", "name": "Bad TRN LLC", "legal_name": "Bad TRN LLC", "trn": "12345",
                         "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    capture.refused(&mut acc, "Accountant", "An expense with no fields", "POST", "/expenses", Some(json!({}))).await;
    capture
        .refused(
            &mut acc,
            "Accountant",
            "An invoice without customer or lines",
            "POST",
            "/invoices",
            Some(json!({ "kind": "invoice", "issue_date": "2026-12-01", "currency": "AED", "lines": [] })),
        )
        .await;
    capture
        .refused(
            &mut owner,
            "Owner",
            "Issue the same invoice twice",
            "POST",
            &format!("/invoices/{first_id}/issue"),
            None,
        )
        .await;
    capture
        .refused(
            &mut acc,
            "Accountant",
            "A document that is both a credit and a debit note",
            "POST",
            "/expenses",
            Some(expense(
                "2026-12-09",
                dewa,
                dewa_trn,
                "X-1",
                "x",
                "utilities",
                ("1", "0.05"),
                "standard",
                json!({ "credit_note": true, "debit_note": true }),
            )),
        )
        .await;
    capture
        .refused(
            &mut acc,
            "Accountant",
            "Record a purchase again (same supplier TRN and document number AFF-5521)",
            "POST",
            "/expenses",
            Some(booked[7].clone()),
        )
        .await;
    // The override a supplier that restarts its numbering needs: an explicit confirmation, then removed again.
    let mut confirmed = booked[7].clone();
    confirmed["allow_duplicate"] = json!(true);
    let dup = acc.ok("POST", &format!("{base}/expenses"), Some(confirmed)).await;
    capture.note(
        "Accountant",
        "The same purchase, confirmed as a different document (`allow_duplicate`)",
        "POST …/expenses",
        "Accepted only with the confirmation the web app asks for (the copy is then deleted)",
    );
    acc.ok("DELETE", &format!("{base}/expenses/{}", dup["id"].as_str().unwrap()), None).await;
    let invoices = viewer.ok("GET", &format!("{base}/invoices"), None).await;
    let mut numbers: Vec<&str> = invoices.as_array().unwrap().iter().filter_map(|i| i["number"].as_str()).collect();
    numbers.sort();
    capture.note(
        "System",
        "Sales document numbers",
        "GET …/invoices",
        &format!("Assigned by the system in sequence when issued, never typed: {}", numbers.join(", ")),
    );
    pack.file(
        "input-validation.md",
        &capture.markdown(
            "Data capture: invalid, incomplete and duplicate data",
            "Each request below was sent through the API the web app uses. The web app shows the same field errors next to the fields.",
        ),
        "A2 Data Capture",
        "Invalid, incomplete and duplicate input refused (a duplicate purchase only with an explicit confirmation)",
    );

    // --- Excise (test cases 7, 10, 11) ------------------------------------------------------------------
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01", "activities": ["importer"] });
    owner.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let main = owner.ok("GET", &format!("{base}/stock/locations"), None).await["locations"][0]["id"].clone();
    let energy = owner
        .ok("POST", &format!("{base}/items"),
            Some(json!({ "name": "Volt Energy 250 ml", "sku": "VOLT", "item_type": "G", "unit_code": "H87", "price": "10",
                         "hs_code": "220299", "track_stock": true, "excise": { "category": "energy", "retail_price": "10" } })))
        .await["id"]
        .clone();
    // The import is billed by the supplier and cleared through customs: the receipt names the purchase.
    let bill = acc
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(expense(
                "2026-10-02",
                "Red Peak Beverages GmbH",
                None,
                "RPB-2026-41",
                "Volt Energy 250 ml x 100",
                "cost_of_sales",
                ("400", "45"),
                "import_goods",
                json!({ "import_value": "900", "supplier_country": "AT", "permit_no": "IMP-2026-778" }),
            )),
        )
        .await;
    acc.ok(
        "POST",
        &format!("{base}/items/{}/movements", energy.as_str().unwrap()),
        Some(json!({ "kind": "receipt", "date": "2026-10-02", "quantity": "100", "unit_cost": "4", "excise": "import",
                     "permit_no": "IMP-2026-778", "location_id": main, "expense_id": bill["id"] })),
    )
    .await;
    let mut drinks = invoice(
        &oasis,
        "2026-10-25",
        "00000000",
        "AED",
        json!([{ "description": "Volt Energy 250 ml", "item_type": "G", "hs_code": "220299", "quantity": "20",
                 "unit_code": "H87", "unit_price": "10", "tax_category": "S", "item_id": energy }]),
    );
    drinks["location_id"] = main;
    let drinks = issue(&mut owner, drinks).await;
    documents.push((drinks, "Tax invoice for excise goods (duty paid)"));

    // --- The Q4 VAT return, prepared and approved (test cases 1, 2, 3) ---------------------------------
    let q4 = format!("{base}/filings/vat/2026-10-01");
    acc.ok("POST", &format!("{q4}/request-review"), None).await;
    for item in fiscenvo::filings::VAT_CHECKLIST {
        acc.ok(
            "POST",
            &format!("{q4}/confirm"),
            Some(json!({ "item": item, "confirmed": true, "note": "Checked against source documents" })),
        )
        .await;
    }
    admin.ok("POST", &format!("{q4}/approve"), None).await;
    let filing = viewer.ok("GET", &q4, None).await;
    assert_eq!(filing["status"], "approved");
    for (id, value, vat) in [("6", "20900.00", "1045.00"), ("10", "21267.25", "1063.36")] {
        let row = filing["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == id).unwrap();
        assert_eq!((&row["amount"], &row["vat"]), (&json!(value), &json!(vat)));
    }
    // The boxes docs/fta/test-cases.md quotes for test case 1.
    let get = |b: &str| {
        let row = filing["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == b).unwrap();
        let n = |k: &str| row[k].as_str().map(|x| x.parse::<rust_decimal::Decimal>().unwrap().normalize().to_string());
        (n("amount"), n("vat"))
    };
    for (b, amount, vat) in [
        ("1b", "6500", "325"),
        ("3", "367.25", "18.36"),
        ("6", "20900", "1045"),
        ("9", "4400", "150"),
        ("10", "21267.25", "1063.36"),
    ] {
        assert_eq!(get(b), (Some(amount.to_string()), Some(vat.to_string())), "box {b}");
    }
    let rest = (get("4").0, get("5").0, get("14").1);
    assert_eq!(rest, (Some("9922.5".into()), Some("60000".into()), Some("175".into())), "boxes 4, 5 and 14");
    pack.json(
        "vat-return/2026Q4-approved.json",
        &filing,
        "A6-1, A6-2",
        "The Q4 2026 VAT return as approved: VAT 201 boxes, data checks, checklist (who confirmed, when), approval (who, when)",
    );
    let mut checks = Vec::new();
    for format in ["json", "csv", "xlsx", "xml"] {
        let bytes = download(&acc, "GET", &format!("{q4}/export?format={format}"), None).await;
        pack.file(
            &format!("vat-return/2026Q4-export.{format}"),
            &bytes,
            "A6-2, A6-3, A6-4",
            "The sealed VAT return file the user downloads (EmaraTax VAT 201 box order), produced without help",
        );
        let file = format!(
            "data:application/octet-stream;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        );
        let mut edited = bytes.clone();
        let at = edited.windows(3).position(|w| w == b".00").expect("a figure") - 1;
        edited[at] = if edited[at] == b'9' { b'8' } else { b'9' };
        let edited = format!(
            "data:application/octet-stream;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&edited)
        );
        let check = format!("{base}/filings/check-file");
        checks.push(json!({ "file": format!("2026Q4-export.{format}"),
            "as_exported": acc.ok("POST", &check, Some(json!({ "file": file }))).await["status"],
            "one_figure_edited": acc.ok("POST", &check, Some(json!({ "file": edited }))).await["status"] }));
    }
    // The EmaraTax offline template (the blank one EmaraTax gives to download), filled from the approved return: every
    // box's input cells hold its approved figures (box 1's relief positive, as the template subtracts it).
    let blank = include_bytes!("fixtures/emaratax/vat201-template.xlsx");
    let file =
        format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(blank));
    let filled = download(&acc, "POST", &format!("{q4}/emaratax-template"), Some(json!({ "file": file }))).await;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(filled.clone())).unwrap();
    let mut sheet = String::new();
    std::io::Read::read_to_string(&mut zip.by_name("xl/worksheets/sheet1.xml").unwrap(), &mut sheet).unwrap();
    let doc = roxmltree::Document::parse(&sheet).unwrap();
    let cell = |r: String| -> String {
        let c = doc.descendants().find(|n| n.has_tag_name("c") && n.attribute("r") == Some(r.as_str()));
        c.and_then(|c| c.children().find(|v| v.has_tag_name("v"))).and_then(|v| v.text()).unwrap_or("").into()
    };
    let rows =
        [("1a", 13), ("1b", 15), ("1c", 17), ("1d", 19), ("1e", 21), ("1f", 23), ("1g", 25), ("3", 29), ("4", 31)];
    let rows = rows.into_iter().chain([("5", 33), ("7", 37), ("9", 45), ("10", 47)]);
    for (id, row) in rows {
        let b = filing["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == id).unwrap();
        assert_eq!(cell(format!("H{row}")), b["amount"].as_str().unwrap(), "box {id}");
        if let Some(vat) = b["vat"].as_str() {
            assert_eq!(cell(format!("K{row}")), vat, "box {id}");
        }
    }
    pack.file(
        "vat-return/2026Q4-emaratax-template.xlsx",
        &filled,
        "A6-2, A6-3",
        "EmaraTax's offline VAT 201 template filled from the approved return: every box's input cells and the refund and profit margin scheme answers; the rest of the workbook as EmaraTax made it",
    );
    pack.json(
        "vat-return/2026Q4-file-check.json",
        &json!(checks),
        "A6-2, A2 Output Controls",
        "Tax → Check a VAT return file on each export as downloaded (unchanged) and with one figure edited (changed)",
    );

    // --- FTA Audit Files (test cases 6-11) --------------------------------------------------------------
    let faf = acc.ok("GET", &format!("{base}/faf?from=2026-10-01&to=2026-12-31"), None).await;
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
    pack.file(
        &format!("faf/{}", faf["name"].as_str().unwrap()),
        faf["content"].as_str().unwrap().as_bytes(),
        "A6-6, A6-8, A6-9",
        "VAT FAF for Q4 2026, generated by the accountant (Appendix 5 format)",
    );
    pack.json("faf/vat-faf-summary.json", &faf["summary"], "A6-8, A6-9, A2 Output Controls",
        "Validation summary of that file: reconciled with the VAT return and the trial balance, file read back against Appendix 5");
    let excise = acc.ok("GET", &format!("{base}/faf/excise?from=2026-10-01&to=2026-12-31"), None).await;
    pack.file(
        &format!("faf/{}", excise["name"].as_str().unwrap()),
        excise["content"].as_str().unwrap().as_bytes(),
        "A6-7, A6-10, A6-11",
        "Excise Tax FAF for Q4 2026 (Appendix 6 format: company, purchases, supplies, general ledger, stock file)",
    );
    pack.json(
        "faf/excise-faf-summary.json",
        &excise["summary"],
        "A6-10, A6-11",
        "Validation summary of the Excise FAF",
    );
    // A sale that cannot be written in Decimal[14,2]: the check names the line and the field.
    issue(
        &mut owner,
        invoice(&oasis, "2027-01-15", "00000000", "AED", json!([line("Tower", "S", None, "2000", "1000000000", "S")])),
    )
    .await;
    let broken = acc.ok("GET", &format!("{base}/faf/check?from=2027-01-01&to=2027-01-31"), None).await;
    assert_eq!(broken["ok"], false, "{broken}");
    pack.json(
        "faf/faf-check-not-correct.json",
        &broken,
        "A2 Output Controls",
        "FAF check for January 2027, where a sale of AED 2 trillion does not fit the FTA format: `ok: false` and the line, field and error",
    );

    // --- Invoices: PDF and PINT AE XML (test cases 12, 13) ---------------------------------------------
    for (doc, what) in &documents {
        let (id, number) = (doc["id"].as_str().unwrap(), doc["number"].as_str().unwrap());
        let pdf = download(&viewer, "GET", &format!("{base}/invoices/{id}/pdf"), None).await;
        assert!(pdf.starts_with(b"%PDF"));
        pack.file(&format!("invoices/{number}.pdf"), &pdf, "A6-12, A6-13", &format!("{number}: {what}"));
        if doc["b2c"] != true {
            let xml = download(&viewer, "GET", &format!("{base}/invoices/{id}/xml"), None).await;
            pack.file(&format!("invoices/{number}.xml"), &xml, "A6-12, A6-13", &format!("{number}: PINT AE e-invoice"));
        }
    }

    // --- The e-invoice record (MD 243/2025 Art. 11 as replaced by MD 197/2026) -----------------------------------
    // The first invoice handed to a provider (a local stand-in for an ASP's bridge): the XML it received, kept byte
    // for byte with its SHA-256, and the provider's answers about delivery and reporting.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let asp = format!("http://{}", listener.local_addr().unwrap());
    let answer =
        json!({ "id": "ASP-1", "status": "accepted", "exchange_status": "accepted", "reporting_status": "reported" });
    let (submitted, checked) = (json!({ "id": "ASP-1", "status": "submitted" }), answer);
    let stand_in = Router::new()
        .route("/documents", axum::routing::post(move || async move { axum::Json(submitted) }))
        .route("/documents/{id}", axum::routing::get(move || async move { axum::Json(checked) }));
    tokio::spawn(async move { axum::serve(listener, stand_in).await.unwrap() });
    owner
        .ok(
            "PUT",
            &format!("{base}/einvoicing"),
            Some(json!({ "provider": "http", "endpoint_url": asp, "api_key": "k" })),
        )
        .await;
    let (id, number) = (first["id"].as_str().unwrap(), first["number"].as_str().unwrap());
    owner.ok("POST", &format!("{base}/invoices/{id}/submit"), None).await;
    owner.ok("POST", &format!("{base}/invoices/{id}/refresh"), None).await;
    let record = viewer.ok("GET", &format!("{base}/invoices/{id}/einvoice"), None).await;
    let sent = download(&viewer, "GET", &format!("{base}/invoices/{id}/xml"), None).await;
    assert_eq!(record[0]["sha256"].as_str(), Some(crypto::hex(&crypto::sha256(&sent)).as_str()), "{record}");
    pack.json(
        &format!("invoices/{number}-einvoice-record.json"),
        &record,
        "A6-12, A6-13",
        &format!("{number}: the e-invoice as handed to the provider (SHA-256 of `{number}.xml`) and its delivery and reporting answers"),
    );

    // --- Reports, audit trail, users, build ----------------------------------------------------------
    pack.json(
        "ledger/trial-balance-2026-12-31.json",
        &viewer.ok("GET", &format!("{l}/reports/trial-balance?as_of=2026-12-31"), None).await,
        "A2 Principles (reporting)",
        "Trial balance at 31 December 2026, which the FAF general ledger reconciles with",
    );
    pack.json(
        "company.json",
        &viewer.ok("GET", &base, None).await,
        "A6-6",
        "Company profile: names in English and Arabic, TRN, tax agency (TAN) and tax agent (TAAN)",
    );
    pack.json(
        "users-and-roles.json",
        &owner.ok("GET", &format!("{base}/members"), None).await,
        "A2 System Access",
        "Four users of the company, each with a role: owner, admin, accountant, viewer",
    );

    // --- Backup and restore (checklist "Backup Controls") ---------------------------------------------
    let backup = download(&owner, "POST", &format!("{base}/export"), Some(json!({ "password": PW }))).await;
    pack.file(
        "backup/fiscenvo-backup.json",
        &backup,
        "A2 Backup Controls",
        "Full backup of the company (owner, password confirmed)",
    );
    let restored = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let backup: Value = serde_json::from_slice(&backup).unwrap();
    let import = format!("/api/companies/{restored}/import/backup");
    let dry = owner.ok("POST", &import, Some(json!({ "backup": backup, "dry_run": true }))).await;
    let done = owner.ok("POST", &import, Some(json!({ "backup": backup, "dry_run": false }))).await;
    let count = async |b: &mut Browser, c: &str, what: &str| {
        b.ok("GET", &format!("/api/companies/{c}/{what}"), None).await.as_array().unwrap().len()
    };
    let compare = json!({
        "dry_run": dry, "import": done,
        "invoices": { "original": count(&mut owner, &cid, "invoices").await, "restored": count(&mut owner, &restored, "invoices").await },
        "expenses": { "original": count(&mut owner, &cid, "expenses").await, "restored": count(&mut owner, &restored, "expenses").await },
        "customers": { "original": count(&mut owner, &cid, "customers").await, "restored": count(&mut owner, &restored, "customers").await },
    });
    pack.json(
        "backup/restore-report.json",
        &compare,
        "A2 Backup Controls",
        "The backup restored into a new, empty company: the check before import, the import report, and record counts before and after",
    );

    // Password history (System Access), last: it changes the viewer's password.
    let change = |from: &str, to: &str| json!({ "current_password": from, "new_password": to });
    viewer.ok("POST", "/api/auth/password", Some(change(PW, "a brand new passphrase"))).await;
    let (status, res) = viewer.call("POST", "/api/auth/password", Some(change("a brand new passphrase", PW))).await;
    assert_eq!(status.as_u16(), 422, "{res}");
    access.note(
        "Viewer",
        "Change the password back to the previous one",
        "POST /api/auth/password",
        &format!("Refused: 422 `{}`", res["fields"]),
    );
    pack.file(
        "access-control.md",
        &access.markdown(
            "System access: roles, second factor and password rules",
            "Each user signs in with their own account (password and a second factor). Each request below was refused.",
        ),
        "A2 System Access",
        "Requests refused by role, without a second factor, and by the password rules (length, common passwords, history)",
    );
    pack.json(
        "audit-log.json",
        &owner.ok("GET", &format!("{base}/audit/export?format=json"), None).await,
        "A2 Principles (audit trail)",
        "The company's whole audit trail after all of the above, as Team → Audit trail → Export JSON writes it (sealed): action, person, IP address, time",
    );
    let health = viewer.ok("GET", "/api/health", None).await;
    pack.json(
        "build.json",
        &health["build"],
        "A2 Processing Logic",
        "The build that produced this set (version, commit, official or community)",
    );

    // --- Manifest -------------------------------------------------------------------------------------
    let mut md = format!(
        "# FTA certification evidence: manifest\n\nGenerated by `backend/tests/fta_evidence.rs` with {} on {} (UTC), \
         from a new sample company booked through the API.\n\n\
         - Company: Falcon Trading LLC (فالكون للتجارة ذ.م.م), TRN 100123456700003, quarterly VAT periods.\n\
         - Users: Aisha Al Mansoori (owner), Sara Admin (admin), Omar Accountant (accountant), Lina Auditor (viewer).\n\
         - Q3 2026 (July to September) is filed and locked; Q4 2026 (October to December) is approved.\n\
         - Test cases: `A6-n` is Appendix 6 test case n, `A2 …` an Appendix 2 checklist heading, of the FTA \
           Certification Guidelines for Tax Accounting Software Providers (2017). See docs/fta/test-cases.md.\n\n\
         | File | Test case | What it shows |\n| --- | --- | --- |\n",
        fiscenvo::version::product(),
        time::OffsetDateTime::now_utc().date(),
    );
    for (file, case, what) in &pack.rows {
        md += &format!("| [{file}]({file}) | {case} | {what} |\n");
    }
    std::fs::write(pack.dir.join("manifest.md"), md).unwrap();
}
