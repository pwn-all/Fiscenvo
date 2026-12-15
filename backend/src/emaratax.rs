//! The EmaraTax offline VAT 201 template, filled from an approved return (B098; docs/TAX-FILING.md "EmaraTax offline
//! template"). EmaraTax lets a return be downloaded as an Excel template, completed offline and uploaded again
//! ("Download offline template", "Upload completed template": FTA EmaraTax VAT 201 user manual, October 2022, pp.
//! 16-17). The template can only be downloaded inside EmaraTax, so `LAYOUT` is the template as users download it
//! (`tests/fixtures/emaratax/vat201-template.xlsx`): a file laid out otherwise is refused, never guessed at.

use std::collections::HashMap;
use std::io::Write;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::calc::round2;
use crate::error::{AppError, AppResult};
use crate::filings::box_value;

/// The largest template accepted (the blank one is about 20 KB).
pub const MAX_FILE: usize = 2 * 1024 * 1024;
/// What the parts of a template unpack to at most, all together: a zip bomb stops here.
const MAX_UNPACKED: usize = 8 * 1024 * 1024;
const SHEET: &str = "xl/worksheets/sheet1.xml";
const VML: &str = "xl/drawings/vmlDrawing1.vml";

const OUTPUT: [Option<char>; 3] = [Some('H'), Some('K'), Some('O')];
const NONE: [Option<char>; 3] = [None; 3];

/// Each box row of the template: the box number (column D), its label (column E, less the `*` of a required box) and
/// the input cells of its amount, VAT and adjustment columns. Boxes 2 and 6 have none (EmaraTax fills them in from the
/// tourist refund operator and from customs, so the template's box 8 leaves them out), box 10 has no adjustment column,
/// and the totals 8 and 11-14 are formulas.
const LAYOUT: [(&str, u32, &str, [Option<char>; 3]); 20] = [
    ("1a", 13, "Standard rated supplies in Abu Dhabi", OUTPUT),
    ("1b", 15, "Standard rated supplies in Dubai", OUTPUT),
    ("1c", 17, "Standard rated supplies in Sharjah", OUTPUT),
    ("1d", 19, "Standard rated supplies in Ajman", OUTPUT),
    ("1e", 21, "Standard rated supplies in Umm Al Qwain", OUTPUT),
    ("1f", 23, "Standard rated supplies in Ras Al Khaimah", OUTPUT),
    ("1g", 25, "Standard rated supplies in Fujairah", OUTPUT),
    ("2", 27, "Tax Refunds provided to Tourists under the Tax Refunds for Tourists Scheme", NONE),
    ("3", 29, "Supplies subject to the reverse charge provisions", [Some('H'), Some('K'), None]),
    ("4", 31, "Zero rated supplies", [Some('H'), None, None]),
    ("5", 33, "Exempt supplies", [Some('H'), None, None]),
    ("6", 35, "Goods imported into the UAE", NONE),
    ("7", 37, "Adjustments to goods imported into the UAE", [Some('H'), Some('K'), None]),
    ("8", 39, "Totals", NONE),
    ("9", 45, "Standard rated expenses", [Some('H'), Some('K'), Some('N')]),
    ("10", 47, "Supplies subject to the reverse charge provisions", [Some('H'), Some('K'), None]),
    ("11", 49, "Totals", NONE),
    ("12", 54, "Total value of due tax for the period", NONE),
    ("13", 56, "Total value of recoverable tax for the period", NONE),
    ("14", 58, "Payable tax for the period", NONE),
];

/// A radio button: its control part and its drawn shape.
type Button = (&'static str, &'static str);

/// The Yes/No questions: the figure answering it, the cell its buttons are linked to (1 Yes, 2 No) and its buttons, Yes
/// first.
const QUESTIONS: [(&str, &str, [Button; 2]); 2] = [
    (
        "refund_requested",
        "D63",
        [("xl/ctrlProps/ctrlProp3.xml", "_x0000_s1045"), ("xl/ctrlProps/ctrlProp4.xml", "_x0000_s1047")],
    ),
    (
        "profit_margin_scheme",
        "D70",
        [("xl/ctrlProps/ctrlProp5.xml", "_x0000_s1049"), ("xl/ctrlProps/ctrlProp6.xml", "_x0000_s1051")],
    ),
];

