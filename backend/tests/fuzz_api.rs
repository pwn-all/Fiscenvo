//! Robustness of the import endpoints against hostile JSON (docs/SECURITY-MODEL.md, "Security tests"): bank
//! statements, payroll registers, marketplace settlements, CRM bundles, Tally exports, supplier e-invoices, bulk
//! e-invoice submission, open items at a cut-over, sanctions lists and the EmaraTax offline template.
//! Seeded mutations replace values with wrong types, extreme numbers, long or malformed text and deep nesting;
//! every answer must be a clean 2xx or 4xx (a handler panic fails the test). The parsers themselves are fuzzed in
//! `src/fuzz.rs`. `SECURITY_ITERATIONS=<n>` raises the per-endpoint count.
mod common;

use axum::http::StatusCode;
use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

/// xorshift64*, as in `src/fuzz.rs`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
}

fn iterations(default: usize) -> usize {
    std::env::var("SECURITY_ITERATIONS").ok().and_then(|v| v.parse::<usize>().ok()).map_or(default, |n| n.max(default))
}

fn hostile(rng: &mut Rng) -> Value {
    let deep = (0..200).fold(json!(1), |v, _| json!([v]));
    let all = [
        json!(null),
        json!(true),
        json!(-1),
        json!(1e308),
        json!(u64::MAX),
        json!(i64::MIN),
        json!("79228162514264337593543950335"),
        json!("-79228162514264337593543950335"),
        json!("0.0000000000000000000000000001"),
        json!(format!("{}1", "0".repeat(100_000))),
        json!("x".repeat(100_000)),
        json!(""),
        json!("9999-12-31"),
        json!("0000-01-01"),
        json!("2026-02-30"),
        json!("2026-13"),
        json!("=cmd|' /C calc'!A0"),
        json!("<script>alert(1)</script>"),
        json!("\u{0}\u{fffe}\u{202e}"),
        json!("../../etc/passwd"),
        json!([]),
        json!({}),
        deep,
    ];
    all[rng.below(all.len())].clone()
}

/// Replaces, removes or multiplies one value somewhere in `v`.
fn mutate(rng: &mut Rng, v: &mut Value) {
    match v {
        Value::Object(m) if !m.is_empty() && rng.below(4) != 0 => {
            let k = m.keys().nth(rng.below(m.len())).unwrap().clone();
            match rng.below(8) {
                0 => {
                    m.remove(&k);
                }
                1 => *m.get_mut(&k).unwrap() = hostile(rng),
                _ => mutate(rng, m.get_mut(&k).unwrap()),
            }
        }
        Value::Array(a) if !a.is_empty() && rng.below(4) != 0 => {
            let i = rng.below(a.len());
            match rng.below(8) {
                0 => {
                    let copy = a[i].clone();
                    a.extend(std::iter::repeat_n(copy, 1 + rng.below(300)));
                }
                1 => a[i] = hostile(rng),
                _ => mutate(rng, &mut a[i]),
            }
        }
        Value::String(s) if rng.below(2) == 0 && !s.is_empty() => {
            let at = s.char_indices().nth(rng.below(s.chars().count())).map_or(0, |(i, _)| i);
            let junk = [
                "\"",
                "<",
                "&",
                "\u{0}",
                ";",
                ",",
                "\n",
                "-",
                ".",
                "9",
                "(",
                "€",
                "<!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]>",
            ];
            s.insert_str(at, junk[rng.below(junk.len())]);
            if rng.below(3) == 0 {
                s.truncate(s.char_indices().nth(rng.below(s.chars().count() + 1)).map_or(s.len(), |(i, _)| i));
            }
        }
        _ => *v = hostile(rng),
    }
}

