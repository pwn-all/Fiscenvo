//! Return files (FTA "Requirements Document for Tax Accounting Software", section 3.1 and section 5: the return
//! file is produced by the software and must not be editable). The FTA has not published the encryption scheme
//! or the credential format it means, so the files are not encrypted. Instead every export of a VAT, Excise or
//! Corporate Tax return (JSON, CSV, XLSX, XML, PDF) carries a seal, an HMAC-SHA256 of its content under a key
//! only this server holds, and `check` tells whether a file is still exactly as exported (docs/TAX-FILING.md
//! "Return files"). Next to it, an Ed25519 signature of the same content under this installation's key (B162):
//! anyone with the public key (`GET /api/seal-key`, Settings → About) checks a file offline (`fiscenvo verify-seal`).
//! Only the vendor's hosted service's key says who made a file; a self-hosted key says it is unchanged since export.

use std::io::Read;

use axum::extract::State;
use axum::response::Response;
use axum::{Json, Router, routing::post};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

use crate::company::CompanyCtx;
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::filings::csv_cell;
use crate::io::{self, Sheet, XLSX_TYPE, xlsx, xml_text};
use crate::validate::Input;
use crate::{AppState, version};

const DOMAIN: &str = "fiscenvo/vat-return/v1";
const PREFIX: &str = "hmac-sha256:";
/// The public-key signature after the HMAC in a seal: `hmac-sha256:<id>:<hex>;ed25519:<id>:<base64url>`.
const ED_PREFIX: &str = "ed25519:";
/// The largest file the check reads (an FTA Audit File can be megabytes): about what the request body limit
/// (`auth::BODY_LIMIT`, 8 MiB) holds once base64-encoded.
// shortcut: a larger file cannot be checked; stream the upload if audit files grow past it.
const MAX: usize = 6_000_000;
const SHEET: &str = "xl/worksheets/sheet1.xml";
/// The line a sealed PDF ends with, after its `%%EOF`: a comment, so readers skip it.
const PDF_SEAL: &[u8] = b"\n%fiscenvo-seal ";
/// The first row of an FTA Audit File (VAT and Excise, `faf.rs`).
const FAF_START: &[u8] = b"CompInfoStart\r\n";
pub const XML_TYPE: &str = "application/xml";

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/filings/check-file", post(check_file))
}

/// The installation's public sealing key, for anyone checking a file offline (Settings → About).
pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/seal-key", axum::routing::get(seal_key))
}

/// The keys that seal return files: the HMAC key only this server checks with, and the Ed25519 key whose public half
/// anyone checks with (B162).
pub struct SealKey {
    hmac: Secret32,
    ed: ed25519_dalek::SigningKey,
}

impl SealKey {
    pub fn new(hmac: Secret32, ed_seed: &[u8; 32]) -> Self {
        Self { hmac, ed: ed25519_dalek::SigningKey::from_bytes(ed_seed) }
    }

    pub fn public(&self) -> ed25519_dalek::VerifyingKey {
        self.ed.verifying_key()
    }
}

/// A server key made on first use. Kept in the database: whoever can write there can change the filed figures
/// themselves, so the key adds no new party to trust.
async fn server_key(db: &sqlx::PgPool, name: &str) -> AppResult<Secret32> {
    sqlx::query("INSERT INTO server_keys (name, secret) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(name)
        .bind(crypto::random_bytes::<32>().as_slice())
        .execute(db)
        .await?;
    let k: Vec<u8> =
        sqlx::query_scalar("SELECT secret FROM server_keys WHERE name = $1").bind(name).fetch_one(db).await?;
    Ok(Secret32::new(k.try_into().map_err(|_| AppError::internal(format!("server_keys.{name} is not 32 bytes")))?))
}

/// The server's sealing keys: `vat_return` (HMAC) and `seal_ed25519` (the Ed25519 seed).
pub async fn key(db: &sqlx::PgPool) -> AppResult<SealKey> {
    let hmac = server_key(db, "vat_return").await?;
    Ok(SealKey::new(hmac, &*server_key(db, "seal_ed25519").await?))
}

/// Names the key in each seal, so a file sealed by another server reads as such, not as changed.
fn key_id(key: &Secret32) -> String {
    crypto::hex(&crypto::hkdf32(key.as_slice(), b"", b"fiscenvo vat return key id")[..6])
}

/// Names a public key in a seal and on Settings → About: the first 6 bytes of its SHA-256, in hex.
pub fn public_key_id(key: &ed25519_dalek::VerifyingKey) -> String {
    crypto::hex(&crypto::sha256(key.as_bytes())[..6])
}

/// What both the HMAC and the signature cover: the domain, the format and the content.
fn sealed_message(format: &str, content: &[u8]) -> Vec<u8> {
    [format!("{DOMAIN}\n{format}\n").as_bytes(), content].concat()
}

fn mac(key: &Secret32, format: &str, content: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_slice()).expect("any key length");
    m.update(&sealed_message(format, content));
    m.finalize().into_bytes().to_vec()
}

/// `hmac-sha256:<key id>:<hex>;ed25519:<public key id>:<base64url signature>` (no comma or whitespace: a CSV cell and
/// the PDF's last line hold it as it is).
fn seal(key: &SealKey, format: &str, content: &[u8]) -> String {
    use ed25519_dalek::Signer;
    let signature = key.ed.sign(&sealed_message(format, content));
    format!(
        "{PREFIX}{}:{};{ED_PREFIX}{}:{}",
        key_id(&key.hmac),
        crypto::hex(&mac(&key.hmac, format, content)),
        public_key_id(&key.public()),
        crypto::b64u(&signature.to_bytes())
    )
}

/// The Ed25519 part of a seal checked with `public`: `unchanged`, `changed`, `unknown_key` (another key signed it) or
/// `unsigned` (no signature: a file sealed before B162, which only its server checks).
fn signature_verdict(
    public: &ed25519_dalek::VerifyingKey,
    format: &str,
    content: &[u8],
    part: Option<&str>,
) -> &'static str {
    let Some((id, sig)) = part.and_then(|p| p.strip_prefix(ED_PREFIX)?.split_once(':')) else { return "unsigned" };
    if id != public_key_id(public) {
        return "unknown_key";
    }
    let valid = crypto::b64u_decode(sig)
        .and_then(|b| ed25519_dalek::Signature::from_slice(&b).ok())
        .is_some_and(|sig| public.verify_strict(&sealed_message(format, content), &sig).is_ok());
    if valid { "unchanged" } else { "changed" }
}