/// `template` (the blank VAT 201 template from EmaraTax) with every box's amount, VAT and adjustment from `figures` (an
/// approved return in its current form, `filings::current_form`) and the refund and profit margin scheme answers. Only
/// the input cells, the totals' cached values, the answers' buttons and the workbook's "recalculate on open" change:
/// every other part stays byte for byte. `422 file: template_unrecognised` for any other file; `409 template_out_of_range` for a figure the
/// template's own validation refuses.
pub fn fill_vat201(template: &[u8], figures: &Value) -> AppResult<Vec<u8>> {
    let writes = writes(figures)?;
    let unrecognised = || AppError::field("file", "template_unrecognised");
    let mut parts = crate::return_file::zip_parts(template, MAX_UNPACKED).map_err(|_| unrecognised())?;
    // The filled file is kept in the tax archive: checked as every Office upload is (`files::sniff`: no VBA project), its
    // part names unpacking where they say, each once (docs/SECURITY-MODEL.md, "Archive entry names are never paths").
    let mut seen = std::collections::HashSet::new();
    if crate::files::sniff(template, "template.xlsx") != Some(crate::io::XLSX_TYPE)
        || !parts.iter().all(|(n, _)| plain_name(n) && seen.insert(n.to_ascii_lowercase()))
    {
        return Err(unrecognised());
    }
    let text = |name: &str| parts.iter().find(|(n, _)| n == name).and_then(|(_, b)| String::from_utf8(b.clone()).ok());
    let sheet = text(SHEET).ok_or_else(unrecognised)?;
    let styles = text("xl/styles.xml").ok_or_else(unrecognised)?;
    let sheet =
        fill_sheet(&sheet, text("xl/sharedStrings.xml").as_deref(), &styles, &writes).ok_or_else(unrecognised)?;
    let workbook = recalc_on_open(&text("xl/workbook.xml").ok_or_else(unrecognised)?).ok_or_else(unrecognised)?;
    let mut edited = vec![(SHEET.to_string(), sheet), ("xl/workbook.xml".into(), workbook)];
    let mut vml = text(VML).ok_or_else(unrecognised)?;
    for (key, cell, buttons) in QUESTIONS {
        let (yes, link) = (figures[key].as_bool() == Some(true), format!("${}${}", &cell[..1], &cell[1..]));
        for (i, (part, shape)) in buttons.into_iter().enumerate() {
            let prop = text(part).filter(|p| p.contains("objectType=\"Radio\""));
            let prop =
                prop.filter(|p| i == 1 || p.contains(&format!("fmlaLink=\"{link}\""))).ok_or_else(unrecognised)?;
            // Its caption, and on the first button the link to the cell.
            let marks = if i == 0 {
                [">Yes<".into(), format!("<x:FmlaLink>{link}</x:FmlaLink>")]
            } else {
                [">No<".into(), String::new()]
            };
            vml = radio_shape(&vml, shape, &marks, yes == (i == 0)).ok_or_else(unrecognised)?;
            edited.push((part.to_string(), radio_prop(&prop, yes == (i == 0))));
        }
    }
    edited.push((VML.into(), vml));
    for (name, body) in edited {
        if let Some(p) = parts.iter_mut().find(|(n, _)| *n == name) {
            p.1 = body.into_bytes();
        }
    }
    let internal = |e: &dyn std::fmt::Display| AppError::internal(format!("template zip: {e}"));
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, body) in &parts {
        if name.ends_with('/') {
            w.add_directory(name.as_str(), opts).map_err(|e| internal(&e))?;
        } else {
            w.start_file(name.as_str(), opts).map_err(|e| internal(&e))?;
            w.write_all(body).map_err(|e| internal(&e))?;
        }
    }
    Ok(w.finish().map_err(|e| internal(&e))?.into_inner())
}

/// The cells to write, `(reference, value)`: every input cell of `LAYOUT` and the two answers.
fn writes(figures: &Value) -> AppResult<Vec<(String, String)>> {
    let max = Decimal::new(9_999_999_999_999, 2); // the template's validation of every figure: ±99,999,999,999.99
    let mut out = Vec::new();
    for (id, row, _, cells) in LAYOUT {
        for (column, cell) in ["amount", "vat", "adjustment"].into_iter().zip(cells) {
            let Some(col) = cell else { continue };
            let x = box_value(figures, id, column);
            // Boxes 1a-1g: the form takes the relief as a positive number and subtracts it (box 8's adjustment is
            // -(O13+…+O25)); Fiscenvo keeps it negative, as the online form shows it.
            let (x, low) = if col == 'O' { (-x, Decimal::ZERO) } else { (x, -max) };
            if x < low || x > max {
                let msg = format!("Box {id} ({column}): {x} is outside what the EmaraTax template takes");
                return Err(AppError::conflict("template_out_of_range", msg));
            }
            out.push((format!("{col}{row}"), round2(if x.is_zero() { Decimal::ZERO } else { x }).to_string()));
        }
    }
    for (key, cell, _) in QUESTIONS {
        out.push((cell.into(), if figures[key].as_bool() == Some(true) { "1" } else { "2" }.into()));
    }
    Ok(out)
}

