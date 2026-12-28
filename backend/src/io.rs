//! Import and export.
//!
//! * Export: CSV exports for spreadsheets, and the JSON backup of earlier versions (API only; the app
//!   makes the full encrypted backup in `backup/`).
//! * Import: JSON backups of earlier versions, and rows from other apps (Zoho Books, QuickBooks, Xero, any CSV).
//!   CSV files are parsed and mapped in the browser; here every row is validated exactly like a
//!   manual entry and takes only what a person can type there, duplicates are skipped (a purchase whose supplier document is already recorded is
//!   imported only once the user confirms it) and nothing lands in a filed VAT period.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, seal_doc};
use crate::customers::{self, Customer, CustomerData};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, ExpenseData};
use crate::filings::{self, csv_cell};
use crate::invoices::{self, InvoiceDoc};
use crate::purchasing;
use crate::validate::{self as v, Input};
use crate::{AppState, auth, rfc3339};

const MAX_ROWS: usize = 5000;
pub const BACKUP_FORMAT: &str = "fiscenvo/backup";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/export", post(export_backup))
        .route("/api/companies/{cid}/export/{file}", get(export_csv))
        .route("/api/companies/{cid}/import/customers", post(import_customers))
        .route("/api/companies/{cid}/import/expenses", post(import_expenses))
        .route("/api/companies/{cid}/import/backup", post(import_backup))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PasswordIn {
    password: String,
}

pub(crate) fn download(content_type: &str, filename: String, body: impl IntoResponse) -> Response {
    ([(header::CONTENT_TYPE, content_type.to_string()), (header::CONTENT_DISPOSITION, attachment(&filename))], body)
        .into_response()
}

/// `Content-Disposition` for a download named after anything a user typed or imported (RFC 6266): a printable
/// ASCII `filename` without quotes, backslashes or slashes, and the exact name in `filename*` (RFC 8187). A control
/// character would fail the response; a raw non-ASCII byte is read as Latin-1.
pub fn attachment(name: &str) -> String {
    let name: String =
        name.chars().filter(|c| !c.is_control()).map(|c| if matches!(c, '/' | '\\') { '_' } else { c }).collect();
    let ascii: String =
        name.chars().map(|c| if (c.is_ascii_graphic() && c != '"') || c == ' ' { c } else { '_' }).collect();
    let utf8: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{utf8}")
}

async fn export_backup(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<PasswordIn>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    auth::confirm_password(&st, ctx.auth.user_id, &req.password).await?;
    let profile = ctx.profile(&st.db).await?;
    let tax = filings::settings(&st.db, ctx.id).await?;
    let customers = customers::load_all(&st.db, &ctx).await?;
    let invoices: Vec<Value> = invoices::load_all(&st, &ctx)
        .await?
        .into_iter()
        .map(|s| {
            json!({ "id": s.id, "kind": s.kind, "status": s.status, "number": s.number, "doc": s.doc,
                    "imported_cutover": s.imported.map(|d| d.to_string()) })
        })
        .collect();
    let expenses: Vec<Value> = expenses::load_range_all(&st, &ctx, None, None)
        .await?
        .into_iter()
        .map(|e| {
            let mut v = serde_json::to_value(&e.data).expect("serialises");
            v["id"] = json!(e.id);
            v["approval"] = json!(e.approval);
            v["imported_cutover"] = json!(e.imported.map(|d| d.to_string()));
            v
        })
        .collect();
    // Every other encrypted document the modules keep (ledger, items, quotes, bank, payroll, …), by
    // table. Chats stay out: they belong to their author, not to the company. Live connector secrets
    // (bank feed connections, migration OAuth tokens, CRM import connections) stay out too: a backup is
    // a portable file.
    let mut modules = serde_json::Map::new();
    for r in crate::registry::rotated() {
        let Some(table) = r.column.strip_suffix(".data") else { continue };
        if ["customers", "invoices", "expenses", "chats", "bank_feeds", "data_migrations", "crm_imports"]
            .contains(&table)
        {
            continue;
        }
        let mut docs = Vec::new();
        for row in sqlx::query(r.select).bind(ctx.id).fetch_all(&st.db).await? {
            let id: uuid::Uuid = sqlx::Row::get(&row, "id");
            let data: Vec<u8> = sqlx::Row::get(&row, "data");
            let plain = crate::crypto::decrypt(&ctx.dek, format!("{}:{id}", r.aad).as_bytes(), &data)
                .map_err(|_| AppError::internal(format!("cannot decrypt {}:{id}", r.aad)))?;
            let doc = serde_json::from_slice::<Value>(&plain)
                .unwrap_or_else(|_| json!({ "base64": crate::crypto::b64u(&plain) }));
            docs.push(json!({ "id": id, "data": doc }));
        }
        modules.insert(table.to_string(), Value::Array(docs));
    }
    let backup = json!({
        "format": BACKUP_FORMAT, "version": 1,
        "modules": modules,
        "exported_at": rfc3339(OffsetDateTime::now_utc()),
        "generator": crate::version::product(),
        "company": { "profile": profile, "tax_settings": tax.map(|t| json!({
            "vat_period_months": t.vat_months, "vat_first_period_start": t.vat_anchor.to_string(),
            "vat_first_period_end": t.vat_first_end.map(|d| d.to_string()),
            "vat_final_period_end": t.vat_final.map(|d| d.to_string()),
            "vat_changes": t.vat_changes,
            "ct_year_end_month": t.ct_year_end_month, "reminders": t.reminders,
            "ct_first_period_start": t.ct_first.map(|(a,_)| a.to_string()),
            "ct_first_period_end": t.ct_first.map(|(_,b)| b.to_string()),
            "ct_uae_formation": t.ct_uae_formation,
            "ct_transitions": t.ct_transitions,
        })) },
        "customers": customers, "invoices": invoices, "expenses": expenses,
    });
    ctx.audit(&st.db, "data.exported", json!({ "format": "backup" })).await;
    let name = format!("fiscenvo-backup-{}.json", filings::today());
    Ok(download("application/json", name, serde_json::to_string_pretty(&backup).expect("serialises")))
}

pub(crate) fn csv<S: AsRef<str>>(header: &[S], rows: impl Iterator<Item = Vec<Value>>) -> String {
    // The BOM makes Excel open UTF-8 (Arabic names) correctly.
    let mut out = String::from("\u{feff}");
    // Headers carry custom field labels: quoted and neutralised like the cells.
    out += &header.iter().map(|h| csv_cell(&json!(h.as_ref()))).collect::<Vec<_>>().join(",");
    out += "\n";
    for r in rows {
        out += &r.iter().map(csv_cell).collect::<Vec<_>>().join(",");
        out += "\n";
    }
    out
}

/// In a purchase file: more than one treatment, or means of payment, for what one cell can say.
const MIXED: &str = "mixed";

/// Whether all its lines have one VAT treatment and recovery.
fn taxed_alike(d: &ExpenseData) -> bool {
    let tax = |l: &expenses::PurchaseLine| {
        (l.treatment.clone(), l.customs.clone(), l.recoverable_percent.normalize(), l.attribution.clone())
    };
    d.lines.first().map(tax).is_none_or(|first| d.lines.iter().all(|l| tax(l) == first))
}

/// How a purchase was settled, as its row of a purchase file says it.
struct Settled {
    /// The money that moved, in the purchase's currency.
    paid: Decimal,
    /// The day of the last payment.
    on: Option<Date>,
    /// AED per unit of a foreign currency when a bill was paid; of several payments, what makes their AED.
    rate: Option<Decimal>,
    method: Option<String>,
    /// What settled a bill without money: an advance or a credit note applied, a loan, a marketplace's payout, a cheque the
    /// bank has not paid yet. Retention held back is still owed.
    applied: Decimal,
}

impl Settled {
    fn of(e: &expenses::StoredExpense) -> Self {
        let d = &e.data;
        if !e.is_bill() {
            // One an employee paid has a day only once the company paid it back.
            let on = match d.payment_method.as_deref() {
                Some("employee") => d.paid_at.as_deref().and_then(v::parse_date),
                _ => d.paid_date(),
            };
            let (paid, method) = (d.gross(), d.payment_method.clone());
            return Self { paid, on, rate: None, method, applied: Decimal::ZERO };
        }
        let mut out = Self { paid: Decimal::ZERO, on: None, rate: None, method: None, applied: Decimal::ZERO };
        let mut worth = Decimal::ZERO;
        for p in d.paid().iter().filter(|p| p.method != "retention") {
            let money = p.applied_with.is_none() && expenses::MONEY_METHODS.contains(&p.method.as_str());
            let Some(day) = p.money_day().filter(|_| money) else {
                out.applied += p.amount;
                continue;
            };
            out.paid += p.amount;
            worth += p.amount * p.rate.unwrap_or_else(|| d.fx());
            out.on = out.on.max(Some(day));
            out.method = match out.method {
                Some(m) if m != p.method => Some(MIXED.into()),
                _ => Some(p.method.clone()),
            };
        }
        out.rate = worth.checked_div(out.paid).filter(|_| d.currency != "AED").map(|r| r.round_dp(6).normalize());
        out
    }
}