/// The seal's HMAC, and its signature when it has one (a file sealed before B162 has none and still checks).
fn verdict(key: &SealKey, format: &str, content: &[u8], seal: Option<&str>) -> &'static str {
    let mut parts = seal.unwrap_or_default().trim().split(';');
    let Some((id, tag)) = parts.next().and_then(|s| s.strip_prefix(PREFIX)?.split_once(':')) else {
        return "unsigned";
    };
    if id != key_id(&key.hmac) {
        return "unknown_key";
    }
    let tag = data_encoding::HEXLOWER.decode(tag.as_bytes()).unwrap_or_default();
    if !crypto::ct_eq(&tag, &mac(&key.hmac, format, content)) {
        return "changed";
    }
    match (parts.next(), parts.next()) {
        (None, _) => "unchanged",
        (Some(part), None) if signature_verdict(&key.public(), format, content, Some(part)) == "unchanged" => {
            "unchanged"
        }
        _ => "changed",
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The return's rows: its boxes, box 1's split into e-commerce and other supplies, and which of them came from the
/// previous app (`filings::previous_rows`).
fn boxes(doc: &Value) -> Vec<Value> {
    let rows =
        ["boxes", "emirate_split"].into_iter().flat_map(|key| doc["figures"][key].as_array().into_iter().flatten());
    rows.cloned().chain(crate::filings::previous_rows(&doc["figures"])).collect()
}

/// The export document (`filings::export_json`) with its seal over the compact JSON of the rest.
pub fn json(key: &SealKey, mut doc: Value) -> String {
    let s = seal(key, "json", &serde_json::to_vec(&doc).expect("serialises"));
    doc["signature"] = json!(s);
    serde_json::to_string_pretty(&doc).expect("serialises")
}

/// The boxes in EmaraTax order, then one row per detail of the return and the seal row over everything above it.
pub fn csv(key: &SealKey, doc: &Value) -> String {
    let mut out = "box,label,amount_aed,vat_aed,adjustment_aed\n".to_string();
    for b in boxes(doc) {
        out += &[&b["box"], &b["label"], &b["amount"], &b["vat"], &b["adjustment"]].map(csv_cell).join(",");
        out += "\n";
    }
    for (k, v) in details(doc) {
        out += &format!("{},{}\n", csv_cell(&json!(k)), csv_cell(&json!(v)));
    }
    seal_csv(key, out)
}

/// `body` and a last row, `"signature","<seal>"`, over everything above it (a byte order mark aside, as `check` reads).
pub fn seal_csv(key: &SealKey, body: String) -> String {
    let s = seal(key, "csv", body.strip_prefix('\u{feff}').unwrap_or(&body).as_bytes());
    body + &format!("{},{}\n", csv_cell(&json!("signature")), csv_cell(&json!(s)))
}

/// `sheet` as a workbook whose last row is the seal, over every part of the workbook but the seal's own text.
fn seal_sheet(key: &SealKey, mut sheet: Sheet) -> Vec<u8> {
    // Sealed like the check reads it: the workbook with the seal's text left out (`xlsx_parts`).
    sheet.rows.push(vec!["Signature".into(), PREFIX.into()]);
    // Our own workbook: no size limit (a long Excise return is megabytes); only an upload is bounded.
    let (content, _) = xlsx_parts(&xlsx(std::slice::from_ref(&sheet)), usize::MAX).expect("the workbook just written");
    let s = seal(key, "xlsx", &content);
    *sheet.rows.last_mut().and_then(|r| r.last_mut()).expect("the signature cell") = s;
    xlsx(&[sheet])
}

/// The seal of an FTA Audit File, kept beside it as `<file>.seal`: Appendix 5 has no field for it and nothing may
/// follow the last table (`faf::verify`), so the file the FTA reads stays exactly in its format (RD 3.1.3: "The
/// taxpayer should not be able to modify any value in the FAF").
pub fn faf_seal(key: &SealKey, csv: &[u8]) -> String {
    format!("{}\n", seal(key, "faf", csv))
}

/// `pdf` with a last line holding the seal over every byte before it.
fn seal_pdf(key: &SealKey, mut pdf: Vec<u8>) -> Vec<u8> {
    let s = seal(key, "pdf", &pdf);
    pdf.extend_from_slice(PDF_SEAL);
    pdf.extend_from_slice(s.as_bytes());
    pdf.push(b'\n');
    pdf
}

/// A return's table (the Excise EX200 with its declarations, the Corporate Tax transfer pricing schedule) as a
/// sealed CSV, XLSX or PDF named `name`.
pub async fn table(
    key: &SealKey,
    format: &str,
    name: &str,
    title: &str,
    notes: Vec<String>,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
) -> AppResult<Response> {
    let (mime, body) = match format {
        "csv" => ("text/csv; charset=utf-8", seal_csv(key, io::table_csv(&header, &rows)).into_bytes()),
        "xlsx" => (XLSX_TYPE, seal_sheet(key, io::table_sheet(title, notes, header, rows))),
        "pdf" => ("application/pdf", seal_pdf(key, io::table_pdf(title, notes, header, rows).await?)),
        _ => return Err(AppError::field("format", "invalid")),
    };
    Ok(io::download(mime, format!("{name}.{format}"), body))
}

/// Records of the company (the audit trail, the amendments of records) as a sealed file named `name`: `csv` (a row per
/// record with `columns`, nested values as JSON, then the seal row) or `json` (the records under `rows`, with the
/// company, the dates and the software, and the `signature`). "Check a return file" reads both.
pub async fn sealed_list(
    st: &AppState,
    ctx: &CompanyCtx,
    (format, name, list): (&str, &str, &str),
    (from, to): (Option<&str>, Option<&str>),
    columns: &[&str],
    rows: Vec<Value>,
) -> AppResult<Response> {
    let key = key(&st.db).await?;
    let profile = ctx.profile(&st.db).await?;
    let (mime, ext, body) = match format {
        "csv" => ("text/csv; charset=utf-8", "csv", list_csv(&key, columns, &rows).into_bytes()),
        "json" => {
            let doc = json!({
                "list": list, "company": profile.legal_name, "trn": profile.trn, "from": from, "to": to,
                "generator": version::product(), "generated_at": crate::rfc3339(time::OffsetDateTime::now_utc()),
                "rows": rows,
            });
            ("application/json", "json", json(&key, doc).into_bytes())
        }
        _ => return Err(AppError::field("format", "invalid")),
    };
    Ok(io::download(mime, format!("{name}.{ext}"), body))
}

/// Records as a sealed CSV: a row per record with `columns`, nested values as JSON, then the seal row.
pub fn list_csv(key: &SealKey, columns: &[&str], rows: &[Value]) -> String {
    let mut out = list_header(columns);
    for row in rows {
        out += &list_row(columns, row);
    }
    seal_csv(key, out)
}

pub(crate) fn list_header(columns: &[&str]) -> String {
    columns.iter().map(|c| csv_cell(&json!(c))).collect::<Vec<_>>().join(",") + "\n"
}

pub(crate) fn list_row(columns: &[&str], row: &Value) -> String {
    let cell = |c: &&str| match &row[*c] {
        v @ (Value::Object(_) | Value::Array(_)) => csv_cell(&json!(v.to_string())),
        v => csv_cell(v),
    };
    columns.iter().map(cell).collect::<Vec<_>>().join(",") + "\n"
}

// ---------------------------------------------------------------------------
// Tax archive (B099)
// ---------------------------------------------------------------------------

/// The least the archive keeps: the same records support the Corporate Tax return, kept 7 years after the Tax Period
/// (Decree-Law 47/2022 Art. 56(1)); VAT and Excise alone ask for 5 (Cabinet Decision 74/2023 Art. 3(1)(a)).
/// For longer duties, e.g. 15 years for real estate VAT, extend the folder's retention.
pub const ARCHIVE_YEARS: u32 = 7;

/// The period's audit file with its seal, the return's sealed files and the period's audit trail, kept in Files →
/// "Tax archive/<return>" when a VAT or Excise return is filed (FTA Requirements Document 3.1.3: the FAF when data is
/// archived). Never stops the filing: a failure is logged, the automation run makes what is missing (`automate`, `late`)
/// and "Archive" on the return makes it again. The return's own files hold the approved figures whenever they are made;
/// the audit file is of the books as they are, so an archive made late says when those give other figures (`differs`).
pub async fn archive_return(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    p: crate::filings::Period,
    late: bool,
) -> AppResult<Vec<uuid::Uuid>> {
    let folder = period_folder(st, ctx, kind, p).await?;
    let mut ids = Vec::new();
    // One audit file for each part of the representative's period a VAT group's membership did not change within
    // (`faf_ranges`), a member's of the days its return reported (`own_days`, kept with it: also restored); one that
    // cannot be made does not keep the return's own files out of the archive.
    let ranges = match kind {
        "vat" => match crate::vat_group::load(st, ctx).await?.filter(|g| g.representative == ctx.id) {
            Some(g) => crate::vat_group::faf_ranges(&g, &p),
            None => {
                let own = Box::pin(crate::filings::own_days(st, ctx, &p)).await?;
                vec![(own.start, own.end)]
            }
        },
        _ => vec![(p.start, p.end)],
    };
    let mut failed = None;
    for (from, to) in ranges {
        let (name, csv, seal) = match crate::faf::file(st, ctx, from, to, kind == "excise", false).await {
            Ok(x) => x,
            Err(e) => {
                failed.get_or_insert(e);
                continue;
            }
        };
        ids.push(crate::files::archive_file(st, ctx, folder, &name, csv.as_bytes(), "text/csv").await?);
        let seal_name = format!("{name}.seal");
        ids.push(crate::files::archive_file(st, ctx, folder, &seal_name, seal.as_bytes(), "text/plain").await?);
    }
    for (name, bytes, mime) in crate::filings::return_files(st, ctx, kind, p.start).await? {
        ids.push(crate::files::archive_file(st, ctx, folder, &name, &bytes, mime).await?);
    }
    ids.extend(crate::team::archive_audit(st, ctx, folder, p.start, crate::filings::today()).await?);
    let mut details = json!({ "kind": kind, "period_start": p.start.to_string(), "files": ids.len() });
    if failed.is_some() {
        details["incomplete"] = json!(true); // without its audit file
    }
    if late && crate::filings::books_changed(st, ctx, kind, p.start).await? {
        details["differs"] = json!(true);
    }
    ctx.audit(&st.db, "filing.archived", details).await;
    match failed {
        Some(e) => Err(e),
        None => Ok(ids),
    }
}

/// The folder of a VAT or Excise return's period in the tax archive ("Tax archive/VAT <start> – <end>").
async fn period_folder(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    p: crate::filings::Period,
) -> AppResult<uuid::Uuid> {
    let title = return_title(kind, &p);
    crate::files::archive_folder(st, ctx, &[crate::files::ARCHIVE, &title], ARCHIVE_YEARS).await
}

fn return_title(kind: &str, p: &crate::filings::Period) -> String {
    format!("{} {} – {}", if kind == "vat" { "VAT" } else { "Excise" }, p.start, p.end)
}

/// What the archive kept of a return whose filed mark is taken back stays, in a folder that says so: the return filed
/// again gets its own. In the caller's transaction.
pub(crate) async fn set_aside(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    p: &crate::filings::Period,
) -> AppResult<()> {
    let title = return_title(kind, p);
    let marked = format!("{title} (taken back {})", crate::filings::today());
    crate::files::rename_archived(tx, ctx, &title, &marked).await
}

/// Keeps `bytes` as file `name` with the return of `kind` for `p` in the tax archive (a new version of a file of that
/// name), as the filled EmaraTax template is kept.
pub async fn keep(
    st: &AppState,
    ctx: &CompanyCtx,
    (kind, p): (&str, crate::filings::Period),
    name: &str,
    bytes: &[u8],
    mime: &str,
) -> AppResult<uuid::Uuid> {
    let folder = period_folder(st, ctx, kind, p).await?;
    crate::files::archive_file(st, ctx, folder, name, bytes, mime).await
}

/// `archive_return`, logged instead of failing (filing never waits on it).
pub async fn archive_or_log(st: &AppState, ctx: &CompanyCtx, kind: &str, p: crate::filings::Period) {
    if let Err(e) = archive_return(st, ctx, kind, p, false).await {
        tracing::warn!("tax archive of the {kind} return from {} not written: {e:?}", p.start);
    }
}

/// When the books are closed to `until`: the VAT audit file (and the Excise one of a registered company) of the days
/// closed `[from, until]` with their seals and the audit trail, in "Tax archive/Books closed <from> – <until>". The VAT
/// file is of the company's own books: a VAT group's member closes its books without the representative and across the
/// days it joined or left, and the group's file is kept with the group's return (`archive_return`).
pub async fn archive_books(
    st: &AppState,
    ctx: &CompanyCtx,
    from: time::Date,
    until: time::Date,
) -> AppResult<Vec<uuid::Uuid>> {
    let title = format!("Books closed {from} – {until}");
    let folder = crate::files::archive_folder(st, ctx, &[crate::files::ARCHIVE, &title], ARCHIVE_YEARS).await?;
    let mut ids = Vec::new();
    let excise = crate::excise::load_profile(st, ctx).await?.registered;
    // Each FAF covers at most five years. Advancing from the inclusive end also covers leap days.
    let mut start = from;
    loop {
        let end = crate::sales::add_months(start, 60).and_then(|d| d.previous_day()).unwrap_or(until).min(until);
        for excise in [false, true].into_iter().filter(|x| !x || excise) {
            let (name, csv, seal) = crate::faf::file(st, ctx, start, end, excise, true).await?;
            ids.push(crate::files::archive_file(st, ctx, folder, &name, csv.as_bytes(), "text/csv").await?);
            ids.push(
                crate::files::archive_file(st, ctx, folder, &format!("{name}.seal"), seal.as_bytes(), "text/plain")
                    .await?,
            );
        }
        if end == until {
            break;
        }
        start = end.next_day().expect("end before until");
    }
    ids.extend(crate::team::archive_audit(st, ctx, folder, from, crate::filings::today()).await?);
    ctx.audit(
        &st.db,
        "ledger.books_archived",
        json!({ "from": from.to_string(), "until": until.to_string(), "files": ids.len() }),
    )
    .await;
    Ok(ids)
}

/// `archive_books`, logged instead of failing (closing never waits on it).
pub async fn archive_books_or_log(st: &AppState, ctx: &CompanyCtx, from: time::Date, until: time::Date) {
    if let Err(e) = archive_books(st, ctx, from, until).await {
        tracing::warn!("tax archive of the books closed to {until} not written: {e:?}");
    }
}

/// What the tax archive lacks: a filed VAT or Excise return (`kind`) or a closing of the books (`books`) without its
/// files (a server that stopped while it wrote them, a full disk), or whose files need a word (`notice`).
struct Gap {
    kind: String,
    period: crate::filings::Period,
    /// `archive_missing`: nothing or not everything was archived; `archive_differs`: archived late, from books that
    /// give other figures than the return.
    notice: &'static str,
    /// The automation run may archive it: nothing was, and it did not try within the last day.
    due: bool,
    /// Worth a notice. A closing the trail knows nothing of is archived quietly, unless that failed.
    told: bool,
}

/// By the audit trail: filing and closing write there with their transaction, and the archive when it is complete. A
/// company restored from a backup has its files but no trail: its folders tell. One filed or closed in the last ten
/// minutes may still be at it.
async fn gaps(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Gap>> {
    use sqlx::Row;
    use time::{Date, OffsetDateTime};
    let returns = sqlx::query(
        "SELECT kind, period_start, period_end, due_date FROM filings WHERE company_id = $1 \
         AND kind IN ('vat', 'excise') AND status = 'filed' AND updated_at < now() - interval '10 minutes' \
         ORDER BY period_start, kind",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let closed: Option<Date> = sqlx::query_scalar("SELECT books_closed_until FROM companies WHERE id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if returns.is_empty() && closed.is_none() {
        return Ok(Vec::new());
    }
    let rows: Vec<(String, String, OffsetDateTime)> = sqlx::query_as(
        "SELECT action, details::text, created_at FROM audit_log WHERE company_id = $1 AND action IN \
         ('filing.archived', 'filing.archive_failed', 'filing.taken_back', 'ledger.books_closed', 'ledger.books_reopened', \
          'ledger.books_archived', 'ledger.archive_failed') ORDER BY id",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let trail: Vec<(&str, Value, OffsetDateTime)> =
        rows.iter().map(|(a, d, at)| (a.as_str(), serde_json::from_str(d).unwrap_or_default(), *at)).collect();
    let now = OffsetDateTime::now_utc();
    let tried = |failed: &str, key: &str, value: &str, kind: Option<&str>| {
        trail.iter().any(|(a, d, at)| {
            *a == failed
                && d[key] == value
                && kind.is_none_or(|k| d["kind"] == k)
                && now - *at < time::Duration::days(1)
        })
    };
    let mut out = Vec::new();
    let mut folders: Option<Vec<(String, Vec<String>)>> = None;
    for r in &returns {
        let kind: String = r.get("kind");
        let period =
            crate::filings::Period { start: r.get("period_start"), end: r.get("period_end"), due: r.get("due_date") };
        let start = period.start.to_string();
        let mine = |d: &Value| d["kind"] == kind.as_str() && d["period_start"] == start.as_str();
        // What was archived before its filed mark was taken back is of that filing (`set_aside`).
        let last = trail.iter().rev().find(|(a, d, _)| ["filing.archived", "filing.taken_back"].contains(a) && mine(d));
        let notice = match last.filter(|(a, ..)| *a == "filing.archived") {
            Some((_, d, _)) if d["incomplete"] == true => "archive_missing",
            Some((_, d, _)) if d["differs"] == true => "archive_differs",
            Some(_) => continue,
            None => {
                if folders.is_none() {
                    folders = Some(crate::files::archive_contents(st, ctx).await?);
                }
                let title = return_title(&kind, &period);
                if folders.iter().flatten().any(|(name, files)| *name == title && complete(files)) {
                    continue;
                }
                let due = !tried("filing.archive_failed", "period_start", &start, Some(&kind));
                out.push(Gap { kind, period, notice: "archive_missing", due, told: true });
                continue;
            }
        };
        out.push(Gap { kind, period, notice, due: false, told: true });
    }
    let Some(closed) = closed else { return Ok(out) };
    let year_end = crate::ledger::year_end_month(st, ctx).await?;
    let day = |v: &Value| v.as_str().and_then(crate::validate::parse_date);
    let mut closings: Vec<(Date, Date, OffsetDateTime)> = Vec::new();
    for (_, d, at) in trail.iter().filter(|(a, ..)| *a == "ledger.books_closed") {
        let Some(until) = day(&d["until"]).filter(|u| *u <= closed) else { continue };
        closings.retain(|c| c.1 != until);
        closings.push((crate::closing::closed_from(day(&d["from"]), until, year_end), until, *at));
    }
    let reopened = trail.iter().any(|(a, d, _)| *a == "ledger.books_reopened" && day(&d["until"]) == Some(closed));
    if !reopened && !closings.iter().any(|c| c.1 == closed) {
        // Closed before closings were in the trail, or restored.
        let ending = format!("– {closed}");
        if folders.is_none() {
            folders = Some(crate::files::archive_contents(st, ctx).await?);
        }
        let kept = |(name, files): &(String, Vec<String>)| {
            name.starts_with("Books closed ") && name.ends_with(&ending) && complete(files)
        };
        if !folders.iter().flatten().any(kept) {
            let before = closings.iter().map(|c| c.1).max();
            closings.push((crate::closing::closed_from(before, closed, year_end), closed, OffsetDateTime::UNIX_EPOCH));
        }
    }
    for (from, until, at) in closings {
        let end = until.to_string();
        // An hour before too: closing in the settings wrote its own entry once the files were kept.
        let archived = trail.iter().any(|(a, d, x)| {
            *a == "ledger.books_archived" && d["until"] == end.as_str() && *x > at - time::Duration::hours(1)
        });
        if archived || now - at < time::Duration::minutes(10) {
            continue;
        }
        let due = !tried("ledger.archive_failed", "until", &end, None);
        let period = crate::filings::Period { start: from, end: until, due: until };
        let told = !due || at != OffsetDateTime::UNIX_EPOCH;
        out.push(Gap { kind: "books".into(), period, notice: "archive_missing", due, told });
    }
    Ok(out)
}

/// The audit trail is the last file an archive gets.
fn complete(files: &[String]) -> bool {
    files.iter().any(|n| n.starts_with("audit-trail-"))
        && files.iter().any(|n| n.ends_with(".json") || n.ends_with(".seal"))
}

/// Archives one filed return or closing whose files are missing, the oldest first, per run: each once, and tried again
/// after a day when it failed. Owners and admins, who archive by hand too.
// shortcut: one per run, so a long history fills in over as many visits; more per run if that ever is too slow.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < crate::company::Role::Admin || !ctx.reaches(crate::access::Area::Tax, true) {
        return Ok(json!({}));
    }
    let work = async {
        let Some(gap) = gaps(st, ctx).await?.into_iter().find(|g| g.due) else { return Ok(json!({ "archived": 0 })) };
        let (start, end) = (gap.period.start.to_string(), gap.period.end.to_string());
        let books = gap.kind == "books";
        let done = if books {
            archive_books(st, ctx, gap.period.start, gap.period.end).await
        } else {
            archive_return(st, ctx, &gap.kind, gap.period, true).await
        };
        if let Err(e) = done {
            tracing::warn!("tax archive of {} {start} – {end} not written: {e:?}", gap.kind);
            if books {
                ctx.audit(&st.db, "ledger.archive_failed", json!({ "until": end })).await;
            } else {
                ctx.audit(&st.db, "filing.archive_failed", json!({ "kind": gap.kind, "period_start": start })).await;
            }
            return Ok(json!({ "archived": 0, "failed": 1 }));
        }
        Ok(json!({ "archived": 1 }))
    };
    let busy = || Ok(json!({ "skipped": "busy" }));
    crate::with_lease(&st.db, &format!("tax-archive:{}", ctx.id), work).await?.unwrap_or_else(busy)
}

/// A filed return or closed books without (all) their files, or archived late from books that give other figures.
pub(crate) async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let gaps = gaps(st, ctx).await?;
    let one = |g: &Gap| {
        json!({ "code": g.notice, "kind": g.kind, "date": g.period.end.to_string(), "tone": "warn",
                "key": format!("{}:{}:{}", g.notice, g.kind, g.period.end),
                "href": format!("/c/{}/tax?tab=archive", ctx.id) })
    };
    Ok(gaps.iter().filter(|g| g.told).map(one).collect())
}

fn details(doc: &Value) -> Vec<(&'static str, String)> {
    let t = &doc["taxpayer"];
    let mut out = vec![
        ("form", text(&doc["form"])),
        ("taxpayer", text(&t["legal_name"])),
        ("trn", text(&t["trn"])),
        ("period_start", text(&doc["period"]["start"])),
        ("period_end", text(&doc["period"]["end"])),
        ("status", text(&doc["status"])),
        ("software", text(&doc["generator"])),
        ("generated_at", text(&doc["generated_at"])),
    ];
    for k in ["vendor_name", "vendor_fta_registration"] {
        if doc[k].is_string() {
            out.push((k, text(&doc[k])));
        }
    }
    out.extend(entered(doc));
    out.extend(heads(doc));
    out
}

/// The heads of the integrity chains the file carries (B159), `<seq>:<hash>` as `GET /integrity` takes them.
pub(crate) fn heads(doc: &Value) -> Vec<(&'static str, String)> {
    let head = |h: &Value| h.is_object().then(|| format!("{}:{}", text(&h["seq"]), text(&h["hash"])));
    let i = &doc["integrity"];
    [("audit_chain", head(&i["audit"])), ("postings_chain", head(&i["postings"]))]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect()
}

/// What box 7 and box 6 carry beyond their figures: the customs declaration and why box 7 adjusts the imports, and the
/// imports recorded here when box 6 shows customs' figure.
fn entered(doc: &Value) -> Vec<(&'static str, String)> {
    let (f, mut out) = (&doc["figures"], Vec::new());
    if f["import_adjustment"].is_object() {
        out.push(("box7_reference", text(&f["import_adjustment"]["reference"])));
        out.push(("box7_note", text(&f["import_adjustment"]["note"])));
    }
    if f["recorded_6"].is_object() {
        out.push(("box6_recorded_amount", text(&f["recorded_6"]["amount"])));
        out.push(("box6_recorded_vat", text(&f["recorded_6"]["vat"])));
    }
    out
}

/// The return in EmaraTax VAT 201 box order with the taxpayer and the software that produced it (RD 3.1). The
/// seal, in the last row, covers every part of the workbook but its own text.
pub fn xlsx_file(key: &SealKey, doc: &Value) -> Vec<u8> {
    let cells = ["box", "label", "amount", "vat", "adjustment"];
    let rows: Vec<Vec<String>> = boxes(doc).iter().map(|b| cells.iter().map(|k| text(&b[*k])).collect()).collect();
    let t = &doc["taxpayer"];
    let mut notes = vec![
        format!("{} · TRN {}", text(&t["legal_name"]), text(&t["trn"])),
        format!(
            "Tax period {} – {} · due {} · {}",
            text(&doc["period"]["start"]),
            text(&doc["period"]["end"]),
            text(&doc["period"]["due"]),
            text(&doc["status"])
        ),
        format!("{} · {}", text(&doc["generator"]), text(&doc["generated_at"])),
    ];
    if let Some(n) = doc["vendor_name"].as_str() {
        notes.push(format!("Vendor {n}"));
    }
    if let Some(r) = doc["vendor_fta_registration"].as_str() {
        notes.push(format!("Vendor FTA registration {r}"));
    }
    notes.extend(entered(doc).into_iter().chain(heads(doc)).map(|(k, v)| format!("{k} {v}")));
    let sheet = Sheet {
        title: "VAT Return (VAT 201)".into(),
        note: notes.join(" · "),
        header: ["Box", "Description", "Amount (AED)", "VAT amount (AED)", "Adjustment (AED)"]
            .map(String::from)
            .to_vec(),
        numeric: vec![false, false, true, true, true],
        rows,
        strong: vec![],
    };
    seal_sheet(key, sheet)
}

/// The VAT 201 return as XML: the same content as the other files, the software's name and version, and the
/// seal as the last element, over the document without that element.
pub fn xml(key: &SealKey, doc: &Value) -> String {
    let t = &doc["taxpayer"];
    let el = |name: &str, v: &Value| match v {
        Value::Null => String::new(),
        v => format!("<{name}>{}</{name}>", xml_text(&text(v))),
    };
    let mut x = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<VATReturn form=\"VAT201\" format=\"1\">\n".to_string();
    x += &format!(
        "  <Software><Name>Fiscenvo</Name><Version>{}</Version>{}{}</Software>\n",
        xml_text(version::VERSION),
        el("Build", &doc["generator"]),
        el("VendorName", &doc["vendor_name"]) + &el("VendorFTARegistration", &doc["vendor_fta_registration"])
    );
    x += &format!("  <Taxpayer>{}{}</Taxpayer>\n", el("LegalName", &t["legal_name"]), el("TRN", &t["trn"]));
    let p = &doc["period"];
    x += &format!("  <Period>{}{}{}</Period>\n", el("Start", &p["start"]), el("End", &p["end"]), el("Due", &p["due"]));
    for (name, v) in [("Status", &doc["status"]), ("GeneratedAt", &doc["generated_at"]), ("Currency", &doc["currency"])]
    {
        x += &format!("  {}\n", el(name, v));
    }
    if doc["approved"].is_object() {
        let a = &doc["approved"];
        x += &format!("  <Approved>{}{}</Approved>\n", el("By", &a["by"]), el("At", &a["at"]));
    }
    x += "  <Boxes>\n";
    for b in boxes(doc) {
        x += &format!(
            "    <Box id=\"{}\">{}{}{}{}</Box>\n",
            xml_text(&text(&b["box"])),
            el("Label", &b["label"]),
            el("Amount", &b["amount"]),
            el("VAT", &b["vat"]),
            el("Adjustment", &b["adjustment"])
        );
    }
    x += "  </Boxes>\n";
    let f = &doc["figures"];
    for (name, v) in [
        ("Payable", &f["payable"]),
        ("RefundRequested", &f["refund_requested"]),
        ("ProfitMarginScheme", &f["profit_margin_scheme"]),
    ] {
        x += &format!("  {}\n", el(name, v));
    }
    if f["import_adjustment"].is_object() {
        let a = &f["import_adjustment"];
        x += &format!(
            "  <ImportAdjustment>{}{}</ImportAdjustment>\n",
            el("Reference", &a["reference"]),
            el("Note", &a["note"])
        );
    }
    if f["recorded_6"].is_object() {
        let r = &f["recorded_6"];
        x += &format!("  <RecordedBox6>{}{}</RecordedBox6>\n", el("Amount", &r["amount"]), el("VAT", &r["vat"]));
    }
    let chains = heads(doc);
    if !chains.is_empty() {
        let el = |(k, v): &(&str, String)| format!("<Chain name=\"{k}\">{}</Chain>", xml_text(v));
        x += &format!("  <Integrity>{}</Integrity>\n", chains.iter().map(el).collect::<String>());
    }
    x += "  ";
    let tail = "\n</VATReturn>\n";
    let s = seal(key, "xml", format!("{x}{tail}").as_bytes());
    format!("{x}<Signature>{s}</Signature>{tail}")
}

/// `{format, status}` of a return file (`json`, `csv`, `xlsx`, `xml`, `pdf`; an FTA Audit File, `faf`, is checked with
/// its seal by `check_faf`): `unchanged` (exactly as this server exported it), `changed`, `unknown_key` (sealed by
/// another server) or `unsigned` (no seal found: not a return file from this app, an export older than the seal, or
/// a file saved again by another program).
pub fn check(key: &SealKey, bytes: &[u8]) -> Value {
    inspect(&|format, content, seal| verdict(key, format, content, seal), bytes)
}

/// How a seal is judged once the content it covers is found: by this server (`verdict`), or offline with only the
/// public key (`verify_offline`).
type Judge<'a> = &'a dyn Fn(&str, &[u8], Option<&str>) -> &'static str;

fn inspect(judge: Judge, bytes: &[u8]) -> Value {
    let (format, status) = if bytes.starts_with(b"PK\x03\x04") {
        ("xlsx", check_xlsx(judge, bytes))
    } else if bytes.starts_with(b"%PDF-") {
        ("pdf", check_pdf(judge, bytes))
    } else if bytes.starts_with(FAF_START) {
        ("faf", "unsigned") // its seal is a file of its own (`check_faf`)
    } else {
        let text = String::from_utf8_lossy(bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&*text);
        match text.trim_start().as_bytes().first() {
            Some(b'{') => ("json", check_json(judge, text)),
            Some(b'<') => ("xml", check_xml(judge, text)),
            _ => ("csv", check_csv(judge, text)),
        }
    };
    json!({ "format": format, "status": status })
}

/// An FTA Audit File and the content of its `.seal` file.
pub fn check_faf(key: &SealKey, bytes: &[u8], seal: &str) -> Value {
    let found = seal.split_whitespace().find(|t| t.starts_with(PREFIX));
    json!({ "format": "faf", "status": verdict(key, "faf", bytes, found) })
}

/// A file (and an FTA Audit File's `.seal`) checked with only the public key `public` (B162): `{format, status,
/// key_id}`, `status` as `check` says it, `unsigned` also for a file sealed before files were signed.
pub fn verify_offline(public: &ed25519_dalek::VerifyingKey, bytes: &[u8], faf_seal: Option<&str>) -> Value {
    let judge = |format: &str, content: &[u8], seal: Option<&str>| {
        let part = seal.and_then(|s| s.trim().split(';').find(|p| p.starts_with(ED_PREFIX)));
        signature_verdict(public, format, content, part)
    };
    let mut out = match faf_seal.filter(|s| !s.trim().is_empty()) {
        Some(seal) => {
            let found = seal.split_whitespace().find(|t| t.starts_with(PREFIX));
            json!({ "format": "faf", "status": judge("faf", bytes, found) })
        }
        None => inspect(&judge, bytes),
    };
    out["key_id"] = json!(public_key_id(public));
    out
}

/// `fiscenvo verify-seal --key <public key> <file> [<file>.seal]` (`main.rs`): a return file, an audit trail export or
/// an FTA Audit File with its `.seal` checked offline with only the public key (base64, as `GET /api/seal-key` gives
/// it). Prints `{format, status, key_id}`; exit code 0 when unchanged, 1 when not, 2 on a usage error.
pub fn verify_cli(args: &[String]) -> i32 {
    let usage = |e: &str| {
        eprintln!("{e}\nusage: fiscenvo verify-seal --key <public key> <file> [<file>.seal]");
        2
    };
    let [flag, public, file, rest @ ..] = args else { return usage("missing arguments") };
    if flag != "--key" || rest.len() > 1 {
        return usage("unexpected arguments");
    }
    let public = base64::engine::general_purpose::STANDARD
        .decode(public.trim())
        .ok()
        .and_then(|k| <[u8; 32]>::try_from(k).ok())
        .and_then(|k| ed25519_dalek::VerifyingKey::from_bytes(&k).ok());
    let Some(public) = public else { return usage("--key: not an Ed25519 public key") };
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) => return usage(&format!("{file}: {e}")),
    };
    let seal = match rest.first().map(std::fs::read_to_string).transpose() {
        Ok(s) => s,
        Err(e) => return usage(&format!("seal file: {e}")),
    };
    let out = verify_offline(&public, &bytes, seal.as_deref());
    println!("{out}");
    if out["status"] == "unchanged" { 0 } else { 1 }
}