/// The worksheet with `writes` in its cells, or `None` when it is not laid out as `LAYOUT` says: each box's number and
/// label in its row, and each cell written an input cell (unlocked, no formula).
fn fill_sheet(sheet: &str, strings: Option<&str>, styles: &str, writes: &[(String, String)]) -> Option<String> {
    let doc = crate::validate::xml(sheet).ok()?;
    let strings = match strings {
        Some(s) => {
            crate::validate::xml(s).ok()?.root_element().children().filter(|n| n.has_tag_name("si")).map(runs).collect()
        }
        None => Vec::new(),
    };
    let styles = crate::validate::xml(styles).ok()?;
    let xfs = styles.root_element().children().find(|n| n.has_tag_name("cellXfs"))?;
    // Every style locks its cells unless its protection says otherwise.
    let locked: Vec<bool> = xfs
        .children()
        .filter(|n| n.has_tag_name("xf"))
        .map(|xf| {
            !xf.children().any(|p| p.has_tag_name("protection") && matches!(p.attribute("locked"), Some("0" | "false")))
        })
        .collect();
    let all: Vec<roxmltree::Node> = doc
        .descendants()
        .filter(|n| n.has_tag_name("row"))
        .flat_map(|r| r.children().filter(|c| c.has_tag_name("c")))
        .collect();
    let cells: HashMap<&str, roxmltree::Node> = all.iter().filter_map(|c| Some((c.attribute("r")?, *c))).collect();
    if cells.len() != all.len() {
        return None; // a cell given twice, or without its reference: a reader may take another one than we write
    }
    let text = |r: &str| -> Option<String> {
        let c = cells.get(r)?;
        let value = c.children().find(|n| n.has_tag_name("v")).and_then(|v| v.text());
        match c.attribute("t") {
            Some("s") => strings.get(value?.trim().parse::<usize>().ok()?).cloned(),
            Some("inlineStr") => Some(runs(*c)),
            _ => value.map(str::to_string),
        }
    };
    for (id, row, label, _) in LAYOUT {
        let named =
            text(&format!("E{row}")).is_some_and(|t| t.trim().trim_end_matches('*').trim().eq_ignore_ascii_case(label));
        if text(&format!("D{row}")).as_deref() != Some(id) || !named {
            return None;
        }
    }
    let mut edits = Vec::new();
    for (r, v) in writes {
        let c = cells.get(r.as_str())?;
        let style = c.attribute("s").map_or(Some(0), |s| s.parse::<usize>().ok())?;
        if *locked.get(style)? || c.children().any(|n| n.has_tag_name("f")) {
            return None;
        }
        let s = c.attribute("s").map(|_| format!(" s=\"{style}\"")).unwrap_or_default();
        edits.push((c.range(), format!("<c r=\"{r}\"{s}><v>{v}</v></c>")));
    }
    // The totals' cached values, so a reader that does not recalculate sees them too (Excel recalculates on open).
    let written: HashMap<&str, Decimal> =
        writes.iter().filter_map(|(r, v)| Some((r.as_str(), v.parse().ok()?))).collect();
    for c in cells.values() {
        let Some(f) = c.children().find(|n| n.has_tag_name("f")).and_then(|f| f.text()) else { continue };
        let (Some(v), Some(x)) = (c.children().find(|n| n.has_tag_name("v")), evaluate(f, &cells, &written, 0)) else {
            continue;
        };
        // `-(O13+…)` of zeros is a negative zero: written as `0.00`, as the inputs are.
        edits.push((v.range(), format!("<v>{}</v>", round2(if x.is_zero() { Decimal::ZERO } else { x }))));
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut out = sheet.to_string();
    for (range, cell) in edits {
        out.replace_range(range, &cell);
    }
    Some(out)
}

/// The value of formula `f`, when it only adds and subtracts cells (`H54-H56`, `-(O13+O15)`): a cell is what `written`
/// puts there, its own formula's value, or its number (an empty or missing cell 0). `None` for anything else, a text
/// cell or a chain deeper than ten formulas: its cached value then stays as it was.
fn evaluate(
    f: &str,
    cells: &HashMap<&str, roxmltree::Node>,
    written: &HashMap<&str, Decimal>,
    depth: u8,
) -> Option<Decimal> {
    if depth > 10 {
        return None;
    }
    let cell = |r: &str| -> Option<Decimal> {
        if let Some(x) = written.get(r) {
            return Some(*x);
        }
        let Some(c) = cells.get(r) else { return Some(Decimal::ZERO) };
        if let Some(f) = c.children().find(|n| n.has_tag_name("f")).and_then(|f| f.text()) {
            return evaluate(f, cells, written, depth + 1);
        }
        if c.attribute("t").is_some_and(|t| t != "n") {
            return None;
        }
        c.children()
            .find(|n| n.has_tag_name("v"))
            .and_then(|v| v.text())
            .map_or(Some(Decimal::ZERO), |v| v.trim().parse().ok())
    };
    // Terms with their signs: a leading `-(…)` negates the sum inside it.
    let (negated, body) = match f.trim().strip_prefix("-(").and_then(|b| b.strip_suffix(')')) {
        Some(b) => (true, b),
        None => (false, f.trim()),
    };
    let reference = |t: &str| {
        let letters = t.bytes().take_while(u8::is_ascii_uppercase).count();
        (1..=3).contains(&letters) && t.len() > letters && t.bytes().skip(letters).all(|b| b.is_ascii_digit())
    };
    let (mut total, mut sign, mut term) = (Decimal::ZERO, Decimal::ONE, String::new());
    for (i, ch) in body.chars().chain(['+']).enumerate() {
        match ch {
            '+' | '-' if term.is_empty() && !(i == 0 && ch == '-') => return None,
            '+' | '-' => {
                if !term.is_empty() {
                    total += sign * if reference(&term) { cell(&term)? } else { return None };
                }
                (sign, term) = (if ch == '-' { -Decimal::ONE } else { Decimal::ONE }, String::new());
            }
            c if c.is_ascii_alphanumeric() => term.push(c),
            _ => return None,
        }
    }
    Some(if negated { -total } else { total })
}

/// A part name as Office writes them (`xl/_rels/workbook.xml.rels`, `[Content_Types].xml`): relative, no `..`, no
/// backslash, no trailing dot, nothing but ASCII letters, digits and `[]_.-` between the slashes.
fn plain_name(name: &str) -> bool {
    name.split('/').all(|s| {
        !s.is_empty() && !s.ends_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"[]_.-".contains(&b))
    })
}