async fn export_csv(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, file)): Path<(Uuid, String)>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    // Custom fields follow the fixed columns as `cf_<key>`, the header the imports read back.
    let fields = crate::custom_fields::load(&st, &ctx).await?;
    let custom = |record: &str| -> Vec<(String, String)> {
        fields.of(record).map(|f| (f.key.clone(), format!("cf_{}", f.key))).collect()
    };
    let with = |head: &[&str], extra: &[(String, String)]| -> Vec<String> {
        head.iter().map(|h| h.to_string()).chain(extra.iter().map(|(_, h)| h.clone())).collect()
    };
    let cells = |extra: &[(String, String)], values: &crate::custom_fields::Values| -> Vec<Value> {
        extra.iter().map(|(k, _)| json!(values.get(k).map(crate::custom_fields::text))).collect()
    };
    let body = match file.as_str() {
        "customers.csv" => {
            let rows = customers::load_all(&st.db, &ctx).await?;
            let extra = custom("customer");
            csv(
                &with(
                    &[
                        "name",
                        "legal_name",
                        "kind",
                        "trn",
                        "email",
                        "phone",
                        "street",
                        "city",
                        "emirate",
                        "region",
                        "country",
                        "postal_code",
                        "designated_zone",
                        "trn_verified_on",
                        "rc_declarations",
                        "legal_name_ar",
                        "foreign_tax_id",
                        "tin",
                    ],
                    &extra,
                ),
                rows.into_iter().map(|c| {
                    let d = c.data;
                    // Reverse-charge declarations as `goods types received[..until]`, one after the other.
                    let declarations: Vec<String> = d
                        .rc_declarations
                        .iter()
                        .map(|r| {
                            let until = r.valid_until.as_deref().map(|u| format!("..{u}")).unwrap_or_default();
                            format!("{} {}{until}", r.goods_types.join("+"), r.received_on)
                        })
                        .collect();
                    let a = d.address;
                    let more = cells(&extra, &d.custom_fields);
                    [
                        vec![
                            json!(d.name),
                            json!(d.legal_name),
                            json!(d.kind),
                            json!(d.trn),
                            json!(d.email),
                            json!(d.phone),
                            json!(a.street),
                            json!(a.city),
                            json!(a.emirate),
                            json!(a.region),
                            json!(a.country),
                            json!(a.postal_code),
                            json!(d.designated_zone),
                            json!(d.trn_verified_on),
                            json!(declarations.join("; ")),
                            json!(d.legal_name_ar),
                            json!(d.foreign_tax_id),
                            json!(d.tin),
                        ],
                        more,
                    ]
                    .concat()
                }),
            )
        }
        "invoices.csv" => {
            let customers: HashMap<Uuid, String> =
                customers::load_all(&st.db, &ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect();
            let rows = invoices::load_all(&st, &ctx).await?;
            let extra = custom("sales");
            csv(
                &with(
                    &[
                        "number",
                        "kind",
                        "status",
                        "issue_date",
                        "due_date",
                        "customer",
                        "currency",
                        "net",
                        "vat",
                        "total",
                        "total_aed",
                        "paid",
                        "due",
                        "einvoice_status",
                    ],
                    &extra,
                ),
                rows.into_iter().map(|s| {
                    let t = s.totals_by(crate::invoices::today()); // as the list shows it
                    let customer = s
                        .doc
                        .customer
                        .as_ref()
                        .map(|c| c.data.name.clone())
                        .or_else(|| s.doc.input.customer_id.and_then(|id| customers.get(&id).cloned()));
                    [
                        vec![
                            json!(s.number),
                            json!(s.kind),
                            json!(s.status),
                            json!(s.doc.input.issue_date),
                            json!(s.doc.input.due_date),
                            json!(customer),
                            json!(s.doc.input.currency),
                            json!(t.tax_exclusive),
                            json!(t.tax_total),
                            json!(t.tax_inclusive),
                            json!(t.tax_inclusive_aed),
                            json!(t.paid),
                            json!(t.due),
                            json!(s.doc.einvoice.status),
                        ],
                        cells(&extra, &s.doc.input.custom_fields),
                    ]
                    .concat()
                }),
            )
        }
        "expenses.csv" => {
            let rows = expenses::load_range(&st, &ctx, None, None).await?;
            let extra = custom("purchase");
            csv(
                &with(
                    &[
                        "date",
                        "supplier_name",
                        "supplier_trn",
                        "supplier_country",
                        "document_number",
                        "description",
                        "category",
                        "treatment",
                        "currency",
                        "net_amount",
                        "vat_amount",
                        "recoverable_percent",
                        "net_aed",
                        "recoverable_vat_aed",
                        "total_aed",
                        "supply_date",
                        "customs",
                        "permit_no",
                        "import_value",
                        "document_type",
                        "original_document",
                        "exchange_rate",
                        "due_date",
                        "paid",
                        "paid_at",
                        "paid_rate",
                        "payment_method",
                        "applied",
                        "received_on",
                        "vat_date",
                        "attribution",
                        "intended_payment_method",
                        "paid_in_cash",
                    ],
                    &extra,
                ),
                rows.into_iter().map(|e| {
                    let t = e.data.totals();
                    let settled = Settled::of(&e);
                    let d = e.data;
                    let more = cells(&extra, &d.custom_fields);
                    [
                        vec![
                            json!(d.date),
                            json!(d.supplier_name),
                            json!(d.supplier_trn),
                            json!(d.supplier_country),
                            json!(d.document_number),
                            json!(d.description),
                            json!(d.category),
                            // One line stands for all: where their VAT is not alike it says so, and is not read back.
                            json!(if taxed_alike(&d) { d.treatment.as_str() } else { MIXED }),
                            json!(d.currency),
                            json!(d.net_amount),
                            json!(d.vat_amount),
                            json!(d.recoverable_percent),
                            json!(t.net_aed),
                            json!(t.recoverable_vat_aed),
                            json!(t.total_aed),
                            json!(d.supply_date),
                            json!((d.treatment == "import_goods").then(|| {
                                if d.customs_release { "released".to_string() } else { d.customs.clone() }
                            })),
                            json!(d.permit_no),
                            json!(d.import_value),
                            json!(if d.credit_note {
                                "credit_note"
                            } else if d.debit_note {
                                "debit_note"
                            } else {
                                "bill"
                            }),
                            json!(d.original_document),
                            json!(d.exchange_rate),
                            json!(d.due_date),
                            json!(settled.paid),
                            json!(settled.on.map(|d| d.to_string())),
                            json!(settled.rate),
                            json!(settled.method),
                            json!((!settled.applied.is_zero()).then_some(settled.applied)),
                            json!(d.received_on),
                            json!(d.vat_date),
                            json!(d.attribution),
                            json!(d.intended_payment_method),
                            json!(d.paid_in_cash.then_some(true)),
                        ],
                        more,
                    ]
                    .concat()
                }),
            )
        }
        _ => return Err(AppError::not_found()),
    };
    ctx.audit(&st.db, "data.exported", json!({ "format": file })).await;
    Ok(download("text/csv; charset=utf-8", file, body))
}

// ---------------------------------------------------------------------------
// Report tables as XLSX (the PDF is in pdf.rs)
// ---------------------------------------------------------------------------

/// One report table for spreadsheet and PDF exports (custom reports, management packs).
pub struct Sheet {
    pub title: String,
    /// A line under the title: period, basis.
    pub note: String,
    pub header: Vec<String>,
    /// Columns holding numbers: numbers in XLSX, right-aligned in PDF.
    pub numeric: Vec<bool>,
    pub rows: Vec<Vec<String>>,
    /// Rows drawn in bold (subtotals and totals).
    pub strong: Vec<usize>,
}

pub const XLSX_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

pub(crate) fn xml_text(s: &str) -> String {
    // XML 1.0 forbids most control characters (even escaped) and U+FFFE/U+FFFF.
    s.chars()
        .filter(|c| (!c.is_control() || matches!(c, '\t' | '\n')) && !matches!(c, '\u{fffe}' | '\u{ffff}'))
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Column letters of a 0-based index: 0 → A, 26 → AA.
fn column_name(mut i: usize) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b'A' + (i % 26) as u8);
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    out.reverse();
    String::from_utf8(out).expect("ASCII")
}

/// One worksheet: title (row 1), note (row 2), header (row 4), then the rows.
fn worksheet(s: &Sheet) -> String {
    let mut xml = String::new();
    let mut row = |r: usize, cells: Vec<(bool, &str)>, bold: bool| {
        xml += &format!("<row r=\"{r}\">");
        let style = if bold { " s=\"1\"" } else { "" };
        for (i, (numeric, value)) in cells.into_iter().enumerate() {
            let at = format!("{}{r}", column_name(i));
            if numeric && value.parse::<rust_decimal::Decimal>().is_ok() {
                xml += &format!("<c r=\"{at}\"{style}><v>{}</v></c>", crate::calc::plain_zero(value));
            } else if !value.is_empty() {
                // Inline strings are never evaluated: a cell cannot become a formula.
                xml += &format!("<c r=\"{at}\"{style} t=\"inlineStr\"><is><t>{}</t></is></c>", xml_text(value));
            }
        }
        xml += "</row>";
    };
    row(1, vec![(false, &s.title)], true);
    row(2, vec![(false, &s.note)], false);
    row(4, s.header.iter().map(|h| (false, h.as_str())).collect(), true);
    for (i, r) in s.rows.iter().enumerate() {
        let cells = r.iter().enumerate().map(|(c, v)| (s.numeric.get(c) == Some(&true), v.as_str())).collect();
        row(i + 5, cells, s.strong.contains(&i));
    }
    format!(
        "{XML_HEAD}<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{xml}</sheetData></worksheet>"
    )
}

const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const STYLES: &str = "<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts><fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills><borders count=\"1\"><border/></borders><cellStyleXfs count=\"1\"><xf/></cellStyleXfs><cellXfs count=\"2\"><xf/><xf fontId=\"1\" applyFont=\"1\"/></cellXfs></styleSheet>";

/// A workbook with one worksheet per sheet. Numeric cells are numbers, everything else inline text.
pub fn xlsx(sheets: &[Sheet]) -> Vec<u8> {
    let n = sheets.len();
    // Sheet names: at most 31 characters, none of []:*?/\, not ending in ' and unique (the number prefix).
    let names: Vec<String> = sheets
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let clean: String = s.title.chars().filter(|c| !"[]:*?/\\".contains(*c) && !c.is_control()).collect();
            let name: String = format!("{}. {clean}", i + 1).chars().take(31).collect();
            name.trim_end_matches('\'').to_string()
        })
        .collect();
    let overrides: String = (1..=n)
        .map(|i| format!("<Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"))
        .collect();
    let list: String = names
        .iter()
        .enumerate()
        .map(|(i, name)| format!("<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>", xml_text(name), i + 1, i + 1))
        .collect();
    let links: String = (1..=n)
        .map(|i| format!("<Relationship Id=\"rId{i}\" Type=\"{REL}/worksheet\" Target=\"worksheets/sheet{i}.xml\"/>"))
        .collect();
    let mut files = vec![
        (
            "[Content_Types].xml".to_string(),
            format!(
                "{XML_HEAD}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>{overrides}</Types>"
            ),
        ),
        (
            "_rels/.rels".to_string(),
            format!(
                "{XML_HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"{REL}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>"
            ),
        ),
        (
            "xl/workbook.xml".to_string(),
            format!(
                "{XML_HEAD}<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"{REL}\"><sheets>{list}</sheets></workbook>"
            ),
        ),
        (
            "xl/_rels/workbook.xml.rels".to_string(),
            format!(
                "{XML_HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{links}<Relationship Id=\"rId{}\" Type=\"{REL}/styles\" Target=\"styles.xml\"/></Relationships>",
                n + 1
            ),
        ),
        ("xl/styles.xml".to_string(), format!("{XML_HEAD}{STYLES}")),
    ];
    files.extend(sheets.iter().enumerate().map(|(i, s)| (format!("xl/worksheets/sheet{}.xml", i + 1), worksheet(s))));
    zip_stored(&files)
}

/// CRC-32 (IEEE 802.3), as zip needs it.
fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// A zip of uncompressed entries, which is all an XLSX needs.
// shortcut: stored, not deflated; a pack of a few thousand rows stays well under a megabyte. Deflate
// (flate2 is already in the tree) if large exports become common.
fn zip_stored(files: &[(String, String)]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    let le16 = |v: &mut Vec<u8>, n: usize| v.extend_from_slice(&(n as u16).to_le_bytes());
    let le32 = |v: &mut Vec<u8>, n: u32| v.extend_from_slice(&n.to_le_bytes());
    for (name, body) in files {
        let (data, offset) = (body.as_bytes(), out.len() as u32);
        let (crc, size) = (crc32(data), data.len() as u32);
        // Local header: version 2.0, no flags, stored, dated 1980-01-01 00:00.
        le32(&mut out, 0x0403_4b50);
        for n in [20, 0, 0, 0, 0x21] {
            le16(&mut out, n);
        }
        for n in [crc, size, size] {
            le32(&mut out, n);
        }
        le16(&mut out, name.len());
        le16(&mut out, 0);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        le32(&mut central, 0x0201_4b50);
        for n in [20, 20, 0, 0, 0, 0x21] {
            le16(&mut central, n);
        }
        for n in [crc, size, size] {
            le32(&mut central, n);
        }
        for n in [name.len(), 0, 0, 0, 0] {
            le16(&mut central, n);
        }
        le32(&mut central, 0);
        le32(&mut central, offset);
        central.extend_from_slice(name.as_bytes());
    }
    let (start, size) = (out.len() as u32, central.len() as u32);
    out.extend_from_slice(&central);
    le32(&mut out, 0x0605_4b50);
    for n in [0, 0, files.len(), files.len()] {
        le16(&mut out, n);
    }
    le32(&mut out, size);
    le32(&mut out, start);
    le16(&mut out, 0);
    out
}

// ---------------------------------------------------------------------------
// Imports
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Report {
    errors: Vec<Value>,
    skipped: usize,
}

