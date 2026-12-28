//! The FTA answer pack (docs/fta/*.md) agrees with the code. The FTA's guidelines (p. 7) disqualify a vendor whose
//! answers are inaccurate, and Appendix 3 condition 4.1 asks for answers "true, complete and accurate", so the pack is
//! checked like code: the tax code list of checklist 2.6 is exactly the set the FAF writes, every function or test it
//! names exists where it says, no answer points at a line number (they drift; the pack names functions instead), and
//! every VAT check a return can raise is documented and translated. No database needed.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The answer pack: every Markdown file of docs/fta.
fn pack() -> Vec<(String, String)> {
    let dir = root().join("docs/fta");
    let mut out: Vec<(String, String)> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().to_string(), std::fs::read_to_string(&p).unwrap()))
        .collect();
    out.sort();
    out
}

/// Every Rust file of the backend (sources and tests), by file name.
fn sources() -> Vec<(String, String)> {
    let mut stack = vec![root().join("backend/src"), root().join("backend/tests")];
    let mut out = Vec::new();
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            stack.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push((p.file_name().unwrap().to_string_lossy().to_string(), std::fs::read_to_string(&p).unwrap()));
        }
    }
    out
}

/// `name` is defined in `text` (a function, a constant, a type).
fn defines(text: &str, name: &str) -> bool {
    ["fn ", "const ", "static ", "struct ", "enum ", "type "].iter().any(|kw| {
        text.match_indices(&format!("{kw}{name}")).any(|(i, m)| {
            let after = text[i + m.len()..].chars().next();
            after.is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
        })
    })
}

/// The backticked spans of a line, in order.
fn spans(line: &str) -> Vec<&str> {
    line.split('`').skip(1).step_by(2).collect()
}

#[test]
fn checklist_codes_are_the_codes_the_faf_writes() {
    let checklist = read("docs/fta/checklist.md");
    let (mut vat, mut excise) = (BTreeSet::new(), BTreeSet::new());
    for line in checklist.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        if let [_, code, tax, ..] = cells.as_slice() {
            let Some(code) = code.strip_prefix('`').and_then(|c| c.strip_suffix('`')) else { continue };
            match *tax {
                "VAT" => vat.insert(code.to_string()),
                "Excise" => excise.insert(code.to_string()),
                _ => false,
            };
        }
    }
    let codes = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(vat, codes(&fiscenvo::faf::TAX_CODES), "checklist 2.6 lists the VAT codes the FAF writes");
    assert_eq!(excise, codes(&fiscenvo::faf::EXCISE_CODES), "checklist 2.6 lists the Excise codes the FAF writes");
}

#[test]
fn every_function_and_test_the_pack_names_exists() {
    let src = sources();
    let mut missing = Vec::new();
    for (doc, text) in pack() {
        for line in text.lines() {
            let s = spans(line);
            // "`file.rs` `name`": defined in that file.
            for w in s.windows(2) {
                let (Some(file), name) = (w[0].rsplit('/').next().filter(|f| f.ends_with(".rs")), w[1]) else {
                    continue;
                };
                if !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
                    continue;
                }
                let found = src.iter().filter(|(n, _)| n == file).collect::<Vec<_>>();
                if found.is_empty() {
                    missing.push(format!("{doc}: no file {file}"));
                } else if !found.iter().any(|(_, t)| defines(t, name)) {
                    missing.push(format!("{doc}: {file} has no `{name}`"));
                }
            }
            // "test `name`", "tests `a`, `b` and `c`": tests anywhere (a file first is the case above).
            for marker in ["test `", "tests `"] {
                for (at, _) in line.match_indices(marker) {
                    let mut rest = &line[at + marker.len() - 1..];
                    while let Some((name, after)) = rest.strip_prefix('`').and_then(|r| r.split_once('`')) {
                        if name.ends_with(".rs")
                            || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                        {
                            break;
                        }
                        if !src.iter().any(|(_, t)| defines(t, name)) {
                            missing.push(format!("{doc}: no test `{name}`"));
                        }
                        rest = after.strip_prefix(", ").or_else(|| after.strip_prefix(" and ")).unwrap_or("");
                    }
                }
            }
        }
    }
    // Any other name in code style (`closing_the_books_locks_every_module`, `correction_needs_voluntary_disclosure`,
    // `vendor_fta_registration`) is somewhere in the code: a renamed test or field is caught wherever it is cited.
    let all: String = src.iter().map(|(_, t)| t.as_str()).collect();
    for (doc, text) in pack() {
        for line in text.lines() {
            for name in spans(line) {
                let code_style = name.contains('_')
                    && name.len() > 3
                    && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
                if code_style && !all.contains(name) {
                    missing.push(format!("{doc}: `{name}` is nowhere in the code"));
                }
            }
        }
    }
    missing.sort();
    missing.dedup();
    assert!(missing.is_empty(), "the FTA pack names what the code does not have:\n{}", missing.join("\n"));
}

#[test]
fn the_pack_names_code_not_line_numbers() {
    let mut found = Vec::new();
    for (doc, text) in pack() {
        for (n, line) in text.lines().enumerate() {
            for s in spans(line) {
                let numbered = s.split_once(".rs:").is_some_and(|(_, l)| l.starts_with(|c: char| c.is_ascii_digit()))
                    || s.strip_prefix(':').is_some_and(|l| l.starts_with(|c: char| c.is_ascii_digit()));
                if numbered {
                    found.push(format!("{doc}:{}: `{s}`", n + 1));
                }
            }
        }
    }
    assert!(found.is_empty(), "line numbers drift with every change; name the function:\n{}", found.join("\n"));
}

/// The VAT checks `filings.rs` can raise (the string after `check(`, CT checks aside).
fn vat_checks() -> BTreeSet<String> {
    let text = read("backend/src/filings.rs");
    let text = &text[..text.find("#[cfg(test)]").unwrap_or(text.len())];
    let mut out = BTreeSet::new();
    for (at, _) in text.match_indices("check(") {
        let call = &text[at..text.len().min(at + 200)];
        let Some(code) = call.split('"').nth(1) else { continue };
        if code == "error" {
            continue; // the code is a constant: below
        }
        if !code.is_empty() && code.chars().all(|c| c.is_ascii_lowercase() || c == '_') && !code.starts_with("ct_") {
            out.insert(code.to_string());
        }
    }
    for (at, _) in text.match_indices(": &str = \"previous_app_") {
        out.extend(text[at..].split('"').nth(1).map(str::to_string));
    }
    out
}

#[test]
fn every_vat_check_is_documented_and_translated() {
    let checks = vat_checks();
    assert!(checks.len() >= 15 && checks.contains("einvoice_not_sent"), "the scan broke: {checks:?}");
    let doc = read("docs/TAX-FILING.md");
    let mut i18n = read("web/src/lib/i18n/en.ts");
    for e in std::fs::read_dir(root().join("web/src/lib/i18n/modules")).unwrap() {
        i18n += &std::fs::read_to_string(e.unwrap().path()).unwrap();
    }
    let mut missing = Vec::new();
    for c in &checks {
        if !doc.contains(&format!("| `{c}` |")) {
            missing.push(format!("{c}: not in docs/TAX-FILING.md \"Automatic checks\""));
        }
        if !i18n.contains(&format!("'chk.{c}'")) {
            missing.push(format!("{c}: no 'chk.{c}' string"));
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}