/// The text of a shared or inline string: its runs, without phonetic hints.
fn runs(n: roxmltree::Node) -> String {
    let text = n.descendants().filter(|t| t.has_tag_name("t") && !t.ancestors().any(|a| a.has_tag_name("rPh")));
    text.filter_map(|t| t.text()).collect()
}

/// A radio button's control part, checked or not.
fn radio_prop(prop: &str, on: bool) -> String {
    let off = prop.replace(" checked=\"Checked\"", "");
    if on { off.replacen("objectType=\"Radio\"", "objectType=\"Radio\" checked=\"Checked\"", 1) } else { off }
}

/// `vml` with the radio button drawn as `shape` checked or not (`<x:Checked>` in its client data), or `None` when no
/// radio button of that id holds each of `marks`.
fn radio_shape(vml: &str, shape: &str, marks: &[String], on: bool) -> Option<String> {
    let start = vml.find(&format!("<v:shape id=\"{shape}\""))?;
    let end = start + vml[start..].find("</v:shape>")?;
    let mut block = vml[start..end].to_string();
    if !block.contains("ObjectType=\"Radio\"") || !marks.iter().all(|m| block.contains(m)) {
        return None;
    }
    if let Some(at) = block.find("<x:Checked>") {
        let close = at + block[at..].find("</x:Checked>")? + "</x:Checked>".len();
        let from = block[..at].trim_end().len(); // with the line break before it
        block.replace_range(from..close, "");
    }
    if on {
        let at = block
            .find("</x:TextVAlign>")
            .map(|i| i + "</x:TextVAlign>".len())
            .or_else(|| block.find("</x:ClientData>"))?;
        let eol = if block.contains("\r\n") { "\r\n" } else { "\n" }; // as Excel wrote the drawing
        block.insert_str(at, &format!("{eol}   <x:Checked>1</x:Checked>"));
    }
    Some(format!("{}{block}{}", &vml[..start], &vml[end..]))
}

