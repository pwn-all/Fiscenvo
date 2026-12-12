//! The VAT return as a file (FTA "Requirements Document for Tax Accounting Software", section 3.1 and section 5:
//! the return file is produced by the software and must not be editable). The FTA has not published the
//! encryption scheme or the credential format it means, so the files are not encrypted. Instead every export
//! (JSON, CSV, XLSX, XML) carries a seal, an HMAC-SHA256 of its content under a key only this server holds,
//! and `check` tells whether a file is still exactly as exported (docs/TAX-FILING.md "Return files").

use std::io::Read;

use axum::extract::State;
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
use crate::io::{Sheet, worksheet, xlsx, xml_text};
use crate::validate::Input;
use crate::{AppState, version};

const DOMAIN: &str = "fiscenvo/vat-return/v1";
const PREFIX: &str = "hmac-sha256:";
/// A return file is a few kilobytes.
const MAX: usize = 1 << 20;
const SHEET: &str = "xl/worksheets/sheet1.xml";
pub const XML_TYPE: &str = "application/xml";

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/filings/check-file", post(check_file))
}

/// The server's sealing key, made on first use. Kept in the database: whoever can write there can change the
/// filed figures themselves, so the key adds no new party to trust.
pub async fn key(db: &sqlx::PgPool) -> AppResult<Secret32> {
    sqlx::query("INSERT INTO server_keys (name, secret) VALUES ('vat_return', $1) ON CONFLICT DO NOTHING")
        .bind(crypto::random_bytes::<32>().as_slice())
        .execute(db)
        .await?;
    let k: Vec<u8> =
        sqlx::query_scalar("SELECT secret FROM server_keys WHERE name = 'vat_return'").fetch_one(db).await?;
    Ok(Secret32::new(k.try_into().map_err(|_| AppError::internal("server_keys.vat_return is not 32 bytes"))?))
}

/// Names the key in each seal, so a file sealed by another server reads as such, not as changed.
fn key_id(key: &Secret32) -> String {
    crypto::hex(&crypto::hkdf32(key.as_slice(), b"", b"fiscenvo vat return key id")[..6])
}

fn mac(key: &Secret32, format: &str, content: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_slice()).expect("any key length");
    m.update(format!("{DOMAIN}\n{format}\n").as_bytes());
    m.update(content);
    m.finalize().into_bytes().to_vec()
}

/// `hmac-sha256:<key id>:<hex>`.
fn seal(key: &Secret32, format: &str, content: &[u8]) -> String {
    format!("{PREFIX}{}:{}", key_id(key), crypto::hex(&mac(key, format, content)))
}

fn verdict(key: &Secret32, format: &str, content: &[u8], seal: Option<&str>) -> &'static str {
    let Some((id, tag)) = seal.and_then(|s| s.trim().strip_prefix(PREFIX)?.split_once(':')) else {
        return "unsigned";
    };
    if id != key_id(key) {
        return "unknown_key";
    }
    let tag = data_encoding::HEXLOWER.decode(tag.as_bytes()).unwrap_or_default();
    if crypto::ct_eq(&tag, &mac(key, format, content)) { "unchanged" } else { "changed" }
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn boxes(doc: &Value) -> impl Iterator<Item = &Value> {
    doc["figures"]["boxes"].as_array().into_iter().flatten()
}

/// The export document (`filings::export_json`) with its seal over the compact JSON of the rest.
pub fn json(key: &Secret32, mut doc: Value) -> String {
    let s = seal(key, "json", &serde_json::to_vec(&doc).expect("serialises"));
    doc["signature"] = json!(s);
    serde_json::to_string_pretty(&doc).expect("serialises")
}

/// The boxes in EmaraTax order, then one row per detail of the return and the seal row over everything above it.
pub fn csv(key: &Secret32, doc: &Value) -> String {
    let mut out = "box,label,amount_aed,vat_aed,adjustment_aed\n".to_string();
    for b in boxes(doc) {
        out += &[&b["box"], &b["label"], &b["amount"], &b["vat"], &b["adjustment"]].map(csv_cell).join(",");
        out += "\n";
    }
    for (k, v) in details(doc) {
        out += &format!("{},{}\n", csv_cell(&json!(k)), csv_cell(&json!(v)));
    }
    let s = seal(key, "csv", out.as_bytes());
    out + &format!("{},{}\n", csv_cell(&json!("signature")), csv_cell(&json!(s)))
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
    if doc["vendor_fta_registration"].is_string() {
        out.push(("vendor_fta_registration", text(&doc["vendor_fta_registration"])));
    }
    out
}

/// The return in EmaraTax VAT 201 box order with the taxpayer and the software that produced it (RD 3.1). The
/// seal, in the last row, covers the worksheet as it is without that row.
pub fn xlsx_file(key: &Secret32, doc: &Value) -> Vec<u8> {
    let cells = ["box", "label", "amount", "vat", "adjustment"];
    let rows: Vec<Vec<String>> = boxes(doc).map(|b| cells.iter().map(|k| text(&b[*k])).collect()).collect();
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
    if let Some(r) = doc["vendor_fta_registration"].as_str() {
        notes.push(format!("Vendor FTA registration {r}"));
    }
    let mut sheet = Sheet {
        title: "VAT Return (VAT 201)".into(),
        note: notes.join(" · "),
        header: ["Box", "Description", "Amount (AED)", "VAT amount (AED)", "Adjustment (AED)"]
            .map(String::from)
            .to_vec(),
        numeric: vec![false, false, true, true, true],
        rows,
        strong: vec![],
    };
    let s = seal(key, "xlsx", worksheet(&sheet).as_bytes());
    sheet.rows.push(vec!["Signature".into(), s]);
    xlsx(&[sheet])
}