async fn company(ceo: &mut Browser) -> String {
    let profile = json!({
        "legal_name": "Falcon Fuzz LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

const CSV: &str = "Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
    01/12/2026;\"Salary; December\";R1;;10,000.00;10,000.00\n02/12/2026;DEWA;R2;1,050.00;;8,950.00\n";
const MT940: &str =
    ":20:X\n:25:AE070331234567890123456\n:60F:C261130AED1000,00\n:61:2612011201C1050,00NTRFINV-1//B1\n:86:PAYMENT\n-";
const CAMT: &str = r#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02"><BkToCstmrStmt><Stmt><Acct><Id><IBAN>AE070331234567890123456</IBAN></Id></Acct>
<Ntry><Amt Ccy="AED">1050.00</Amt><CdtDbtInd>CRDT</CdtDbtInd><BookgDt><Dt>2026-12-01</Dt></BookgDt></Ntry></Stmt></BkToCstmrStmt></Document>"#;
const UBL: &str = r#"<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
<cbc:ID>SUP-1</cbc:ID><cbc:IssueDate>2026-11-20</cbc:IssueDate><cac:AccountingSupplierParty><cac:Party><cac:PartyLegalEntity><cbc:RegistrationName>Cloud FZ LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingSupplierParty>
<cac:TaxTotal><cbc:TaxAmount currencyID="AED">5</cbc:TaxAmount></cac:TaxTotal><cac:LegalMonetaryTotal><cbc:PayableAmount currencyID="AED">105</cbc:PayableAmount></cac:LegalMonetaryTotal>
<cac:InvoiceLine><cbc:InvoicedQuantity>1</cbc:InvoicedQuantity><cbc:LineExtensionAmount currencyID="AED">100</cbc:LineExtensionAmount><cac:Item><cbc:Name>Hosting</cbc:Name></cac:Item></cac:InvoiceLine></Invoice>"#;
/// Two lines of 10^13 at a rate of 10^13% and one at 5%, without the VAT breakdown: sharing the VAT out over them once
/// overflowed (a panic answering the upload).
const HOSTILE_UBL: &str = r#"<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
<cbc:ID>SUP-2</cbc:ID><cbc:IssueDate>2026-11-20</cbc:IssueDate><cac:AccountingSupplierParty><cac:Party><cac:PartyLegalEntity><cbc:RegistrationName>Cloud FZ LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingSupplierParty>
<cac:InvoiceLine><cbc:LineExtensionAmount currencyID="AED">10000000000000</cbc:LineExtensionAmount><cac:Item><cbc:Name>A</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>10000000000000</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine>
<cac:InvoiceLine><cbc:LineExtensionAmount currencyID="AED">10000000000000</cbc:LineExtensionAmount><cac:Item><cbc:Name>B</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>10000000000000</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine>
<cac:InvoiceLine><cbc:LineExtensionAmount currencyID="AED">10000000000000</cbc:LineExtensionAmount><cac:Item><cbc:Name>C</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine></Invoice>"#;
const TALLY: &str = r#"<ENVELOPE><BODY><IMPORTDATA><REQUESTDATA><TALLYMESSAGE><LEDGER NAME="Oasis"><PARENT>Sundry Debtors</PARENT><OPENINGBALANCE>-1500.00</OPENINGBALANCE></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Sales"><DATE>20260515</DATE><VOUCHERNUMBER>S-1</VOUCHERNUMBER><PARTYLEDGERNAME>Oasis</PARTYLEDGERNAME>
<ALLLEDGERENTRIES.LIST><LEDGERNAME>Oasis</LEDGERNAME><AMOUNT>-105.00</AMOUNT></ALLLEDGERENTRIES.LIST><ALLLEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>100.00</AMOUNT></ALLLEDGERENTRIES.LIST>
<ALLINVENTORYENTRIES.LIST><STOCKITEMNAME>W</STOCKITEMNAME><ACTUALQTY>8 Nos</ACTUALQTY><AMOUNT>100.00</AMOUNT></ALLINVENTORYENTRIES.LIST></VOUCHER></TALLYMESSAGE></REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>"#;

fn purchase_rows() -> Value {
    let row = |n: &str, net: &str, vat: &str, treatment: &str| {
        json!({ "date": "2026-11-20", "supplier_name": "Gulf Supplies", "supplier_trn": "100222333444003", "document_number": n,
                "description": format!("{treatment} line"), "category": "office", "currency": "AED", "net_amount": net,
                "vat_amount": vat, "treatment": treatment, "due_date": "2026-12-20" })
    };
    json!([
        row("GS-1", "1000", "50", "standard"),
        row("GS-1", "500", "0", "exempt"),
        row("GS-2", "10", "0.5", "standard"),
        { "date": "2026-11-20", "supply_date": "2026-10-31", "supplier_name": "Muscat Juices", "supplier_country": "OM",
          "document_number": "IMP-31", "description": "Lime juice", "currency": "AED", "category": "cost_of_sales",
          "net_amount": "400", "import_value": "900", "vat_amount": "45", "treatment": "import_goods",
          "customs": "reverse_charge", "permit_no": "DXB1031" }
    ])
}

#[tokio::test]
async fn fuzz_api_imports() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // At thousands of iterations per target the run can take over an hour: the session must outlive it.
    let mut cfg = test_config(url);
    (cfg.session_ttl_secs, cfg.session_idle_secs) = (86_400, 86_400);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("fuzz-{run}@falcon.ae"), PW).await;
    let cid = company(&mut ceo).await;
    let base = format!("/api/companies/{cid}");
    let account = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let tally = ceo
        .ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "tally", "cutover": "2026-06-30" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let row = json!({ "name": "Ravi", "person_id": "0012345", "emirates_id": "784-1990-1234567-1", "iban": "AE070331234567890123456",
        "nationality": "IN", "joining_date": "2025-01-01", "routing_code": "803320101", "basic": "8000", "housing": "2000",
        "transport": "500", "overtime": "0", "deductions": "100", "net": "10400", "leave_days": 2, "start": "2026-11-01",
        "end": "2026-11-30", "monthly_gross": "10500" });
    let bundle = json!({
        "accounts": [{ "id": "A1", "name": "Oasis <b>Retail</b>", "trn": "100111222333003", "phone": "050 123 4567", "country": "UAE" }],
        "contacts": [{ "id": "C1", "first_name": "Aisha", "account": "A1", "email": "x@y.ae" }],
        "deals": [{ "id": "D1", "title": "Renewal", "account": "A1", "amount": "12,500.50", "stage": "Closed Won", "close_date": "2026-12-31" }],
        "notes": [{ "id": "N1", "kind": "call", "body": "<p>Called &amp; agreed</p>", "date": "2026-11-02", "deal": "D1" }],
        "tasks": [{ "id": "T1", "subject": "Follow up", "date": "2026-12-05", "contact": "C1" }],
        "stages": [{ "id": "S1", "name": "Closed Won", "kind": "won" }]
    });
    let rows = json!([{ "date": "2026-11-01", "order": "N-1", "kind": "sale", "amount": "105.00" },
        { "date": "2026-11-03", "kind": "fee", "amount": "-10.00" }, { "date": "2026-11-03", "kind": "fee_vat", "amount": "-0.50" }]);
    let mapping = json!({ "header_row": 0, "date": 0, "description": [1], "debit": 3, "credit": 4, "balance": 5, "date_format": "dmy" });
    // The VAT return's boxes 2, 6 and 7 (a retailer in the tourist refund scheme) and the holiday calendar.
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                           "tourist_refund_scheme": true });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    // An approved VAT return, whose EmaraTax offline template is filled (B098).
    let q3 = format!("{base}/filings/vat/2026-07-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q3}/confirm"), Some(json!({ "item": item, "confirmed": true }))).await;
    }
    ceo.ok("POST", &format!("{q3}/approve"), None).await;
    let template = include_bytes!("fixtures/emaratax/vat201-template.xlsx");
    let template =
        format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(template));
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    // An issued invoice for bulk e-invoice submission (the sandbox provider: nothing leaves).
    let buyer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let buyer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await["id"].as_str().unwrap().to_string();
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
        "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(json!({ "provider": "sandbox" }))).await;
    // Open items at a cut-over with its opening journal (docs/MIGRATION.md), previewed.
    let opening = json!({ "date": "2026-06-30", "memo": "Opening", "lines": [{ "account": "1100", "debit": "1367.25" }, { "account": "3000", "credit": "1367.25" }] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(opening)).await;
    let open_rows = json!([
        { "number": "OB-1", "date": "2026-05-01", "due_date": "2026-06-01", "contact": "Oasis", "trn": "100765432100003", "total": "1200", "open": "1000" },
        { "number": "OB-2", "date": "2026-06-30", "contact": "Nile", "currency": "USD", "rate": "3.6725", "open": "100", "credit": false }
    ]);
    // An order with plenty to bill, line by line (B089).
    let po = json!({ "supplier": { "name": "Gulf Paper", "trn": "100222333444003" }, "issue_date": "2026-11-01", "currency": "AED",
        "lines": [{ "description": "Paper", "quantity": "1000000", "unit_code": "C62", "unit_price": "1", "tax_category": "S" }] });
    let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(po)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/purchase-orders/{po}/mark-sent"), None).await;
    // A tracking dimension (B115) whose values a journal line shares 60/40.
    let branch = json!({ "name": "Branch", "values": [{ "name": "Deira" }, { "name": "Marina" }] });
    let branch = ceo.ok("POST", &format!("{base}/dimensions"), Some(branch)).await;
    let (deira, marina) = (branch["values"][0]["id"].as_str().unwrap(), branch["values"][1]["id"].as_str().unwrap());
    let targets: Vec<(&str, String, Value)> = vec![
        (
            "dimension",
            format!("{base}/dimensions"),
            json!({ "name": "Cost centre", "values": [{ "name": "Sales" }, { "name": "Admin" }], "required_on": ["purchases"] }),
        ),
        (
            "journal with dimensions",
            format!("{base}/ledger/journals"),
            json!({ "date": "2026-12-10", "memo": "Rent split", "lines": [
                { "account": "6100", "debit": "1000", "credit": "0", "dims": { deira: "60", marina: "40" } },
                { "account": "2500", "debit": "0", "credit": "1000" }] }),
        ),
        ("scan pages", format!("{base}/documents"), json!({ "filename": "scan.jpg", "pages": [png, png] })),
        (
            "order bill lines",
            format!("{base}/purchase-orders/{po}/bill"),
            json!({ "date": "2026-11-20", "allow_duplicate": true, "lines": [{ "line": 0, "quantity": "2.5", "unit_price": "1.02" }] }),
        ),
        (
            "recurring bill",
            format!("{base}/recurring-bills"),
            json!({ "frequency": "monthly", "interval": 1, "start_date": "2027-01-01", "max_runs": 12, "book": false,
                    "bill": { "supplier_name": "Marina Towers", "description": "Rent", "category": "rent", "currency": "AED",
                              "net_amount": "10000", "vat_amount": "500", "treatment": "standard" } }),
        ),
        (
            "recurring journal",
            format!("{base}/ledger/recurring-journals"),
            json!({ "frequency": "monthly", "start_date": "2027-01-31", "reverse": true, "journal": { "memo": "Accrual",
                    "lines": [{ "account": "6100", "debit": "100", "credit": "0" }, { "account": "2500", "debit": "0", "credit": "100" }] } }),
        ),
        (
            "bank signs",
            format!("{base}/bank/accounts/{account}/preview"),
            json!({"content":"Date,Description,Amount\n01/12/2026,Fee,−100.00 DR\n02/12/2026,Refund,-100 CR\n"}),
        ),
        (
            "bank csv",
            format!("{base}/bank/accounts/{account}/preview"),
            json!({ "content": CSV, "format": "csv", "mapping": mapping }),
        ),
        (
            "provider payout",
            format!("{base}/bank/accounts/{account}/preview"),
            json!({"content":"Date,Description,Reference,Amount\n2026-12-01,Provider payout,B1,-10.01\n2026-12-01,Provider fee,B2,-0.01"}),
        ),
        ("bank mt940", format!("{base}/bank/accounts/{account}/preview"), json!({ "content": MT940 })),
        (
            "bank camt",
            format!("{base}/bank/accounts/{account}/preview"),
            json!({ "content": CAMT, "format": "camt053" }),
        ),
        (
            "bank camt batch",
            format!("{base}/bank/accounts/{account}/preview"),
            json!({ "content": CAMT.replace("</Ntry>", "<NtryDtls><TxDtls/><TxDtls/></NtryDtls></Ntry>"), "format": "camt053" }),
        ),
        (
            "payroll",
            format!("{base}/payroll/import"),
            json!({ "month": "2026-11", "dry_run": true, "create_unknown": true, "rows": [row] }),
        ),
        (
            "marketplace",
            format!("{base}/marketplaces/preview"),
            json!({ "marketplace": "noon", "rows": rows,
            "payouts": [{ "date": "2026-11-30", "amount": "94.50" }], "fee_invoice": "F-1" }),
        ),
        (
            "crm",
            format!("{base}/crm/import"),
            json!({ "source": "hubspot", "namespace":"example", "bundle": bundle, "dry_run": true }),
        ),
        ("emaratax template", format!("{q3}/emaratax-template"), json!({ "file": template })),
        ("tally", format!("{base}/migrate/{tally}/tally"), json!({ "xml": TALLY })),
        ("inbound", format!("{base}/inbound"), json!({ "xml": UBL, "filename": "a.xml" })),
        ("inbound hostile rates", format!("{base}/inbound"), json!({ "xml": HOSTILE_UBL, "filename": "h.xml" })),
        // A bill exported a row per line (grouped into one purchase with lines) and a one-line purchase.
        ("purchases", format!("{base}/import/expenses"), json!({ "dry_run": true, "rows": purchase_rows() })),
        ("einvoice bulk", format!("{base}/einvoices/submit"), json!({ "ids": [inv] })),
        (
            "external credit note",
            format!("{base}/invoices"),
            json!({ "kind": "credit_note", "customer_id": buyer, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                "credit_note": { "original_number": "EXT-103", "original_issue_date": "2026-11-20", "previous_aed": "800",
                                "reason_code": "DL8.61.1.C", "event_date": "2026-11-30" },
                "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] }),
        ),
        // Discounts and charges on the whole document, attachments and the issue date's reason (E-INVOICING.md).
        (
            "invoice adjustments",
            format!("{base}/invoices"),
            json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }],
                "adjustments": [{ "percent": "5", "reason": "Discount", "tax_category": "S" },
                                { "charge": true, "amount": "10", "reason_code": "ABK", "tax_category": "O", "on_behalf": true }],
                "embed_pdf": true, "issue_date_reason": "Issued on paper" }),
        ),
        (
            "opening items",
            format!("{base}/opening-items/preview"),
            json!({ "cutover": "2026-06-30", "kind": "invoices", "vat": "included", "rows": open_rows }),
        ),
        (
            "sanctions list",
            format!("{base}/screening/lists"),
            json!({ "version": format!("fuzz-{run}"), "filename": "un.xml",
                "file": "PENPTlNPTElEQVRFRF9MSVNUPjxJTkRJVklEVUFMPjxGSVJTVF9OQU1FPk11aGFtbWFkPC9GSVJTVF9OQU1FPjxTRUNPTkRfTkFNRT5BbC1YPC9TRUNPTkRfTkFNRT48L0lORElWSURVQUw+PC9DT05TT0xJREFURURfTElTVD4=" }),
        ),
    ];
    // A tagged counterparty: the transfer pricing values recorded in the CT return are keyed by its id.
    let parties = json!({ "parties": [{ "name": "Falcon India", "country": "IN", "related_party": true, "basis": "ownership" }] });
    let party = ceo.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await["related_parties"][0]
        ["id"]
        .as_str()
        .unwrap()
        .to_string();
    let project = json!({"name":"Battery materials","billing":"non_billable",
        "rd":{"council_ref":"ERDC-2026-42","approved_on":"2026-01-01"}});
    let project = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].clone();
    let puts: Vec<(&str, String, Value)> = vec![
        (
            "ct return inputs",
            format!("{base}/filings/ct/2026-01-01"),
            json!({ "adjustments": { "exempt_income_costs": "1000" }, "ct": {
                "rd": { "staff": "3", "projects": [{"project_id":project, "cost_contribution":"1000000",
                    "arrangement_ref":"CCA-9", "arrangement_staff":"3"}] },
                "foreign_tax": [{ "country": "GB", "income": "100000", "tax_paid": "20000", "evidence": "Certificate" }],
                "ip_assets": [{ "name": "Patent", "overall_income": "1000", "qualifying_expenditure": "70", "overall_expenditure": "100", "records_kept": true }],
                "audited": true, "audit_opinion": "unmodified", "auditor": "Gulf Audit", "qfzp_opex": "10", "qfzp_capex": "5",
                "qfzp_conditions": { "adequate_assets": true, "substance": false } } }),
        ),
        (
            "transfer pricing values",
            format!("{base}/filings/ct/2026-01-01/classification"),
            json!({ "tp_values": { format!("{party}:services"): { "method": "other", "method_other": "Benchmark", "market_income": "12.50",
                    "market_expenditure": "3", "evidence": "Study", "downward_approved": true }, format!("{party}:connected"): null } }),
        ),
        (
            "vat return entries",
            format!("{base}/filings/vat/2026-04-01"),
            json!({ "adjustments": { "1b": "-10" }, "prefilled": { "2": { "amount": "-2000", "vat": "-100" },
                "6": { "amount": "20000", "vat": "1000" } }, "box7": { "amount": "1000", "vat": "50", "reference": "101-1", "note": "Customs" },
                "corrections": [{ "period": "2026-01-01", "box": "1b", "amount": "100", "vat": "5", "note": "x", "found_on": "2026-04-10" }] }),
        ),
        (
            "approval rules",
            format!("{base}/approvals/settings"),
            json!({ "enabled": true, "threshold_aed": "5000", "invoices": { "enabled": true, "threshold_aed": "50000" },
                    "journals": { "enabled": false }, "matching": { "bill_on": "received", "quantity_tolerance_pct": "2.5",
                    "price_tolerance_pct": "1" } }),
        ),
        (
            "holiday",
            format!("{base}/tax-settings/holidays/2027-03-10"),
            json!({ "name": "Eid Al Fitr", "holiday": true }),
        ),
        (
            "e-invoicing profile",
            format!("{base}/einvoicing/profile"),
            json!({ "phase": "auto", "revenue_aed": "50000000.00", "revenue_year_end": "2025-12-31",
                    "evidence": "Audited FS 2025", "voluntary_from": "2026-07-01", "pilot": true,
                    "asp_appointed_on": "2026-10-01", "emaratax_onboarded_on": "2026-10-15", "participant_confirmed": true }),
        ),
    ];
    let n = iterations(60);
    let mut rng = Rng(0x00f0_22a9_1d00_0001);
    let started = std::time::Instant::now();
    let all = targets.iter().map(|t| ("POST", t)).chain(puts.iter().map(|t| ("PUT", t)));
    for (method, (name, path, seed)) in all {
        let (status, body) = ceo.call(method, path, Some(seed.clone())).await;
        assert!(status.is_success(), "{name}: the seed itself is accepted: {status} {body}");
        for i in 0..n {
            let mut v = seed.clone();
            for _ in 0..1 + rng.below(3) {
                mutate(&mut rng, &mut v);
            }
            let (status, res) = ceo.call(method, path, Some(v.clone())).await;
            assert!(
                status.is_success() || status.is_client_error() && status != StatusCode::NOT_FOUND,
                "{name} #{i}: {status} {res}\nrequest: {}",
                v.to_string().chars().take(2000).collect::<String>()
            );
        }
    }
    eprintln!("api imports: {} endpoints x {n} requests in {:.2?}", targets.len() + puts.len(), started.elapsed());
}