impl Report {
    fn error(&mut self, section: &str, row: usize, err: AppError) {
        let fields: serde_json::Map<String, Value> = match err {
            AppError::Validation(f) => f.into_iter().map(|(k, c)| (k, json!(c))).collect(),
            AppError::Api { code, .. } => [("_".to_string(), json!(code))].into_iter().collect(),
            AppError::Internal(_) => [("_".to_string(), json!("invalid"))].into_iter().collect(),
        };
        self.errors.push(json!({ "section": section, "row": row, "fields": fields }));
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RowsIn {
    rows: Vec<Value>,
    dry_run: bool,
    /// Rows of purchases the preview flagged as duplicates that the user confirmed are other documents.
    allow_duplicates: HashSet<usize>,
}

fn too_many(rows: usize) -> AppResult<()> {
    if rows > MAX_ROWS { Err(AppError::field("rows", "too_long")) } else { Ok(()) }
}

/// The customers an import finds its contacts among. Members of a VAT group share its TRN, each with a TIN of its own
/// (MoF e-invoicing guidelines §13.2), so a TRN alone names a customer only where one registration is one company. Two
/// companies of one name with other numbers stay two.
#[derive(Default)]
pub(crate) struct CustomerIndex(Vec<Known>);

struct Known {
    id: Uuid,
    trn: Option<String>,
    /// Its own TIN, when it is not the first digits of its TRN.
    tin: Option<String>,
    /// The tax number of its own country, with the country.
    foreign: Option<(String, String)>,
    names: [String; 2],
    /// Planned by this import, not here yet.
    new: bool,
}

fn member_tin(d: &CustomerData) -> Option<&str> {
    d.tin.as_deref().filter(|tin| d.trn.as_deref().is_none_or(|trn| !trn.starts_with(tin)))
}

/// The tax number a business has abroad, however it is written: with or without its country (DE 811 234 567, 811234567).
fn foreign_number(d: &CustomerData) -> Option<(String, String)> {
    let country = d.address.country.to_ascii_uppercase();
    let number: String = d.foreign_tax_id.as_deref()?.chars().filter(char::is_ascii_alphanumeric).collect();
    let number = number.to_ascii_uppercase();
    let own = number.strip_prefix(&country).unwrap_or(&number).to_string();
    (!own.is_empty()).then_some((country, own))
}

impl CustomerIndex {
    pub(crate) fn new(existing: &[Customer]) -> Self {
        let mut idx = Self::default();
        for c in existing {
            idx.add(&c.data, c.id);
        }
        idx.0.iter_mut().for_each(|c| c.new = false);
        idx
    }

    pub(crate) fn add(&mut self, d: &CustomerData, id: Uuid) {
        let names = [v::fold(&d.name), v::fold(d.legal_name())];
        let tin = member_tin(d).map(str::to_string);
        self.0.push(Known { id, trn: d.trn.clone(), tin, foreign: foreign_number(d), names, new: true });
    }

    /// The customer `d` is: by its TIN, else by its name among those of its TRN, else (a registration known once, as a
    /// company of its own) by the TRN, else by its name. `422 contact: several_customers` when several fit. Two names
    /// with one TRN in the import itself stay two customers.
    pub(crate) fn find(&mut self, d: &CustomerData) -> AppResult<Option<Uuid>> {
        let several = || AppError::field("contact", "several_customers");
        let one = |found: Vec<&Known>| match found.as_slice() {
            [] => Ok(None),
            [c] => Ok(Some(c.id)),
            _ => Err(several()),
        };
        let name = v::fold(&d.name);
        let named = |c: &&Known| c.names.contains(&name);
        let mut same: Vec<&Known> = self.0.iter().filter(|c| d.trn.is_some() && c.trn == d.trn).collect();
        if !same.is_empty() {
            if let Some(tin) = member_tin(d) {
                let exact: Vec<&Known> = same.iter().copied().filter(|c| c.tin.as_deref() == Some(tin)).collect();
                match exact.as_slice() {
                    [] => same.retain(|c| c.tin.is_none()), // the others are other members
                    [c] => return Ok(Some(c.id)),
                    _ => {
                        return one(exact.into_iter().filter(named).collect())
                            .and_then(|c| c.map(Some).ok_or_else(several));
                    }
                }
            }
            let by_name: Vec<&Known> = same.iter().copied().filter(named).collect();
            return match (by_name.as_slice(), same.as_slice()) {
                ([_, ..], _) => one(by_name),
                (_, [c]) if c.tin.is_none() && !c.new => Ok(Some(c.id)),
                (_, all) if all.iter().all(|c| c.new) => Ok(None),
                _ => Err(several()),
            };
        }
        // By the name it goes by here first: a legal name can be another customer's trading name. One with another number
        // is another company, and the one found takes the numbers, so that a later row with others is another one too.
        let (tin, foreign) = (member_tin(d), foreign_number(d));
        let mut shown = self.0.iter_mut().filter(|c| {
            c.names[0] == name
                && (c.trn.is_none() || d.trn.is_none())
                && (c.foreign.is_none() || foreign.is_none() || c.foreign == foreign)
                && (c.tin.is_none() || tin.is_none() || c.tin.as_deref() == tin)
        });
        let Some(found) = shown.next() else { return Ok(None) };
        if shown.next().is_some() {
            return Err(several());
        }
        found.trn = found.trn.take().or_else(|| d.trn.clone());
        found.tin = found.tin.take().or_else(|| tin.map(str::to_string));
        found.foreign = found.foreign.take().or(foreign);
        Ok(Some(found.id))
    }

    /// Another customer has the TRN and is no other member of a VAT group (`customers::refuse_same_trn`).
    fn has_trn(&self, d: &CustomerData) -> bool {
        let other = |c: &Known| c.tin.is_some() && member_tin(d).is_some() && c.tin.as_deref() != member_tin(d);
        d.trn.is_some() && self.0.iter().any(|c| c.trn == d.trn && !other(c))
    }

    /// The customer `id` goes by another name here than `name`: it was found by its registration.
    pub(crate) fn renamed(&self, id: Uuid, name: &str) -> bool {
        self.0.iter().any(|c| c.id == id && !c.names.contains(&v::fold(name)))
    }
}

/// Columns `cf_<key>` of a spreadsheet row (as the CSV exports write them) become `custom_fields.<key>`.
fn lift_custom(mut row: Value) -> Value {
    if let Some(o) = row.as_object_mut() {
        let keys: Vec<String> = o.keys().filter(|k| k.starts_with("cf_")).cloned().collect();
        for k in keys {
            let v = o.remove(&k).unwrap_or_default();
            if !o.get("custom_fields").is_some_and(Value::is_object) {
                o.insert("custom_fields".into(), json!({}));
            }
            o["custom_fields"][&k[3..]] = v;
        }
    }
    row
}

/// Checks the custom fields of an imported row like a new record entered by hand.
async fn import_fields(
    st: &AppState,
    ctx: &CompanyCtx,
    defs: &crate::custom_fields::Defs,
    record: &str,
    values: &mut crate::custom_fields::Values,
) -> AppResult<()> {
    crate::custom_fields::check_values(st, ctx, defs, record, values, crate::custom_fields::Mode::Create).await
}

/// Parses, normalises and validates one customer row.
fn customer_row(row: Value) -> AppResult<CustomerData> {
    let mut d: CustomerData = serde_json::from_value(lift_custom(row)).map_err(|_| AppError::field("_", "invalid"))?;
    d.normalize();
    d.validate()?;
    Ok(d)
}

/// `reversal` and `corrects` are the server's (`expenses::reverse`), and imported purchases get new ids: a reversed
/// purchase (out of the books) and a correction still waiting for approval (`waiting`; it would no longer reverse its
/// original) are left out (`false`), and the rest lose the link.
fn unlinked(d: &mut ExpenseData, waiting: bool) -> bool {
    let keep = d.reversal.take().is_none() && !(waiting && d.corrects.is_some());
    (d.corrects, d.corrects_version) = (None, None);
    keep
}

/// The row waits for approval or was rejected, as exported.
fn waiting(row: &Value) -> bool {
    row["approval"].as_str().is_some_and(|a| ["pending", "rejected"].contains(&a))
}

/// An amount a row of a file gives beside the purchase's own fields.
fn amount_in(row: &Value, key: &str) -> AppResult<Option<Decimal>> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => serde_json::from_value(x.clone()).map(Some).map_err(|_| AppError::field(key, "invalid")),
    }
}

/// What a purchase file says was paid, against what the purchase comes to: all its lines together, with the VAT the file left
/// out. `paid` is the money, or `open` what is still owed of the total after `applied`; `owed` is what a person said of a
/// purchase that says neither. One not paid in full is a bill, due on its own date when the file names no other day; its payment is
/// of `paid_at`, at `paid_rate`, by `payment_method`.
fn paid_in_file(row: &Value, d: &mut ExpenseData) -> AppResult<()> {
    let (paid, open, rate) = (amount_in(row, "paid")?, amount_in(row, "open")?, amount_in(row, "paid_rate")?);
    if paid.is_none() && open.is_none() && !row["owed"].is_boolean() {
        return Ok(()); // nothing said: `due_date` and `payments` as they are
    }
    let mut whole = d.clone();
    // How a bill was paid is its payment's (below), not the bill's.
    whole.payment_method.take_if(|_| whole.due_date.is_some());
    whole.normalize();
    whole.validate()?;
    let gross = whole.gross();
    let applied = amount_in(row, "applied")?.unwrap_or_default();
    let paid = match (paid, open) {
        (None, Some(open)) => {
            let left = gross.checked_sub(open).and_then(|x| x.checked_sub(applied));
            Some(left.ok_or_else(|| AppError::field("open", "out_of_range"))?)
        }
        (paid, _) => paid,
    };
    let rate = rate.filter(|_| whole.currency != "AED");
    // Paid when bought, a purchase has no other rate than its own.
    let at_once = paid.map_or(row["owed"] != true, |p| p == gross && rate.is_none_or(|r| r == whole.fx()));
    let said = if row["paid"].is_null() { "open" } else { "paid" };
    if d.due_date.is_none() && !at_once {
        // An advance is the money given: one paid in part is another amount.
        if d.category == "supplier_advance" {
            return Err(AppError::field(said, "out_of_range"));
        }
        d.due_date = Some(d.date.clone());
    }
    if d.due_date.is_none() {
        return Ok(());
    }
    let (day, method) = (d.paid_at.take(), d.payment_method.take());
    let Some(amount) = paid.filter(|p| !p.is_zero()) else { return Ok(()) };
    let method = method.unwrap_or_else(|| "bank_transfer".into());
    if !expenses::MONEY_METHODS.contains(&method.as_str()) {
        return Err(AppError::field("payment_method", "invalid"));
    }
    if amount < Decimal::ZERO || amount > gross {
        return Err(AppError::field(said, "out_of_range"));
    }
    let date = day.unwrap_or_else(|| d.date.clone());
    d.payments = Some(vec![expenses::BillPayment { date, amount, rate, method, ..Default::default() }]);
    Ok(())
}

/// `restore`: a row of a legacy JSON backup, which must keep its notice, its checks and its settlements or be refused; a
/// purchase file's row says what a person can type on the form (`ExpenseData::drop_marks`), and its payments are checked
/// as typed ones by `typed_payments`.
fn expense_row(row: Value, filed: &[(Date, Date)], restore: bool) -> AppResult<(ExpenseData, Date)> {
    for kind in ["credit_note", "debit_note"] {
        if row.get(kind).is_some_and(|v| !v.is_boolean()) {
            return Err(AppError::field(kind, "invalid"));
        }
    }
    let row = lift_custom(row);
    // A purchase file may leave VAT and recovery out, as the purchase form does; a backup says what was booked.
    let read = if restore { serde_json::from_value(row.clone()) } else { ExpenseData::asked(&row) };
    let mut d: ExpenseData = read.map_err(|_| AppError::field("_", "invalid"))?;
    // A row-by-row merge cannot substantiate the supplier notice (VAT Decree-Law
    // Art. 64(2)) or keep both sides of an application if it skips a duplicate.
    if d.bad_debt_notice.take().is_some() && restore {
        return Err(AppError::field("bad_debt_notice", "full_backup_required"));
    }
    if !restore {
        d.drop_marks();
        paid_in_file(&row, &mut d)?;
    }
    if d.paid().iter().any(|p| p.applied_with.is_some() || !expenses::MONEY_METHODS.contains(&p.method.as_str())) {
        return Err(AppError::field("payments", "full_backup_required"));
    }
    // Only the destination's profiles can establish identity, never an id from a file.
    d.supplier_id = None;
    // A restored bill keeps the payments that moved money (links to other records do not survive their new ids), as
    // `add_payment` takes them: a money method, a reference of 100 characters at most, a bank account's code or cash;
    // a planned date still to come makes a bill due then, as in manual entry.
    // A cheque of the register (not in this file) comes back as the bank payment of the day the bank paid it.
    let paid: Vec<expenses::BillPayment> = d
        .paid()
        .iter()
        .filter_map(|p| match (p.cheque, p.cleared.as_ref()) {
            (None, _) => Some(p.clone()),
            (Some(_), Some(c)) if p.amount > rust_decimal::Decimal::ZERO => {
                Some(expenses::BillPayment { date: c.date.clone(), account: Some(c.account.clone()), ..p.clone() })
            }
            _ => None,
        })
        .collect();
    if paid.iter().any(|p| {
        d.due_date.is_none()
            || v::parse_date(&p.date).is_none()
            || p.amount <= Decimal::ZERO
            || p.amount.normalize().scale() > 2
            || p.rate.is_some_and(|r| r < Decimal::new(1, 6) || r > Decimal::from(100_000))
    }) {
        return Err(AppError::field("payments", "invalid"));
    }
    let whole = |p: expenses::BillPayment| expenses::BillPayment {
        id: Uuid::now_v7(),
        reference: p.reference.map(|r| r.trim().chars().take(100).collect()),
        account: p.account.filter(|c| crate::bank::bank_code_ok(c) || c == crate::ledger::acct::CASH),
        applied_with: None,
        by: None,
        cheque: None,
        cheque_date: None,
        reverse_settlement: false,
        credited_vat: None,
        cleared: None,
        voucher: None,
        ..p
    };
    d.payments = Some(if restore { paid.into_iter().map(whole).collect() } else { paid });
    d.plan_as_bill(crate::invoices::today());
    let supply_date = d.supply_date.clone();
    let credit_on_receipt = d.credit_on_receipt;
    d.normalize();
    if restore {
        // Preserve the booked split, including both an absent liability
        // date and an explicit liability date equal to the invoice date.
        d.credit_on_receipt = credit_on_receipt;
        if supply_date.is_none() || (d.credit_note && !credit_on_receipt && supply_date.as_ref() == Some(&d.date)) {
            d.supply_date = supply_date;
        }
    }
    let date = d.validate()?;
    let paid_total = d.paid().iter().try_fold(rust_decimal::Decimal::ZERO, |a, p| a.checked_add(p.amount));
    if paid_total.is_none_or(|sum| sum > d.gross()) {
        return Err(AppError::field("payments", "invalid"));
    }
    if expenses::posting_dates(&d, None).iter().any(|date| filed.iter().any(|(s, e)| s <= date && date <= e)) {
        return Err(AppError::field("date", "period_locked"));
    }
    Ok((d, date))
}