/// The VAT 201 return as XML: the same content as the other files, the software's name and version, and the
/// seal as the last element, over the document without that element.
pub fn xml(key: &Secret32, doc: &Value) -> String {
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
        el("VendorFTARegistration", &doc["vendor_fta_registration"])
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
    x += "  ";
    let tail = "\n</VATReturn>\n";
    let s = seal(key, "xml", format!("{x}{tail}").as_bytes());
    format!("{x}<Signature>{s}</Signature>{tail}")
}

/// `{format, status}`: `unchanged` (exactly as this server exported it), `changed`, `unknown_key` (sealed by
/// another server) or `unsigned` (no seal found: not a return file from this app, an export older than the
/// seal, or a file saved again by another program).
pub fn check(key: &Secret32, bytes: &[u8]) -> Value {
    let (format, status) = if bytes.starts_with(b"PK\x03\x04") {
        ("xlsx", check_xlsx(key, bytes))
    } else {
        let text = String::from_utf8_lossy(bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&*text);
        match text.trim_start().as_bytes().first() {
            Some(b'{') => ("json", check_json(key, text)),
            Some(b'<') => ("xml", check_xml(key, text)),
            _ => ("csv", check_csv(key, text)),
        }
    };
    json!({ "format": format, "status": status })
}

fn check_json(key: &Secret32, text: &str) -> &'static str {
    let Ok(Value::Object(mut doc)) = serde_json::from_str::<Value>(text) else { return "unsigned" };
    let s = doc.remove("signature");
    let content = serde_json::to_vec(&doc).expect("serialises");
    verdict(key, "json", &content, s.as_ref().and_then(Value::as_str))
}

fn check_csv(key: &Secret32, text: &str) -> &'static str {
    let body = text.trim_end_matches(['\r', '\n']);
    let start = body.rfind('\n').map_or(0, |i| i + 1);
    let cells: Vec<&str> = body[start..].split(',').map(|c| c.trim_matches('"')).collect();
    if cells.first() != Some(&"signature") {
        return "unsigned";
    }
    verdict(key, "csv", &text.as_bytes()[..start], cells.get(1).copied())
}

/// The seal element of `text` (a child of the root named `Signature`, or the last `row` of a worksheet) and the
/// document without it.
fn cut(text: &str, last: impl Fn(&roxmltree::Document) -> Option<std::ops::Range<usize>>) -> Option<(String, String)> {
    let doc = crate::validate::xml(text).ok()?;
    let r = last(&doc)?;
    let seal = doc
        .descendants()
        .filter(|n| n.is_text() && r.contains(&n.range().start))
        .filter_map(|n| n.text())
        .find(|t| t.trim().starts_with(PREFIX))?
        .to_string();
    Some((format!("{}{}", &text[..r.start], &text[r.end..]), seal))
}

fn check_xml(key: &Secret32, text: &str) -> &'static str {
    let found = cut(text, |d| d.root_element().children().rfind(|n| n.has_tag_name("Signature")).map(|n| n.range()));
    match found {
        Some((content, s)) => verdict(key, "xml", content.as_bytes(), Some(&s)),
        None => "unsigned",
    }
}

fn check_xlsx(key: &Secret32, bytes: &[u8]) -> &'static str {
    let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else { return "unsigned" };
    let Ok(entry) = zip.by_name(SHEET) else { return "unsigned" };
    let mut sheet = String::new();
    if entry.take(MAX as u64).read_to_string(&mut sheet).is_err() {
        return "changed"; // the worksheet's checksum or text is broken: edited inside the zip
    }
    match cut(&sheet, |d| d.descendants().rfind(|n| n.has_tag_name("row")).map(|n| n.range())) {
        Some((content, s)) => verdict(key, "xlsx", content.as_bytes(), Some(&s)),
        None => "unsigned",
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileIn {
    /// The file as a data URL.
    file: String,
}

/// Tells whether a VAT return file is still exactly as this server exported it. Nothing is stored.
async fn check_file(State(st): State<AppState>, _ctx: CompanyCtx, Input(req): Input<FileIn>) -> AppResult<Json<Value>> {
    let bytes = req
        .file
        .split_once(";base64,")
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("file", "invalid"))?;
    if bytes.len() > MAX {
        return Err(AppError::field("file", "too_large"));
    }
    Ok(Json(check(&key(&st.db).await?, &bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let key = Secret32::new([3u8; 32]);
        let other = Secret32::new([4u8; 32]);
        let status = |k: &Secret32, b: &[u8]| check(k, b)["status"].as_str().unwrap().to_string();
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

    #[test]
    fn xml_is_well_formed_with_the_boxes() {
        let key = Secret32::new([3u8; 32]);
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
}