/// `GET /api/seal-key`: the public key that checks this installation's return files offline.
async fn seal_key(State(st): State<AppState>) -> AppResult<Json<Value>> {
    let public = key(&st.db).await?.public();
    Ok(Json(json!({
        "algorithm": "ed25519", "key_id": public_key_id(&public),
        "public_key": base64::engine::general_purpose::STANDARD.encode(public.as_bytes()),
    })))
}

fn check_json(judge: Judge, text: &str) -> &'static str {
    let Ok(Value::Object(mut doc)) = serde_json::from_str::<Value>(text) else { return "unsigned" };
    // As written by the export: a key given twice (a reader may take the other one) would be outside the seal.
    let exact = serde_json::to_string_pretty(&doc).is_ok_and(|p| p == text.trim());
    let s = doc.remove("signature");
    let content = serde_json::to_vec(&doc).expect("serialises");
    match judge("json", &content, s.as_ref().and_then(Value::as_str)) {
        "unchanged" if !exact => "changed",
        v => v,
    }
}

fn check_csv(judge: Judge, text: &str) -> &'static str {
    let body = text.trim_end_matches(['\r', '\n']);
    let start = body.rfind('\n').map_or(0, |i| i + 1);
    let cells: Vec<&str> = body[start..].split(',').map(|c| c.trim_matches('"')).collect();
    match cells[..] {
        ["signature", seal] => judge("csv", &text.as_bytes()[..start], Some(seal)),
        ["signature", ..] => "changed", // another cell on the seal's row would be outside the seal
        _ => "unsigned",
    }
}