/// The rest of a purchase row that a person would type on the form: the cash float it was paid from, and its payments
/// (`expenses::checked_payment`), a repeated one refused.
async fn typed_payments(st: &AppState, ctx: &CompanyCtx, codes: &[String], d: &mut ExpenseData) -> AppResult<()> {
    let float = d.paid_account.take().filter(|c| crate::bank::cash_code(c)); // a bank account is a bank line's to name
    expenses::paid_from_float(st, ctx, d, float).await?;
    let mut paid: Vec<expenses::BillPayment> = Vec::new();
    for (i, p) in d.payments.take().unwrap_or_default().into_iter().enumerate() {
        let p = expenses::checked_payment(st, ctx, (&d.currency, d.fx()), codes, p).await.map_err(|e| match e {
            AppError::Validation(f) => {
                AppError::Validation(f.into_iter().map(|(k, c)| (format!("payments.{i}.{k}"), c)).collect())
            }
            e => e,
        })?;
        if paid.iter().any(|x| expenses::repeats(x, &p)) {
            return Err(AppError::field("payments", "duplicate"));
        }
        paid.push(p);
    }
    d.payments = Some(paid);
    Ok(())
}

/// What a row of a purchase file says about its line (`expenses::PurchaseLine`).
const LINE_KEYS: [&str; 12] = [
    "description",
    "category",
    "account",
    "net_amount",
    "import_value",
    "vat_amount",
    "treatment",
    "customs",
    "recoverable_percent",
    "attribution",
    "project_id",
    "deductibility",
];

type ExpenseKey = (String, String, String, bool, bool);

/// One supplier, number, date and document kind per purchase. A credit reduces input
/// VAT (Decree-Law 8/2017 Art. 63(2)), even if the supplier reuses the bill's number.
pub(crate) fn group_lines(rows: Vec<Value>) -> Vec<(usize, AppResult<Value>)> {
    let key = |r: &Value| -> Option<ExpenseKey> {
        let s = |k: &str| r.get(k).and_then(Value::as_str).map(str::trim).filter(|x| !x.is_empty());
        let number = s("document_number").filter(|_| r.get("lines").is_none())?;
        let supplier =
            s("supplier_trn").map(v::compact_upper).unwrap_or_else(|| v::fold(s("supplier_name").unwrap_or("")));
        Some((supplier, v::fold(number), s("date")?.to_string(), r["credit_note"] == true, r["debit_note"] == true))
    };
    // Number, date and supplier are compared in normalised form. Even when
    // the TRN matches, conflicting supplier names need correction.
    let header = |r: &Value| {
        let mut h = serde_json::Map::new();
        h.insert("supplier_name".into(), json!(r["supplier_name"].as_str().map(v::fold)));
        for (k, v) in r.as_object().into_iter().flatten() {
            if LINE_KEYS.contains(&k.as_str())
                || matches!(k.as_str(), "document_number" | "date" | "supplier_trn" | "supplier_name")
                || (matches!(k.as_str(), "credit_note" | "debit_note") && v.is_boolean())
            {
                continue;
            }
            h.insert(k.clone(), v.clone());
        }
        h
    };
    let line = |r: &Value| -> Value {
        let mut l = serde_json::Map::new();
        for k in LINE_KEYS {
            if let Some(x) = r.get(k) {
                l.insert(k.into(), x.clone());
            }
        }
        Value::Object(l)
    };
    let mut out = Vec::new();
    let mut groups: HashMap<ExpenseKey, Vec<(usize, Value)>> = HashMap::new();
    for (i, row) in rows.into_iter().enumerate() {
        if let Some(k) = key(&row) {
            groups.entry(k).or_default().push((i, row));
        } else {
            out.push((i, Ok(row)));
        }
    }
    for group in groups.into_values() {
        let mut rows = group.into_iter();
        let (i, mut head) = rows.next().expect("nonempty group");
        if !rows.as_slice().is_empty() {
            let first = header(&head);
            if rows.as_slice().iter().any(|(_, row)| header(row) != first) {
                for id in std::iter::once(i).chain(rows.map(|(id, _)| id)) {
                    out.push((id, Err(AppError::field("document_number", "inconsistent_header"))));
                }
                continue;
            }
            let mut lines = vec![line(&head)];
            for (id, row) in rows {
                let new = line(&row);
                if lines.contains(&new) {
                    // A copied row stays separate for the duplicate check.
                    out.push((id, Ok(row)));
                } else {
                    lines.push(new);
                }
            }
            head["lines"] = Value::Array(lines);
        }
        out.push((i, Ok(head)));
    }
    out.sort_unstable_by_key(|(i, _)| *i);
    out
}

/// Supplier documents by folded number, each with where it was seen: `{date}` of a purchase already recorded
/// or `{of_row}` of an earlier row of the file. Found by the rule of manual entry (`expenses::same_document`)
/// on any date (FTA checklist 2.17).
#[derive(Default)]
pub(crate) struct Documents<T>(HashMap<(String, bool, bool), Vec<Seen<T>>>);

struct Seen<T> {
    supplier_id: Option<Uuid>,
    trn: Option<String>,
    name: String,
    at: T,
}

impl<T> Documents<T> {
    pub(crate) fn add(&mut self, d: &ExpenseData, at: T) {
        if let Some(n) = d.document_number.as_deref().filter(|n| !n.trim().is_empty()) {
            self.0.entry((v::fold(n), d.credit_note, d.debit_note)).or_default().push(Seen {
                supplier_id: d.supplier_id,
                trn: d.supplier_trn.clone(),
                name: d.supplier_name.clone(),
                at,
            });
        }
    }
    pub(crate) fn find(&self, d: &ExpenseData) -> Option<&T> {
        let n = d.document_number.as_deref()?;
        self.0
            .get(&(v::fold(n), d.credit_note, d.debit_note))?
            .iter()
            .find(|s| {
                // A name-only row and a row with an alias and a TRN can
                // still resolve to the same supplier profile.
                (s.supplier_id.is_some() && s.supplier_id == d.supplier_id)
                    || crate::suppliers::same(d.supplier_trn.as_deref(), &d.supplier_name, s.trn.as_deref(), &s.name)
            })
            .map(|s| &s.at)
    }
}

/// Supplier, document and date. Without a document number, the amounts, their currency and the description stand in for
/// it: two different receipts from one supplier on one day are not duplicates.
fn expense_key(d: &ExpenseData) -> ExpenseKey {
    let document = match d.document_number.as_deref().filter(|n| !n.is_empty()) {
        Some(n) => n.to_lowercase(),
        None => {
            let (net, vat) = (d.net_amount.normalize(), d.vat_amount.normalize());
            format!("{} {net}|{vat}|{}", d.currency, d.description.to_lowercase())
        }
    };
    (
        d.supplier_trn.clone().unwrap_or_else(|| d.supplier_name.to_lowercase()),
        document,
        d.date.clone(),
        d.credit_note,
        d.debit_note,
    )
}