/// The workbook told to recalculate on open (`fullCalcOnLoad`), so the template's totals follow the figures written.
fn recalc_on_open(workbook: &str) -> Option<String> {
    let at = workbook.find("<calcPr")? + "<calcPr".len();
    let end = at + workbook[at..].find('>')?;
    let tag = workbook[at..end].replace(" fullCalcOnLoad=\"0\"", "").replace(" fullCalcOnLoad=\"false\"", "");
    let on = if tag.contains("fullCalcOnLoad=") { "" } else { " fullCalcOnLoad=\"1\"" };
    Some(format!("{}{on}{tag}{}", &workbook[..at], &workbook[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEMPLATE: &[u8] = include_bytes!("../tests/fixtures/emaratax/vat201-template.xlsx");

    fn parts(file: &[u8]) -> Vec<(String, Vec<u8>)> {
        crate::return_file::zip_parts(file, usize::MAX).unwrap()
    }

    fn part(file: &[u8], name: &str) -> String {
        String::from_utf8(parts(file).into_iter().find(|(n, _)| n == name).unwrap().1).unwrap()
    }

    /// A return with a figure in every box the template takes, boxes 2 and 6 as EmaraTax prefilled them.
    fn figures(refund: bool, margin: bool) -> Value {
        let b = |id: &str, amount: Option<&str>, vat: Option<&str>, adjustment: Option<&str>| json!({ "box": id, "amount": amount, "vat": vat, "adjustment": adjustment });
        json!({
            "boxes": [
                b("1a", Some("1000.00"), Some("50.00"), Some("0.00")),
                b("1b", Some("14000.00"), Some("700.00"), Some("-40.00")),
                b("1c", Some("0.00"), Some("0.00"), Some("0.00")),
                b("1d", Some("200.00"), Some("10.00"), Some("0.00")),
                b("1e", Some("0.00"), Some("0.00"), Some("-0.01")),
                b("1f", Some("0.00"), Some("0.00"), Some("0.00")),
                b("1g", Some("-100.00"), Some("-5.00"), Some("0.00")),
                b("2", Some("-2000.00"), Some("-100.00"), None),
                b("3", Some("3672.50"), Some("183.63"), None),
                b("4", Some("2000.00"), None, None),
                b("5", Some("60000.00"), None, None),
                b("6", Some("3000.00"), Some("150.00"), None),
                b("7", Some("-200.00"), Some("-10.00"), None),
                b("8", Some("82572.50"), Some("978.63"), Some("-40.01")),
                b("9", Some("1200.00"), Some("60.00"), Some("-25.50")),
                b("10", Some("6672.50"), Some("333.63"), None),
                b("11", Some("7872.50"), Some("393.63"), Some("-25.50")),
                b("12", None, Some("938.62"), None),
                b("13", None, Some("368.13"), None),
                b("14", None, Some("570.49"), None),
            ],
            "payable": "570.49", "refund_requested": refund, "profit_margin_scheme": margin,
        })
    }

    /// The cells of a worksheet by reference: their byte range and value.
    fn cells(sheet: &str) -> HashMap<String, (std::ops::Range<usize>, Option<String>)> {
        let doc = roxmltree::Document::parse(sheet).unwrap();
        doc.descendants()
            .filter(|n| n.has_tag_name("c"))
            .map(|c| {
                let v = c.children().find(|n| n.has_tag_name("v")).and_then(|v| v.text()).map(str::to_string);
                (c.attribute("r").unwrap().to_string(), (c.range(), v))
            })
            .collect()
    }

    fn refused(r: AppResult<Vec<u8>>) -> String {
        match r {
            Err(AppError::Validation(f)) => format!("{}: {}", f[0].0, f[0].1),
            Err(AppError::Api { code, .. }) => code.into(),
            Err(e) => panic!("{e:?}"),
            Ok(_) => "filled".into(),
        }
    }

    /// The template's parts, edited by `edit` and zipped again.
    fn rezip(edit: impl Fn(&str, String) -> String) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, body) in parts(TEMPLATE) {
            w.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).unwrap();
            let body = match String::from_utf8(body) {
                Ok(text) => edit(&name, text).into_bytes(),
                Err(e) => e.into_bytes(),
            };
            w.write_all(&body).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// Golden: every input cell holds its box's figure (box 1's relief as the positive number the form subtracts),
    /// nothing else in the sheet moves (writing the template's own cells back gives it byte for byte), the workbook
    /// recalculates on open, and every other part is the template's.
    #[test]
    fn every_box_goes_in_its_cell_and_nothing_else_moves() {
        let filled = fill_vat201(TEMPLATE, &figures(false, false)).unwrap();
        let want = [
            ("H13", "1000.00"),
            ("K13", "50.00"),
            ("O13", "0.00"),
            ("H15", "14000.00"),
            ("K15", "700.00"),
            ("O15", "40.00"),
            ("H17", "0.00"),
            ("K17", "0.00"),
            ("O17", "0.00"),
            ("H19", "200.00"),
            ("K19", "10.00"),
            ("O19", "0.00"),
            ("H21", "0.00"),
            ("K21", "0.00"),
            ("O21", "0.01"),
            ("H23", "0.00"),
            ("K23", "0.00"),
            ("O23", "0.00"),
            ("H25", "-100.00"),
            ("K25", "-5.00"),
            ("O25", "0.00"),
            ("H29", "3672.50"),
            ("K29", "183.63"),
            ("H31", "2000.00"),
            ("H33", "60000.00"),
            ("H37", "-200.00"),
            ("K37", "-10.00"),
            ("H45", "1200.00"),
            ("K45", "60.00"),
            ("N45", "-25.50"),
            ("H47", "6672.50"),
            ("K47", "333.63"),
            ("D63", "2"),
            ("D70", "2"),
        ];
        let (before, after) = (part(TEMPLATE, SHEET), part(&filled, SHEET));
        let (old, new) = (cells(&before), cells(&after));
        for (r, v) in want {
            assert_eq!(new[r].1.as_deref(), Some(v), "{r}");
        }
        // The totals' formulas stay; their cached values are what they add up to (boxes 2 and 6 and box 10's
        // adjustment, EmaraTax's or absent, count as the template has them: 0).
        let totals = [
            ("H39", "80572.50"),
            ("K39", "928.63"),
            ("N39", "-40.01"),
            ("H49", "7872.50"),
            ("K49", "393.63"),
            ("N49", "-25.50"),
            ("H54", "888.62"),
            ("H56", "368.13"),
            ("H58", "520.49"),
        ];
        for (r, v) in totals {
            assert_eq!(new[r].1.as_deref(), Some(v), "{r}");
            assert!(after[new[r].0.clone()].contains("<f>") && before[old[r].0.clone()].contains("<v>0</v>"), "{r}");
        }
        // Boxes 2 and 6 (EmaraTax's) and box 10's adjustment are left as they were.
        for (r, (_, v)) in &old {
            if !want.iter().chain(&totals).any(|(w, _)| w == r) {
                assert_eq!(&new[r].1, v, "{r}");
            }
        }
        let mut restored = after.clone();
        let mut written: Vec<&str> = want.iter().chain(&totals).map(|(r, _)| *r).collect();
        written.sort_by_key(|r| std::cmp::Reverse(new[*r].0.start));
        for r in written {
            restored.replace_range(new[r].0.clone(), &before[old[r].0.clone()]);
        }
        assert_eq!(restored, before);
        assert_eq!(
            part(&filled, "xl/workbook.xml"),
            part(TEMPLATE, "xl/workbook.xml").replace("<calcPr calcId", "<calcPr fullCalcOnLoad=\"1\" calcId")
        );
        let template = parts(TEMPLATE);
        let names = |p: &[(String, Vec<u8>)]| p.iter().map(|p| p.0.clone()).collect::<Vec<_>>();
        assert_eq!(names(&template), names(&parts(&filled)), "the same parts, in the same order");
        for ((name, a), (_, b)) in template.iter().zip(&parts(&filled)) {
            if name != SHEET && name != "xl/workbook.xml" {
                assert!(a == b, "{name} changed");
            }
        }
        // A filled file filled again with the same return: the same parts.
        assert_eq!(parts(&fill_vat201(&filled, &figures(false, false)).unwrap()), parts(&filled));
    }

    /// No adjustment in boxes 1a-1g: the cached total `-(O13+…)` is `0.00`, never `-0.00`.
    #[test]
    fn a_nil_total_is_written_without_a_sign() {
        let mut f = figures(false, false);
        for b in f["boxes"].as_array_mut().unwrap() {
            if b["box"].as_str().is_some_and(|x| x.len() == 2 && x.ends_with(|c: char| c.is_ascii_lowercase()))
                || b["box"] == "8"
            {
                b["adjustment"] = json!("0.00");
            }
        }
        let filled = fill_vat201(TEMPLATE, &f).unwrap();
        assert_eq!(cells(&part(&filled, SHEET))["N39"].1.as_deref(), Some("0.00"));
    }

    /// Only sums and differences of cells are worked out; anything else, a text cell or a loop keeps its cached value.
    #[test]
    fn totals_are_worked_out_from_cells_only() {
        let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>2.5</v></c><c r="B1" t="s"><v>0</v></c>
            <c r="C1"><f>C2+A1</f><v>0</v></c></row><row r="2"><c r="C2"><f>C1</f><v>0</v></c></row></sheetData></worksheet>"#;
        let doc = roxmltree::Document::parse(sheet).unwrap();
        let cells: HashMap<&str, roxmltree::Node> =
            doc.descendants().filter(|n| n.has_tag_name("c")).map(|c| (c.attribute("r").unwrap(), c)).collect();
        let written = HashMap::from([("D1", Decimal::new(100, 0))]);
        let eval = |f: &str| evaluate(f, &cells, &written, 0);
        assert_eq!(eval("A1+D1-Z9"), Some(Decimal::new(1025, 1)), "a missing cell is 0");
        assert_eq!(eval("-(A1+D1)"), Some(Decimal::new(-1025, 1)));
        assert_eq!(eval("-A1"), Some(Decimal::new(-25, 1)));
        for f in ["A1*2", "SUM(A1)", "A1+5", "A1--D1", "A1+", "$A$1", "B1+A1", "C1", ""] {
            assert_eq!(eval(f), None, "{f}");
        }
    }

    /// The refund and profit margin scheme answers: the linked cell and the checked button, in the control part and in
    /// the drawing; answered No again, the parts are the template's.
    #[test]
    fn the_answers_check_their_buttons() {
        let yes = fill_vat201(TEMPLATE, &figures(true, true)).unwrap();
        let sheet = cells(&part(&yes, SHEET));
        assert_eq!((sheet["D63"].1.as_deref(), sheet["D70"].1.as_deref()), (Some("1"), Some("1")));
        for (n, on) in [(3, true), (4, false), (5, true), (6, false)] {
            let prop = part(&yes, &format!("xl/ctrlProps/ctrlProp{n}.xml"));
            assert_eq!(prop.contains("checked=\"Checked\""), on, "{prop}");
        }
        let vml = part(&yes, VML);
        for (shape, on) in
            [("_x0000_s1045", true), ("_x0000_s1047", false), ("_x0000_s1049", true), ("_x0000_s1051", false)]
        {
            let start = vml.find(&format!("<v:shape id=\"{shape}\"")).unwrap();
            let block = &vml[start..start + vml[start..].find("</v:shape>").unwrap()];
            assert_eq!(block.contains("<x:Checked>1</x:Checked>"), on, "{shape}");
        }
        // Only the refund: the margin scheme stays No.
        let refund = fill_vat201(TEMPLATE, &figures(true, false)).unwrap();
        assert_eq!(part(&refund, "xl/ctrlProps/ctrlProp6.xml"), part(TEMPLATE, "xl/ctrlProps/ctrlProp6.xml"));
        assert_eq!(part(&refund, "xl/ctrlProps/ctrlProp5.xml"), part(TEMPLATE, "xl/ctrlProps/ctrlProp5.xml"));
        let no = fill_vat201(&yes, &figures(false, false)).unwrap();
        for name in [VML, "xl/ctrlProps/ctrlProp3.xml", "xl/ctrlProps/ctrlProp4.xml", "xl/ctrlProps/ctrlProp5.xml"] {
            assert_eq!(part(&no, name), part(TEMPLATE, name), "{name}");
        }
    }

    /// The template's validation: ±99,999,999,999.99 in every figure cell, and box 1's adjustment column takes the
    /// relief only (0 to 99,999,999,999.99 once turned positive).
    #[test]
    fn figures_the_template_refuses() {
        let with = |id: &str, column: &str, x: &str| {
            let mut f = figures(false, false);
            let b = f["boxes"].as_array_mut().unwrap().iter_mut().find(|b| b["box"] == id).unwrap();
            b[column] = json!(x);
            refused(fill_vat201(TEMPLATE, &f))
        };
        assert_eq!(with("1b", "amount", "99999999999.99"), "filled");
        assert_eq!(with("1b", "amount", "100000000000.00"), "template_out_of_range");
        assert_eq!(with("9", "vat", "-99999999999.99"), "filled");
        assert_eq!(with("9", "vat", "-100000000000.00"), "template_out_of_range");
        assert_eq!(with("9", "adjustment", "-99999999999.99"), "filled");
        assert_eq!(with("1a", "adjustment", "-99999999999.99"), "filled");
        assert_eq!(with("1a", "adjustment", "-100000000000.00"), "template_out_of_range");
        assert_eq!(with("1a", "adjustment", "0.00"), "filled");
        assert_eq!(with("1a", "adjustment", "0.01"), "template_out_of_range", "the form only subtracts box 1's");
        // Box 4 has no VAT cell and box 2 no cell at all: what they hold is not written.
        assert_eq!(with("4", "vat", "100000000000.00"), "filled");
        assert_eq!(with("2", "amount", "-100000000000.00"), "filled");
    }

    /// Anything but the template, or the template laid out otherwise, is refused rather than filled.
    #[test]
    fn other_files_are_refused() {
        let f = figures(false, false);
        let unrecognised = "file: template_unrecognised";
        assert_eq!(refused(fill_vat201(b"not a workbook", &f)), unrecognised);
        let ours =
            crate::io::xlsx(&[crate::io::table_sheet("VAT Return (VAT 201)", vec![], vec!["Box".into()], vec![])]);
        assert_eq!(refused(fill_vat201(&ours, &f)), unrecognised, "Fiscenvo's own export");
        let edited = |part: &'static str, from: &'static str, to: &'static str| {
            rezip(move |name, text| if name == part { text.replacen(from, to, 1) } else { text })
        };
        assert_eq!(refused(fill_vat201(&edited("xl/workbook.xml", "", ""), &f)), "filled", "zipped again");
        let cases = [
            ("a label", "xl/sharedStrings.xml", "in Dubai*", "in Dubai Marina*"),
            ("a box number", "xl/sharedStrings.xml", "<t>1b</t>", "<t>1h</t>"),
            ("a row moved", SHEET, "<c r=\"D45\" s=\"19\"><v>9</v></c>", "<c r=\"D45\" s=\"19\"><v>10</v></c>"),
            ("an input cell locked", SHEET, "<c r=\"H15\" s=\"82\">", "<c r=\"H15\" s=\"83\">"),
            (
                "an input cell with a formula",
                SHEET,
                "<c r=\"K45\" s=\"82\"><v>0</v>",
                "<c r=\"K45\" s=\"82\"><f>H45*5%</f><v>0</v>",
            ),
            ("an input cell missing", SHEET, "<c r=\"N45\" s=\"82\"><v>0</v></c>", ""),
            (
                "a cell given twice",
                SHEET,
                "<c r=\"H15\" s=\"82\"><v>0</v></c>",
                "<c r=\"H15\" s=\"82\"><v>0</v></c><c r=\"H15\" s=\"82\"><v>9</v></c>",
            ),
            ("a button not linked", "xl/ctrlProps/ctrlProp3.xml", "fmlaLink=\"$D$63\"", "fmlaLink=\"$D$64\""),
            ("a button not a radio", "xl/ctrlProps/ctrlProp4.xml", "objectType=\"Radio\"", "objectType=\"CheckBox\""),
            ("a drawing without the Yes", VML, ">Yes<", ">Oui<"),
            ("no calculation settings", "xl/workbook.xml", "<calcPr calcId=\"191029\"/>", ""),
            ("not XML", SHEET, "<sheetData>", "<sheetData"),
        ];
        for (what, part, from, to) in cases {
            assert_eq!(refused(fill_vat201(&edited(part, from, to), &f)), unrecognised, "{what}");
        }
        // A part missing; a part added that is a VBA project (by name, or by its content type: refused in every Office
        // upload), or whose name unpacks outside the folder or over another part; a zip that unpacks to more than 8 MB.
        let zipped = |list: Vec<(String, Vec<u8>)>| {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for (name, body) in list {
                w.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).unwrap();
                w.write_all(&body).unwrap();
            }
            w.finish().unwrap().into_inner()
        };
        let missing = parts(TEMPLATE).into_iter().filter(|(n, _)| n != VML).collect();
        assert_eq!(refused(fill_vat201(&zipped(missing), &f)), unrecognised);
        let added = |name: &str| {
            let mut list = parts(TEMPLATE);
            list.push((name.to_string(), b"\xd0\xcf\x11\xe0".to_vec()));
            refused(fill_vat201(&zipped(list), &f))
        };
        assert_eq!(added("xl/media/image9.bin"), "filled", "a part more is no reason");
        for name in ["xl/vbaProject.bin", "../evil.bin", "/xl/x.bin", "xl\\x.bin", "xl/x.bin.", "XL/workbook.xml"] {
            assert_eq!(added(name), unrecognised, "{name}");
        }
        let vba = "<Override PartName=\"/xl/media/image9.bin\" ContentType=\"application/vnd.ms-office.vbaProject\"/></Types>";
        let renamed =
            rezip(|name, text| if name == "[Content_Types].xml" { text.replace("</Types>", vba) } else { text });
        assert_eq!(refused(fill_vat201(&renamed, &f)), unrecognised, "a VBA project by its content type");
        let bomb = rezip(
            |name, text| if name == "xl/theme/theme1.xml" { format!("{text}{}", " ".repeat(9 << 20)) } else { text },
        );
        assert!(bomb.len() < 100_000, "{}", bomb.len());
        assert_eq!(refused(fill_vat201(&bomb, &f)), unrecognised);
    }
}