fn check_xml(judge: Judge, text: &str) -> &'static str {
    let Ok(doc) = crate::validate::xml(text) else { return "unsigned" };
    let Some(sig) = doc.root_element().children().rfind(|n| n.has_tag_name("Signature")) else { return "unsigned" };
    let (r, seal) = (sig.range(), sig.text().unwrap_or_default());
    // The element holds the seal only: an attribute or a child in it would be outside the seal.
    if text[r.clone()] != format!("<Signature>{seal}</Signature>") {
        return "changed";
    }
    judge("xml", format!("{}{}", &text[..r.start], &text[r.end..]).as_bytes(), Some(seal))
}

/// What the seal of a workbook covers: every part, by name and byte for byte, with only the seal's text (the last
/// text of the worksheet that starts with `hmac-sha256:`) left out; and the seal. So a part added (a second sheet,
/// shared strings), removed, renamed or edited (styles, relationships, the seal's row) is a change. `Err` is the
/// check's answer when the file cannot be read so.
fn xlsx_parts(bytes: &[u8], limit: usize) -> Result<(Vec<u8>, String), &'static str> {
    let mut parts: std::collections::BTreeMap<String, Vec<u8>> = zip_parts(bytes, limit)?.into_iter().collect();
    let (range, seal) = {
        let text = std::str::from_utf8(parts.get(SHEET).ok_or("unsigned")?).map_err(|_| "changed")?;
        let doc = crate::validate::xml(text).map_err(|_| "changed")?;
        let cell = doc.descendants().rfind(|n| n.is_text() && n.text().is_some_and(|t| t.starts_with(PREFIX)));
        let cell = cell.ok_or("unsigned")?;
        (cell.range(), cell.text().unwrap_or_default().to_string())
    };
    parts.get_mut(SHEET).expect("read above").drain(range);
    let mut content = Vec::new();
    for (name, body) in &parts {
        for field in [name.as_bytes(), body] {
            content.extend_from_slice(&(field.len() as u64).to_le_bytes());
            content.extend_from_slice(field);
        }
    }
    Ok((content, seal))
}