/// Inserts the customers an import found missing from those of `index`. One that came since (another import, or entered
/// by hand) would be doubled: `409 conflict`, and importing again finds it.
pub(crate) async fn insert_customers(
    st: &AppState,
    ctx: &CompanyCtx,
    rows: &[(Uuid, CustomerData)],
    index: &CustomerIndex,
    tx: &mut sqlx::PgConnection,
) -> AppResult<()> {
    if !rows.is_empty() {
        let known: HashSet<Uuid> = index.0.iter().filter(|c| !c.new).map(|c| c.id).collect();
        let mut added = customers::lock_all(&mut *tx, ctx).await?;
        added.retain(|c| !known.contains(&c.id));
        let mut here = CustomerIndex::new(&added);
        if rows.iter().any(|(_, d)| !matches!(here.find(d), Ok(None))) {
            return Err(AppError::conflict("conflict", "Customers were added meanwhile: check the import again"));
        }
    }
    for (id, d) in rows {
        sqlx::query("INSERT INTO customers (id, company_id, data) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "customers", *id, d))
            .execute(&mut *tx)
            .await?;
    }
    let _ = st;
    let rows: Vec<(Uuid, &CustomerData)> = rows.iter().map(|(id, d)| (*id, d)).collect();
    crate::sanctions::screen_customers(tx, ctx, &rows).await
}

/// Rows are (data, date, approval): `approval` NULL means the expense is in the books.
async fn insert_expenses(
    ctx: &CompanyCtx,
    rows: &[(ExpenseData, Date, Option<String>)],
    submitted_by: Option<Uuid>,
    tx: &mut sqlx::PgConnection,
) -> AppResult<Vec<Uuid>> {
    let mut ids = Vec::with_capacity(rows.len());
    let profiles = crate::suppliers::profiles_in(&mut *tx, ctx).await?;
    // Linked to the profile its supplier has here, as a bill entered by hand (an id in the file is not taken).
    let mut linked = rows
        .iter()
        .map(|(d, _, _)| {
            let mut d = ExpenseData { supplier_id: None, supplier_office: None, ..d.clone() };
            crate::suppliers::link_to(&profiles, &mut d)?;
            crate::suppliers::place(&profiles, &mut d).map(|_| d)
        })
        .collect::<AppResult<Vec<_>>>()?;
    crate::suppliers::hold(&mut *tx, ctx, &mut linked).await?;
    for ((_, date, approval), d) in rows.iter().zip(&linked) {
        crate::ledger::hold_lease(tx, ctx, d).await?;
        let mut d = d.clone();
        d.payments.get_or_insert_with(Vec::new);
        let d = &d;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO expenses (id, company_id, date, data, approval, submitted_by, liability_on) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(date)
        .bind(seal_doc(&ctx.dek, "expenses", id, d))
        .bind(approval)
        .bind(submitted_by)
        .bind(d.earlier_liability())
        .execute(&mut *tx)
        .await?;
        crate::review::consider_in(&mut *tx, ctx, "expense", id, Some("import")).await?;
        crate::expenses::movements(&mut *tx, ctx, id, None, Some(d)).await?;
        ids.push(id);
    }
    Ok(ids)
}

async fn import_customers(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<RowsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    too_many(req.rows.len())?;
    let defs = crate::custom_fields::load(&st, &ctx).await?;
    let mut report = Report::default();
    let mut rows = Vec::new();
    for (i, row) in req.rows.into_iter().enumerate() {
        let parsed = match customer_row(row) {
            Ok(mut d) => {
                let checked = async {
                    customers::check_new(&st, &ctx, &mut d).await?;
                    import_fields(&st, &ctx, &defs, "customer", &mut d.custom_fields).await
                };
                checked.await.map(|_| d)
            }
            Err(e) => Err(e),
        };
        match parsed {
            Err(e) => report.error("customers", i, e),
            Ok(d) => rows.push((i, d)),
        }
    }
    // A concurrent import of the same file waits, then finds the customers of the first one.
    let write = if req.dry_run { None } else { Some(ctx.begin_exclusive(&st.db).await?) };
    let mut index = CustomerIndex::new(&customers::load_all(&st.db, &ctx).await?);
    let mut valid = Vec::new();
    for (i, d) in rows {
        match index.find(&d) {
            Err(e) => {
                report.error("customers", i, e);
                continue;
            }
            Ok(None) if !index.has_trn(&d) => {}
            Ok(_) => {
                report.skipped += 1;
                continue;
            }
        }
        let id = Uuid::now_v7();
        index.add(&d, id);
        valid.push((id, d));
    }
    if let Some(mut tx) = write.filter(|_| !valid.is_empty()) {
        insert_customers(&st, &ctx, &valid, &index, &mut tx).await?;
        ctx.audit_tx(&mut tx, "data.imported", json!({ "customers": valid.len() })).await?;
        tx.commit().await?;
    }
    Ok(Json(
        json!({ "dry_run": req.dry_run, "created": { "customers": valid.len() }, "skipped": report.skipped, "errors": report.errors }),
    ))
}

// Validate the rows before calling this. The import needs no other connection
// while it holds the document lock. Previews only read.
async fn purchase_import(
    st: &AppState,
    ctx: &CompanyCtx,
    dry_run: bool,
) -> AppResult<(Option<crate::db::Tx>, Vec<expenses::StoredExpense>)> {
    let mut tx = if dry_run { None } else { Some(ctx.begin(&st.db).await?) };
    let mut existing = match tx.as_deref_mut() {
        Some(tx) => expenses::documents_locked(tx, ctx).await?,
        None => expenses::load_range_all(st, ctx, None, None).await?,
    };
    // Include pending, expected and rejected expenses. A reversed purchase is out of the books.
    existing.retain(|e| e.data.reversal.is_none());
    Ok((tx, existing))
}

/// The exchange rate of a foreign-currency row (Decree-Law Art. 69), as for a purchase typed in: the file's, else the
/// Central Bank's for its date of supply, which is returned to be shown; `published` keeps what was looked up. A row
/// never says itself where its rate came from.
#[allow(clippy::type_complexity)]
async fn row_rate(
    st: &AppState,
    ctx: &CompanyCtx,
    row: &mut Value,
    published: &mut HashMap<(String, String), (Option<Decimal>, Option<crate::fx::Source>)>,
) -> AppResult<Option<Value>> {
    let Some(o) = row.as_object_mut() else { return Ok(None) };
    o.remove("fx_source");
    let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
    let currency = text("currency").unwrap_or_else(|| "AED".into()).to_ascii_uppercase();
    let Some(day) = text("supply_date").or_else(|| text("date")).filter(|_| currency != "AED") else { return Ok(None) };
    if let Some(given) = o.get("exchange_rate").filter(|r| !r.is_null()) {
        if let Ok(rate) = serde_json::from_value::<Decimal>(given.clone()) {
            let source = crate::fx::vat_rate(st, ctx, &currency, &day, &mut Some(rate)).await?;
            o.insert("fx_source".into(), json!(source));
        }
        return Ok(None);
    }
    let key = (currency.clone(), day.clone());
    if !published.contains_key(&key) {
        let mut rate = None;
        let source = crate::fx::vat_rate(st, ctx, &currency, &day, &mut rate).await?;
        published.insert(key.clone(), (rate, source));
    }
    let (Some(rate), Some(source)) = &published[&key] else { return Ok(None) };
    o.insert("exchange_rate".into(), json!(rate));
    o.insert("fx_source".into(), json!(source));
    Ok(Some(json!({ "currency": currency, "rate": rate, "date": source.date })))
}

async fn import_expenses(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<RowsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    too_many(req.rows.len())?;
    let filed = filings::filed_vat_periods(&st.db, ctx.id).await?;
    let rules = purchasing::settings(&st, &ctx).await?;
    let defs = crate::custom_fields::load(&st, &ctx).await?;
    let mut report = Report::default();
    let registered = filings::purchase_registration(&st, &ctx).await?;
    let codes: Vec<String> = crate::bank::ledger_codes(&st, &ctx).await?.into_iter().map(|(c, _)| c).collect();
    // Every row checked like a manual entry first, before the lock below: custom fields are read from the pool,
    // which saves waiting for that lock may hold.
    let (mut rows, mut rates, mut published) = (Vec::new(), Vec::new(), HashMap::new());
    // Bills another advance, credit note or loan had settled: they owe it here, until it is applied again.
    let mut applied = Vec::new();
    for (i, row) in group_lines(req.rows) {
        let row = match row {
            Ok(row) => row,
            Err(e) => {
                report.error("expenses", i, e);
                continue;
            }
        };
        let mut row = row;
        let waits = waiting(&row);
        if let Some(mut used) = row_rate(&st, &ctx, &mut row, &mut published).await? {
            used["row"] = json!(i);
            rates.push(used);
        }
        let otherwise = amount_in(&row, "applied");
        let parsed = match otherwise
            .as_ref()
            .map_err(|_| AppError::field("applied", "invalid"))
            .and(expense_row(row, &filed, false))
        {
            Ok((mut d, date)) => match import_fields(&st, &ctx, &defs, "purchase", &mut d.custom_fields).await {
                // The accounts it names are checked against the chart, as for a purchase entered by hand.
                Ok(()) => match crate::ledger::check_accounts(&st, &ctx, &mut d, None).await {
                    Ok(()) => typed_payments(&st, &ctx, &codes, &mut d).await.map(|_| (d, date)),
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        let (mut d, date) = match parsed {
            Err(e) => {
                report.error("expenses", i, e);
                continue;
            }
            Ok(p) => p,
        };
        if !registered(date) {
            d.recover_nothing();
        }
        if !unlinked(&mut d, waits) {
            report.skipped += 1;
            continue;
        }
        applied.extend(
            otherwise
                .ok()
                .flatten()
                .filter(|a| !a.is_zero())
                .map(|amount| json!({ "row": i, "amount": amount, "currency": d.currency })),
        );
        rows.push((i, d, date));
    }
    let (tx, existing) = purchase_import(&st, &ctx, req.dry_run).await?;
    let mut documents = Documents::default();
    for e in &existing {
        documents.add(&e.data, json!({ "date": e.data.date }));
    }
    let mut receipts: HashMap<_, _> =
        existing.iter().map(|e| (expense_key(&e.data), json!({ "date": e.data.date }))).collect();
    let (mut valid, mut duplicates) = (Vec::new(), Vec::new());
    for (i, d, date) in rows {
        let earlier = if d.document_number.as_deref().is_some_and(|n| !n.trim().is_empty()) {
            // As in manual entry: the same supplier document on any date waits for the user's confirmation.
            let earlier = documents.find(&d).cloned();
            documents.add(&d, json!({ "of_row": i }));
            earlier
        } else {
            // A receipt without a number that is like another one: the user says when both are right.
            let earlier = receipts.get(&expense_key(&d)).cloned();
            receipts.entry(expense_key(&d)).or_insert_with(|| json!({ "of_row": i }));
            earlier
        };
        if let Some(mut at) = earlier.filter(|_| !req.allow_duplicates.contains(&i)) {
            at["row"] = json!(i);
            duplicates.push(at);
            report.skipped += 1;
            continue;
        }
        // The same approval rule as an expense entered by hand: until it is approved nothing pays it.
        let pending = purchasing::needs_approval(&rules.expenses, ctx.role, d.totals().total_aed);
        if pending && !d.paid().is_empty() {
            report.error("expenses", i, AppError::field("payments", "not_posted"));
            continue;
        }
        valid.push((d, date, pending.then(|| "pending".to_string())));
    }
    if let Some(mut tx) = tx.filter(|_| !valid.is_empty()) {
        insert_expenses(&ctx, &valid, Some(ctx.auth.user_id), &mut tx).await?;
        ctx.audit_tx(&mut tx, "data.imported", json!({ "expenses": valid.len() })).await?;
        tx.commit().await?;
    }
    Ok(Json(json!({ "dry_run": req.dry_run, "created": { "expenses": valid.len() }, "skipped": report.skipped,
                    "duplicates": duplicates, "rates": rates, "applied": applied, "errors": report.errors })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BackupIn {
    backup: Value,
    dry_run: bool,
}

/// The legacy import has no cheque register. Only full backups can substantiate a return.
pub(crate) fn restored_payments(
    doc: &InvoiceDoc,
    issued: bool,
    filed: &[(Date, Date)],
    register: Option<(Uuid, &HashMap<Uuid, crate::cheques::ChequeData>)>,
) -> AppResult<()> {
    let invalid = || AppError::field("payments", "invalid");
    let mut held = HashMap::new();
    // What each card payment (its Stripe payment intent) holds: its receipt, less chargebacks, plus disputes won.
    let mut card: HashMap<&str, Decimal> = HashMap::new();
    fn intent(p: &invoices::Payment) -> Option<&str> {
        p.reference.as_deref().and_then(|r| r.split(" · ").next()).map(str::trim).filter(|i| i.starts_with("pi_"))
    }
    for p in &doc.payments {
        let date = v::parse_date(&p.date).ok_or_else(invalid)?;
        // Older payment providers retained trailing zeroes. Test the value in
        // fils without rounding a genuine fraction or rewriting a filed document.
        if !issued || p.amount.is_zero() || p.amount.normalize().scale() > 2 || p.method.trim().is_empty() {
            return Err(invalid());
        }
        if filed.iter().any(|(s, e)| *s <= date && date <= *e) {
            return Err(AppError::field("payments", "period_locked"));
        }
        if p.amount.is_sign_positive() {
            if p.reverse_settlement {
                return Err(invalid());
            }
            if let Some(id) = p.cheque
                && !register.is_some_and(|(_, cheques)| {
                    cheques.get(&id).is_some_and(|c| c.collected(p.id)) && p.deposit.is_some()
                })
                && held.insert(id, p).is_some()
            {
                return Err(invalid());
            }
            let won = p.reference.as_deref().is_some_and(|r| r.contains(" · "));
            if let Some(i) = intent(p).filter(|_| p.provider.as_deref() == Some("stripe") || won) {
                *card.entry(i).or_default() += p.amount;
            }
            continue;
        }
        // A card chargeback (`bank::match_chargeback`) takes back no more than its payment intent holds.
        if p.cheque.is_none() && doc.input.kind == "invoice" && p.applied_with.is_none() && p.deposit.is_none() {
            let left = intent(p).and_then(|i| card.get_mut(i)).ok_or_else(invalid)?;
            *left += p.amount;
            if *left < Decimal::ZERO {
                return Err(invalid());
            }
            continue;
        }
        // The register returns exactly what it last received, then may settle again (partial
        // payment or re-presentation). Older returns predate the exchange-rounding flag.
        let (invoice, cheques) = register.ok_or_else(invalid)?;
        let id = p.cheque.ok_or_else(invalid)?;
        let cheque = cheques.get(&id).ok_or_else(invalid)?;
        let receipt = held.remove(&id).ok_or_else(invalid)?;
        if doc.input.kind != "invoice"
            || cheque.currency != doc.input.currency
            || cheque.security
            || receipt.applied_with.is_some()
            || p.applied_with.is_some()
            || receipt.method != "20"
            || p.method != "20"
            || receipt.amount != -p.amount
            || receipt.date > p.date
            || receipt.deposit.is_some()
            || p.deposit.is_some()
            || !cheque.links.iter().any(|l| l.kind == "invoice" && l.id == invoice && l.amount >= receipt.amount)
            || !cheque.history.iter().any(|e| {
                e.date == p.date && matches!(e.status.as_str(), "bounced" | "returned" | "partly_paid" | "cancelled")
            })
        {
            return Err(invalid());
        }
    }
    Ok(())
}

/// A restored issued invoice must keep closed books unchanged, including its revenue-recognition dates.
fn restored_postings(
    doc: &InvoiceDoc,
    kind: &str,
    filed: &[(Date, Date)],
    excise: &crate::excise::FiledGoods,
) -> AppResult<()> {
    let now = OffsetDateTime::now_utc();
    let s = invoices::Stored {
        id: Uuid::nil(),
        kind: kind.into(),
        status: "issued".into(),
        number: None,
        doc: doc.clone(),
        imported: None,
        created_at: now,
        updated_at: now,
    };
    if crate::excise::moves_goods(&s)
        && let Some(date) = v::parse_date(invoices::stock_day(&s))
        && excise.contains(date, doc.input.lines.iter().filter_map(|line| line.item_id))
    {
        return Err(AppError::field("stock_release_date", "period_locked"));
    }
    if invoices::posting_dates(&s).iter().any(|d| filed.iter().any(|(start, end)| start <= d && d <= end)) {
        return Err(AppError::field("issue_date", "period_locked"));
    }
    Ok(())
}

/// Highest numeric suffix among `numbers` that start with `prefix` (e.g. INV-00042 → 42).
fn max_sequence<'a>(numbers: impl Iterator<Item = &'a str>, prefix: &str) -> i64 {
    // Don't let an arbitrary external identifier exhaust a BIGINT counter.
    numbers
        .filter_map(|n| n.strip_prefix(prefix))
        .filter(|s| s.trim_start_matches('0').len() <= 18 && s.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|s| s.parse().ok())
        .max()
        .unwrap_or(0)
}

/// All document kinds share the same unique (company_id, number). An imported sale can occupy
/// a self-billing number, just as a migrated credit may use the company's current sale prefix.
pub(crate) async fn advance_sequences<'a>(
    tx: &mut sqlx::PgConnection,
    company: Uuid,
    profile: &crate::company::CompanyProfile,
    numbers: impl Iterator<Item = &'a str> + Clone,
) -> AppResult<()> {
    let high = |prefix| max_sequence(numbers.clone(), prefix);
    sqlx::query(
        "UPDATE companies SET invoice_seq = GREATEST(invoice_seq, $2), credit_note_seq = GREATEST(credit_note_seq, $3), \
         self_billing_seq = GREATEST(self_billing_seq, $4), self_billing_credit_seq = GREATEST(self_billing_credit_seq, $5) \
         WHERE id = $1",
    )
    .bind(company)
    .bind(high(&profile.invoice_prefix))
    .bind(high(&profile.credit_note_prefix))
    .bind(high(invoices::SELF_BILLING_PREFIX))
    .bind(high(invoices::SELF_BILLING_CREDIT_PREFIX))
    .execute(tx)
    .await?;
    Ok(())
}

async fn import_backup(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<BackupIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let b = req.backup;
    if b["format"] != BACKUP_FORMAT || b["version"] != 1 {
        return Err(AppError::field("backup", "invalid"));
    }
    let list = |k: &str| b[k].as_array().cloned().unwrap_or_default();
    let (raw_customers, raw_invoices, raw_expenses) = (list("customers"), list("invoices"), list("expenses"));
    too_many(raw_customers.len().max(raw_invoices.len()).max(raw_expenses.len()))?;
    // The hold lives on the original invoice. A merge can skip either side,
    // so reject the entire merge before the credit could become spendable.
    if raw_invoices.iter().any(|row| {
        row["doc"]["online_refunds"]
            .as_array()
            .is_some_and(|refunds| refunds.iter().any(|r| r["status"] == "pending" && !r["credit_note_id"].is_null()))
    }) {
        return Err(AppError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "pending_backup_refund",
            "The backup includes a pending credit note refund. Resolve it and export again or restore a full backup.",
        ));
    }
    let mut report = Report::default();

    // A concurrent restore must see the first import before planning any linked records.
    let write = if req.dry_run { None } else { Some(ctx.begin_exclusive(&st.db).await?) };

    // Customers: map the backup's ids to new (or already existing) customers.
    let mut index = CustomerIndex::new(&customers::load_all(&st.db, &ctx).await?);
    let mut id_map: HashMap<Uuid, Uuid> = HashMap::new();
    let mut new_customers = Vec::new();
    for (i, row) in raw_customers.into_iter().enumerate() {
        let old: Option<Uuid> = row["id"].as_str().and_then(|s| s.parse().ok());
        match customer_row(row) {
            Err(e) => report.error("customers", i, e),
            Ok(d) => {
                let id = match index.find(&d) {
                    Err(e) => {
                        report.error("customers", i, e);
                        continue;
                    }
                    Ok(Some(existing)) => {
                        report.skipped += 1;
                        existing
                    }
                    Ok(None) => {
                        let id = Uuid::now_v7();
                        index.add(&d, id);
                        new_customers.push((id, d));
                        id
                    }
                };
                if let Some(old) = old {
                    id_map.insert(old, id);
                }
            }
        }
    }

    // Invoices: drafts become drafts; issued documents keep their number, UUID and snapshots.
    let filed = filings::filed_vat_periods(&st.db, ctx.id).await?;
    let excise = crate::excise::FiledGoods::load(&st, &ctx, None).await?;
    // Draft IDs are stable across backups of the source company. Compare both the original row
    // and earlier imports into this company, even after issuance or a move to the trash.
    let mut numbers = HashMap::new();
    let mut sources = HashMap::new();
    for (id, number, source) in sqlx::query_as::<_, (Uuid, Option<String>, Option<Uuid>)>(
        "SELECT id, number, legacy_draft_id FROM invoices WHERE company_id = $1",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?
    {
        sources.insert(id, id);
        if let Some(old) = source {
            sources.insert(old, id);
        }
        if let Some(n) = number {
            numbers.insert(n, id);
        }
    }
    // Backup id → id here (new, or the existing document a duplicate was matched to).
    let mut doc_ids: HashMap<Uuid, Uuid> = HashMap::new();
    let mut new_invoices = Vec::new();
    for (i, row) in raw_invoices.into_iter().enumerate() {
        // Brought over at a cut-over: only meaningful with their opening journal, which this partial
        // restore does not bring back; restoring them as ordinary documents would book them twice.
        if row["imported_cutover"].is_string() {
            report.error("invoices", i, AppError::field("imported_cutover", "not_restorable"));
            continue;
        }
        let kind = row["kind"].as_str().unwrap_or_default().to_string();
        let status = row["status"].as_str().unwrap_or_default().to_string();
        let number = row["number"].as_str().map(str::to_string);
        let old_id: Option<Uuid> = row["id"].as_str().and_then(|s| s.parse().ok());
        let id = Uuid::now_v7();
        let parsed: Result<InvoiceDoc, _> = serde_json::from_value(row["doc"].clone());
        let result: AppResult<(Uuid, Option<InvoiceDoc>)> = (|| {
            let mut doc = parsed.map_err(|_| AppError::field("doc", "invalid"))?;
            if !["invoice", "credit_note"].contains(&kind.as_str()) || !["draft", "issued"].contains(&status.as_str()) {
                return Err(AppError::field("status", "invalid"));
            }
            // The row's kind is the document's: a credit note row holding an invoice would book it backwards.
            if doc.input.kind != kind {
                return Err(AppError::field("kind", "invalid"));
            }
            doc.input.customer_id = doc.input.customer_id.and_then(|c| id_map.get(&c).copied());
            if status == "draft" && doc.input.customer_id.is_none() {
                return Err(AppError::field("customer_id", "invalid"));
            }
            invoices::normalize_document(&mut doc.input, status == "issued");
            // An issued document keeps its buyer frozen in `doc.customer`: its customer may have been deleted
            // since (deleted customers are not in the file), so it comes back without one.
            let detached = status == "issued" && doc.customer.is_some() && doc.input.customer_id.is_none();
            match invoices::validate(&doc.input) {
                Err(AppError::Validation(f)) if status == "issued" => {
                    // Older summaries without a supply date keep their posting. A draft
                    // must supply the date before it can be issued.
                    let rest: Vec<_> = f
                        .into_iter()
                        .filter(|(k, code)| {
                            *code != "required" || !(k == "supply_date" || (detached && k == "customer_id"))
                        })
                        .collect();
                    if !rest.is_empty() {
                        return Err(AppError::Validation(rest));
                    }
                }
                r => r?,
            }
            if status == "issued" {
                invoices::credits::restored_values(&doc)?;
            }
            // The cheque register is not in this file (the full backup has it): a cheque's payments come back as the money
            // it brought, a bank payment on the day it cleared; held, bounced or returned, nothing.
            doc.payments = std::mem::take(&mut doc.payments)
                .into_iter()
                .filter_map(|p| match (p.cheque, p.deposit.clone()) {
                    (None, _) => Some(invoices::Payment { voucher: None, voucher_balance: None, ..p }),
                    (Some(_), Some(d)) if p.amount > rust_decimal::Decimal::ZERO => Some(invoices::Payment {
                        date: d.date,
                        account: Some(d.account),
                        deposit: None,
                        cheque: None,
                        reverse_settlement: false,
                        voucher: None,
                        voucher_balance: None,
                        ..p
                    }),
                    _ => None,
                })
                .collect();
            restored_payments(&doc, status == "issued", &filed, None)?;
            // Bad debts written off (`vat_records`): only on issued invoices, each within what was open and booked to
            // the bad-debts account's ten codes (`ledger::role_code`).
            let fair = |w: &invoices::WriteOff| {
                w.amount > rust_decimal::Decimal::ZERO
                    && w.amount.scale() <= 2
                    && v::parse_date(&w.date).is_some()
                    && w.account.parse::<u32>().is_ok_and(|c| {
                        let role: u32 = crate::ledger::acct::BAD_DEBTS.parse().unwrap_or_default();
                        (role..role + 10).contains(&c)
                    })
            };
            if !doc.write_offs.is_empty()
                && (status != "issued"
                    || kind != "invoice"
                    || !doc.write_offs.iter().all(fair)
                    || !doc.bad_debts().consistent)
            {
                return Err(AppError::field("write_offs", "invalid"));
            }
            if status == "issued" {
                let n = number.clone().ok_or_else(|| AppError::field("number", "required"))?;
                if doc.uuid.is_none() || doc.customer.is_none() || doc.seller.is_none() {
                    return Err(AppError::field("doc", "invalid"));
                }
                restored_postings(&doc, &kind, &filed, &excise)?;
                if let Some(&existing) = numbers.get(&n) {
                    return Ok((existing, None)); // already present: skip
                }
                numbers.insert(n, id);
            } else {
                let source = old_id.ok_or_else(|| AppError::field("id", "invalid"))?;
                if let Some(&existing) = sources.get(&source) {
                    return Ok((existing, None));
                }
                sources.insert(source, id);
                // What issuing sets is no draft's, whatever the file says.
                doc = InvoiceDoc {
                    input: doc.input,
                    payments: doc.payments,
                    created_by: doc.created_by,
                    fx_source: doc.fx_source,
                    replaces: doc.replaces,
                    ..Default::default()
                };
            }
            Ok((id, Some(doc)))
        })();
        match result {
            Err(e) => report.error("invoices", i, e),
            Ok((id, doc)) => {
                if let Some(old) = old_id {
                    doc_ids.insert(old, id);
                }
                match doc {
                    None => report.skipped += 1,
                    Some(doc) => {
                        let source = old_id.filter(|_| status == "draft");
                        let number = number.filter(|_| status == "issued");
                        new_invoices.push((id, kind, status, number, doc, source))
                    }
                }
            }
        }
    }
    // Applied credit and the invoice a credit or debit note refers to point at the backup's ids. A credit applied with
    // a document that is not restored now (a duplicate kept as it was, or a row that failed) is dropped: the
    // other half of the pair would be missing, so the credit stays open to apply again.
    let remap = |id: Uuid| doc_ids.get(&id).copied().unwrap_or(id);
    let restored: std::collections::HashSet<Uuid> = new_invoices.iter().map(|(id, ..)| *id).collect();
    for (_, _, _, _, doc, _) in &mut new_invoices {
        doc.payments.retain(|p| p.applied_with.is_none_or(|w| restored.contains(&remap(w))));
        for p in &mut doc.payments {
            p.applied_with = p.applied_with.map(remap);
        }
        for id in [&mut doc.replaces, &mut doc.reissued_as, &mut doc.dispatched_by].into_iter().flatten() {
            *id = remap(*id);
        }
        for refund in &mut doc.online_refunds {
            refund.credit_note_id = refund.credit_note_id.map(remap);
        }
        for c in [doc.input.credit_note.as_mut(), doc.input.debit_note.as_mut()].into_iter().flatten() {
            c.original_invoice_id = c.original_invoice_id.map(remap);
            // A goods return can draw paid duty from every credited sale.
            for r in &mut c.references {
                r.invoice_id = r.invoice_id.map(remap);
            }
        }
        for part in doc.input.lines.iter_mut().flat_map(|l| &mut l.margin_credit) {
            part.sale = remap(part.sale);
        }
    }

    let mut new_sources = Vec::new();
    let mut new_expenses = Vec::new();
    for (i, row) in raw_expenses.into_iter().enumerate() {
        let old_id = row["id"].as_str().and_then(|id| id.parse::<Uuid>().ok());
        if row["imported_cutover"].is_string() {
            report.error("expenses", i, AppError::field("imported_cutover", "not_restorable"));
            continue;
        }
        // A non-posting purchase must never turn into a posted bill on restore.
        let approval = match &row["approval"] {
            Value::Null => None,
            Value::String(a) if matches!(a.as_str(), "pending" | "rejected" | "expected") => Some(a.clone()),
            _ => {
                report.error("expenses", i, AppError::field("approval", "invalid"));
                continue;
            }
        };
        let (mut d, date) = match expense_row(row, &filed, true) {
            Err(e) => {
                report.error("expenses", i, e);
                continue;
            }
            Ok(p) => p,
        };
        if let Err(e) = crate::ledger::check_accounts(&st, &ctx, &mut d, None).await {
            report.error("expenses", i, e);
            continue;
        }
        if !unlinked(&mut d, approval.is_some()) {
            report.skipped += 1;
            continue;
        }
        new_sources.push(old_id);
        new_expenses.push((d, date, approval));
    }

    // Match each existing purchase just once (pending, expected and rejected ones too; a reversed purchase is out of
    // the books), read under the lock every save of a numbered purchase takes. A confirmed duplicate in the file
    // survives, and a second merge (even one already running) adds nothing.
    let mut write = write;
    let existing = match write.as_deref_mut() {
        Some(tx) => expenses::documents_locked(tx, &ctx).await?,
        None => expenses::load_range_all(&st, &ctx, None, None).await?,
    };
    let mut here: HashMap<ExpenseKey, Vec<Uuid>> = HashMap::new();
    for e in existing.into_iter().filter(|e| e.data.reversal.is_none()) {
        here.entry(expense_key(&e.data)).or_default().push(e.id);
    }
    // A margin sale keeps its purchase: the backup's id → the purchase here (matched, or inserted below).
    let mut source_ids = HashMap::new();
    let (sources, rows) = (std::mem::take(&mut new_sources), std::mem::take(&mut new_expenses));
    for (old_id, row) in sources.into_iter().zip(rows) {
        if let Some(id) = here.get_mut(&expense_key(&row.0)).and_then(Vec::pop) {
            if let Some(old) = old_id {
                source_ids.insert(old, id);
            }
            report.skipped += 1;
        } else {
            new_sources.push(old_id);
            new_expenses.push(row);
        }
    }

    if let Some(mut tx) = write {
        let profile = ctx.profile(&st.db).await?;
        insert_customers(&st, &ctx, &new_customers, &index, &mut tx).await?;
        // The submitter is not in the backup: any admin may decide on restored pending expenses.
        let inserted = insert_expenses(&ctx, &new_expenses, None, &mut tx).await?;
        for (old, id) in new_sources.into_iter().zip(inserted) {
            if let Some(old) = old {
                source_ids.insert(old, id);
            }
        }
        // Keep a margin sale attached to its purchase, including a bill already here.
        for line in new_invoices.iter_mut().flat_map(|(_, _, _, _, doc, _)| &mut doc.input.lines) {
            for source in &mut line.margin_sources {
                if let Some(new) = source_ids.get(source) {
                    *source = *new;
                }
            }
        }
        for (id, kind, status, number, doc, source) in &new_invoices {
            crate::review::consider_in(&mut tx, &ctx, "invoice", *id, Some("import")).await?;
            sqlx::query(
                "INSERT INTO invoices (id, company_id, kind, status, number, data, legacy_draft_id) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(ctx.id)
            .bind(kind)
            .bind(status)
            .bind(number)
            .bind(seal_doc(&ctx.dek, "invoices", *id, doc))
            .bind(source)
            .execute(&mut *tx)
            .await?;
            for p in doc.payments.iter().filter(|p| p.applied_with.is_none()) {
                crate::aml::after_save(&mut tx, &ctx, &invoices::payment_movement(doc, p)).await?;
            }
        }
        advance_sequences(&mut tx, ctx.id, &profile, new_invoices.iter().filter_map(|(_, _, _, n, ..)| n.as_deref()))
            .await?;
        let details = json!({ "format": "backup", "customers": new_customers.len(), "invoices": new_invoices.len(), "expenses": new_expenses.len() });
        ctx.audit_tx(&mut tx, "data.imported", details).await?;
        tx.commit().await?;
        // Tax calendar: only when this company has none yet.
        let t = &b["company"]["tax_settings"];
        if filings::settings(&st.db, ctx.id).await?.is_none() && t.is_object() {
            let anchor = t["vat_first_period_start"].as_str().and_then(v::parse_date);
            let first = t["vat_first_period_end"]
                .as_str()
                .and_then(v::parse_date)
                .filter(|d| Some(*d) >= anchor && d.next_day().is_some_and(|n| n.day() == 1));
            let last =
                t["vat_final_period_end"].as_str().and_then(v::parse_date).filter(|d| Some(*d) >= first.or(anchor));
            let anchor = anchor.filter(|d| d.day() == 1 || first.is_some());
            let months = t["vat_period_months"].as_i64().filter(|m| [1, 3, 12].contains(m));
            let ct = t["ct_year_end_month"].as_i64().filter(|m| (1..=12).contains(m));
            let ct_start = t["ct_first_period_start"].as_str().and_then(v::parse_date);
            let ct_end = t["ct_first_period_end"].as_str().and_then(v::parse_date);
            let changes = serde_json::from_value::<Vec<filings::CtTransition>>(
                t.get("ct_transitions").cloned().unwrap_or_else(|| json!([])),
            );
            let periods = serde_json::from_value::<Vec<filings::VatChange>>(
                t.get("vat_changes").cloned().unwrap_or_else(|| json!([])),
            )
            .ok()
            .filter(|c| {
                c.len() <= 50 && filings::invalid_vat_change(c, anchor.filter(|_| first.is_some()), last).is_none()
            });
            let mut tx = ctx.begin_exclusive(&st.db).await?;
            let natural = crate::corporate_tax::profile_on(&mut *tx, &ctx).await?.entity
                == crate::corporate_tax::Entity::NaturalPerson;
            if let (Some(a), Some(m), Some(c), Ok(changes), Some(periods)) = (anchor, months, ct, changes, periods)
                && ct_start.is_some() == ct_end.is_some()
                && filings::valid_ct_calendar(c as i32, ct_start.zip(ct_end), &changes, natural)
            {
                let old = filings::calendar_in(&mut tx, ctx.id).await?;
                if old != (c as i32, ct_start.zip(ct_end), changes.clone()) {
                    crate::ledger::keep_closed_years(&st, &ctx, &mut tx, old).await?;
                }
                sqlx::query("UPDATE companies SET vat_period_months = $2, vat_first_period_start = $3, ct_year_end_month = $4, vat_first_period_end = $5, vat_final_period_end = $6, ct_first_period_start=$7, ct_first_period_end=$8, ct_transitions=$9, ct_uae_formation=$10, vat_changes=$11 WHERE id=$1 AND vat_period_months IS NULL")
                    .bind(ctx.id)
                    .bind(m as i32)
                    .bind(a)
                    .bind(c as i32)
                    .bind(first)
                    .bind(last)
                    .bind(ct_start)
                    .bind(ct_end)
                    .bind(sqlx::types::Json(changes))
                    .bind(t["ct_uae_formation"].as_bool().unwrap_or(false))
                    .bind(sqlx::types::Json(periods))
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        }
    }
    Ok(Json(json!({
        "dry_run": req.dry_run,
        "created": { "customers": new_customers.len(), "invoices": new_invoices.len(), "expenses": new_expenses.len() },
        "skipped": report.skipped,
        "errors": report.errors,
    })))
}

// ---------------------------------------------------------------------------
// Report tables (tax schedules) as CSV, XLSX or PDF
// ---------------------------------------------------------------------------

/// A report table as a download in `format` ("csv", "xlsx" or "pdf"); `name` is the file name
/// without extension. PDF rendering runs off the async threads.
pub async fn table(
    format: &str,
    name: &str,
    title: &str,
    notes: Vec<String>,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
) -> AppResult<Response> {
    let (mime, body) = match format {
        "csv" => ("text/csv; charset=utf-8", table_csv(&header, &rows).into_bytes()),
        "xlsx" => (XLSX_TYPE, xlsx(&[table_sheet(title, notes, header, rows)])),
        "pdf" => ("application/pdf", table_pdf(title, notes, header, rows).await?),
        _ => return Err(AppError::field("format", "invalid")),
    };
    Ok(download(mime, format!("{name}.{format}"), body))
}

pub(crate) fn table_csv(header: &[String], rows: &[Vec<String>]) -> String {
    csv(header, rows.iter().map(|r| r.iter().map(|c| json!(c)).collect()))
}

/// The worksheet of a table: a column is numeric when every filled cell is a decimal, except identifiers a spreadsheet
/// would mangle (whole numbers of more than 11 digits such as TRNs, or multi-digit codes with a leading zero).
pub(crate) fn table_sheet(title: &str, notes: Vec<String>, header: Vec<String>, rows: Vec<Vec<String>>) -> Sheet {
    let is_num = |v: &str| {
        if v.bytes().all(|b| b.is_ascii_digit()) && (v.len() > 11 || (v.len() > 1 && v.starts_with('0'))) {
            return false;
        }
        v.parse::<rust_decimal::Decimal>().is_ok()
    };
    let numeric = (0..header.len())
        .map(|c| rows.iter().filter_map(|r| r.get(c)).filter(|v| !v.is_empty()).all(|v| is_num(v)))
        .collect();
    Sheet { title: title.into(), note: notes.join(" · "), header, numeric, rows, strong: vec![] }
}

/// The table as a PDF, rendered off the async threads.
pub(crate) async fn table_pdf(
    title: &str,
    notes: Vec<String>,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
) -> AppResult<Vec<u8>> {
    let title = title.to_string();
    tokio::task::spawn_blocking(move || crate::pdf::table(&title, &notes, &header, &rows))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_receipts_allow_trailing_zeroes_but_not_fractional_fils() {
        let valid = |amount: &str| {
            let mut doc = InvoiceDoc::default();
            doc.input.kind = "invoice".into();
            doc.payments.push(invoices::Payment {
                id: Uuid::now_v7(),
                date: "2026-03-01".into(),
                method: "54".into(),
                amount: amount.parse().unwrap(),
                online: true,
                reference: Some("P-100".into()),
                ..Default::default()
            });
            restored_payments(&doc, true, &[], None).is_ok()
        };
        assert!(valid("105.000"));
        assert!(valid("105.0100"));
        assert!(!valid("105.001"));
    }

    /// A chargeback (`bank::match_chargeback`) reverses a Stripe receipt of the invoice, at most what it holds.
    #[test]
    fn a_card_chargeback_reverses_its_receipt() {
        let mut doc = InvoiceDoc::default();
        doc.input.kind = "invoice".into();
        let receipt = invoices::Payment {
            id: Uuid::now_v7(),
            date: "2026-11-12".into(),
            method: "54".into(),
            amount: 100.into(),
            reference: Some("pi_2".into()),
            provider: Some("stripe".into()),
            online: true,
            ..Default::default()
        };
        let line = |amount: i64| invoices::Payment {
            id: Uuid::now_v7(),
            date: "2026-12-01".into(),
            method: "54".into(),
            amount: amount.into(),
            reference: Some(format!("pi_2 · {}", Uuid::now_v7())),
            account: Some("1011".into()),
            reverse_settlement: amount < 0,
            ..Default::default()
        };
        let valid = |payments: Vec<invoices::Payment>| {
            restored_payments(&InvoiceDoc { payments, ..doc.clone() }, true, &[], None).is_ok()
        };
        assert!(valid(vec![receipt.clone(), line(-100)]));
        assert!(valid(vec![receipt.clone(), line(-100), line(100), line(-60)]), "won, then charged back in part");
        assert!(!valid(vec![receipt.clone(), line(-101)]), "more than the charge paid");
        assert!(!valid(vec![receipt.clone(), line(-100), line(-1)]), "taken back twice");
        assert!(!valid(vec![line(-100)]), "no receipt to reverse");
        let other = invoices::Payment { reference: Some("pi_9".into()), ..receipt };
        assert!(!valid(vec![other, line(-100)]), "another payment's");
    }

    #[test]
    fn only_a_matching_cheque_receipt_can_be_returned() {
        let invoice = Uuid::now_v7();
        let cheque = Uuid::now_v7();
        let mut doc = InvoiceDoc::default();
        doc.input.kind = "invoice".into();
        let receipt = invoices::Payment {
            id: Uuid::now_v7(),
            date: "2026-10-01".into(),
            method: "20".into(),
            cheque: Some(cheque),
            amount: 100.into(),
            ..Default::default()
        };
        let returned = invoices::Payment {
            id: Uuid::now_v7(),
            date: "2026-10-02".into(),
            amount: -receipt.amount,
            reverse_settlement: true,
            ..receipt.clone()
        };
        let register = HashMap::from([(
            cheque,
            crate::cheques::ChequeData {
                currency: doc.input.currency.clone(),
                links: vec![crate::cheques::Link {
                    kind: "invoice".into(),
                    id: invoice,
                    amount: receipt.amount,
                    ..Default::default()
                }],
                history: vec![crate::cheques::Event {
                    date: returned.date.clone(),
                    status: "bounced".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )]);
        let valid = |d: &InvoiceDoc| restored_payments(d, true, &[], Some((invoice, &register))).is_ok();
        doc.payments = vec![receipt, returned.clone()];
        assert!(valid(&doc));
        assert!(restored_payments(&doc, true, &[], None).is_err());
        assert!(restored_payments(&doc, true, &[], Some((Uuid::now_v7(), &register))).is_err());
        doc.payments[1].reverse_settlement = false;
        assert!(valid(&doc), "older returns keep their original exchange rounding");
        doc.payments.push(returned);
        assert!(!valid(&doc), "cannot return a receipt twice");
        doc.payments.pop();
        doc.payments[1].amount = (-99).into();
        assert!(!valid(&doc), "wrong amount");
        doc.payments.remove(0);
        assert!(!valid(&doc), "no receipt");
    }

    /// B001: rows of one supplier document (same supplier, number and date) become one purchase with a line per row;
    /// other rows stay as they are, each named by its first row.
    #[test]
    fn rows_of_one_bill_become_lines() {
        let row = |n: &str, date: &str, desc: &str, net: &str, treatment: &str| {
            json!({ "date": date, "supplier_name": "Gulf Supplies", "supplier_trn": "100222333444003", "document_number": n,
                    "description": desc, "net_amount": net, "vat_amount": "0", "treatment": treatment, "category": "office" })
        };
        let rows = vec![
            row("GS-1", "2026-11-20", "Shelving", "1000", "standard"),
            row("GS-2", "2026-11-20", "Other bill", "10", "zero"),
            row("gs-1 ", "2026-11-20", "Insurance", "500", "exempt"),
            row("GS-1", "2026-11-21", "Same number, another day", "5", "zero"),
            row("GS-1", "2026-11-20", "Shelving", "1000", "standard"),
        ];
        let grouped: Vec<_> = group_lines(rows).into_iter().map(|(i, r)| (i, r.unwrap())).collect();
        // The copied row (4) stays a document of its own, for the duplicate rule to flag.
        assert_eq!(grouped.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1, 3, 4]);
        let lines = grouped[0].1["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            (lines[0]["description"].as_str(), lines[1]["treatment"].as_str()),
            (Some("Shelving"), Some("exempt"))
        );
        assert!(grouped[1].1.get("lines").is_none() && grouped[2].1.get("lines").is_none());
        assert!(grouped[3].1.get("lines").is_none());
        let mut d: ExpenseData = serde_json::from_value(grouped[0].1.clone()).unwrap();
        d.normalize();
        assert_eq!((d.net_amount.to_string(), d.lines.len()), ("1500".to_string(), 2));
    }

    #[test]
    fn members_of_a_vat_group_are_told_apart() {
        let customer = |name: &str, tin: Option<&str>| {
            let mut d = CustomerData {
                name: name.into(),
                legal_name: Some(name.into()),
                trn: Some("100123456700003".into()),
                tin: tin.map(str::to_string),
                ..Default::default()
            };
            d.normalize();
            d
        };
        let here = |list: &[(Uuid, CustomerData)]| {
            let list = list.iter().map(|(id, data)| Customer {
                id: *id,
                data: data.clone(),
                created_at: String::new(),
                updated_at: String::new(),
            });
            CustomerIndex::new(&list.collect::<Vec<_>>())
        };
        let (oasis, palm) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut index =
            here(&[(oasis, customer("Oasis", Some("1111111111"))), (palm, customer("Palm", Some("1222222222")))]);
        assert_eq!(index.find(&customer("oasis ", None)).unwrap(), Some(oasis), "by name");
        assert_eq!(index.find(&customer("Palm Trading", Some("1222222222"))).unwrap(), Some(palm), "by TIN");
        assert!(index.find(&customer("Dana", None)).is_err(), "either of them, or a third");
        assert_eq!(index.find(&customer("Dana", Some("1333333333"))).unwrap(), None, "a third member");
        index.add(&customer("Dana", Some("1333333333")), Uuid::from_u128(3));
        assert_eq!(index.find(&customer("Dana", None)).unwrap(), Some(Uuid::from_u128(3)));
        // One company of its own, spelled otherwise; two names in one file are two customers.
        let mut index = here(&[(oasis, customer("Oasis", None))]);
        assert_eq!(index.find(&customer("Oasis LLC", None)).unwrap(), Some(oasis));
        assert!(index.renamed(oasis, "Oasis LLC") && !index.renamed(oasis, "OASIS"));
        index = CustomerIndex::default();
        index.add(&customer("Oasis", None), oasis);
        assert_eq!(index.find(&customer("Palm", None)).unwrap(), None);
        assert!(index.has_trn(&customer("Palm", None)));
        // Two customers of one name and no TRN to tell them apart.
        let plain = |name: &str| CustomerData { name: name.into(), ..Default::default() };
        let mut index = here(&[(oasis, plain("Oasis")), (palm, plain("Oasis"))]);
        assert!(index.find(&plain("Oasis")).is_err());
    }

    #[test]
    fn grouped_imports_keep_each_customs_value_separate_from_cost() {
        let line = |name, cost, base| {
            json!({
                "date":"2026-03-31", "supplier_name":"Gulf Supplies", "document_number":"B-1",
                "description":name, "net_amount":cost, "import_value":base, "vat_amount":"0",
                "treatment":"import_goods", "customs":"reverse_charge"
            })
        };
        let rows = group_lines(vec![line("Cans", "400", "900"), line("Bottles", "300", "400")]);
        let mut d: ExpenseData = serde_json::from_value(rows[0].1.as_ref().unwrap().clone()).unwrap();
        d.normalize();
        assert_eq!(d.vat_base_aed(), rust_decimal::Decimal::from(1300));
        assert_eq!(d.gross(), rust_decimal::Decimal::from(700));
    }

    #[test]
    fn expense_import_checks_service_and_payment_dates() {
        let closed = [(Date::MIN, v::parse_date("2026-01-31").unwrap())];
        let row = json!({
            "date": "2026-02-15", "supplier_name": "Supplier", "description": "Consulting",
            "net_amount": "100", "vat_amount": "0", "currency": "AED"
        });
        assert!(expense_row(row.clone(), &closed, false).is_ok(), "a purchase wholly in the open period is accepted");
        for fields in
            [json!({ "service_start": "2026-01-01", "service_end": "2026-01-31" }), json!({ "paid_at": "2026-01-31" })]
        {
            let mut input = row.clone();
            input.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            assert!(
                matches!(expense_row(input.clone(), &closed, false), Err(AppError::Validation(f))
                    if f.iter().any(|(key, code)| key == "date" && *code == "period_locked")),
                "the document date is open but its postings reach closed books: {input}"
            );
            assert!(expense_row(input, &[], false).is_ok(), "the same purchase is valid with the books open");
        }
    }

    #[test]
    fn invoice_restore_checks_revenue_recognition_dates() {
        let closed = [(Date::MIN, v::parse_date("2026-01-31").unwrap())];
        let mut doc = InvoiceDoc {
            input: invoices::InvoiceInput {
                issue_date: "2026-02-15".into(),
                period_start: Some("2026-01-01".into()),
                period_end: Some("2026-01-31".into()),
                lines: vec![invoices::Line {
                    quantity: rust_decimal::Decimal::ONE,
                    unit_price: rust_decimal::Decimal::from(100),
                    tax_category: "S".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            matches!(restored_postings(&doc, "invoice", &closed, &Default::default()), Err(AppError::Validation(f))
                if f.iter().any(|(key, code)| key == "issue_date" && *code == "period_locked"))
        );
        assert!(restored_postings(&doc, "invoice", &[], &Default::default()).is_ok());
        doc.input.period_start = Some("2026-02-01".into());
        doc.input.period_end = Some("2026-02-28".into());
        assert!(
            restored_postings(&doc, "invoice", &closed, &Default::default()).is_ok(),
            "revenue wholly in the open period is accepted"
        );
    }

    #[test]
    fn sequence_after_import() {
        assert_eq!(max_sequence(["INV-00007", "INV-00042", "CN-00003", "X"].into_iter(), "INV-"), 42);
        assert_eq!(max_sequence(std::iter::empty(), "INV-"), 0);
    }

    #[test]
    fn xlsx_is_a_zip_with_typed_cells() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!([0, 25, 26, 27, 701].map(column_name), ["A", "Z", "AA", "AB", "ZZ"]);
        let sheet = Sheet {
            title: "Sales / month".into(),
            note: "2026-01-01 – 2026-03-31".into(),
            header: vec!["Month".into(), "Net (AED)".into()],
            numeric: vec![false, true],
            rows: vec![vec!["2026-01".into(), "1250.50".into()], vec!["=1+2 <b>".into(), "n/a".into()]],
            strong: vec![1],
        };
        let file = xlsx(&[sheet]);
        assert!(file.starts_with(b"PK\x03\x04") && file.windows(4).any(|w| w == b"PK\x05\x06"));
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("<c r=\"B5\"><v>1250.50</v></c>"), "numbers stay numbers");
        assert!(
            text.contains("<c r=\"A6\" s=\"1\" t=\"inlineStr\"><is><t>=1+2 &lt;b&gt;</t>"),
            "text is never a formula"
        );
        assert!(text.contains("<c r=\"B6\" s=\"1\" t=\"inlineStr\"><is><t>n/a</t>"), "a non-number stays text");
        assert!(text.contains("<sheet name=\"1. Sales  month\""), "sheet names drop / and get a number");
        let quoted = Sheet {
            title: "Top customer by 'Dubai Mall' revenue".into(),
            note: String::new(),
            header: Vec::new(),
            numeric: Vec::new(),
            rows: Vec::new(),
            strong: Vec::new(),
        };
        let text = String::from_utf8_lossy(&xlsx(&[quoted])).into_owned();
        assert!(
            text.contains("<sheet name=\"1. Top customer by 'Dubai Mall\""),
            "no trailing apostrophe after the cut"
        );
    }

    #[test]
    fn csv_has_bom_and_quotes() {
        let out = csv(&["a"], vec![vec![json!("x,\"y\"")]].into_iter());
        assert!(out.starts_with('\u{feff}'));
        assert!(out.contains("\"x,\"\"y\"\"\""));
    }

    /// A column of identifiers stays text in a workbook: a TRN as a number shows as 1.00123E+14, a code loses its
    /// leading zero. Amounts and counts stay numbers.
    #[test]
    fn identifiers_stay_text_in_a_workbook() {
        let header = ["TRN", "Amount", "Code", "Line"].map(String::from).to_vec();
        let rows = vec![
            vec!["100123456700003".into(), "1000.00".into(), "0501".into(), "12".into()],
            vec!["".into(), "-0.50".into(), "".into(), "0".into()],
        ];
        assert_eq!(table_sheet("Checks", vec![], header, rows).numeric, [false, true, false, true]);
    }
}