/// Every part of a zip in its order, `(name, bytes)`; `Err` (the check's answer) when it cannot be read (`unsigned`),
/// or holds more than 32 parts, two of one name, a broken checksum or parts that unpack to more than `limit` together
/// (`changed`).
pub(crate) fn zip_parts(bytes: &[u8], limit: usize) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| "unsigned")?;
    // One part per central directory entry: two of one name would let a reader open another one than this check.
    // Counted in the central directory only: a part's own bytes (a deflated stream by chance) may hold the signature.
    let directory = bytes.get(zip.central_directory_start() as usize..).unwrap_or_default();
    let entries = directory.windows(4).filter(|w| *w == b"PK\x01\x02").count();
    if entries != zip.len() || zip.len() > 32 {
        return Err("changed");
    }
    let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
    // `limit` bounds all the parts together, so a small upload cannot unpack into much more.
    let mut left = limit;
    for i in 0..zip.len() {
        let mut part = zip.by_index(i).map_err(|_| "changed")?;
        let name = part.name().map_err(|_| "changed")?.to_string();
        let mut body = Vec::new();
        // A broken checksum or parts too large: edited inside the zip.
        part.by_ref().take(left.saturating_add(1) as u64).read_to_end(&mut body).map_err(|_| "changed")?;
        left = left.checked_sub(body.len()).ok_or("changed")?;
        if parts.iter().any(|(n, _)| *n == name) {
            return Err("changed");
        }
        parts.push((name, body));
    }
    Ok(parts)
}

fn check_pdf(judge: Judge, bytes: &[u8]) -> &'static str {
    let Some(at) = bytes.windows(PDF_SEAL.len()).rposition(|w| w == PDF_SEAL) else { return "unsigned" };
    // Nothing may follow the seal: an update appended to a PDF changes what a reader shows.
    match std::str::from_utf8(&bytes[at + PDF_SEAL.len()..]).map(|s| s.trim_end_matches(['\r', '\n'])) {
        Ok(s) if !s.contains(char::is_whitespace) => judge("pdf", &bytes[..at], Some(s)),
        _ => "changed",
    }
}

fn check_xlsx(judge: Judge, bytes: &[u8]) -> &'static str {
    match xlsx_parts(bytes, MAX) {
        Ok((content, seal)) => judge("xlsx", &content, Some(&seal)),
        Err(status) => status,
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileIn {
    /// The file as a data URL.
    file: String,
    /// For an FTA Audit File: the text of its `.seal` file.
    seal: Option<String>,
}

/// Tells whether a return file is still exactly as this server exported it. Nothing is stored.
async fn check_file(State(st): State<AppState>, _ctx: CompanyCtx, Input(req): Input<FileIn>) -> AppResult<Json<Value>> {
    let bytes = req
        .file
        .split_once(";base64,")
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("file", "invalid"))?;
    if bytes.len() > MAX {
        return Err(AppError::field("file", "too_large"));
    }
    if req.seal.as_ref().is_some_and(|s| s.len() > 1000) {
        return Err(AppError::field("seal", "too_long"));
    }
    let key = key(&st.db).await?;
    // A seal file means an FTA Audit File, whatever its first bytes: one saved again (line ends, a byte order mark)
    // is a changed one.
    Ok(Json(match req.seal.filter(|s| !s.trim().is_empty()) {
        Some(seal) => check_faf(&key, &bytes, &seal),
        None => check(&key, &bytes),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server's keys: the HMAC key and the Ed25519 seed from one byte.
    fn test_key(n: u8) -> SealKey {
        SealKey::new(Secret32::new([n; 32]), &[n.wrapping_add(100); 32])
    }

    fn doc() -> Value {
        json!({
            "form": "VAT201", "generator": "Fiscenvo 0.1.0 (community build)", "generated_at": "2026-12-12T10:00:00Z",
            "vendor_fta_registration": "FTA-SW-0001",
            "taxpayer": { "legal_name": "Falcon & Sons <Trading> LLC", "trn": "100123456700003" },
            "period": { "start": "2026-10-01", "end": "2026-12-31", "due": "2027-01-28" },
            "currency": "AED", "status": "approved", "approved": { "by": "Aisha", "at": "2026-12-12T09:00:00Z" },
            "figures": { "boxes": [
                { "box": "1b", "label": "Standard rated supplies in Dubai", "amount": "1000.00", "vat": "50.00", "adjustment": "0.00" },
                { "box": "9", "label": "Standard rated expenses", "amount": "200.00", "vat": "10.00", "adjustment": null },
                { "box": "14", "label": "Payable tax for the period", "amount": null, "vat": "40.00", "adjustment": null }
            ], "payable": "40.00", "refund_requested": false, "profit_margin_scheme": false }
        })
    }

    #[test]
    fn every_format_round_trips_and_shows_a_change() {
        let key = test_key(3);
        let other = test_key(4);
        let status = |k: &SealKey, b: &[u8]| check(k, b)["status"].as_str().unwrap().to_string();
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("json", json(&key, doc()).into_bytes()),
            ("csv", csv(&key, &doc()).into_bytes()),
            ("xml", xml(&key, &doc()).into_bytes()),
            ("xlsx", xlsx_file(&key, &doc())),
        ];
        for (format, file) in &files {
            assert_eq!(check(&key, file), json!({ "format": format, "status": "unchanged" }));
            assert_eq!(status(&other, file), "unknown_key", "{format}");
            // One figure changed in place: 50.00 becomes 59.00 (in the xlsx its zip checksum breaks too).
            let mut tampered = file.clone();
            let at = file.windows(5).position(|w| w == b"50.00").unwrap();
            tampered[at + 1] = b'9';
            assert_eq!(status(&key, &tampered), "changed", "{format}");
            // The seal itself edited, or dropped.
            let mut forged = file.clone();
            let at = file.windows(PREFIX.len()).position(|w| w == PREFIX.as_bytes()).unwrap() + PREFIX.len() + 20;
            forged[at] = if forged[at] == b'0' { b'1' } else { b'0' };
            assert_eq!(status(&key, &forged), "changed", "{format}");
        }
        // The xlsx edited and zipped again, so every checksum is right: the seal still tells.
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(files[3].1.clone())).unwrap();
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).unwrap();
            let (name, mut body) = (f.name().unwrap().to_string(), String::new());
            f.read_to_string(&mut body).unwrap();
            w.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut w, body.replacen("<v>50.00</v>", "<v>59.00</v>", 1).as_bytes()).unwrap();
        }
        let rezipped = w.finish().unwrap().into_inner();
        assert_eq!(status(&key, &rezipped), "changed");
        assert_eq!(status(&key, b"box,label\n\"1a\",\"x\"\n"), "unsigned");
        assert_eq!(status(&key, b"{\"form\":\"VAT201\"}"), "unsigned");
        assert_eq!(status(&key, b"<VATReturn/>"), "unsigned");
        assert_eq!(status(&key, b"PK\x03\x04garbage"), "unsigned");
        // A CSV saved again by a spreadsheet (no quotes, CRLF) no longer matches.
        let resaved = String::from_utf8(files[1].1.clone()).unwrap().replace('"', "").replace('\n', "\r\n");
        assert_eq!(status(&key, resaved.as_bytes()), "changed");
    }

    /// The workbook's parts, edited by `edit` (`None` drops a part) and zipped again with every checksum right.
    fn rezip(file: &[u8], edit: impl Fn(&str, String) -> Option<(String, String)>) -> Vec<u8> {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(file)).unwrap();
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).unwrap();
            let (name, mut body) = (f.name().unwrap().to_string(), String::new());
            f.read_to_string(&mut body).unwrap();
            if let Some((name, body)) = edit(&name, body) {
                w.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut w, body.as_bytes()).unwrap();
            }
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn nothing_shown_is_outside_the_seal() {
        let key = test_key(3);
        let status = |b: &[u8]| check(&key, b)["status"].as_str().unwrap().to_string();
        let book = xlsx_file(&key, &doc());
        let same = |name: &str, body: String| Some((name.to_string(), body));
        assert_eq!(status(&rezip(&book, same)), "unchanged", "zipped again, nothing edited");
        // Shared strings: a part the worksheet can point at instead of its inline text.
        let strings = r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="1" uniqueCount="1"><si><t>99999.00</t></si></sst>"#;
        let with_strings = rezip(&book, |name, body| {
            match name {
            "[Content_Types].xml" => Some((name.into(), body.replace("</Types>", "<Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/></Types>"))),
            _ => Some((name.into(), body)),
        }
        });
        let mut w = zip::ZipWriter::new_append(std::io::Cursor::new(with_strings)).unwrap();
        w.start_file("xl/sharedStrings.xml", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut w, strings.as_bytes()).unwrap();
        assert_eq!(status(&w.finish().unwrap().into_inner()), "changed", "shared strings added");
        // A second sheet listed in the workbook, the worksheet itself untouched.
        let second = rezip(&book, |name, body| match name {
            "xl/workbook.xml" => Some((
                name.into(),
                body.replace("</sheets>", "<sheet name=\"Figures\" sheetId=\"2\" r:id=\"rId1\"/></sheets>"),
            )),
            _ => Some((name.into(), body)),
        });
        assert_eq!(status(&second), "changed", "a second sheet");
        // Styles that would show a number otherwise; a part renamed; a part dropped.
        let styled =
            rezip(&book, |name, body| Some((name.into(), body.replace("<b/>", "<b/><color rgb=\"FFFFFFFF\"/>"))));
        assert_eq!(status(&styled), "changed", "styles");
        let renamed = rezip(&book, |name, body| {
            Some((if name == "xl/styles.xml" { "xl/Styles.xml".into() } else { name.into() }, body))
        });
        assert_eq!(status(&renamed), "changed", "a renamed part");
        assert_eq!(
            status(&rezip(&book, |name, body| (name != "xl/styles.xml").then(|| (name.into(), body)))),
            "changed"
        );
        // The seal's row: another cell on it, or its label edited.
        let row = rezip(&book, |name, body| {
            Some((
                name.into(),
                body.replace(
                    "</row></sheetData>",
                    "<c r=\"C99\" t=\"inlineStr\"><is><t>1.00</t></is></c></row></sheetData>",
                ),
            ))
        });
        assert_eq!(status(&row), "changed", "a cell added to the seal's row");
        let label = rezip(&book, |name, body| Some((name.into(), body.replace("<t>Signature</t>", "<t>Total</t>"))));
        assert_eq!(status(&label), "changed", "the seal's label");

        // CSV: nothing after the seal on its row.
        let csv_file = csv(&key, &doc());
        assert_eq!(status(format!("{},\"9999.00\"\n", csv_file.trim_end()).as_bytes()), "changed");
        // XML: the seal's element holds the seal only.
        let x = xml(&key, &doc());
        let child = x.replace("</Signature>", "<Box id=\"1a\"><VAT>99.00</VAT></Box></Signature>");
        assert_eq!(status(child.as_bytes()), "changed", "an element inside the seal's");
        assert_eq!(status(x.replace("<Signature>", "<Signature note=\"x\">").as_bytes()), "changed");
        // JSON: a key given twice, which a reader may take instead of the sealed one.
        let j = json(&key, doc());
        let twice = j.replacen("{\n", "{\n  \"figures\": { \"payable\": \"0.00\" },\n", 1);
        assert_eq!(status(twice.as_bytes()), "changed");
        assert_eq!(status(format!("{j}\n").as_bytes()), "unchanged", "a final line break is no change");
    }

    /// The central directory's entries are counted in the directory: a part's own bytes may hold its signature (a
    /// deflated stream does by chance), which is no second entry; one directory entry more than the reader sees is.
    #[test]
    fn only_the_directory_counts_its_entries() {
        let zip_of = |parts: &[(&str, &[u8])]| {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            for (name, body) in parts {
                w.start_file(*name, stored).unwrap();
                std::io::Write::write_all(&mut w, body).unwrap();
            }
            w.finish().unwrap().into_inner()
        };
        let one = zip_of(&[("data.bin", b"PK\x01\x02 inside a part")]);
        assert_eq!(zip_parts(&one, usize::MAX).map(|p| p.len()), Ok(1));
        // Two directory entries of one name: the reader keeps one.
        let mut twice = zip_of(&[("x1", b"a"), ("x2", b"b")]);
        let at = twice.windows(2).rposition(|w| w == b"x2").unwrap();
        twice[at + 1] = b'1';
        assert!(zip_parts(&twice, usize::MAX).is_err());
    }

    #[test]
    fn a_workbook_of_megabytes_is_sealed_and_checked() {
        let key = test_key(3);
        let row = |i: usize| {
            vec!["EX201".into(), i.to_string(), "Cola 330 ml, imported through Jebel Ali".into(), "1.00".into()]
        };
        let header = ["Form", "Line", "Description", "Tax (AED)"].map(String::from).to_vec();
        let sheet = io::table_sheet("Excise Tax Return (EX200)", vec![], header, (0..8_000).map(row).collect());
        let book = seal_sheet(&key, sheet);
        assert!(book.len() > 1 << 20, "{}", book.len());
        assert_eq!(check(&key, &book)["status"], "unchanged");
    }

    #[test]
    fn xml_is_well_formed_with_the_boxes() {
        let key = test_key(3);
        let x = xml(&key, &doc());
        let d = roxmltree::Document::parse(&x).expect("well-formed");
        let root = d.root_element();
        assert_eq!((root.tag_name().name(), root.attribute("form")), ("VATReturn", Some("VAT201")));
        let child = |n: roxmltree::Node<'_, '_>, name: &str| {
            n.children().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).map(str::to_string)
        };
        let sw = root.children().find(|n| n.has_tag_name("Software")).unwrap();
        assert_eq!(child(sw, "Name").as_deref(), Some("Fiscenvo"));
        assert_eq!(child(sw, "Version").as_deref(), Some(version::VERSION));
        assert_eq!(child(sw, "VendorFTARegistration").as_deref(), Some("FTA-SW-0001"));
        let tp = root.children().find(|n| n.has_tag_name("Taxpayer")).unwrap();
        assert_eq!(child(tp, "LegalName").as_deref(), Some("Falcon & Sons <Trading> LLC"));
        let boxes: Vec<(String, Option<String>)> = root
            .descendants()
            .filter(|n| n.has_tag_name("Box"))
            .map(|b| (b.attribute("id").unwrap().to_string(), child(b, "VAT")))
            .collect();
        assert_eq!(
            boxes,
            [
                ("1b".into(), Some("50.00".into())),
                ("9".into(), Some("10.00".into())),
                ("14".into(), Some("40.00".into()))
            ]
        );
        let nine = root.descendants().find(|n| n.attribute("id") == Some("9")).unwrap();
        assert!(child(nine, "Adjustment").is_none(), "an empty value has no element");
        assert!(child(root, "Signature").unwrap().starts_with(PREFIX));
        // Without a registration number the element is left out.
        let mut plain = doc();
        plain.as_object_mut().unwrap().remove("vendor_fta_registration");
        assert!(!xml(&key, &plain).contains("VendorFTARegistration"));
        assert!(!csv(&key, &plain).contains("vendor_fta_registration"));
    }

    /// B162: every format checks offline with only the public key; a byte changed or another installation's key does
    /// not; a file sealed before signatures (HMAC only) still checks on its server and is unsigned offline.
    #[test]
    fn files_verify_offline_with_the_public_key() {
        let (key, other) = (test_key(3), test_key(4));
        let public = key.public();
        let offline = |b: &[u8]| verify_offline(&public, b, None)["status"].as_str().unwrap().to_string();
        let sheet = io::table_sheet("Excise Tax Return (EX200)", vec![], vec!["Box".into()], vec![vec!["1".into()]]);
        let pdf_body = b"%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\n%%EOF".to_vec();
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("json", json(&key, doc()).into_bytes()),
            ("csv", csv(&key, &doc()).into_bytes()),
            ("xml", xml(&key, &doc()).into_bytes()),
            ("xlsx", xlsx_file(&key, &doc())),
            ("xlsx", seal_sheet(&key, sheet)),
            ("pdf", seal_pdf(&key, pdf_body)),
        ];
        for (format, file) in &files {
            let out = verify_offline(&public, file, None);
            assert_eq!(
                (out["format"].as_str(), out["status"].as_str()),
                (Some(*format), Some("unchanged")),
                "{format}"
            );
            assert_eq!(out["key_id"], public_key_id(&public));
            assert_eq!(verify_offline(&other.public(), file, None)["status"], "unknown_key", "{format}");
            // One byte of the content changed (the first byte after the format's header).
            let mut tampered = file.clone();
            let at = if *format == "xlsx" { tampered.len() / 2 } else { 12 };
            tampered[at] ^= 0x01;
            assert_ne!(offline(&tampered), "unchanged", "{format}");
            assert_eq!(check(&key, file)["status"], "unchanged", "the server's own check, both seals");
        }
        // The FTA Audit File and its `.seal`.
        let faf = b"CompInfoStart\r\nTRN,Name\r\n".to_vec();
        let seal = faf_seal(&key, &faf);
        assert_eq!(verify_offline(&public, &faf, Some(&seal))["status"], "unchanged");
        assert_eq!(verify_offline(&public, b"CompInfoStart\r\nTRN,Other\r\n", Some(&seal))["status"], "changed");
        // A seal of before B162 (the HMAC alone) still checks on its server, and is unsigned offline.
        let mut old = json(&key, doc());
        let full = serde_json::from_str::<Value>(&old).unwrap()["signature"].as_str().unwrap().to_string();
        old = old.replace(&full, full.split(';').next().unwrap());
        assert_eq!(check(&key, old.as_bytes())["status"], "unchanged");
        assert_eq!(offline(old.as_bytes()), "unsigned");
        // A signature swapped for another installation's, the HMAC kept: changed for the server, unknown offline.
        let theirs =
            serde_json::from_str::<Value>(&json(&other, doc())).unwrap()["signature"].as_str().unwrap().to_string();
        let swapped = json(&key, doc()).replace(full.split(';').nth(1).unwrap(), theirs.split(';').nth(1).unwrap());
        assert_eq!(check(&key, swapped.as_bytes())["status"], "changed");
        assert_eq!(offline(swapped.as_bytes()), "unknown_key");
        // The seal holds no comma or whitespace: a CSV cell and the PDF's last line keep it whole.
        assert!(!full.contains(',') && !full.contains(char::is_whitespace), "{full}");
    }
}
