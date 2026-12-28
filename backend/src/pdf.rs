//! PDF copies of invoices, credit notes and quotes, attached to customer emails and downloadable.
//! Same content and bilingual labels as the printed view (web/src/lib/components/InvoiceDocument.svelte).
//! One embedded font covers Latin and Arabic (IBM Plex Sans Arabic, SIL OFL 1.1): rustybuzz shapes
//! each run and unicode-bidi puts mixed English/Arabic text in visual order.
use krilla::Document;
use krilla::color::rgb;
use krilla::geom::{PathBuilder, Point, Rect};
use krilla::metadata::Metadata;
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::Fill;
use krilla::text::{Font, GlyphId, KrillaGlyph};
use rust_decimal::Decimal;
use rustybuzz::{Direction, Face, UnicodeBuffer};
use unicode_bidi::BidiInfo;
use uuid::Uuid;

use crate::calc::Totals;
use crate::company::{Address, CompanyProfile};
use crate::customers::Customer;
use crate::invoices::InvoiceInput;
use crate::io::Sheet;
use crate::sales::grouped;

const REGULAR: &[u8] = include_bytes!("../assets/fonts/IBMPlexSansArabic-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../assets/fonts/IBMPlexSansArabic-Bold.ttf");
/// The UAE Dirham sign (U+20C3, Unicode 18.0) only, which the main font lacks (B158; `scripts/dirham-font.py`).
const DIRHAM: &[u8] = include_bytes!("../assets/fonts/FiscenvoDirham.ttf");
/// The UAE Dirham sign (B158): it stands left of the amount, instead of "AED" (CBUAE guidelines).
pub const DIRHAM_SIGN: char = '\u{20C3}';

/// How a currency is written before an amount: the Dirham sign for AED when the company prints it (B158), else its code.
pub fn currency_mark<'a>(s: &CompanyProfile, code: &'a str) -> &'a str {
    if s.dirham_sign && code == "AED" { "\u{20C3}" } else { code }
}

// A4 in points, page margin, and where content stops above the page footer.
const W: f32 = 595.28;
const H: f32 = 841.89;
const M: f32 = 40.0;
const BOTTOM: f32 = H - 60.0;

type Rgb = (u8, u8, u8);
const INK: Rgb = (24, 24, 27);
const MUTED: Rgb = (113, 113, 122);
const RULE: Rgb = (228, 228, 231);
const SHADE: Rgb = (244, 244, 245);
const RED: Rgb = (220, 38, 38);

/// The label of what an invoice wrote off as a bad debt.
const WRITTEN_OFF: (&str, &str) = ("Written off (bad debt)", "مشطوب (ديون معدومة)");

/// Everything one document needs, already decrypted (serialised only to fingerprint it, `portal.rs`).
#[derive(Clone, serde::Serialize)]
pub struct Doc {
    /// "invoice", "credit_note", "quote", "sales_order", "delivery_note" (no prices; `input.issue_date` is the
    /// delivery date), "purchase_order" (then `seller` is us, `buyer` the supplier) or "self_billed" (then
    /// `seller` is the supplier, `buyer` us: we raise its tax invoice).
    pub kind: String,
    pub draft: bool,
    pub number: String,
    pub type_code: Option<String>,
    pub input: InvoiceInput,
    pub seller: CompanyProfile,
    pub buyer: Option<Customer>,
    pub totals: Totals,
    pub pay_url: Option<String>,
    pub uuid: Option<Uuid>,
    /// Sold to a consumer (B2C, `pint_ae::consumer`): a simplified tax invoice.
    pub simplified: bool,
    /// Billed as a disclosed agent: the principal we sell for.
    pub principal: Option<Box<crate::customers::CustomerData>>,
    /// Custom fields marked "print", listed with the document facts (docs/CUSTOMIZATION.md).
    pub fields: Vec<crate::invoices::Attribute>,
    /// A quote or order printed as a proforma invoice (B157): titled so, "not a tax invoice", no ledger or VAT effect.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub proforma: bool,
}

impl Doc {
    pub fn filename(&self) -> String {
        let n = self.number.replace(['"', '\\', '/'], "");
        format!("{}.pdf", if n.is_empty() { "draft".into() } else { n })
    }
}

enum Op {
    Text { x: f32, y: f32, size: f32, bold: bool, color: Rgb, text: String },
    Rect { x: f32, y: f32, w: f32, h: f32, color: Rgb },
}

/// A shaped run: its text, glyphs in visual order, advance in ems and its font (`Shaper::faces`).
type Run = (String, Vec<KrillaGlyph>, f32, usize);

struct Shaper {
    /// Regular, bold, and the Dirham sign's own font.
    faces: [Face<'static>; 3],
}

impl Shaper {
    fn new() -> Self {
        let face = |data| Face::from_slice(data, 0).expect("embedded font parses");
        Self { faces: [face(REGULAR), face(BOLD), face(DIRHAM)] }
    }

    /// Splits one line into direction runs (visual order) and shapes each; the Dirham sign is a run of its own font.
    fn runs(&self, text: &str, bold: bool) -> Vec<Run> {
        let info = BidiInfo::new(text, None);
        let mut out = Vec::new();
        for para in &info.paragraphs {
            let (levels, runs) = info.visual_runs(para, para.range.clone());
            for r in runs {
                let rtl = levels[r.start].is_rtl();
                let mut parts: Vec<(&str, usize)> = Vec::new();
                for piece in text[r.clone()].split_inclusive(DIRHAM_SIGN) {
                    let head = piece.strip_suffix(DIRHAM_SIGN).unwrap_or(piece);
                    parts.extend(
                        [(head, usize::from(bold)), (&piece[head.len()..], 2)].into_iter().filter(|p| !p.0.is_empty()),
                    );
                }
                if rtl {
                    parts.reverse();
                }
                for (s, font) in parts {
                    out.push(self.shape(s, font, rtl));
                }
            }
        }
        out
    }

    fn shape(&self, s: &str, font: usize, rtl: bool) -> Run {
        let face = &self.faces[font];
        let upem = face.units_per_em() as f32;
        let mut buf = UnicodeBuffer::new();
        buf.push_str(s);
        buf.guess_segment_properties();
        buf.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
        let shaped = rustybuzz::shape(face, &[], buf);
        let mut clusters: Vec<usize> = shaped.glyph_infos().iter().map(|g| g.cluster as usize).collect();
        clusters.sort_unstable();
        clusters.dedup();
        let mut width = 0.0;
        let glyphs = shaped
            .glyph_infos()
            .iter()
            .zip(shaped.glyph_positions())
            .map(|(g, p)| {
                let start = g.cluster as usize;
                let end = clusters.iter().copied().find(|&c| c > start).unwrap_or(s.len());
                width += p.x_advance as f32 / upem;
                KrillaGlyph::new(
                    GlyphId::new(g.glyph_id),
                    p.x_advance as f32 / upem,
                    p.x_offset as f32 / upem,
                    p.y_offset as f32 / upem,
                    p.y_advance as f32 / upem,
                    start..end,
                    None,
                )
            })
            .collect();
        (s.to_string(), glyphs, width, font)
    }

    fn width(&self, text: &str, size: f32, bold: bool) -> f32 {
        self.runs(text, bold).iter().map(|r| r.2).sum::<f32>() * size
    }

    /// Word-wraps to `max` points; keeps blank lines; breaks words wider than the column.
    fn wrap(&self, text: &str, size: f32, bold: bool, max: f32) -> Vec<String> {
        let mut lines = Vec::new();
        for para in text.lines() {
            let mut line = String::new();
            for word in para.split_whitespace() {
                let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
                if line.is_empty() || self.width(&candidate, size, bold) <= max {
                    line = candidate;
                } else {
                    lines.push(std::mem::replace(&mut line, word.to_string()));
                }
                while line.chars().count() > 1 && self.width(&line, size, bold) > max {
                    let mut head = String::new();
                    for c in line.chars() {
                        if !head.is_empty() && self.width(&format!("{head}{c}"), size, bold) > max {
                            break;
                        }
                        head.push(c);
                    }
                    line = line[head.len()..].to_string();
                    lines.push(head);
                }
            }
            lines.push(line);
        }
        lines
    }
}

struct Layout {
    sh: Shaper,
    pages: Vec<Vec<Op>>,
}

impl Layout {
    fn op(&mut self, op: Op) {
        self.pages.last_mut().expect("a page is open").push(op);
    }
    fn text(&mut self, x: f32, y: f32, size: f32, bold: bool, color: Rgb, text: &str) {
        if !text.trim().is_empty() {
            self.op(Op::Text { x, y, size, bold, color, text: text.to_string() });
        }
    }
    fn right(&mut self, right: f32, y: f32, size: f32, bold: bool, color: Rgb, text: &str) {
        let w = self.sh.width(text, size, bold);
        self.text(right - w, y, size, bold, color, text);
    }
    /// Right-aligned text inside horizontal column bounds `(left, right)`, shrunk only if needed to fit.
    fn right_in(&mut self, (left, right): (f32, f32), y: f32, size: f32, bold: bool, color: Rgb, text: &str) {
        let max_w = right - left - 6.0;
        let w = self.sh.width(text, size, bold);
        let s = if w > max_w && max_w > 0.0 { (size * max_w / w).max(2.5) } else { size };
        self.right(right - 3.0, y, s, bold, color, text);
    }
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgb) {
        self.op(Op::Rect { x, y, w, h, color });
    }
    /// Wrapped lines at the left margin from baseline `y`; returns the baseline after the last line.
    fn para(&mut self, mut y: f32, max: f32, size: f32, bold: bool, color: Rgb, text: &str) -> f32 {
        for line in self.sh.wrap(text, size, bold, max) {
            self.text(M, y, size, bold, color, &line);
            y += size * 1.4;
        }
        y
    }
    /// "Label: value" with the value in bold.
    fn pair(&mut self, x: f32, y: f32, size: f32, label: &str, value: &str) {
        let label = format!("{label}: ");
        self.text(x, y, size, false, INK, &label);
        let w = self.sh.width(&label, size, false);
        self.text(x + w, y, size, true, INK, value);
    }
}

fn hex(s: &str) -> Option<Rgb> {
    let s = s.strip_prefix('#')?;
    let n = u32::from_str_radix(s, 16).ok().filter(|_| s.len() == 6)?;
    Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

fn day(s: &str) -> String {
    s.split('-').rev().collect::<Vec<_>>().join("/")
}

pub fn address(a: &Address) -> String {
    let po = a.po_box.as_ref().map(|p| format!("P.O. Box {p}"));
    // UAE Human Readability Format v1.0 (IBT-040, IBT-055, IBT-080): always show the country code, including AE.
    [
        a.building.clone(),
        Some(a.street.clone()),
        a.additional.clone(),
        Some(a.city.clone()),
        a.region.clone(),
        po,
        Some(a.country.clone()),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.trim().is_empty())
    .collect::<Vec<_>>()
    .join(", ")
}

fn emirate(code: Option<&str>) -> String {
    let (en, ar) = match code.unwrap_or_default() {
        "AUH" => ("Abu Dhabi", "أبوظبي"),
        "DXB" => ("Dubai", "دبي"),
        "SHJ" => ("Sharjah", "الشارقة"),
        "AJM" => ("Ajman", "عجمان"),
        "UAQ" => ("Umm Al Quwain", "أم القيوين"),
        "RAK" => ("Ras Al Khaimah", "رأس الخيمة"),
        "FUJ" => ("Fujairah", "الفجيرة"),
        _ => return String::new(),
    };
    format!("{en} / {ar}")
}

fn unit(code: &str) -> &str {
    match code {
        "H87" => "piece",
        "C62" => "unit",
        "HUR" => "hour",
        "DAY" => "day",
        "MON" => "month",
        "KGM" => "kg",
        "MTR" => "metre",
        "LTR" => "litre",
        "E48" => "service",
        "MIN" => "min",
        "WEE" => "week",
        "ANN" => "year",
        "GRM" => "g",
        "TNE" => "tonne",
        "CMT" => "cm",
        "MMT" => "mm",
        "KMT" => "km",
        "MTK" => "m²",
        "MTQ" => "m³",
        "MLT" => "ml",
        "KWH" => "kWh",
        "SET" => "set",
        "PR" => "pair",
        "DZN" => "dozen",
        "XBX" => "box",
        "XCT" => "carton",
        "XPK" => "package",
        "XBG" => "bag",
        "XPX" => "pallet",
        "LS" => "lump sum",
        other => other,
    }
}

fn category(c: &str) -> &'static str {
    match c {
        "S" => "Standard 5%",
        "Z" => "Zero-rated 0%",
        "E" => "Exempt",
        "O" => "Out of scope",
        "AE" => "Reverse charge",
        "N" => "Margin scheme",
        _ => "",
    }
}

/// Compact line-level VAT rate and category code (IBT-151, IBT-152) printed under the AED VAT amount (BTAE-08).
fn line_vat_meta(c: &str) -> String {
    match c {
        "S" => "5% (S)".into(),
        "Z" => "0% (Z)".into(),
        "E" => "Exempt (E)".into(),
        "O" => "Out of scope (O)".into(),
        "AE" => "5% RC (AE)".into(),
        "N" => "Margin".into(),
        other => other.into(),
    }
}

fn reason(code: &str) -> &'static str {
    match code {
        "DL8.61.1.A" => "Supply cancelled / إلغاء التوريد",
        "DL8.61.1.B" => "Tax treatment changed / تغيّر المعاملة الضريبية",
        "DL8.61.1.C" => "Consideration altered / تعديل المقابل",
        "DL8.61.1.D" => "Goods or services returned / إرجاع السلع أو الخدمات",
        "DL8.61.1.E" => "Tax charged in error / احتساب الضريبة عن طريق الخطأ",
        "VD" => "Volume discount / خصم على الكمية",
        _ => "",
    }
}

/// English and Arabic label; the Arabic is a right-to-left isolate so its brackets stay with it.
pub(crate) fn bi(en: &str, ar: &str) -> String {
    format!("{en} · \u{2067}{ar}\u{2069}")
}

fn qty(d: Decimal) -> String {
    let n = d.normalize();
    if n.fract().is_zero() { grouped(n).trim_end_matches(".00").to_string() } else { n.to_string() }
}

pub fn render(d: &Doc) -> Result<Vec<u8>, String> {
    let (layout, label) = invoice_layout(d);
    finish(&layout, &label)
}

fn invoice_layout(d: &Doc) -> (Layout, String) {
    let mut l = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
    let (s, i, t) = (&d.seller, &d.input, &d.totals);
    let accent = s.brand_color.as_deref().and_then(hex).unwrap_or((14, 124, 102));
    let quote = d.kind == "quote";
    let po = d.kind == "purchase_order";
    let order = d.kind == "sales_order";
    // A delivery note shows what was handed over, never prices: it is not a tax invoice.
    let delivery = d.kind == "delivery_note";
    // A margin-scheme invoice states the total only: no VAT amount, no net (Executive Regulation Art. 29(7)).
    let margin = i.lines.iter().any(|l| l.tax_category == crate::calc::MARGIN);
    let tax_document = ["invoice", "credit_note", "self_billed"].contains(&d.kind.as_str());
    let (title_en, title_ar) = title(d);
    let foreign = i.currency != "AED";
    let content = W - 2.0 * M;

    // Header: seller on the left, title on the right.
    let left_w = seller_width(&l.sh, (title_en, title_ar));
    let mut y = M + 14.0;
    y = l.para(y, left_w, 13.0, true, INK, &s.legal_name);
    if let Some(ar) = s.legal_name_ar.as_deref() {
        y = l.para(y, left_w, 11.0, true, INK, ar);
    }
    y = l.para(y + 2.0, left_w, 8.5, false, MUTED, &address(&s.address));
    y = l.para(y, left_w, 8.5, false, MUTED, &emirate(s.address.emirate.as_deref()));
    if let Some(trn) = s.trn.as_deref() {
        l.pair(M, y, 8.5, &bi("TRN", "الرقم الضريبي"), trn);
        y += 12.0;
    }
    let contact = [s.phone.as_deref(), s.email.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    y = l.para(y, left_w, 8.5, false, MUTED, &contact);
    l.right(W - M, M + 18.0, 20.0, true, accent, title_en);
    l.right(W - M, M + 42.0, 16.0, true, accent, title_ar);
    let mut ry = M + 62.0;
    if d.draft {
        l.right(W - M, ry, 10.0, true, RED, &bi("DRAFT", "مسودة"));
        ry += 14.0;
    }
    y = y.max(ry) + 4.0;
    l.rect(M, y, content, 1.5, accent);
    y += 20.0;

    // Buyer on the left, document facts on the right.
    let half = content / 2.0 - 10.0;
    let fx = M + content / 2.0 + 10.0;
    let to = if po {
        bi("Supplier", "المورد")
    } else if delivery {
        bi("Deliver to", "التسليم إلى")
    } else if order {
        bi("Customer", "العميل")
    } else {
        bi("Bill to", "فاتورة إلى")
    };
    let mut by = l.para(y, half, 7.5, true, MUTED, &to);
    if let Some(b) = d.buyer.as_ref().map(|c| &c.data) {
        by = l.para(by + 2.0, half, 10.0, true, INK, b.legal_name());
        if let Some(ar) = b.legal_name_ar.as_deref() {
            by = l.para(by, half, 9.5, false, INK, ar);
        }
        by = l.para(by, half, 8.5, false, MUTED, &address(&b.address));
        by = l.para(by, half, 8.5, false, MUTED, &emirate(b.address.emirate.as_deref()));
        if let Some(trn) = b.trn.as_deref() {
            l.pair(M, by, 8.5, &bi("TRN", "الرقم الضريبي"), trn);
            by += 12.0;
        }
    }
    // Where the goods go (IBG-13), under the buyer: the recipient of a triangular sale, an export's place abroad.
    if let Some(dv) = i.delivery.as_ref().filter(|dv| !delivery && (dv.address.is_some() || dv.party_name.is_some())) {
        by = l.para(by + 6.0, half, 7.5, true, MUTED, &bi("Deliver to", "التسليم إلى"));
        if let Some(name) = dv.party_name.as_deref() {
            by = l.para(by + 2.0, half, 9.0, true, INK, name);
        }
        if let Some(a) = dv.address.as_ref() {
            by = l.para(by, half, 8.5, false, MUTED, &address(a));
            by = l.para(by, half, 8.5, false, MUTED, &emirate(a.emirate.as_deref()));
        }
        if let Some(id) = dv.party_id.as_deref() {
            l.pair(M, by, 8.5, &bi("ID", "ID"), id);
            by += 12.0;
        }
    }
    let mut facts: Vec<(String, String)> = vec![
        (bi("Number", "الرقم"), if d.number.is_empty() { "—".into() } else { d.number.clone() }),
        (bi("Date", "التاريخ"), day(&i.issue_date)),
    ];
    // UAE Human Readability Format v1.0: invoice type code (IBT-003) and invoice currency code (IBT-005).
    if tax_document && let Some(code) = d.type_code.as_deref() {
        facts.push((bi("Document type", "نوع المستند"), code.to_string()));
    }
    if !delivery {
        facts.push((bi("Currency", "العملة"), i.currency.clone()));
    }
    if let Some(due) = i.due_date.as_deref() {
        let label = if quote {
            bi("Valid until", "صالح حتى")
        } else if order {
            bi("Deliver by", "التسليم بحلول")
        } else if po {
            bi("Expected by", "موعد التسليم")
        } else {
            bi("Due date", "تاريخ الاستحقاق")
        };
        facts.push((label, day(due)));
    }
    if let Some(sd) = i.supply_date.as_deref() {
        facts.push((bi("Date of supply", "تاريخ التوريد"), day(sd)));
    }
    if let Some(po) = i.purchase_order.as_deref() {
        facts.push((bi("PO", "أمر الشراء"), po.to_string()));
    }
    if let Some(date) = i.delivery.as_ref().and_then(|dv| dv.date.as_deref()).filter(|_| !delivery) {
        facts.push((bi("Delivered", "تم التسليم"), day(date)));
    }
    // A free-zone beneficiary other than the buyer (BTAE-01, MoF guidelines §10.4 scenario 1).
    if let Some(b) = i.beneficiary.as_ref().filter(|_| i.flag(crate::pint_ae::FLAG_FREE_ZONE)) {
        let who = [b.name.as_deref(), Some(b.id.as_str())].into_iter().flatten().collect::<Vec<_>>();
        facts.push((bi("Beneficiary", "المستفيد"), who.join(" · ")));
    }
    let reference = if i.credit() { &i.credit_note } else { &i.debit_note };
    if let Some(cn) = reference {
        if let Some(n) = cn.original_number.as_deref() {
            let date = cn.original_issue_date.as_deref().map(day).unwrap_or_default();
            // A credit note for several invoices lists each (MoF e-invoicing guidelines §12.2(3)).
            let more = cn.references.iter().map(|r| format!("{} {}", r.number, day(&r.issue_date)));
            let all: Vec<String> = std::iter::once(format!("{n} {date}").trim().to_string()).chain(more).collect();
            let label = if all.len() > 1 {
                bi("Original invoices", "الفواتير الأصلية")
            } else {
                bi("Original invoice", "الفاتورة الأصلية")
            };
            facts.push((label, all.join("\n")));
        }
        let why = [Some(reason(&cn.reason_code)), cn.reason.as_deref()].into_iter().flatten().collect::<Vec<_>>();
        facts.push((bi("Reason", "السبب"), why.join("\n")));
    }
    if foreign {
        let rate = i.exchange_rate.map(|r| r.normalize().to_string()).unwrap_or_default();
        facts.push((bi("Exchange rate", "سعر الصرف"), format!("1 {} = {rate} AED", i.currency)));
    }
    for f in &d.fields {
        facts.push((f.name_ar.as_deref().map_or_else(|| f.name.clone(), |ar| bi(&f.name, ar)), f.value.clone()));
    }
    let mut fy = y;
    for (label, value) in &facts {
        l.text(fx, fy, 8.0, false, MUTED, label);
        let lw = l.sh.width(label, 8.0, false) + 8.0;
        for line in l.sh.wrap(value, 8.5, true, half - lw) {
            l.right(W - M, fy, 8.5, true, INK, &line);
            fy += 12.0;
        }
    }
    y = by.max(fy) + 10.0;

    // Line items. Delivery notes omit prices; margin-scheme invoices omit VAT amounts (Art. 29(7));
    // standard priced documents include line net (IBT-131), VAT in AED (BTAE-08) with rate/code (IBT-151/152),
    // and line total incl. VAT in AED (BTAE-10) per UAE Human Readability Format v1.0.
    let detailed = !delivery && !margin;
    let widths = if delivery {
        [18.0, 0.0, 90.0, 0.0, 0.0, 0.0, 0.0, 0.0]
    } else if margin {
        [18.0, 0.0, 66.0, 66.0, 34.0, 50.0, 76.0, 0.0]
    } else {
        [16.0, 0.0, 52.0, 58.0, 30.0, 62.0, 62.0, 66.0]
    };
    let columns = if delivery {
        3
    } else if margin {
        7
    } else {
        8
    };
    let desc_w = content - widths.iter().sum::<f32>();
    let mut xs = [M; 9];
    for c in 0..8 {
        xs[c + 1] = xs[c] + if c == 1 { desc_w } else { widths[c] };
    }
    let cur_mark = currency_mark(s, &i.currency);
    let aed_mark = currency_mark(s, "AED");
    let net_label = format!("{} ({cur_mark})", if detailed { "Net" } else { "Amount" });
    let vat_label = if detailed { format!("VAT ({aed_mark})") } else { "VAT".into() };
    let total_col_label = format!("Total ({aed_mark})");
    let heads = if detailed {
        [
            ("#", ""),
            ("Description", "الوصف"),
            ("Qty", "الكمية"),
            ("Unit price", "سعر الوحدة"),
            ("Disc.", "الخصم"),
            (net_label.as_str(), "الصافي"),
            (vat_label.as_str(), "الضريبة"),
            (total_col_label.as_str(), "الإجمالي"),
        ]
    } else {
        [
            ("#", ""),
            ("Description", "الوصف"),
            ("Qty", "الكمية"),
            ("Unit price", "سعر الوحدة"),
            ("Disc.", "الخصم"),
            ("VAT", "الضريبة"),
            (net_label.as_str(), "المبلغ"),
            ("", ""),
        ]
    };
    let header = |l: &mut Layout, y: f32| -> f32 {
        l.rect(M, y, content, 28.0, SHADE);
        for (c, (en, ar)) in heads.iter().enumerate().take(columns) {
            if c <= 1 {
                l.text(xs[c] + 4.0, y + 11.0, 7.5, true, INK, en);
                l.text(xs[c] + 4.0, y + 22.0, 7.5, false, MUTED, ar);
            } else {
                l.right_in((xs[c], xs[c + 1]), y + 11.0, 7.5, true, INK, en);
                l.right_in((xs[c], xs[c + 1]), y + 22.0, 7.5, false, MUTED, ar);
            }
        }
        y + 28.0
    };
    y = header(&mut l, y);
    let cell_size = if detailed { 8.0 } else { 8.5 };
    let min_lines = if detailed { 2 } else { 1 };
    for (n, line) in i.lines.iter().enumerate() {
        let mut desc = l.sh.wrap(&line.description, 8.5, false, desc_w - 8.0);
        // Below the description, smaller: the HS code and the item's printed custom fields.
        let plain = desc.len();
        if let Some(hs) = line.hs_code.as_deref() {
            desc.push(format!("HS {hs}"));
        }
        for a in &line.attributes {
            desc.extend(l.sh.wrap(&format!("{}: {}", a.name, a.value), 7.5, false, desc_w - 8.0));
        }
        let row_height = |count: usize| count as f32 * 12.0 + 8.0;
        let count = desc.len().max(min_lines);
        // Keep ordinary rows together. A row taller than a fresh page can start in the remaining space.
        if y + row_height(min_lines) > BOTTOM
            || (y + row_height(count) > BOTTOM && M + 28.0 + row_height(count) <= BOTTOM)
        {
            l.pages.push(Vec::new());
            y = header(&mut l, M);
        }
        let base = y + 13.0;
        l.text(xs[0] + 4.0, base, 8.5, false, MUTED, &(n + 1).to_string());
        let qty_num = qty(line.quantity);
        let qty_unit = unit(&line.unit_code);
        let qty_full = format!("{qty_num} {qty_unit}");
        if delivery {
            l.right_in((xs[2], xs[3]), base, cell_size, false, INK, &qty_full);
        } else if margin {
            let cells = [
                qty_full,
                crate::sales::unit_price(line.unit_price),
                line.discount_percent
                    .filter(|p| !p.is_zero())
                    .map(|p| format!("{}%", p.normalize()))
                    .unwrap_or("—".into()),
                // VAT is on the margin and its amount is not shown (Executive Regulation Art. 29(7)).
                "Margin".into(),
                t.lines.get(n).map(|lt| grouped(lt.net)).unwrap_or_default(),
            ];
            for (c, cell) in cells.iter().enumerate() {
                l.right_in((xs[c + 2], xs[c + 3]), base, cell_size, false, INK, cell);
            }
        } else {
            let qty_col = (xs[2], xs[3]);
            if l.sh.width(&qty_full, cell_size, false) <= qty_col.1 - qty_col.0 - 6.0 {
                l.right(qty_col.1 - 3.0, base, cell_size, false, INK, &qty_full);
            } else {
                l.right_in(qty_col, base, cell_size, false, INK, &qty_num);
                l.right_in(qty_col, base + 11.0, 7.0, false, MUTED, qty_unit);
            }
            let disc = line
                .discount_percent
                .filter(|p| !p.is_zero())
                .map(|p| format!("{}%", p.normalize()))
                .unwrap_or("—".into());
            let (net_s, vat_aed_s, total_aed_s) = t
                .lines
                .get(n)
                .map(|lt| (grouped(lt.net), grouped(lt.tax_aed), grouped(lt.net_aed + lt.tax_aed)))
                .unwrap_or_default();
            l.right_in((xs[3], xs[4]), base, cell_size, false, INK, &crate::sales::unit_price(line.unit_price));
            l.right_in((xs[4], xs[5]), base, cell_size, false, INK, &disc);
            l.right_in((xs[5], xs[6]), base, cell_size, false, INK, &net_s);
            l.right_in((xs[6], xs[7]), base, cell_size, false, INK, &vat_aed_s);
            l.right_in((xs[6], xs[7]), base + 11.0, 7.0, false, MUTED, &line_vat_meta(&line.tax_category));
            l.right_in((xs[7], xs[8]), base, cell_size, false, INK, &total_aed_s);
        }
        let mut first = 0;
        loop {
            let capacity = ((BOTTOM - y - 8.0) / 12.0).floor() as usize;
            let end = (first + capacity.max(1)).min(count);
            for (k, text) in desc.iter().enumerate().take(end).skip(first) {
                let muted = k >= plain;
                l.text(
                    xs[1] + 4.0,
                    y + 13.0 + (k - first) as f32 * 12.0,
                    if muted { 7.5 } else { 8.5 },
                    false,
                    if muted { MUTED } else { INK },
                    text,
                );
            }
            y += row_height(end - first);
            l.rect(M, y, content, 0.6, RULE);
            if end == count {
                break;
            }
            // Repeat the heading and line number on continuation pages. Quantities and amounts print once.
            first = end;
            l.pages.push(Vec::new());
            y = header(&mut l, M);
            l.text(xs[0] + 4.0, y + 13.0, 8.5, false, MUTED, &(n + 1).to_string());
        }
    }
    y += 16.0;

    // Totals on the right, payment details and notes on the left.
    let sx = W - M - 280.0;
    let mut sums: Vec<(String, String, bool)> = Vec::new();
    if !margin && !delivery {
        // Discounts and charges on the whole document, between the lines' total and the total before VAT.
        if !i.adjustments.is_empty() {
            sums.push((bi("Subtotal", "المجموع الفرعي"), grouped(t.line_total), false));
        }
        for (a, at) in i.adjustments.iter().zip(&t.adjustments) {
            let (en, ar) = if a.charge { ("Charge", "الرسوم") } else { ("Discount", "خصم") };
            let what = a.percent.map(|p| format!(" {}%", p.normalize())).unwrap_or_default();
            let why = a.reason.as_deref().map(|r| format!(" · {r}")).unwrap_or_default();
            let amount = if a.charge { grouped(at.amount) } else { format!("-{}", grouped(at.amount)) };
            sums.push((format!("{}{what}{why} · {}", bi(en, ar), category(&a.tax_category)), amount, false));
        }
        sums.push((bi("Total excl. VAT", "الإجمالي دون الضريبة"), grouped(t.tax_exclusive), false));
        for b in &t.breakdown {
            let rate_s = if b.category == "AE" {
                b.rate.map(|r| format!(" {}%", r.normalize())).unwrap_or_default()
            } else {
                String::new()
            };
            // 5% of the category, as on the lines; what a credit note's VAT differs by has its own row.
            let tax = if b.category == "S" { b.tax - t.vat_rounding } else { b.tax };
            sums.push((
                format!("{}{rate_s} ({}) · {}", category(&b.category), b.category, grouped(b.taxable)),
                grouped(tax),
                false,
            ));
        }
        if !t.vat_rounding.is_zero() {
            sums.push((bi("VAT rounding difference", "فرق تقريب الضريبة"), grouped(t.vat_rounding), false));
        }
        sums.push((bi("VAT", "ضريبة القيمة المضافة"), grouped(t.tax_total), false));
    }
    let grand = sums.len();
    let total_label = if margin {
        bi("Total", "الإجمالي")
    } else {
        bi("Total incl. VAT", "الإجمالي شامل الضريبة")
    };
    if !delivery {
        sums.push((total_label, format!("{} {}", currency_mark(s, &i.currency), grouped(t.tax_inclusive)), true));
    }
    if foreign && margin && !delivery {
        sums.push((
            bi("Total (AED)", "الإجمالي (درهم)"),
            format!("{} {}", currency_mark(s, "AED"), grouped(t.tax_inclusive_aed)),
            false,
        ));
    } else if foreign && !delivery {
        sums.push((
            bi("VAT (AED)", "الضريبة (درهم)"),
            format!("{} {}", currency_mark(s, "AED"), grouped(t.tax_total_aed)),
            false,
        ));
        sums.push((
            bi("Total incl. VAT (AED)", "الإجمالي شامل الضريبة (درهم)"),
            format!("{} {}", currency_mark(s, "AED"), grouped(t.tax_inclusive_aed)),
            false,
        ));
    }
    // Written off as a bad debt (docs/TAX-FILING.md "Bad debt relief"): what is neither paid nor still due. A deemed
    // supply asks for nothing at all.
    let written = if i.deemed() {
        Decimal::ZERO
    } else {
        (t.tax_inclusive - t.paid - t.due - t.retention_held).max(Decimal::ZERO)
    };
    let held = t.retention_held;
    if d.kind == "invoice" && (t.paid > Decimal::ZERO || written > Decimal::ZERO || held > Decimal::ZERO) {
        if t.paid > Decimal::ZERO {
            sums.push((bi("Paid", "المدفوع"), grouped(t.paid), false));
        }
        if written > Decimal::ZERO {
            sums.push((bi(WRITTEN_OFF.0, WRITTEN_OFF.1), grouped(written), false));
        }
        // Upfront retention (B151): billed and taxed, paid when released.
        if held > Decimal::ZERO {
            sums.push((bi("Retention held", "المبالغ المحتجزة"), format!("-{}", grouped(held)), false));
        }
        sums.push((
            bi("Balance due", "الرصيد المستحق"),
            format!("{} {}", currency_mark(s, &i.currency), grouped(t.due)),
            true,
        ));
    }
    if y + sums.len() as f32 * 16.0 + 8.0 > BOTTOM {
        l.pages.push(Vec::new());
        y = M + 10.0;
    }
    let mut sy = y;
    for (k, (label, value, strong)) in sums.iter().enumerate() {
        let small = k > 0 && k + 1 < grand;
        if k == grand {
            l.rect(sx - 6.0, sy - 12.0, W - M - sx + 6.0, 20.0, SHADE);
        }
        let (size, color) = if small { (7.5, MUTED) } else { (8.5, INK) };
        l.text(sx, sy, size, *strong, color, label);
        let lw = l.sh.width(label, size, *strong);
        l.right_in(
            (sx + lw + 3.0, W - M - 1.0),
            sy,
            if k == grand { 10.0 } else { size },
            *strong,
            if k == grand { accent } else { color },
            value,
        );
        sy += if k == grand { 20.0 } else { 15.0 };
    }

    let nw = sx - M - 24.0;
    let mut notes: Vec<(String, f32, bool, Rgb)> = Vec::new();
    let mut add = |text: String, size: f32, bold: bool, color: Rgb| notes.push((text, size, bold, color));
    if let Some(cn) = i.credit_note.as_ref().filter(|_| i.credit()) {
        let numbers = cn.original_number.iter().chain(cn.references.iter().map(|r| &r.number));
        for (number, v) in numbers.zip(&cn.values) {
            add(format!("{} · {number} (AED)", bi("Supply", "التوريد")), 7.5, true, MUTED);
            for (label, amount) in [
                (bi("Previous value", "القيمة السابقة"), v.before_aed),
                (bi("Corrected value", "القيمة المصححة"), v.corrected_aed),
                (bi("Difference", "الفرق"), v.before_aed - v.corrected_aed),
            ] {
                add(format!("{label}  {}", grouped(amount)), 8.5, false, INK);
            }
            if !margin {
                add(
                    format!("{}  {}", bi("VAT on difference", "الضريبة على الفرق"), grouped(v.vat_aed)),
                    8.5,
                    false,
                    INK,
                );
            }
        }
    }
    // Executive Regulation Art. 59(1)(l): the recipient accounts for the tax on reverse-charge lines.
    for (en, ar) in crate::pint_ae::reverse_charge_statements(&i.lines).into_iter().filter(|_| tax_document) {
        add(en.to_string(), 8.5, true, INK);
        add(ar.to_string(), 8.5, true, INK);
    }
    // Executive Regulation Art. 29(7): the invoice must clearly state that the tax was charged on the margin.
    if margin && tax_document {
        add(crate::pint_ae::MARGIN_STATEMENT.0.to_string(), 8.5, true, INK);
        add(crate::pint_ae::MARGIN_STATEMENT.1.to_string(), 8.5, true, INK);
    }
    // Disclosed agent billing: we issue it as if we made the supply (Art. 59(11)); the buyer learns whose it is.
    if let Some(p) = d.principal.as_ref() {
        let trn = p.trn.as_deref().map(|t| format!(", TRN {t}")).unwrap_or_default();
        add(bi("Issued as disclosed agent", "صادرة بصفة وكيل مُفصَح عنه"), 7.5, true, MUTED);
        add(format!("In the name and on behalf of {}{trn}", p.legal_name()), 8.5, true, INK);
        add(format!("باسم ولحساب {}{trn}", p.legal_name()), 8.5, true, INK);
    }
    // Decree-Law Art. 65 and Executive Regulation Art. 59: only a tax invoice is one; the goods' tax invoice follows
    // within 14 days of their delivery (Art. 67(1)).
    if delivery || d.proforma {
        add(bi("Not a tax invoice", "ليست فاتورة ضريبية"), 8.5, true, INK);
    }
    // Nothing is paid for a deemed supply (Decree-Law Art. 11): its tax is ours to pay.
    if i.deemed() && tax_document {
        add("Deemed supply: no payment is due".to_string(), 8.5, true, INK);
        add("التوريد المفترض: لا يوجد مبلغ مستحق الدفع".to_string(), 8.5, true, INK);
    }
    // An order is paid by us: our bank details would only confuse the supplier; nothing is paid on a delivery.
    if let Some(bank) = s.bank.as_ref().filter(|b| b.iban.is_some() && !po && !delivery && !i.deemed()) {
        add(bi("Bank details", "البيانات البنكية"), 7.5, true, MUTED);
        let name = [bank.bank_name.as_deref(), bank.account_name.as_deref()].into_iter().flatten().collect::<Vec<_>>();
        add(name.join(" · "), 8.5, false, INK);
        let swift = bank.swift.as_deref().map(|s| format!(" · SWIFT {s}")).unwrap_or_default();
        add(format!("IBAN {}{swift}", bank.iban.as_deref().unwrap_or_default()), 8.5, true, INK);
    }
    if let Some(n) = i.notes.as_deref() {
        add(bi("Notes", "ملاحظات"), 7.5, true, MUTED);
        add(n.to_string(), 8.5, false, INK);
    }
    if let Some(terms) = i.terms.as_deref() {
        add(terms.to_string(), 8.5, false, INK);
    }
    if let Some(terms) = crate::invoices::retention_terms(i, t).filter(|_| tax_document) {
        add(terms, 8.5, false, INK);
    }
    // A progress certificate (B151): the work certified on the order to date, before and by this invoice.
    if let Some(c) = i.certificate.as_ref().filter(|_| d.kind == "invoice") {
        let pct = |x: Decimal| {
            if c.contract.is_zero() {
                String::new()
            } else {
                format!(" ({}%)", crate::calc::round2(x * Decimal::ONE_HUNDRED / c.contract).normalize())
            }
        };
        add(
            bi(&format!("Progress certificate {} · order {}", c.number, c.order_number), "شهادة التقدم"),
            7.5,
            true,
            MUTED,
        );
        add(format!("Contract value {}", grouped(c.contract)), 8.5, false, INK);
        add(format!("Certified to date {}{}", grouped(c.to_date), pct(c.to_date)), 8.5, true, INK);
        add(format!("Previously certified {}{}", grouped(c.previous), pct(c.previous)), 8.5, false, INK);
        add(format!("This certificate {}", grouped(c.to_date - c.previous)), 8.5, true, INK);
    }
    if let Some(url) = d.pay_url.as_deref() {
        add(bi("Pay online", "ادفع عبر الإنترنت"), 7.5, true, MUTED);
        add(url.to_string(), 8.5, false, accent);
    }
    let mut ny = y;
    for (k, (text, size, bold, color)) in notes.iter().enumerate() {
        if k > 0 && *size < 8.0 {
            ny += 6.0; // space before each caption
        }
        for line in l.sh.wrap(text, *size, *bold, nw) {
            if ny > BOTTOM {
                l.pages.push(Vec::new());
                ny = M + 10.0;
            }
            // Arabic lines (the first letter decides) sit on the right of the column.
            if line.chars().find(|c| c.is_alphabetic()).is_some_and(|c| ('\u{0600}'..='\u{06FF}').contains(&c)) {
                l.right(M + nw, ny, *size, *bold, *color, &line);
            } else {
                l.text(M, ny, *size, *bold, *color, &line);
            }
            ny += size * 1.4;
        }
    }
    y = ny.max(sy) + 12.0;

    // The total in words (B086), when the company prints it: English, then Arabic on the right.
    if s.amount_in_words && !delivery {
        let (en, ar) = crate::words::amount_words(t.tax_inclusive, &i.currency);
        let mut lines = vec![(bi("Amount in words", "المبلغ بالحروف"), 7.5, false, MUTED)];
        lines.extend(l.sh.wrap(&en, 8.5, true, content).into_iter().map(|x| (x, 8.5, true, INK)));
        let arabic = l.sh.wrap(&ar, 8.5, true, content);
        if y + (lines.len() + arabic.len()) as f32 * 12.0 > BOTTOM {
            l.pages.push(Vec::new());
            y = M + 10.0;
        }
        for (text, size, bold, color) in lines {
            l.text(M, y, size, bold, color, &text);
            y += size * 1.5;
        }
        for line in arabic {
            l.right(W - M, y, 8.5, true, INK, &line);
            y += 12.0;
        }
        y += 8.0;
    }

    let mut tail: Vec<(String, f32)> = Vec::new();
    if let Some(f) = s.invoice_footer.as_deref() {
        tail.push((f.to_string(), 8.0));
    }
    if let Some(u) = d.uuid {
        tail.push((format!("UUID {u}"), 7.0));
    }
    for (text, size) in tail {
        for line in l.sh.wrap(&text, size, false, content) {
            if y > BOTTOM {
                l.pages.push(Vec::new());
                y = M + 10.0;
            }
            l.text(M, y, size, false, MUTED, &line);
            y += size * 1.4;
        }
    }

    // Page footer: who and which document, and page numbers.
    let pages = l.pages.len();
    let label = format!("{title_en} {}", d.number);
    for (p, page) in l.pages.iter_mut().enumerate() {
        let mut footer = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
        footer.rect(M, H - 40.0, content, 0.6, RULE);
        footer.text(M, H - 26.0, 7.5, false, MUTED, &format!("{} · {}", s.display_name(), label.trim()));
        footer.right(W - M, H - 26.0, 7.5, false, MUTED, &format!("{} / {pages}", p + 1));
        let ops = footer.pages.pop().unwrap_or_default();
        page.extend(ops);
    }
    (l, label)
}

/// The document's title in English and Arabic.
fn title(d: &Doc) -> (&'static str, &'static str) {
    // Drafts have no frozen document type. Use the same exempt/out-of-scope test as issue.
    let code = d.type_code.as_deref().or_else(|| {
        if !matches!(d.kind.as_str(), "invoice" | "credit_note") {
            return None;
        }
        if !d.seller.vat_registered || matches!(crate::pint_ae::type_code(&d.input), "480" | "81") {
            Some(if d.kind == "credit_note" { "81" } else { "480" })
        } else {
            None
        }
    });
    match (d.kind.as_str(), code) {
        // A request for payment before the supply, never a tax invoice (Executive Regulation Art. 59).
        ("quote" | "sales_order", _) if d.proforma => ("Proforma Invoice", "الفاتورة الأولية"),
        ("quote", _) => ("Quotation", "عرض سعر"),
        ("sales_order", _) => ("Sales Order", "أمر بيع"),
        ("delivery_note", _) => ("Delivery Note", "إشعار تسليم"),
        // An advance with no VAT on it (480: not registered, or exempt or out of scope) is no tax invoice.
        ("invoice", Some("480")) if d.input.deposit => ("Invoice · Advance Payment", "فاتورة · دفعة مقدمة"),
        // A tax invoice for an advance payment (Decree-Law Art. 25(7)): still the words "Tax Invoice" (Art. 59(1)(a)).
        ("invoice", _) if d.input.deposit && d.simplified => {
            ("Simplified Tax Invoice · Advance Payment", "فاتورة ضريبية مبسطة · دفعة مقدمة")
        }
        ("invoice", _) if d.input.deposit => ("Tax Invoice · Advance Payment", "فاتورة ضريبية · دفعة مقدمة"),
        // A deemed supply (Decree-Law Art. 11, MoF guidelines §10.4 scenario 2): a tax invoice nobody pays.
        ("invoice", _) if d.input.deemed() => ("Tax Invoice · Deemed Supply", "فاتورة ضريبية · التوريد المفترض"),
        ("purchase_order", _) => ("Purchase Order", "أمر شراء"),
        // Only a VAT document is a tax credit note (Executive Regulation Art. 60): 81, like 480, has no VAT.
        ("credit_note", Some("81")) => ("Credit Note", "إشعار دائن"),
        // A credit note our customer raised for us under self-billing (Art. 60(4)(d)).
        ("credit_note", Some("261")) => crate::pint_ae::SELF_BILLED_CREDIT_TITLE,
        ("credit_note", _) => ("Tax Credit Note", "إشعار دائن ضريبي"),
        // Executive Regulation Art. 60(4)(d) and 59(9)(d): "Tax Credit Note created by buyer", "Tax Invoice raised by buyer";
        // also our sale a customer raised for us (389, 261).
        ("self_billed", _) if d.input.credit_note.is_some() => crate::pint_ae::SELF_BILLED_CREDIT_TITLE,
        ("self_billed", _) | ("invoice", Some("389")) => crate::pint_ae::SELF_BILLED_TITLE,
        // A debit note is an additional tax invoice (Decree-Law Art. 62(1)), so it keeps the invoice's words.
        ("invoice", Some("480")) if d.input.debit_note.is_some() => ("Debit Note", "إشعار مدين"),
        ("invoice", _) if d.input.debit_note.is_some() && d.simplified => {
            ("Simplified Tax Invoice · Debit Note", "فاتورة ضريبية مبسطة · إشعار مدين")
        }
        ("invoice", _) if d.input.debit_note.is_some() => ("Tax Invoice · Debit Note", "فاتورة ضريبية · إشعار مدين"),
        (_, Some("480")) => ("Invoice", "فاتورة"),
        // Executive Regulation Art. 59(2)(a) wants the words "Tax Invoice" on it, which this title keeps;
        // allowed for a recipient who is not a Registrant (Art. 59(5)(a)) and never for an e-invoice (59(16)).
        _ if d.simplified => ("Simplified Tax Invoice", "فاتورة ضريبية مبسطة"),
        _ => ("Tax Invoice", "فاتورة ضريبية"),
    }
}

/// The header's seller column: what the title on the right leaves, keeping at least 200 points for it.
fn seller_width(sh: &Shaper, (en, ar): (&str, &str)) -> f32 {
    W - 2.0 * M - (sh.width(en, 20.0, true).max(sh.width(ar, 16.0, true)) + 16.0).max(200.0)
}

/// `1234.5` → `1,234.50`, `12` → `12`; anything that is not a number stays as it is.
fn figure(v: &str) -> String {
    match v.parse::<Decimal>() {
        Ok(d) if v.contains('.') => grouped(d),
        Ok(d) => grouped(d).trim_end_matches(".00").to_string(),
        Err(_) => v.to_string(),
    }
}

/// Cuts `text` with an ellipsis to fit `max` points.
fn fit(sh: &Shaper, text: &str, size: f32, bold: bool, max: f32) -> String {
    let width = sh.width(text, size, bold);
    if width <= max || text.is_empty() {
        return text.to_string();
    }
    // Start from the proportional length and step back: shaping every prefix would be quadratic.
    let mut keep = (text.chars().count() as f32 * max / width) as usize;
    loop {
        let cut = format!("{}…", text.chars().take(keep).collect::<String>().trim_end());
        if keep == 0 || sh.width(&cut, size, bold) <= max {
            return cut;
        }
        keep -= 1;
    }
}

/// Report tables (custom reports, management packs). Each sheet starts a page with its title and note,
/// the header row repeats on every page, numeric columns are right-aligned with thousands separators,
/// and columns share the page width by their content (text too wide is cut with an ellipsis).
pub fn tables(company: &str, title: &str, sheets: &[Sheet]) -> Result<Vec<u8>, String> {
    let mut l = Layout { sh: Shaper::new(), pages: Vec::new() };
    let content = W - 2.0 * M;
    let top = M + 20.0;
    for s in sheets {
        l.pages.push(Vec::new());
        let mut y = top;
        l.text(M, y, 14.0, true, INK, &s.title);
        l.text(M, y + 18.0, 9.0, false, MUTED, &s.note);
        y += 40.0;
        let size = if s.header.len() > 6 { 7.0 } else { 8.5 };
        let (row_h, pad) = (size * 1.9, 8.0);
        let numeric = |c: usize| s.numeric.get(c) == Some(&true);
        let shown = |c: usize, v: &str| if numeric(c) { figure(v) } else { v.to_string() };
        let mut widths: Vec<f32> = s.header.iter().map(|h| l.sh.width(h, size, true)).collect();
        for r in s.rows.iter().take(100) {
            for (c, v) in r.iter().enumerate().take(widths.len()) {
                widths[c] = widths[c].max(l.sh.width(&shown(c, v), size, false).min(content / 2.0));
            }
        }
        let scale = content / widths.iter().map(|w| w + pad).sum::<f32>().max(1.0);
        let widths: Vec<f32> = widths.iter().map(|w| (w + pad) * scale).collect();
        let draw_row = |l: &mut Layout, y: f32, cells: &[String], bold: bool| {
            let mut x = M;
            for (c, w) in widths.iter().enumerate() {
                let text = fit(&l.sh, &cells.get(c).map(|v| shown(c, v)).unwrap_or_default(), size, bold, w - pad);
                if numeric(c) {
                    l.right(x + w - pad / 2.0, y, size, bold, INK, &text);
                } else {
                    l.text(x + pad / 2.0, y, size, bold, INK, &text);
                }
                x += w;
            }
        };
        let header = |l: &mut Layout, y: f32| {
            l.rect(M, y - size - 3.0, content, row_h, SHADE);
            draw_row(l, y, &s.header, true);
        };
        header(&mut l, y);
        y += row_h;
        if s.rows.is_empty() {
            l.text(M + pad / 2.0, y, size, false, MUTED, &bi("No rows", "لا توجد بيانات"));
        }
        for (i, r) in s.rows.iter().enumerate() {
            if y + row_h > BOTTOM {
                l.pages.push(Vec::new());
                y = top;
                header(&mut l, y);
                y += row_h;
            }
            let strong = s.strong.contains(&i);
            if strong {
                l.rect(M, y - size - 3.0, content, 0.6, RULE);
            }
            draw_row(&mut l, y, r, strong);
            y += row_h;
        }
    }
    if l.pages.is_empty() {
        l.pages.push(Vec::new());
    }
    let pages = l.pages.len();
    for (p, page) in l.pages.iter_mut().enumerate() {
        let mut footer = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
        footer.rect(M, H - 40.0, content, 0.6, RULE);
        footer.text(M, H - 26.0, 7.5, false, MUTED, &format!("{company} · {title}"));
        footer.right(W - M, H - 26.0, 7.5, false, MUTED, &format!("{} / {pages}", p + 1));
        page.extend(footer.pages.pop().unwrap_or_default());
    }
    finish(&l, title)
}

fn finish(l: &Layout, title: &str) -> Result<Vec<u8>, String> {
    finish_sized(l, title, W, H)
}

/// `finish` on pages of `w` × `h` points.
fn finish_sized(l: &Layout, title: &str, w: f32, h: f32) -> Result<Vec<u8>, String> {
    let mut doc = Document::new();
    doc.set_metadata(Metadata::new().title(title.trim().to_string()).creator(crate::version::product()));
    draw_sized(&mut doc, l, w, h);
    doc.finish().map_err(|e| format!("PDF: {e:?}"))
}

/// A file appended to a bundle after its cover letter.
pub enum Attachment {
    /// A PDF from outside: checked (`readable`), then every page is embedded as it is.
    Pdf { name: String, bytes: Vec<u8> },
    /// A PDF we made (an invoice): embedded without the checks.
    Own { name: String, bytes: Vec<u8> },
    /// A photo or scan, fitted on an A4 page.
    Image { name: String, mime: String, bytes: Vec<u8> },
}

/// The cover letter of a bundle: a title, the letter in English and in Arabic, and what is enclosed.
pub struct Cover {
    pub title: String,
    pub letter_en: String,
    pub letter_ar: String,
    pub enclosures: Vec<String>,
}

/// The most pixels an attached image may declare (40 MP, about 160 MB decoded): a few hundred bytes can claim more
/// than the server's memory, and failing to allocate it stops the process.
const IMAGE_PIXELS: u64 = 40_000_000;
/// Width × height as a PNG, JPEG or WebP header declares it; `None` for anything else.
pub fn declared_pixels(b: &[u8]) -> Option<u64> {
    let be16 = |i: usize| Some(u64::from(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?)));
    let le = |i: usize, n: usize| Some(b.get(i..i + n)?.iter().rev().fold(0u64, |a, x| (a << 8) | u64::from(*x)));
    if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.get(12..16) == Some(b"IHDR") {
        return Some(
            u64::from(u32::from_be_bytes(b.get(16..20)?.try_into().ok()?))
                * u64::from(u32::from_be_bytes(b.get(20..24)?.try_into().ok()?)),
        );
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        loop {
            while b.get(i) == Some(&0xFF) && b.get(i + 1) == Some(&0xFF) {
                i += 1; // fill bytes
            }
            let marker = *b.get(i + 1).filter(|_| b.get(i) == Some(&0xFF))?;
            // Start of frame: every SOFn but DHT (C4), JPG (C8) and DAC (CC).
            if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
                return Some(be16(i + 5)? * be16(i + 7)?);
            }
            i += 2 + usize::try_from(be16(i + 2)?).ok()?;
        }
    }
    if b.get(..4) == Some(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return match b.get(12..16)? {
            b"VP8 " => Some((le(26, 2)? & 0x3FFF) * (le(28, 2)? & 0x3FFF)),
            b"VP8L" => le(21, 4).map(|x| ((x & 0x3FFF) + 1) * (((x >> 14) & 0x3FFF) + 1)),
            b"VP8X" => Some((le(24, 3)? + 1) * (le(27, 3)? + 1)),
            _ => None,
        };
    }
    None
}

/// The deepest nesting of arrays and dictionaries, and how much Flate streams may inflate to, in an outside PDF.
const PDF_DEPTH: usize = 64;
const PDF_INFLATED: u64 = 64 << 20;

/// What a PDF reader nests by in outside bytes, as it tokenises them (ISO 32000-1 7.2, 7.3).
enum Tok<'a> {
    /// `[` or `<<`, where it starts.
    Open(usize),
    /// `]` or `>>`, where it starts.
    Close(usize),
    /// A comment, a literal string or a hexadecimal string.
    Text(&'a [u8]),
    /// A stream: where its data starts (on the line after the `stream` keyword) and where its `endstream` ends.
    Stream(usize, usize),
    /// A name (with its `/`), a number or another keyword: where it starts and ends.
    Word(usize, usize),
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Where the line after `at` starts: past the next CR, LF or CR LF.
fn next_line(b: &[u8], at: usize) -> usize {
    match b[at..].iter().position(|c| matches!(c, b'\r' | b'\n')) {
        Some(p) => at + p + if b[at + p..].starts_with(b"\r\n") { 2 } else { 1 },
        None => b.len(),
    }
}

/// Whitespace and delimiters: where a name, a number or a keyword ends.
const BREAK: &[u8] = b"\x00\t\n\x0c\r ()<>[]{}/%";

fn tokens(b: &[u8]) -> impl Iterator<Item = Tok<'_>> {
    let mut i = 0;
    std::iter::from_fn(move || {
        loop {
            let start = i;
            let c = *b.get(i)?;
            let pair = b.get(i..i + 2);
            i += 1;
            match c {
                b'[' => return Some(Tok::Open(start)),
                b']' => return Some(Tok::Close(start)),
                b'<' | b'>' if pair == Some(&[c, c]) => {
                    i += 1;
                    return Some(if c == b'<' { Tok::Open(start) } else { Tok::Close(start) });
                }
                b'%' => i = b[i..].iter().position(|c| matches!(c, b'\r' | b'\n')).map_or(b.len(), |p| i + p),
                b'<' => i = b[i..].iter().position(|c| *c == b'>').map_or(b.len(), |p| i + p + 1),
                b'(' => {
                    // Balanced parentheses; a backslash escapes the next byte.
                    let mut open = 1;
                    while open > 0 && i < b.len() {
                        match b[i] {
                            b'\\' => i += 1,
                            b'(' => open += 1,
                            b')' => open -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    i = i.min(b.len());
                }
                _ if c != b'/' && BREAK.contains(&c) => continue,
                // A keyword, a number or a name (with its `/`: `/stream` is no keyword).
                _ => {
                    i = b[i..].iter().position(|c| BREAK.contains(c)).map_or(b.len(), |p| i + p);
                    if &b[start..i] == b"stream" {
                        let data = next_line(b, i);
                        i = find(&b[data..], b"endstream").map_or(b.len(), |e| data + e + 9);
                        return Some(Tok::Stream(data, i));
                    }
                    return Some(Tok::Word(start, i));
                }
            }
            return Some(Tok::Text(&b[start..i]));
        }
    })
}

/// Whether nesting stays within `PDF_DEPTH` in outside PDF bytes, or in an object stream's (which holds no
/// streams).
fn shallow(bytes: &[u8], objstm: bool) -> bool {
    let mut depth = 0;
    tokens(bytes).all(|t| match t {
        Tok::Open(_) => {
            depth += 1;
            depth <= PDF_DEPTH
        }
        Tok::Close(_) => {
            depth = depth.saturating_sub(1);
            true
        }
        // An offset (in the xref or an object stream) may start the reader inside a comment or a string.
        Tok::Text(s) => {
            depth + s.iter().filter(|c| **c == b'[').count() + s.windows(2).filter(|w| *w == b"<<").count() <= PDF_DEPTH
        }
        // Data skipped as a stream's could hide nesting an offset points the reader at.
        Tok::Stream(..) => !objstm,
        Tok::Word(..) => true,
    })
}

/// Name tokens of PDF bytes with `#xx` escapes decoded (ISO 32000-1 7.3.5: `/J#61vaScript` is `/JavaScript`), and
/// where each ends. A name ends at a delimiter or whitespace (7.2.2); longer ones than any checked name are cut,
/// not kept whole.
pub(crate) fn names(bytes: &[u8]) -> impl Iterator<Item = (Vec<u8>, usize)> + '_ {
    let hex = |b: u8| (b as char).to_digit(16);
    let mut i = 0;
    std::iter::from_fn(move || {
        let start = i + bytes.get(i..)?.iter().position(|b| *b == b'/')? + 1;
        let mut name = Vec::new();
        let mut j = start;
        while let Some(&b) = bytes.get(j).filter(|b| !BREAK.contains(b)) {
            let decoded = match (b, bytes.get(j + 1).and_then(|h| hex(*h)), bytes.get(j + 2).and_then(|l| hex(*l))) {
                (b'#', Some(h), Some(l)) => {
                    j += 2;
                    (h * 16 + l) as u8
                }
                _ => b,
            };
            if name.len() <= 16 {
                name.push(decoded);
            }
            j += 1;
        }
        i = j;
        Some((name, j))
    })
}

/// A filter a reader applies to a stream's data, as far as `decode` follows it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Filter {
    Flate,
    Hex,
    A85,
    /// Any other (LZW, images, `Crypt`): not decoded here.
    Other,
}

/// What the dictionary of a stream may say about its data.
#[derive(Clone, Default)]
pub(crate) struct StreamDict {
    /// `/Type /ObjStm`, or `/N` with `/First` in one dictionary: hayro reads any stream an xref entry points into
    /// as an object stream by those two alone.
    pub objstm: bool,
    /// Its filters in order, at most four.
    pub filters: Vec<Filter>,
    /// `DecodeParms`: a predictor may reshape the data after Flate.
    pub parms: bool,
    /// Filters this cannot follow: by reference (`/Filter 5 0 R`, `/Filter [5 0 R]`), more than four, or under
    /// `/F` (which pdf.js takes for `/Filter`).
    pub unreadable: bool,
}

impl StreamDict {
    /// Whether `decode` reads all of an object stream as a reader does.
    pub(crate) fn plain(&self) -> bool {
        !self.unreadable && !self.parms && !self.filters.contains(&Filter::Other)
    }
}

/// A dictionary outside stream data, and what its own keys (not those of the dictionaries inside it) say: `/N`
/// with `/First`, `/Filter` by reference (`5 0 R`, or an array of anything but names), and `/F` naming filters (a
/// name, an array or a reference; a stream's `/F` is otherwise a file, other dictionaries' a number or a thread's
/// first bead). A `/Filter` that is a dictionary (a signature's build properties) filters nothing.
struct Dict {
    span: std::ops::Range<usize>,
    objstm: bool,
    filter: bool,
    f: bool,
}

/// Where stream data starts and ends, and every dictionary outside it, read from the tokens: comments and any
/// whitespace (NUL too) between a key and its value change nothing, and an unmatched `[` or `<<` hides no later
/// dictionary (each is closed on its own `>>`).
fn dictionaries(pdf: &[u8]) -> (Vec<usize>, Vec<Dict>) {
    #[derive(Clone, Copy, PartialEq)]
    enum Key {
        Filter,
        F,
        Other,
    }
    /// What the value of the last key has shown so far: every value is followed, so a name that is a value
    /// (`/X /Filter`) is never taken for a key, nor a key for a value.
    #[derive(Clone, Copy)]
    enum Value {
        Next,
        Number,
        Numbers,
        /// An array, this deep.
        Array(u32),
    }
    #[derive(Default)]
    struct Open {
        start: usize,
        n: bool,
        first: bool,
        filter: bool,
        f: bool,
        value: Option<(Key, Value)>,
    }
    let flag = |d: &mut Open, k: Key| match k {
        Key::Filter => d.filter = true,
        Key::F => d.f = true,
        Key::Other => {}
    };
    let (mut bounds, mut dicts, mut open) = (Vec::new(), Vec::new(), std::collections::VecDeque::<Open>::new());
    for t in tokens(pdf) {
        let at = match t {
            Tok::Text(s) if s.starts_with(b"%") => continue, // a comment is whitespace to a reader
            Tok::Stream(data, end) => {
                bounds.extend([data, end]);
                open.clear();
                continue;
            }
            Tok::Open(at) | Tok::Close(at) => at,
            _ => 0,
        };
        let (dict, array) =
            (matches!(t, Tok::Open(_)) && pdf[at] == b'<', matches!(t, Tok::Open(_)) && pdf[at] == b'[');
        let end = matches!(t, Tok::Close(_)) && pdf[at] == b']';
        if matches!(t, Tok::Close(_)) && pdf[at] == b'>' {
            if let Some(d) = open.pop_back() {
                dicts.push(Dict { span: d.start..at + 2, objstm: d.n && d.first, filter: d.filter, f: d.f });
            }
            continue;
        }
        let w = match t {
            Tok::Word(s, e) => &pdf[s..e],
            _ => &[][..],
        };
        let (name, number) = (w.starts_with(b"/"), !w.is_empty() && w.iter().all(u8::is_ascii_digit));
        if let Some(d) = open.back_mut() {
            // The token as (part of) the value of the last key, or as the next key.
            let key = match d.value.take() {
                None => true,
                Some((k, Value::Next)) => {
                    if k == Key::F && (name || array) {
                        flag(d, k);
                    }
                    if number {
                        d.value = Some((k, Value::Number));
                    } else if array {
                        d.value = Some((k, Value::Array(1)));
                    }
                    // A name, a string, a dictionary (opened below) or a keyword is the whole value.
                    false
                }
                Some((k, Value::Number)) if number => {
                    d.value = Some((k, Value::Numbers));
                    false
                }
                Some((k, Value::Numbers)) if w == b"R" => {
                    flag(d, k);
                    false
                }
                // The number was the value: this is the next key.
                Some((_, Value::Number | Value::Numbers)) => true,
                Some((k, Value::Array(depth))) => {
                    if end {
                        d.value = (depth > 1).then_some((k, Value::Array(depth - 1)));
                    } else {
                        d.value = Some((k, Value::Array(depth + u32::from(array))));
                        // Anything but a name in an array of filters cannot be followed.
                        if k == Key::Filter && !name {
                            flag(d, k);
                        }
                    }
                    false
                }
            };
            if key && name {
                let k = match names(w).next().map(|(n, _)| n).as_deref() {
                    Some(b"Filter") => Key::Filter,
                    Some(b"F") => Key::F,
                    Some(b"N") => {
                        d.n = true;
                        Key::Other
                    }
                    Some(b"First") => {
                        d.first = true;
                        Key::Other
                    }
                    _ => Key::Other,
                };
                d.value = Some((k, Value::Next));
            }
        }
        if dict {
            // Thousands deep is no file a reader opens; the outermost, unclosed ones go first.
            if open.len() == 4096 {
                open.pop_front();
            }
            open.push_back(Open { start: at, ..Default::default() });
        }
    }
    (bounds, dicts)
}

/// Every place where a reader may start the data of a stream, and what the dictionary it reads it with may say.
/// Readers start the data on the line after the `stream` keyword (browsers skip the rest of that line); hayro,
/// when that fails, after the first `stream` and end of line past the dictionary, even inside a string, a comment
/// or `endstream`. So every `stream` outside a stream's data counts, and its dictionary is every name back to the
/// last stream boundary the tokens see, which a crafted string or comment cannot move.
pub(crate) fn streams(pdf: &[u8]) -> impl Iterator<Item = (StreamDict, &[u8])> {
    let (bounds, dicts) = dictionaries(pdf);
    let (mut at, mut line, mut window, mut dict, mut own_f, mut next) =
        (0, 0, usize::MAX, StreamDict::default(), false, 0);
    std::iter::from_fn(move || {
        loop {
            let kw = at + find(&pdf[at..], b"stream")?;
            let w = bounds.partition_point(|b| *b <= kw);
            if w % 2 == 1 {
                // Inside a stream's data or its `endstream`: no keyword, and no dictionary either.
                at = bounds[w];
                continue;
            }
            if w != window {
                (window, dict, own_f, at) =
                    (w, StreamDict::default(), false, w.checked_sub(1).map_or(0, |i| bounds[i]));
            }
            // Readers take the abbreviated filter names in any stream's dictionary too.
            for (n, _) in names(&pdf[at..kw]) {
                let filter = match n.as_slice() {
                    b"ObjStm" => {
                        dict.objstm = true;
                        continue;
                    }
                    b"DecodeParms" | b"DP" => {
                        dict.parms = true;
                        continue;
                    }
                    b"FlateDecode" | b"Fl" => Filter::Flate,
                    b"ASCIIHexDecode" | b"AHx" => Filter::Hex,
                    b"ASCII85Decode" | b"A85" => Filter::A85,
                    b"LZW" | b"RL" | b"CCF" | b"DCT" | b"Crypt" => Filter::Other,
                    n if n.ends_with(b"Decode") && n != b"Decode" => Filter::Other,
                    _ => continue,
                };
                if dict.filters.len() < 4 {
                    dict.filters.push(filter);
                } else {
                    dict.unreadable = true;
                }
            }
            // Each dictionary closed in this window before the keyword, once; the last (outermost) is the stream's
            // own.
            while let Some(d) = dicts.get(next).filter(|d| d.span.end <= kw) {
                if w == 0 || d.span.start >= bounds[w - 1] {
                    (dict.objstm, dict.unreadable, own_f) = (dict.objstm || d.objstm, dict.unreadable || d.filter, d.f);
                }
                next += 1;
            }
            at = kw + 6;
            // Kept across keywords: a run of them on one line is not searched again for its end.
            if line <= at {
                line = next_line(pdf, at);
            }
            let mut d = dict.clone();
            d.unreadable |= own_f;
            return Some((d, &pdf[line..]));
        }
    })
}

const WHITE: &[u8] = b"\x00\t\n\x0c\r ";

/// ASCIIHex data up to its `>` (whitespace skipped, an odd last digit as if followed by 0), and the bytes read.
/// Some writers leave the `>` out: `endstream` ends it too (a reader that reads on fails on its letters).
fn ascii_hex(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    let end = (0..data.len()).find(|&i| data[i] == b'>' || data[i..].starts_with(b"endstream"))?;
    let digits = data[..end].iter().filter(|c| !WHITE.contains(c)).map(|c| (*c as char).to_digit(16).map(|d| d as u8));
    let digits: Vec<u8> = digits.collect::<Option<_>>()?;
    Some((digits.chunks(2).map(|p| p[0] << 4 | p.get(1).unwrap_or(&0)).collect(), end + 1))
}

/// ASCII85 data up to its `~` (whitespace skipped, `z` for four zero bytes), and the bytes read. As hayro reads it:
/// a group of one character, a value past 32 bits or any other character is an error.
fn ascii85(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    fn flush(group: &mut Vec<u8>, out: &mut Vec<u8>) -> Option<()> {
        match group.len() {
            0 => return Some(()),
            1 => return None,
            _ => {}
        }
        // A short group is padded with `u`, and gives one byte less than its characters.
        let value = (0..5)
            .try_fold(0u32, |v, i| v.checked_mul(85)?.checked_add(u32::from(group.get(i).unwrap_or(&b'u') - b'!')))?;
        out.extend_from_slice(&value.to_be_bytes()[..group.len().saturating_sub(1)]);
        group.clear();
        Some(())
    }
    let (mut out, mut group) = (Vec::new(), Vec::with_capacity(5));
    for (i, &c) in data.iter().enumerate() {
        match c {
            b'!'..=b'u' => {
                group.push(c);
                if group.len() == 5 {
                    flush(&mut group, &mut out)?;
                }
            }
            b'z' => {
                flush(&mut group, &mut out)?;
                out.extend_from_slice(&[0; 4]);
            }
            b'~' => {
                flush(&mut group, &mut out)?;
                return Some((out, i + 1));
            }
            _ if WHITE.contains(&c) => {}
            _ => return None,
        }
    }
    None
}

/// A stream's data decoded by its filters in order, with the work (what is read and what comes out) charged to
/// `budget`; `None` when it does not decode, the budget runs out, or Flate follows a filter not decoded here (its
/// size could not be counted). Decoding ends at such a filter.
pub(crate) fn decode(d: &StreamDict, data: &[u8], budget: &mut u64) -> Option<Vec<u8>> {
    let mut data = std::borrow::Cow::Borrowed(data);
    for (i, f) in d.filters.iter().enumerate() {
        let (out, read) = match f {
            Filter::Flate => (inflate(&data, budget)?, 0),
            Filter::Hex => ascii_hex(&data)?,
            Filter::A85 => ascii85(&data)?,
            Filter::Other => return (!d.filters[i..].contains(&Filter::Flate)).then(|| data.into_owned()),
        };
        if *f != Filter::Flate {
            *budget = budget.checked_sub((out.len() + read) as u64)?;
        }
        data = out.into();
    }
    Some(data.into_owned())
}

/// The zlib (or raw deflate) data at the start of `data` inflated as readers do, without its checksum (it ends
/// itself); `None` when it is broken or the work would take `budget` past zero. The work is what comes out, what
/// is read and a little per call, which bounds it on overlapping streams too.
fn inflate(data: &[u8], budget: &mut u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let zlib = data.len() > 1
        && data[0] & 0x0F == 8
        && data[1] & 0x20 == 0
        && u16::from_be_bytes([data[0], data[1]]) % 31 == 0;
    let mut d = flate2::read::DeflateDecoder::new(&data[if zlib { 2 } else { 0 }..]);
    let mut out = Vec::new();
    let read = d.by_ref().take(*budget + 1).read_to_end(&mut out);
    *budget = budget.checked_sub(out.len() as u64 + d.total_in() + 1024)?;
    read.ok().map(|_| out)
}

/// Whether an outside PDF may go to the PDF reader, which recurses into nested arrays and dictionaries and inflates
/// streams without a limit: a crafted file would overflow the stack or fill the memory and stop the server. Nesting
/// is counted as the reader tokenises, in the file and in its object streams; every Flate stream (also behind
/// ASCIIHex or ASCII85) counts against the inflated size, and one that does not decode, or an object stream that
/// is not Flate that way, is refused.
// shortcut: streams compressed without Flate (LZW) are not inflated here, and an object the xref places inside a
// stream's data, a string or a comment is not seen: `probe` is the backstop before the reader.
pub fn embeddable(pdf: &[u8]) -> bool {
    // Reading the file's own streams once is on top.
    let mut budget = PDF_INFLATED + pdf.len() as u64;
    shallow(pdf, false)
        && streams(pdf).all(|(d, data)| {
            if d.unreadable {
                return false;
            }
            if !d.filters.contains(&Filter::Flate) {
                return !d.objstm;
            }
            decode(&d, data, &mut budget).is_some_and(|plain| !d.objstm || (d.plain() && shallow(&plain, true)))
        })
}

/// Whether an outside PDF may go to the PDF reader in this process: it passes `embeddable` (cheap, first), then
/// `probe`.
pub fn readable(pdf: &[u8], slot: &ProbeSlot) -> bool {
    embeddable(pdf) && probe(pdf, slot)
}

/// The hidden first argument that makes this program the PDF probe's child (`main.rs`); not a command.
pub const PROBE_ARG: &str = "__pdf-probe";
/// What the child prints when the PDF went through: a program that is not this one (a test harness) never does.
const PROBE_OK: &[u8] = b"pdf-probe: ok";
/// The child's stack, smaller than the blocking pool's (2 MiB): nesting it survives, the server survives.
const PROBE_STACK: usize = 1 << 20;
const PROBE_TIME: std::time::Duration = std::time::Duration::from_secs(20);
static PROBE_PROGRAM: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// At most two probe children at once (each may use 1 GiB).
static PROBES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
const PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// A turn at the PDF probe, which `readable` and `bundle` need: taken before their blocking work, so a request
/// waits for one here (at most `PROBE_WAIT`, then `409 busy`) and never on a thread of the blocking pool.
pub struct ProbeSlot {
    _permit: tokio::sync::SemaphorePermit<'static>,
}

impl ProbeSlot {
    /// A slot when one of `attachments` is a PDF from outside (`bundle` probes those only), else none.
    pub async fn for_bundle(attachments: &[Attachment]) -> crate::error::AppResult<Option<Self>> {
        if attachments.iter().any(|a| matches!(a, Attachment::Pdf { .. })) {
            Self::take().await.map(Some)
        } else {
            Ok(None)
        }
    }

    pub async fn take() -> crate::error::AppResult<Self> {
        match tokio::time::timeout(PROBE_WAIT, PROBES.acquire()).await {
            Ok(Ok(permit)) => Ok(Self { _permit: permit }),
            _ => Err(crate::error::AppError::conflict("busy", "Other PDFs are being checked; try again in a minute")),
        }
    }
}

/// The program `probe` starts: this one unless set first (tests run the server binary, not themselves).
pub fn set_probe_program(path: impl Into<std::path::PathBuf>) {
    let _ = PROBE_PROGRAM.set(path.into());
}

/// Whether the PDF reader gets through an outside PDF as `bundle` uses it, tried first in a child process (this
/// program again, with `PROBE_ARG`) under limits: a file that overflows the stack (a cyclic or very deep page
/// tree), fills the memory or loops stops the child instead of the server. Parsing is deterministic and the
/// child's stack the smaller, so what passes there passes here. A failure, a signal or the timeout refuses.
fn probe(pdf: &[u8], _slot: &ProbeSlot) -> bool {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let Some(program) = PROBE_PROGRAM.get().cloned().or_else(|| std::env::current_exe().ok()) else { return false };
    let mut command = Command::new(program);
    command.arg(PROBE_ARG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else { return false };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else { return false };
    let pdf = pdf.to_vec();
    // Written and read on threads, so a child that stops reading cannot hold this one past the timeout.
    let writer = std::thread::spawn(move || stdin.write_all(&pdf));
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.take(64).read_to_end(&mut out);
        out
    });
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < PROBE_TIME => std::thread::sleep(std::time::Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let _ = writer.join();
    status.is_some_and(|s| s.success()) && reader.join().is_ok_and(|out| out == PROBE_OK)
}

/// The probe's child (`main.rs` runs it for `PROBE_ARG`): limits itself, reads one PDF from stdin, embeds its
/// pages as `bundle` does and finishes the document, then prints `PROBE_OK`. Anything else ends it otherwise.
pub fn probe_child() -> ! {
    use std::io::{Read, Write};
    #[cfg(unix)]
    for (resource, limit) in
        [(libc::RLIMIT_AS, PROBE_MEMORY as libc::rlim_t), (libc::RLIMIT_CPU, PROBE_CPU_SECONDS as libc::rlim_t)]
    {
        // SAFETY: setrlimit only reads the struct passed to it.
        unsafe { libc::setrlimit(resource, &libc::rlimit { rlim_cur: limit, rlim_max: limit }) };
    }
    #[cfg(windows)]
    if !windows_limits() {
        std::process::exit(1); // unlimited, the file is not read here: refused
    }
    let mut pdf = Vec::new();
    let ok = std::io::stdin().read_to_end(&mut pdf).is_ok()
        && std::thread::Builder::new()
            .stack_size(PROBE_STACK)
            .spawn(move || {
                let mut doc = Document::new();
                embed(&mut doc, pdf) && doc.finish().is_ok()
            })
            .is_ok_and(|t| t.join().unwrap_or(false));
    if ok {
        let _ = std::io::stdout().write_all(PROBE_OK);
    }
    std::process::exit(i32::from(!ok));
}

/// The probe child's memory: what a PDF the reader gets through may take.
const PROBE_MEMORY: usize = 1 << 30;
/// The probe child's CPU time, in seconds.
const PROBE_CPU_SECONDS: u64 = 20;

/// The Job Object's limits on Windows (`windows_limits`), from the Unix ones: the process memory in bytes and the
/// user CPU time in the 100-nanosecond units `PerProcessUserTimeLimit` takes.
#[cfg(any(windows, test))]
const fn job_limits() -> (usize, i64) {
    (PROBE_MEMORY, PROBE_CPU_SECONDS as i64 * 10_000_000)
}

/// The Unix limits on Windows (B165): this process in a Job Object of its own that caps its memory at `PROBE_MEMORY`
/// (an allocation past it fails, and the reader's process ends) and its CPU time at `PROBE_CPU_SECONDS`. False when
/// the job cannot be set up.
#[cfg(windows)]
fn windows_limits() -> bool {
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_PROCESS_TIME;
    (info.ProcessMemoryLimit, info.BasicLimitInformation.PerProcessUserTimeLimit) = job_limits();
    // SAFETY: Win32 calls with a struct of the documented layout (windows-sys) and its size; the job's handle stays open
    // (and its limits with it) until this short-lived process exits.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        !job.is_null()
            && SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) != 0
            && AssignProcessToJobObject(job, GetCurrentProcess()) != 0
    }
}

/// Every page of a PDF into `doc`, as embedded pages; false when the reader cannot read it.
fn embed(doc: &mut Document, pdf: Vec<u8>) -> bool {
    let Ok(pdf) = krilla::pdf::Pdf::new(pdf) else { return false };
    let pages: Vec<usize> = (0..pdf.pages().len()).collect();
    doc.embed_pdf_pages(&krilla::pdf::PdfDocument::new(std::sync::Arc::new(pdf)), &pages);
    true
}

/// A grey PNG for tests elsewhere (`fuzz`).
#[cfg(test)]
pub(crate) fn tests_png(w: u32, h: u32) -> Vec<u8> {
    tests::png(w, h)
}

/// A photo or scan fitted on an A4 page of its own; false when it cannot be read (or declares too many pixels).
fn image_page(doc: &mut Document, mime: &str, bytes: &[u8]) -> bool {
    let data: krilla::Data = bytes.to_vec().into();
    // krilla decodes the whole image into memory as it is created: the header's size is checked first.
    let image = match mime {
        _ if declared_pixels(bytes).is_none_or(|n| n > IMAGE_PIXELS) => Err("too large".into()),
        "image/png" => krilla::image::Image::from_png(data, true),
        "image/jpeg" => krilla::image::Image::from_jpeg(data, true),
        "image/webp" => krilla::image::Image::from_webp(data, true),
        _ => Err("unsupported".into()),
    };
    let Ok(image) = image else { return false };
    let (iw, ih) = image.size();
    let scale = ((W - 2.0 * M) / iw as f32).min((H - 2.0 * M) / ih as f32).min(1.0);
    let (w, h) = (iw as f32 * scale, ih as f32 * scale);
    let mut page = doc.start_page_with(PageSettings::from_wh(W, H).expect("A4 is a valid size"));
    let mut surface = page.surface();
    surface.push_transform(&krilla::geom::Transform::from_translate((W - w) / 2.0, M));
    if let Some(s) = krilla::geom::Size::from_wh(w, h) {
        surface.draw_image(image, s);
    }
    surface.pop();
    surface.finish();
    page.finish();
    true
}

/// Photos of the pages of one paper document as one PDF, a page each in the order given (FTA Decision 4/2026 Art. 2:
/// an electronic copy holds every page in the original order). `Err` names the first page that cannot be read.
pub fn scan(title: &str, pages: &[(Vec<u8>, &str)]) -> Result<Vec<u8>, usize> {
    let mut doc = Document::new();
    doc.set_metadata(Metadata::new().title(title.to_string()).creator(crate::version::product()));
    for (i, (bytes, mime)) in pages.iter().enumerate() {
        if !image_page(&mut doc, mime, bytes) {
            return Err(i);
        }
    }
    doc.finish().map_err(|_| 0)
}

/// One PDF: the cover letter, then each attachment's pages. An attachment that cannot be read gets a
/// page saying so instead of failing the whole bundle.
pub fn bundle(c: &Cover, attachments: &[Attachment], slot: Option<&ProbeSlot>) -> Result<Vec<u8>, String> {
    let mut l = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
    let content = W - 2.0 * M;
    let top = M + 24.0;
    let mut y = top;
    l.text(M, y, 15.0, true, INK, &c.title);
    y += 30.0;
    // English from the left, Arabic from the right; a long letter flows onto more pages.
    for (text, rtl) in [(&c.letter_en, false), (&c.letter_ar, true)] {
        for line in l.sh.wrap(text, 10.0, false, content) {
            if y + 14.0 > BOTTOM {
                l.pages.push(Vec::new());
                y = top;
            }
            if rtl {
                l.right(W - M, y, 10.0, false, INK, &line)
            } else {
                l.text(M, y, 10.0, false, INK, &line)
            }
            y += 14.0;
        }
        y += 16.0;
    }
    if !c.enclosures.is_empty() {
        if y + 30.0 > BOTTOM {
            l.pages.push(Vec::new());
            y = top;
        }
        l.text(M, y, 10.0, true, INK, &bi("Enclosures", "المرفقات"));
        y += 16.0;
        for (i, e) in c.enclosures.iter().enumerate() {
            if y + 14.0 > BOTTOM {
                l.pages.push(Vec::new());
                y = top;
            }
            l.text(M, y, 9.5, false, MUTED, &format!("{}. {e}", i + 1));
            y += 14.0;
        }
    }
    let mut doc = Document::new();
    doc.set_metadata(Metadata::new().title(c.title.trim().to_string()).creator(crate::version::product()));
    draw(&mut doc, &l);
    for a in attachments {
        let failed = match a {
            // Without a slot (`ProbeSlot::for_bundle`) an outside PDF cannot be probed, so it is not embedded.
            Attachment::Pdf { name, bytes } => {
                (!(slot.is_some_and(|s| readable(bytes, s)) && embed(&mut doc, bytes.clone()))).then_some(name)
            }
            Attachment::Own { name, bytes } => (!embed(&mut doc, bytes.clone())).then_some(name),
            Attachment::Image { name, mime, bytes } => (!image_page(&mut doc, mime, bytes)).then_some(name),
        };
        if let Some(name) = failed {
            let mut note = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
            note.text(M, top, 11.0, false, RED, &format!("Could not include / تعذر تضمين: {name}"));
            draw(&mut doc, &note);
        }
    }
    doc.finish().map_err(|e| format!("PDF: {e:?}"))
}

/// A report as a table on A4, on its side above six columns: title, notes, then rows. Columns share the width by their
/// content and every cell wraps in its own; figures are right-aligned; empty rows leave a gap and a row whose other cells
/// are all empty is a bold section heading across the page. Used for the return files and the report downloads.
pub fn table(title: &str, notes: &[String], header: &[String], rows: &[Vec<String>]) -> Result<Vec<u8>, String> {
    let (l, (w, h)) = table_layout(title, notes, header, rows);
    finish_sized(&l, title, w, h)
}

fn table_layout(title: &str, notes: &[String], header: &[String], rows: &[Vec<String>]) -> (Layout, (f32, f32)) {
    let mut l = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
    let n = header.len().max(1);
    let (w, h) = if n > 6 { (H, W) } else { (W, H) };
    let (content, bottom, pad) = (w - 2.0 * M, h - 60.0, 6.0);
    let is_heading = |row: &[String]| row.iter().skip(1).all(|c| c.is_empty());
    let is_figure = |c: &str| c.trim_end_matches('%').replace(',', "").parse::<Decimal>().is_ok();
    let cells = |c: usize| {
        let filled = rows.iter().filter(|r| !is_heading(r)).filter_map(move |r| r.get(c));
        filled.map(|v| crate::calc::plain_zero(v)).filter(|v| !v.is_empty())
    };
    // A column of figures may hold a word or two (an audit answer among the amounts of a return).
    let figures: Vec<bool> = (0..n)
        .map(|c| {
            let (all, figures) = cells(c).fold((0, 0), |(a, f), v| (a + 1, f + usize::from(is_figure(v))));
            figures * 2 > all
        })
        .collect();
    // What each column needs at least (its figures and the longest word whole) and at most (no cell wrapped), in ems.
    let word = |text: &str| text.split_whitespace().max_by_key(|x| x.chars().count()).unwrap_or("").to_string();
    let (mut least, mut most) = (vec![0.0f32; n], vec![0.0f32; n]);
    for c in 0..n {
        let mut longest = String::new();
        for v in cells(c) {
            // No line of a page holds more than 300 characters.
            let start = v.char_indices().nth(300).map_or(v, |(end, _)| &v[..end]);
            let width = l.sh.width(start, 1.0, false);
            most[c] = most[c].max(width);
            if figures[c] && is_figure(v) {
                least[c] = least[c].max(width);
            } else if word(v).chars().count() > longest.chars().count() {
                longest = word(v);
            }
        }
        // One long word (a reference, an address) breaks rather than takes the page.
        least[c] = least[c].max(l.sh.width(&longest, 1.0, false).min(8.0));
        for x in header.get(c).into_iter().flat_map(|x| x.split_whitespace()) {
            least[c] = least[c].max(l.sh.width(x, 1.0, true));
        }
        most[c] = most[c].max(least[c]);
    }
    let needs = |em: &[f32], size: f32| em.iter().sum::<f32>() * size + pad * n as f32;
    let mut size = 8.0f32;
    while size > 4.5 && needs(&least, size) > content {
        size -= 0.25;
    }
    let (low, high) = (needs(&least, size), needs(&most, size));
    let widths: Vec<f32> = (0..n)
        .map(|c| {
            let (low_c, high_c) = (least[c] * size + pad, most[c] * size + pad);
            if high <= content {
                high_c * content / high
            } else if low <= content {
                low_c + (high_c - low_c) * (content - low) / (high - low)
            } else {
                low_c * content / low
            }
        })
        .collect();
    let leading = size * 1.375;
    // The cells of a row, each wrapped in its column, a line of the page at a time.
    let wrapped = |l: &Layout, row: &[String], bold: bool| -> Vec<Vec<String>> {
        let cell = |c: usize| row.get(c).map(|v| crate::calc::plain_zero(v)).unwrap_or("");
        (0..n).map(|c| l.sh.wrap(cell(c), size, bold, widths[c] - pad + 0.1)).collect()
    };
    let height = |cells: &[Vec<String>]| cells.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let line = |l: &mut Layout, y: f32, cells: &[Vec<String>], k: usize, bold: bool| {
        let mut x = M;
        for (c, width) in widths.iter().enumerate() {
            let text = cells[c].get(k).map(String::as_str).unwrap_or("");
            if figures[c] {
                l.right(x + width - pad / 2.0, y, size, bold, INK, text);
            } else {
                l.text(x + pad / 2.0, y, size, bold, INK, text);
            }
            x += width;
        }
    };
    let heads = wrapped(&l, header, true);
    let head = |l: &mut Layout, y: f32| {
        let lines = height(&heads);
        l.rect(M, y - size - 2.0, content, leading * lines as f32 + 4.0, SHADE);
        for k in 0..lines {
            line(l, y + leading * k as f32, &heads, k, true);
        }
        y + leading * lines as f32 + 5.0
    };
    let top = M + 14.0;
    let mut y = top;
    let titles = l.sh.wrap(title, 14.0, true, content).into_iter().map(|t| (t, 14.0, true, INK, 22.0));
    let noted = notes.iter().flat_map(|n| l.sh.wrap(n, 8.5, false, content)).map(|t| (t, 8.5, false, MUTED, 11.9));
    for (text, size, bold, color, step) in titles.chain(noted).collect::<Vec<_>>() {
        if y + step > bottom {
            l.pages.push(Vec::new());
            y = top;
        }
        l.text(M, y, size, bold, color, &text);
        y += step;
    }
    let page = bottom - head(&mut Layout { sh: Shaper::new(), pages: vec![Vec::new()] }, top);
    // The header goes with its first line.
    if y + 6.0 + (bottom - top - page) + leading > bottom {
        l.pages.push(Vec::new());
        y = top - 6.0;
    }
    y = head(&mut l, y + 6.0);
    for row in rows {
        let heading = is_heading(row);
        let cells = if heading {
            vec![l.sh.wrap(row.first().map(String::as_str).unwrap_or(""), size, true, content - pad)]
        } else {
            wrapped(&l, row, false)
        };
        let lines = height(&cells);
        // Kept together unless it is taller than a page.
        if y + leading * lines as f32 > bottom && leading * lines as f32 <= page {
            l.pages.push(Vec::new());
            y = head(&mut l, top);
        }
        for k in 0..lines {
            if y + leading > bottom {
                l.pages.push(Vec::new());
                y = head(&mut l, top);
            }
            if heading {
                l.text(M + pad / 2.0, y, size, true, INK, cells[0].get(k).map(String::as_str).unwrap_or(""));
            } else {
                line(&mut l, y, &cells, k, false);
            }
            y += leading;
        }
        y += 3.0;
        l.rect(M, y - size - 1.0, content, 0.4, RULE);
    }
    let pages = l.pages.len();
    for (p, page) in l.pages.iter_mut().enumerate() {
        let mut footer = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
        let name = fit(&footer.sh, title, 7.5, false, content - 60.0);
        footer.text(M, h - 26.0, 7.5, false, MUTED, &name);
        footer.right(w - M, h - 26.0, 7.5, false, MUTED, &format!("{} / {pages}", p + 1));
        page.extend(footer.pages.pop().unwrap_or_default());
    }
    (l, (w, h))
}

/// A letter or statement on A4: a title, paragraphs, label/value rows (labels wrapped, values bold at the right; a
/// row with both empty leaves a gap) and closing paragraphs. Final settlement statements and experience certificates.
pub fn letter(title: &str, intro: &[String], rows: &[(String, String)], outro: &[String]) -> Result<Vec<u8>, String> {
    let mut l = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
    let content = W - 2.0 * M;
    let top = M + 20.0;
    let mut y = top;
    l.text(M, y, 15.0, true, INK, title);
    y += 28.0;
    for p in intro {
        y = l.para(y, content, 9.5, false, INK, p) + 4.0;
    }
    y += 6.0;
    let (label_w, value_w) = (content * 0.62, content * 0.36);
    for (label, value) in rows {
        if label.is_empty() && value.is_empty() {
            y += 8.0;
            continue;
        }
        let lines = l.sh.wrap(label, 9.0, false, label_w);
        if y + 13.0 * lines.len() as f32 > BOTTOM {
            l.pages.push(Vec::new());
            y = top;
        }
        for (k, line) in lines.iter().enumerate() {
            l.text(M, y + 13.0 * k as f32, 9.0, false, MUTED, line);
        }
        l.right(W - M, y, 9.0, true, INK, &fit(&l.sh, value, 9.0, true, value_w));
        y += 13.0 * lines.len() as f32 + 3.0;
        l.rect(M, y - 8.0, content, 0.5, RULE);
        y += 8.0;
    }
    y += 10.0;
    for p in outro {
        if y + 14.0 > BOTTOM {
            l.pages.push(Vec::new());
            y = top;
        }
        y = if p.is_empty() { y + 10.0 } else { l.para(y, content, 9.5, false, INK, p) + 4.0 };
    }
    finish(&l, title)
}

/// Draws a layout's pages into a document.
fn draw(doc: &mut Document, l: &Layout) {
    draw_sized(doc, l, W, H)
}

/// `draw` on pages of `w` × `h` points (a cheque leaf).
fn draw_sized(doc: &mut Document, l: &Layout, w: f32, h: f32) {
    let fonts = [REGULAR, BOLD, DIRHAM].map(|data| Font::new(data.into(), 0).expect("embedded font parses"));
    let size = PageSettings::from_wh(w, h).expect("a valid page size");
    for ops in &l.pages {
        let mut page = doc.start_page_with(size.clone());
        let mut surface = page.surface();
        for op in ops {
            let color = match op {
                Op::Text { color, .. } | Op::Rect { color, .. } => *color,
            };
            surface.set_fill(Some(Fill {
                paint: rgb::Color::new(color.0, color.1, color.2).into(),
                opacity: NormalizedF32::ONE,
                rule: Default::default(),
            }));
            match op {
                Op::Text { x, y, size, bold, text, .. } => {
                    let mut x = *x;
                    for (run, glyphs, width, font) in l.sh.runs(text, *bold) {
                        let font = fonts[font].clone();
                        surface.draw_glyphs(Point::from_xy(x, *y), &glyphs, font, &run, *size, false);
                        x += width * size;
                    }
                }
                Op::Rect { x, y, w, h, .. } => {
                    if let Some(r) = Rect::from_xywh(*x, *y, *w, *h) {
                        let mut pb = PathBuilder::new();
                        pb.push_rect(r);
                        if let Some(path) = pb.finish() {
                            surface.draw_path(&path);
                        }
                    }
                }
            }
        }
        surface.finish();
        page.finish();
    }
}

// ---------------------------------------------------------------------------
// Receipt and payment vouchers (B087)
// ---------------------------------------------------------------------------

/// A receipt voucher (money received, RV) or payment voucher (money paid, PV), already decrypted.
#[derive(Clone, serde::Serialize)]
pub struct Voucher {
    /// `receipt` or `payment`.
    pub kind: String,
    pub number: String,
    pub date: String,
    pub seller: CompanyProfile,
    /// Who paid (a receipt) or was paid (a payment), and their TRN.
    pub party: String,
    pub party_trn: Option<String>,
    pub currency: String,
    pub amount: Decimal,
    /// How: cash, cheque, transfer, card (English, Arabic).
    pub method: (String, String),
    /// The cheque's number, bank and date, or the transfer's reference: `(label, value)`.
    pub details: Vec<(String, String)>,
    pub documents: Vec<VoucherLine>,
}

/// A document the payment settles, what it paid of it and what is left to pay after it.
#[derive(Clone, serde::Serialize)]
pub struct VoucherLine {
    pub number: String,
    pub date: String,
    pub total: Decimal,
    pub paid: Decimal,
    pub balance: Decimal,
}

impl Voucher {
    pub fn filename(&self) -> String {
        format!("{}.pdf", self.number.replace(['"', '\\', '/'], ""))
    }
}

/// A voucher on A4: the company, its title and number, the party, the amount in figures and in words (English and
/// Arabic), how it was paid, the documents it settles with the balance left, and lines to sign.
pub fn voucher(v: &Voucher) -> Result<Vec<u8>, String> {
    let (l, title) = voucher_layout(v);
    finish(&l, &title)
}

fn voucher_layout(v: &Voucher) -> (Layout, String) {
    let mut l = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
    let s = &v.seller;
    let accent = s.brand_color.as_deref().and_then(hex).unwrap_or((14, 124, 102));
    let content = W - 2.0 * M;
    let receipt = v.kind == "receipt";
    let (title_en, title_ar) = if receipt {
        ("Receipt Voucher", "قسيمة استلام")
    } else {
        ("Payment Voucher", "قسيمة الدفع")
    };
    let left_w = seller_width(&l.sh, (title_en, title_ar));
    let mut y = M + 14.0;
    y = l.para(y, left_w, 13.0, true, INK, &s.legal_name);
    if let Some(ar) = s.legal_name_ar.as_deref() {
        y = l.para(y, left_w, 11.0, true, INK, ar);
    }
    y = l.para(y + 2.0, left_w, 8.5, false, MUTED, &address(&s.address));
    if let Some(trn) = s.trn.as_deref() {
        l.pair(M, y, 8.5, &bi("TRN", "الرقم الضريبي"), trn);
        y += 12.0;
    }
    l.right(W - M, M + 18.0, 20.0, true, accent, title_en);
    l.right(W - M, M + 42.0, 16.0, true, accent, title_ar);
    y = y.max(M + 62.0) + 4.0;
    l.rect(M, y, content, 1.5, accent);
    y += 22.0;
    // The party on the left, number and date on the right.
    let who = if receipt { bi("Received from", "ورد من") } else { bi("Paid to", "مدفوع إلى") };
    l.text(M, y, 7.5, true, MUTED, &who);
    l.pair(W - M - 170.0, y, 9.0, &bi("Number", "الرقم"), &v.number);
    let mut py = l.para(y + 14.0, content / 2.0, 11.0, true, INK, &v.party);
    if let Some(trn) = v.party_trn.as_deref() {
        l.pair(M, py, 8.5, &bi("TRN", "الرقم الضريبي"), trn);
        py += 12.0;
    }
    l.pair(W - M - 170.0, y + 16.0, 9.0, &bi("Date", "التاريخ"), &day(&v.date));
    y = py.max(y + 30.0) + 8.0;
    // The amount, in figures and in words.
    l.rect(M, y, content, 30.0, SHADE);
    l.text(M + 10.0, y + 19.0, 8.0, true, MUTED, &bi("Amount", "المبلغ"));
    l.right(W - M - 10.0, y + 21.0, 16.0, true, accent, &format!("{} {}", v.currency, grouped(v.amount)));
    y += 48.0;
    let (en, ar) = crate::words::amount_words(v.amount, &v.currency);
    l.text(M, y, 7.5, true, MUTED, &bi("The sum of", "مجموع"));
    y += 14.0;
    y = l.para(y, content, 10.0, true, INK, &en);
    for line in l.sh.wrap(&ar, 10.0, true, content) {
        l.right(W - M, y, 10.0, true, INK, &line);
        y += 14.0;
    }
    y += 8.0;
    l.text(M, y, 7.5, true, MUTED, &bi("By", "بواسطة"));
    l.text(M + 120.0, y, 9.0, true, INK, &bi(&v.method.0, &v.method.1));
    y += 14.0;
    for (label, value) in &v.details {
        l.pair(M + 120.0, y, 8.5, label, value);
        y += 12.0;
    }
    y += 10.0;
    // The documents it settles.
    if !v.documents.is_empty() {
        let cols = [content - 4.0 * 85.0, 85.0, 85.0, 85.0, 85.0];
        let heads = [
            ("Document", "الوثيقة"),
            ("Date", "التاريخ"),
            ("Total", "الإجمالي"),
            ("Paid now", "المدفوع"),
            ("Balance due", "الرصيد المستحق"),
        ];
        l.rect(M, y, content, 26.0, SHADE);
        let mut x = M;
        for (k, (h, w)) in heads.iter().zip(cols).enumerate() {
            if k == 0 {
                l.text(x + 4.0, y + 11.0, 7.5, true, INK, h.0);
                l.text(x + 4.0, y + 21.0, 7.5, false, MUTED, h.1);
            } else {
                l.right(x + w - 4.0, y + 11.0, 7.5, true, INK, h.0);
                l.right(x + w - 4.0, y + 21.0, 7.5, false, MUTED, h.1);
            }
            x += w;
        }
        y += 26.0;
        for d in &v.documents {
            if y + 20.0 > BOTTOM - 80.0 {
                l.pages.push(Vec::new());
                y = M + 10.0;
            }
            let cells = [d.number.clone(), day(&d.date), grouped(d.total), grouped(d.paid), grouped(d.balance)];
            let mut x = M;
            for (k, (cell, w)) in cells.iter().zip(cols).enumerate() {
                if k == 0 {
                    l.text(x + 4.0, y + 13.0, 8.5, false, INK, &fit(&l.sh, cell, 8.5, false, w - 8.0));
                } else {
                    l.right(x + w - 4.0, y + 13.0, 8.5, false, INK, cell);
                }
                x += w;
            }
            y += 20.0;
            l.rect(M, y, content, 0.6, RULE);
        }
        y += 10.0;
    }
    // Signatures.
    if y + 70.0 > BOTTOM {
        l.pages.push(Vec::new());
        y = M + 10.0;
    }
    y = y.max(BOTTOM - 70.0) + 40.0;
    let signs = if receipt {
        [bi("Received by", "تم استلامها بواسطة"), bi("Authorised signature", "التوقيع المصرح به")]
    } else {
        [bi("Paid by", "مدفوع من قبل"), bi("Receiver's signature", "توقيع المستلم")]
    };
    let half = content / 2.0 - 20.0;
    for (k, label) in signs.iter().enumerate() {
        let x = M + k as f32 * (half + 40.0);
        l.rect(x, y, half, 0.8, INK);
        l.text(x, y + 12.0, 8.0, false, MUTED, label);
    }
    let pages = l.pages.len();
    for (p, page) in l.pages.iter_mut().enumerate() {
        let mut footer = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
        footer.rect(M, H - 40.0, content, 0.6, RULE);
        footer.text(M, H - 26.0, 7.5, false, MUTED, &format!("{} · {title_en} {}", s.display_name(), v.number));
        footer.right(W - M, H - 26.0, 7.5, false, MUTED, &format!("{} / {pages}", p + 1));
        page.extend(footer.pages.pop().unwrap_or_default());
    }
    (l, format!("{title_en} {}", v.number))
}

// ---------------------------------------------------------------------------
// Cheque leaves (B088)
// ---------------------------------------------------------------------------

/// Millimetres from a cheque leaf's top-left corner: where a field's text starts on its baseline (the date: the left
/// edge of its first box; the figures: where the amount ends).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Mm {
    pub x: f64,
    pub y: f64,
}

/// A cheque book's print layout (docs/BANK.md "Printing cheques"): a preset leaf with its fixed fields, each placed in
/// millimetres and moved after a calibration print. Not a designer: the fields are always these.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ChequeLayout {
    pub preset: String,
    /// The leaf, in millimetres.
    pub width: f64,
    pub height: f64,
    /// Eight boxes, DDMMYYYY, `date_pitch` millimetres apart.
    pub date: Mm,
    pub date_pitch: f64,
    pub payee: Mm,
    pub payee_width: f64,
    /// Up to two lines, the second `words_gap` below the first.
    pub words: Mm,
    pub words_width: f64,
    pub words_gap: f64,
    pub figures: Mm,
    /// "A/C Payee Only" between two lines.
    pub crossing: Mm,
    /// The amount in words in English (`en`) or Arabic (`ar`).
    pub language: String,
    /// Text size in points.
    pub font: f64,
}

/// The preset leaves: a starting point for the common UAE cheque (8 × 3.5 inches), to measure against a real leaf and
/// adjust with the calibration print.
// shortcut: one generic leaf, no bank-specific presets (no measured leaves of each bank to copy); add one row per bank
// once its leaf is measured.
pub const CHEQUE_PRESETS: &[Preset] = &[("standard", standard_leaf)];

/// A preset's name and its layout.
pub type Preset = (&'static str, fn() -> ChequeLayout);

fn standard_leaf() -> ChequeLayout {
    ChequeLayout {
        preset: "standard".into(),
        width: 203.2,
        height: 88.9,
        date: Mm { x: 150.0, y: 13.0 },
        date_pitch: 5.5,
        payee: Mm { x: 24.0, y: 30.0 },
        payee_width: 140.0,
        words: Mm { x: 24.0, y: 40.0 },
        words_width: 120.0,
        words_gap: 8.0,
        figures: Mm { x: 195.0, y: 46.0 },
        crossing: Mm { x: 6.0, y: 8.0 },
        language: "en".into(),
        font: 10.0,
    }
}

impl Default for ChequeLayout {
    fn default() -> Self {
        standard_leaf()
    }
}

impl ChequeLayout {
    pub fn validate(&self, e: &mut crate::validate::Errors) {
        if !CHEQUE_PRESETS.iter().any(|p| p.0 == self.preset) {
            e.add("layout.preset", "invalid");
        }
        let within = |v: f64, lo: f64, hi: f64| v.is_finite() && (lo..=hi).contains(&v);
        if !within(self.width, 120.0, 250.0) || !within(self.height, 50.0, 120.0) {
            e.add("layout.width", "out_of_range");
        }
        let fields = [
            ("date", self.date),
            ("payee", self.payee),
            ("words", self.words),
            ("figures", self.figures),
            ("crossing", self.crossing),
        ];
        for (name, at) in fields {
            if !within(at.x, 0.0, self.width) || !within(at.y, 0.0, self.height) {
                e.add(format!("layout.{name}"), "out_of_range");
            }
        }
        if !within(self.date_pitch, 3.0, 12.0) || self.date.x + 8.0 * self.date_pitch > self.width {
            e.add("layout.date_pitch", "out_of_range");
        }
        if !within(self.payee_width, 20.0, self.width) || !within(self.words_width, 20.0, self.width) {
            e.add("layout.words_width", "out_of_range");
        }
        if !within(self.words_gap, 3.0, 20.0) || !within(self.font, 7.0, 14.0) {
            e.add("layout.font", "out_of_range");
        }
        if !["en", "ar"].contains(&self.language.as_str()) {
            e.add("layout.language", "invalid");
        }
    }
}

/// One cheque to print.
pub struct Leaf {
    pub layout: ChequeLayout,
    pub date: time::Date,
    pub payee: String,
    pub words: String,
    pub figures: String,
    pub payee_only: bool,
}

const PT_PER_MM: f64 = 72.0 / 25.4;

/// Millimetres to points (the layout keeps millimetres as typed: 203.2, not 203.1999969).
fn pt(mm: f64) -> f32 {
    (mm * PT_PER_MM) as f32
}

/// The amount in words of a leaf and its size: smaller until it takes at most two lines, down to 6 points.
fn words_lines(sh: &Shaper, leaf: &Leaf) -> (Vec<String>, f32) {
    let max = pt(leaf.layout.words_width);
    let mut size = leaf.layout.font as f32;
    let mut lines = sh.wrap(&leaf.words, size, true, max);
    while lines.len() > 2 && size > 6.0 {
        size -= 0.5;
        lines = sh.wrap(&leaf.words, size, true, max);
    }
    (lines, size)
}

/// The field whose text does not fit where the leaf's layout puts it (`words` or `payee`): such a cheque is not printed,
/// since a bank returns one whose amount in words or payee is cut.
pub fn cheque_overflow(leaf: &Leaf) -> Option<&'static str> {
    let sh = Shaper::new();
    if words_lines(&sh, leaf).0.len() > 2 {
        return Some("words");
    }
    (sh.width(&leaf.payee, leaf.layout.font as f32, true) > pt(leaf.layout.payee_width)).then_some("payee")
}

/// Where each field of a leaf prints: `(field, x, y, text)` in points from the leaf's top-left, the x where the text
/// starts (right-aligned fields already moved left by their width).
fn leaf_fields(sh: &Shaper, leaf: &Leaf) -> Vec<(&'static str, f32, f32, String, f32)> {
    let (lay, size) = (&leaf.layout, leaf.layout.font as f32);
    let mut out = Vec::new();
    let digits = format!("{:02}{:02}{:04}", leaf.date.day(), u8::from(leaf.date.month()), leaf.date.year());
    for (k, ch) in digits.chars().enumerate() {
        let centre = pt(lay.date.x + lay.date_pitch * (k as f64 + 0.5));
        let text = ch.to_string();
        out.push(("date", centre - sh.width(&text, size, true) / 2.0, pt(lay.date.y), text, size));
    }
    out.push(("payee", pt(lay.payee.x), pt(lay.payee.y), fit(sh, &leaf.payee, size, true, pt(lay.payee_width)), size));
    let max = pt(lay.words_width);
    let (lines, wsize) = words_lines(sh, leaf);
    let arabic = lay.language == "ar";
    for (k, line) in lines.into_iter().take(2).enumerate() {
        let y = pt(lay.words.y + lay.words_gap * k as f64);
        let x = if arabic { pt(lay.words.x) + max - sh.width(&line, wsize, true) } else { pt(lay.words.x) };
        out.push(("words", x, y, line, wsize));
    }
    let fw = sh.width(&leaf.figures, size, true);
    out.push(("figures", pt(lay.figures.x) - fw, pt(lay.figures.y), leaf.figures.clone(), size));
    out
}

/// "A/C Payee Only" between two lines, at the crossing's place.
fn crossing(l: &mut Layout, at: Mm) {
    let (x, y, w) = (pt(at.x), pt(at.y), pt(34.0));
    l.rect(x, y - 9.0, w, 0.8, INK);
    l.text(x + 3.0, y, 7.0, true, INK, "A/C PAYEE ONLY");
    l.rect(x, y + 4.0, w, 0.8, INK);
}

/// Issued cheques printed on their leaves, one page each (the page is the leaf).
pub fn cheques(leaves: &[Leaf]) -> Result<Vec<u8>, String> {
    let mut doc = Document::new();
    doc.set_metadata(Metadata::new().title("Cheques".to_string()).creator(crate::version::product()));
    for leaf in leaves {
        let mut l = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
        if leaf.payee_only {
            crossing(&mut l, leaf.layout.crossing);
        }
        for (_, x, y, text, size) in leaf_fields(&l.sh, leaf) {
            l.text(x, y, size, true, INK, &text);
        }
        draw_sized(&mut doc, &l, pt(leaf.layout.width), pt(leaf.layout.height));
    }
    doc.finish().map_err(|e| format!("PDF: {e:?}"))
}

/// A calibration print of a layout: the leaf's outline, a 10 mm grid, the date boxes and every field with a sample
/// where it will print, named, to hold against a real leaf.
pub fn cheque_calibration(layout: &ChequeLayout) -> Result<Vec<u8>, String> {
    let mut l = Layout { sh: Shaper::new(), pages: vec![Vec::new()] };
    let (w, h) = (pt(layout.width), pt(layout.height));
    for k in 0..=(layout.width / 10.0) as usize {
        l.rect(pt(k as f64 * 10.0), 0.0, 0.3, h, RULE);
    }
    for k in 0..=(layout.height / 10.0) as usize {
        l.rect(0.0, pt(k as f64 * 10.0), w, 0.3, RULE);
    }
    for (x, y, rw, rh) in [(0.0, 0.0, w, 0.8), (0.0, h - 0.8, w, 0.8), (0.0, 0.0, 0.8, h), (w - 0.8, 0.0, 0.8, h)] {
        l.rect(x, y, rw, rh, MUTED);
    }
    // The date boxes as the leaf has them.
    let font = layout.font as f32;
    let (bx, by, bh) = (pt(layout.date.x), pt(layout.date.y) - font - 3.0, font + 6.0);
    for k in 0..=8 {
        l.rect(bx + pt(layout.date_pitch) * k as f32, by, 0.5, bh, MUTED);
    }
    l.rect(bx, by, pt(layout.date_pitch) * 8.0, 0.5, MUTED);
    l.rect(bx, by + bh, pt(layout.date_pitch) * 8.0, 0.5, MUTED);
    let sample = Leaf {
        layout: layout.clone(),
        date: time::Date::from_calendar_date(2026, time::Month::December, 31).expect("a valid date"),
        payee: "PAYEE NAME / اسم المستفيد".into(),
        words: if layout.language == "ar" {
            "فقط ألف ومائتان وخمسون درهماً لا غير".into()
        } else {
            "One Thousand Two Hundred and Fifty Dirhams Only".into()
        },
        figures: "**1,250.00**".into(),
        payee_only: true,
    };
    crossing(&mut l, layout.crossing);
    let mut named = Vec::new();
    for (field, x, y, text, size) in leaf_fields(&l.sh, &sample) {
        l.text(x, y, size, true, INK, &text);
        if !named.contains(&field) {
            named.push(field);
            l.text(x, y - size - 2.0, 6.0, false, RED, field);
        }
    }
    l.text(
        pt(2.0),
        h - pt(2.0),
        6.0,
        false,
        MUTED,
        &format!("{} × {} mm · {}", layout.width, layout.height, layout.preset),
    );
    let mut doc = Document::new();
    doc.set_metadata(Metadata::new().title("Cheque calibration".to_string()).creator(crate::version::product()));
    draw_sized(&mut doc, &l, w, h);
    doc.finish().map_err(|e| format!("PDF: {e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::customers::CustomerData;
    use crate::invoices::Line;

    /// B165: the Windows probe child's Job Object takes the Unix limits, 1 GiB and 20 s of CPU in 100 ns units.
    #[test]
    fn the_windows_job_takes_the_unix_limits() {
        assert_eq!(job_limits(), (1_073_741_824, 200_000_000));
    }

    /// A grey `w` × `h` PNG.
    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        use std::io::Write;
        let chunk = |out: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
            out.extend((data.len() as u32).to_be_bytes());
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(data);
            out.extend(kind);
            out.extend(data);
            out.extend(crc.sum().to_be_bytes());
        };
        let mut header = [w.to_be_bytes(), h.to_be_bytes()].concat();
        header.extend([8, 0, 0, 0, 0]); // 8-bit greyscale
        let rows: Vec<u8> =
            (0..h).flat_map(|_| std::iter::once(0).chain(std::iter::repeat_n(128, w as usize))).collect();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&rows).unwrap();
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, b"IHDR", &header);
        chunk(&mut out, b"IDAT", &z.finish().unwrap());
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// B088: a cheque prints on a page the size of its leaf, each field within 0.5 mm of where its layout puts it.
    #[test]
    fn a_cheque_leaf_puts_each_field_where_its_layout_says() {
        let layout = ChequeLayout { payee: Mm { x: 30.0, y: 31.5 }, language: "en".into(), ..ChequeLayout::default() };
        let leaf = Leaf {
            layout: layout.clone(),
            date: time::Date::from_calendar_date(2026, time::Month::December, 31).unwrap(),
            payee: "Gulf Supplies LLC".into(),
            words: crate::words::amount_words(Decimal::from(1250), "AED").0,
            figures: "**1,250.00**".into(),
            payee_only: true,
        };
        let sh = Shaper::new();
        let fields = leaf_fields(&sh, &leaf);
        let mm = |pt: f32| f64::from(pt) / PT_PER_MM;
        let near = |a: f64, b: f64| (a - b).abs() <= 0.5;
        let at = |name: &str| fields.iter().filter(|f| f.0 == name).collect::<Vec<_>>();
        let payee = at("payee")[0];
        assert!(near(mm(payee.1), 30.0) && near(mm(payee.2), 31.5), "{payee:?}");
        let digits = at("date");
        assert_eq!(digits.iter().map(|f| f.3.as_str()).collect::<String>(), "31122026", "DDMMYYYY in the boxes");
        for (k, f) in digits.iter().enumerate() {
            let centre = mm(f.1 + sh.width(&f.3, f.4, true) / 2.0);
            assert!(near(centre, layout.date.x + layout.date_pitch * (k as f64 + 0.5)), "box {k}: {centre}");
            assert!(near(mm(f.2), layout.date.y));
        }
        let words = at("words");
        assert!(near(mm(words[0].1), layout.words.x) && near(mm(words[0].2), layout.words.y), "{words:?}");
        let figures = at("figures")[0];
        assert!(near(mm(figures.1 + sh.width(&figures.3, figures.4, true)), layout.figures.x), "the amount ends there");
        // Arabic words end at the right of their line.
        let ar = Leaf { layout: ChequeLayout { language: "ar".into(), ..layout.clone() }, ..leaf_clone(&leaf) };
        let w = leaf_fields(&sh, &ar).into_iter().find(|f| f.0 == "words").unwrap();
        assert!(near(mm(w.1 + sh.width(&w.3, w.4, true)), layout.words.x + layout.words_width));
        // The page is the leaf: 8 × 3.5 inches.
        let pdf = cheques(&[leaf]).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        let media = text.split("/MediaBox").nth(1).expect("a MediaBox").split(']').next().unwrap().replace('[', "");
        let n: Vec<f64> = media.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        assert!(near(n[2] / PT_PER_MM, 203.2) && near(n[3] / PT_PER_MM, 88.9), "{media}");
        assert!(cheque_calibration(&layout).is_ok());
    }

    /// A cheque never prints without its whole amount in words or payee: AED 777,777.77 takes three lines of 50 mm
    /// (Arabic: of 35 mm), two of 120 mm.
    #[test]
    fn a_cheque_whose_words_do_not_fit_is_named() {
        let (en, ar) = crate::words::amount_words("777777.77".parse().unwrap(), "AED");
        let leaf = |language: &str, words_width: f64, payee: &str| Leaf {
            layout: ChequeLayout { language: language.into(), words_width, ..ChequeLayout::default() },
            date: time::Date::from_calendar_date(2026, time::Month::December, 31).unwrap(),
            payee: payee.into(),
            words: if language == "ar" { ar.clone() } else { en.clone() },
            figures: "**777,777.77**".into(),
            payee_only: true,
        };
        let sh = Shaper::new();
        for (language, narrow) in [("en", 50.0), ("ar", 35.0)] {
            assert_eq!(cheque_overflow(&leaf(language, narrow, "Gulf Supplies LLC")), Some("words"), "{language}");
            let wide = leaf(language, 120.0, "Gulf Supplies LLC");
            assert_eq!(cheque_overflow(&wide), None, "{language}");
            let printed: Vec<String> =
                leaf_fields(&sh, &wide).into_iter().filter(|f| f.0 == "words").map(|f| f.3).collect();
            assert_eq!(printed.join(" "), wide.words, "every word prints");
        }
        let long =
            "Gulf Supplies and General Trading Establishment for Building Materials LLC, Sharjah Industrial Area";
        assert_eq!(cheque_overflow(&leaf("en", 120.0, long)), Some("payee"));
    }

    fn leaf_clone(l: &Leaf) -> Leaf {
        Leaf {
            layout: l.layout.clone(),
            date: l.date,
            payee: l.payee.clone(),
            words: l.words.clone(),
            figures: l.figures.clone(),
            payee_only: l.payee_only,
        }
    }

    #[test]
    fn cheque_layouts_stay_on_the_leaf() {
        let mut e = crate::validate::Errors::default();
        ChequeLayout::default().validate(&mut e);
        assert!(e.0.is_empty(), "{:?}", e.0);
        let off = ChequeLayout { figures: Mm { x: 260.0, y: 10.0 }, language: "fr".into(), ..ChequeLayout::default() };
        let mut e = crate::validate::Errors::default();
        off.validate(&mut e);
        let fields: Vec<&str> = e.0.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(fields, ["layout.figures", "layout.language"]);
    }

    /// B087: a voucher renders with its words and a table of the documents it settles.
    #[test]
    fn a_voucher_renders() {
        let v = Voucher {
            kind: "receipt".into(),
            number: "RV-00001".into(),
            date: "2026-12-01".into(),
            seller: CompanyProfile { legal_name: "Falcon Trading LLC".into(), ..Default::default() },
            party: "Oasis Retail LLC".into(),
            party_trn: Some("100765432100003".into()),
            currency: "AED".into(),
            amount: Decimal::from(26250),
            method: ("Cheque".into(), "الشيك".into()),
            details: vec![(bi("Cheque no.", "رقم الشيك:"), "000101".into())],
            documents: vec![VoucherLine {
                number: "INV-00001".into(),
                date: "2026-06-01".into(),
                total: Decimal::from(105000),
                paid: Decimal::from(26250),
                balance: Decimal::from(78750),
            }],
        };
        for (kind, en, ar) in
            [("receipt", "Receipt Voucher", "قسيمة استلام"), ("payment", "Payment Voucher", "قسيمة الدفع")]
        {
            let mut v = v.clone();
            v.kind = kind.into();
            let (layout, _) = voucher_layout(&v);
            let lines = layout
                .pages
                .iter()
                .flatten()
                .filter_map(|op| match op {
                    Op::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            let (words, arabic) = crate::words::amount_words(v.amount, &v.currency);
            for text in
                [en, ar, "RV-00001", "000101", "INV-00001", "AED 26,250.00", "105,000.00", "78,750.00", &words, &arabic]
            {
                assert!(lines.contains(text), "{text}: {lines}");
            }
        }
        let pdf = voucher(&v).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert_eq!(v.filename(), "RV-00001.pdf");
    }

    /// FTA Decision 4/2026 Art. 2: every photographed page in one PDF, in the order given; a page that is not an image
    /// is named.
    #[test]
    fn a_scan_keeps_every_page_in_order() {
        let pages = [(png(7, 5), "image/png"), (png(9, 5), "image/png"), (png(8, 5), "image/png")];
        let pdf = scan("Receipt", &pages).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert_eq!(text.matches("/Type/Page").count() - text.matches("/Type/Pages").count(), 3);
        let at = |w: u32| text.find(&format!("/Width {w}")).unwrap_or_else(|| panic!("no image {w} wide"));
        assert!(at(7) < at(9) && at(9) < at(8), "the pages in the order photographed");
        let broken = [(png(7, 5), "image/png"), (b"not an image".to_vec(), "image/jpeg")];
        assert_eq!(scan("Receipt", &broken), Err(1));
    }

    /// The probe's slots are the process's: one test at a time takes them.
    static SLOTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Two probes at once: a third request waits for a slot without a thread, and after `PROBE_WAIT` gets `busy`.
    #[tokio::test(start_paused = true)]
    async fn probe_slots_wait_then_answer_busy() {
        let _turn = SLOTS.lock().await;
        let (a, b) = (ProbeSlot::take().await.unwrap(), ProbeSlot::take().await.unwrap());
        let started = tokio::time::Instant::now();
        let busy = ProbeSlot::take().await.err().expect("no third slot");
        assert!(matches!(busy, crate::error::AppError::Api { code: "busy", .. }), "{busy:?}");
        assert_eq!(started.elapsed(), PROBE_WAIT);
        // A bundle of images and our own PDFs probes nothing: it does not wait for a slot.
        let (image, own) = (
            Attachment::Image { name: "a.png".into(), mime: "image/png".into(), bytes: vec![] },
            Attachment::Own { name: "a.pdf".into(), bytes: vec![] },
        );
        let started = tokio::time::Instant::now();
        assert!(ProbeSlot::for_bundle(&[image, own]).await.unwrap().is_none());
        assert_eq!(started.elapsed(), std::time::Duration::ZERO);
        let outside = Attachment::Pdf { name: "a.pdf".into(), bytes: vec![] };
        assert!(ProbeSlot::for_bundle(&[outside]).await.is_err(), "an outside PDF needs a slot");
        let waiting = tokio::spawn(ProbeSlot::take());
        tokio::time::sleep(PROBE_WAIT / 2).await;
        drop(a);
        assert!(waiting.await.unwrap().is_ok(), "a freed slot goes to the one waiting");
        drop(b);
    }

    /// Our own PDFs (the invoices of a justification) go in without the probe; an outside one never goes in
    /// without it (here the probe cannot run: no such program).
    #[tokio::test]
    async fn own_pdfs_skip_the_probe() {
        set_probe_program("/nonexistent/fiscenvo");
        let _turn = SLOTS.lock().await;
        let slot = ProbeSlot::take().await.unwrap();
        let rows: Vec<Vec<String>> = (0..150).map(|i| vec![format!("Row {i}"), i.to_string()]).collect();
        let ours = table("Schedule", &[], &["Item".into(), "Amount".into()], &rows).unwrap();
        let cover = Cover { title: "Bundle".into(), letter_en: "x".into(), letter_ar: "x".into(), enclosures: vec![] };
        let pages = |b: &[u8]| {
            let t = String::from_utf8_lossy(b);
            t.matches("/Type/Page").count() - t.matches("/Type/Pages").count()
        };
        let n = pages(&ours);
        assert!(n > 1 && embeddable(&ours));
        let own = bundle(&cover, &[Attachment::Own { name: "a.pdf".into(), bytes: ours.clone() }], None).unwrap();
        assert_eq!(pages(&own), 1 + n, "embedded");
        let outside = bundle(&cover, &[Attachment::Pdf { name: "a.pdf".into(), bytes: ours }], Some(&slot)).unwrap();
        assert_eq!(pages(&outside), 2, "a note instead");
    }

    #[test]
    fn ascii_filters_decode_as_the_reader_does() {
        assert_eq!(ascii85(b"9jqo^ z\n%K~>rest"), Some((b"Man \0\0\0\0\x0e".to_vec(), 11)));
        assert_eq!(ascii85(b"!!!!!~>"), Some((vec![0; 4], 6)));
        for bad in [b"9jqo^ v~>".as_slice(), b"9~>", b"s8W-\"~>", b"9jqo^"] {
            assert_eq!(ascii85(bad), None, "{}", String::from_utf8_lossy(bad));
        }
        assert_eq!(ascii_hex(b"48 65\n6c6C6f7>>"), Some((b"Hellop".to_vec(), 14)));
        assert_eq!(ascii_hex(b"4865\nendstream"), Some((b"He".to_vec(), 6)), "no `>`");
        assert_eq!(ascii_hex(b"4g>"), None);
        assert_eq!(ascii_hex(b"48"), None, "no end");
    }

    /// The text of a PDF's compressed streams (fonts, ToUnicode maps, page content), for what a reader extracts.
    fn inflated(pdf: &[u8]) -> String {
        use std::io::Read;
        let mut out = String::new();
        let mut at = 0;
        while let Some(i) = pdf[at..].windows(6).position(|w| w == b"stream") {
            let start = at + i + 6;
            let start = start + if pdf[start..].starts_with(b"\r\n") { 2 } else { 1 };
            let Some(len) = pdf[start..].windows(9).position(|w| w == b"endstream") else { break };
            let mut text = Vec::new();
            if flate2::read::ZlibDecoder::new(&pdf[start..start + len]).read_to_end(&mut text).is_ok() {
                out.push_str(&String::from_utf8_lossy(&text));
            }
            at = start + len + 9;
        }
        out
    }

    #[test]
    fn the_dirham_sign_replaces_aed_and_is_embedded_with_its_own_glyph() {
        let lines = vec![Line {
            description: "Consulting".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: Decimal::from(1234),
            tax_category: "S".into(),
            ..Default::default()
        }];
        let doc = |sign: bool| Doc {
            kind: "quote".into(),
            draft: false,
            number: "QT-00001".into(),
            type_code: None,
            totals: crate::calc::compute(&lines, &[], Decimal::ONE),
            input: InvoiceInput {
                issue_date: "2027-01-15".into(),
                currency: "AED".into(),
                lines: lines.clone(),
                ..Default::default()
            },
            seller: CompanyProfile { legal_name: "Falcon".into(), dirham_sign: sign, ..Default::default() },
            buyer: None,
            pay_url: None,
            uuid: None,
            simplified: false,
            principal: None,
            fields: Vec::new(),
            proforma: false,
        };
        assert_eq!(currency_mark(&doc(true).seller, "AED"), "\u{20C3}");
        assert_eq!(currency_mark(&doc(true).seller, "USD"), "USD", "other currencies keep their code");
        let on = inflated(&render(&doc(true)).unwrap());
        // The glyph's font is embedded and maps back to U+20C3 (ToUnicode), so text extraction reads the sign.
        assert!(on.to_ascii_uppercase().contains("20C3"), "a ToUnicode entry for the sign");
        let off = render(&doc(false)).unwrap();
        assert!(!inflated(&off).to_ascii_uppercase().contains("20C3"), "off: no sign and no extra font");
        assert_eq!(off, render(&doc(false)).unwrap(), "off: the same bytes every time");
        // The shaper draws the sign from its own font, the rest from the main one.
        let runs = Shaper::new().runs("Total \u{20C3} 1,296.70", false);
        let fonts: Vec<usize> = runs.iter().map(|r| r.3).collect();
        assert_eq!((fonts, runs[1].0.as_str()), (vec![0, 2, 0], "\u{20C3}"));
    }

    #[test]
    fn a_tall_invoice_line_keeps_every_serial_on_the_page() {
        let serials: Vec<_> = (0..180).map(|n| format!("S{n:03}")).collect();
        let lines = vec![Line {
            description: serials.join("\n"),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: Decimal::from(1234),
            tax_category: "S".into(),
            ..Default::default()
        }];
        let doc = Doc {
            kind: "invoice".into(),
            draft: false,
            number: "INV-001".into(),
            type_code: Some("380".into()),
            totals: crate::calc::compute(&lines, &[], Decimal::ONE),
            input: InvoiceInput {
                issue_date: "2026-01-15".into(),
                currency: "AED".into(),
                lines,
                ..Default::default()
            },
            seller: CompanyProfile::default(),
            buyer: None,
            pay_url: None,
            uuid: None,
            simplified: false,
            principal: None,
            fields: Vec::new(),
            proforma: false,
        };
        let (layout, _) = invoice_layout(&doc);
        let mut printed = Vec::new();
        let mut quantities = 0;
        for page in &layout.pages {
            let mut columns = false;
            for op in page {
                if let Op::Text { text, y, .. } = op {
                    columns |= text == "Description";
                    if text.starts_with('S') && text.len() == 4 && text[1..].parse::<u32>().is_ok() {
                        assert!(columns && (M..BOTTOM).contains(y), "{text} at {y}");
                        printed.push(text.clone());
                    }
                    if text == &format!("1 {}", unit("C62")) {
                        quantities += 1;
                    }
                }
            }
        }
        assert_eq!(printed, serials);
        assert_eq!(quantities, 1);
    }

    /// The last credit note of a sale of two at 10.50 takes the 0.52 left of its VAT: the line keeps its 0.53, and the
    /// difference is printed.
    #[test]
    fn a_credit_note_prints_its_vat_rounding() {
        let lines = vec![Line {
            description: "Lamp".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: Decimal::new(1050, 2),
            tax_category: "S".into(),
            ..Default::default()
        }];
        let input = InvoiceInput { kind: "credit_note".into(), currency: "AED".into(), lines, ..Default::default() };
        let doc = crate::invoices::InvoiceDoc { credited_vat: Some(Decimal::new(52, 2)), input, ..Default::default() };
        let print = Doc {
            kind: "credit_note".into(),
            draft: false,
            number: "CN-002".into(),
            type_code: Some("381".into()),
            totals: doc.totals(),
            input: doc.input,
            seller: CompanyProfile::default(),
            buyer: None,
            pay_url: None,
            uuid: None,
            simplified: false,
            principal: None,
            fields: Vec::new(),
            proforma: false,
        };
        let (layout, _) = invoice_layout(&print);
        let text: Vec<&str> = layout
            .pages
            .iter()
            .flatten()
            .filter_map(|op| match op {
                Op::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let count = |s: &str| text.iter().filter(|t| **t == s).count();
        assert!(text.iter().any(|t| t.contains("VAT rounding difference")), "{text:?}");
        // 0.53 on the line and in the category, −0.01, then VAT 0.52 and a total of 11.02.
        assert_eq!((count("0.53"), count("-0.01"), count("0.52")), (2, 1, 1), "{text:?}");
        assert!(text.iter().any(|t| t.ends_with("11.02")), "{text:?}");
    }

    #[test]
    fn long_invoice_with_arabic_buyer_spans_pages() {
        let lines: Vec<Line> = (0..60)
            .map(|n| Line {
                description: format!(
                    "Consulting services, phase {n}, including travel and a long explanation that wraps"
                ),
                quantity: Decimal::from(n + 1),
                unit_code: "HUR".into(),
                unit_price: Decimal::new(125_050, 2),
                tax_category: "S".into(),
                ..Default::default()
            })
            .collect();
        let totals = crate::calc::compute(&lines, &[], Decimal::ONE);
        let doc = Doc {
            kind: "invoice".into(),
            draft: false,
            number: "INV-2026-0001".into(),
            type_code: Some("388".into()),
            input: InvoiceInput {
                issue_date: "2026-12-10".into(),
                due_date: Some("2027-01-09".into()),
                currency: "USD".into(),
                exchange_rate: Some(Decimal::new(36725, 4)),
                notes: Some("Thank you for your business.\nPlease quote the invoice number.".into()),
                lines,
                ..Default::default()
            },
            seller: CompanyProfile {
                legal_name: "Falcon Trading LLC".into(),
                legal_name_ar: Some("فالكون للتجارة ذ.م.م".into()),
                trn: Some("100123456700003".into()),
                address: Address {
                    street: "Sheikh Zayed Road".into(),
                    city: "Dubai".into(),
                    emirate: Some("DXB".into()),
                    country: "AE".into(),
                    ..Default::default()
                },
                bank: Some(crate::company::Bank {
                    bank_name: Some("Gulf Trust Bank".into()),
                    iban: Some("AE070331234567890123456".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            buyer: Some(Customer {
                id: Uuid::nil(),
                data: CustomerData { name: "شركة النور للتجارة 12".into(), ..Default::default() },
                created_at: String::new(),
                updated_at: String::new(),
            }),
            totals,
            pay_url: Some("https://checkout.stripe.com/c/pay/cs_test_a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6q7r8s9t0".into()),
            uuid: Some(Uuid::nil()),
            simplified: false,
            principal: None,
            fields: vec![crate::invoices::Attribute {
                name: "Project".into(),
                name_ar: Some("المشروع".into()),
                value: "Villa 12".into(),
            }],
            proforma: false,
        };
        assert_eq!(title(&doc).0, "Tax Invoice");
        // A quote or order printed as a proforma is never a tax invoice (B157).
        for kind in ["quote", "sales_order"] {
            let pf = Doc { kind: kind.into(), proforma: true, ..doc.clone() };
            assert_eq!(title(&pf), ("Proforma Invoice", "الفاتورة الأولية"));
        }
        assert_eq!(title(&Doc { proforma: true, ..doc.clone() }).0, "Tax Invoice", "an invoice is never a proforma");
        assert_eq!(title(&Doc { simplified: true, ..doc.clone() }).0, "Simplified Tax Invoice");
        assert_eq!(title(&Doc { simplified: true, type_code: Some("480".into()), ..doc.clone() }).0, "Invoice");
        let credit =
            |code: &str| title(&Doc { kind: "credit_note".into(), type_code: Some(code.into()), ..doc.clone() });
        assert_eq!(
            (credit("381"), credit("81")),
            (("Tax Credit Note", "إشعار دائن ضريبي"), ("Credit Note", "إشعار دائن"))
        );
        // Reprints include the previous adjusted value, even on a long multi-page credit.
        let mut printed = Doc { kind: "credit_note".into(), type_code: Some("381".into()), ..doc.clone() };
        printed.input.kind = "credit_note".into();
        printed.input.credit_note =
            Some(crate::invoices::CreditNoteRef { original_number: Some("INV-1".into()), ..Default::default() });
        let old = render(&printed).unwrap();
        printed.input.credit_note.as_mut().unwrap().values.push(crate::invoices::CreditValue {
            before_aed: Decimal::from(800),
            corrected_aed: Decimal::from(700),
            vat_aed: Decimal::from(5),
        });
        assert!(render(&printed).unwrap() != old);
        let mut debit = doc.clone();
        debit.input.debit_note = Some(crate::invoices::CreditNoteRef::default());
        assert_eq!(title(&debit).0, "Tax Invoice · Debit Note");
        assert_eq!(title(&Doc { simplified: true, ..debit.clone() }).0, "Simplified Tax Invoice · Debit Note");
        assert_eq!(title(&Doc { type_code: Some("480".into()), ..debit.clone() }).0, "Debit Note");
        let mut advance = doc.clone();
        advance.input.deposit = true;
        assert_eq!(title(&advance).0, "Tax Invoice · Advance Payment");
        let mut outside = Doc { type_code: None, draft: true, ..advance.clone() };
        for l in &mut outside.input.lines {
            l.tax_category = "O".into();
        }
        assert_eq!(title(&outside).0, "Invoice · Advance Payment");
        outside.input.deposit = false;
        outside.kind = "credit_note".into();
        assert_eq!(title(&outside).0, "Credit Note");
        assert_eq!(title(&Doc { type_code: Some("480".into()), ..advance }).0, "Invoice · Advance Payment");
        // Executive Regulation Art. 59(9)(d).
        assert_eq!(title(&Doc { kind: "self_billed".into(), ..doc.clone() }).0, "Tax Invoice raised by buyer");
        let mut sbc = Doc { kind: "self_billed".into(), ..doc.clone() };
        sbc.input.credit_note = Some(crate::invoices::CreditNoteRef::default());
        assert_eq!(title(&sbc).0, "Tax Credit Note created by buyer");
        // A margin-scheme invoice by a disclosed agent renders with its statements.
        let mut margin = doc.clone();
        for l in &mut margin.input.lines {
            (l.tax_category, l.purchase_price) = ("N".into(), Some(Decimal::from(100)));
        }
        margin.totals = crate::calc::compute(&margin.input.lines, &[], Decimal::ONE);
        margin.principal = Some(Box::new(CustomerData {
            name: "Gulf Insurance".into(),
            trn: Some("100555666700003".into()),
            ..Default::default()
        }));
        let margin_pdf = render(&margin).unwrap();
        if let Ok(path) = std::env::var("PDF_SAMPLE_MARGIN") {
            std::fs::write(path, &margin_pdf).unwrap();
        }
        // The seller column never runs under the title.
        let sh = Shaper::new();
        for t in [
            crate::pint_ae::SELF_BILLED_TITLE,
            crate::pint_ae::SELF_BILLED_CREDIT_TITLE,
            ("Simplified Tax Invoice", "فاتورة ضريبية مبسطة"),
            ("Tax Credit Note", "إشعار دائن ضريبي"),
            ("Simplified Tax Invoice · Debit Note", "فاتورة ضريبية مبسطة · إشعار مدين"),
        ] {
            assert!(M + seller_width(&sh, t) < W - M - sh.width(t.0, 20.0, true), "{t:?}");
        }
        let pdf = render(&doc).unwrap();
        if let Ok(path) = std::env::var("PDF_SAMPLE") {
            std::fs::write(path, &pdf).unwrap(); // to look at the layout
        }
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(embeddable(&pdf) && !crate::recruit::pdf_active(&pdf), "our own PDF passes the checks of outside ones");
        let text = String::from_utf8_lossy(&pdf);
        let pages = text.matches("/Type/Page").count() - text.matches("/Type/Pages").count();
        assert!(pages > 1, "expected several pages, found {pages}");
    }

    #[test]
    fn report_tables_paginate_and_format_figures() {
        assert_eq!(
            (figure("1234567.5"), figure("-12"), figure("1.50"), figure("n/a")),
            ("1,234,567.50".into(), "-12".into(), "1.50".into(), "n/a".into())
        );
        let sh = Shaper::new();
        assert_eq!(fit(&sh, "short", 9.0, false, 200.0), "short");
        assert_eq!(fit(&sh, "", 9.0, false, -3.0), "", "an empty cell in a squeezed column stays empty");
        let cut = fit(&sh, &"Consulting services ".repeat(10), 9.0, false, 80.0);
        assert!(cut.ends_with('…') && sh.width(&cut, 9.0, false) <= 80.0, "{cut}");
        let sheet = |title: &str, n: usize| Sheet {
            title: title.into(),
            note: "1 Jan 2026 – 31 Mar 2026".into(),
            header: vec!["Customer".into(), "Invoices".into(), "Net (AED)".into()],
            numeric: vec![false, true, true],
            rows: (0..n).map(|i| vec![format!("شركة النور {i}"), i.to_string(), format!("{i}000.50")]).collect(),
            strong: vec![n.saturating_sub(1)],
        };
        let pdf = tables("Falcon Trading LLC", "Monthly pack", &[sheet("Sales by customer", 120), sheet("Empty", 0)])
            .unwrap();
        if let Ok(path) = std::env::var("PDF_TABLES_SAMPLE") {
            std::fs::write(path, &pdf).unwrap(); // to look at the layout
        }
        assert!(pdf.starts_with(b"%PDF-"));
        let text = String::from_utf8_lossy(&pdf);
        let pages = text.matches("/Type/Page").count() - text.matches("/Type/Pages").count();
        assert!(pages >= 4, "120 rows span pages and the second sheet starts its own: {pages}");
    }

    #[test]
    fn mixed_direction_text_keeps_digits_in_order() {
        let sh = Shaper::new();
        // An RTL paragraph with a number: three runs, the digits shaped left to right.
        let runs = sh.runs("شارع 12 دبي", false);
        assert!(runs.iter().any(|r| r.0.contains("12")), "{:?}", runs.iter().map(|r| &r.0).collect::<Vec<_>>());
        assert!(sh.width("Total", 10.0, true) > 0.0);
        assert_eq!(sh.wrap("a b c", 10.0, false, 1000.0), vec!["a b c"]);
        assert!(sh.wrap(&"x".repeat(200), 10.0, false, 100.0).len() > 1);
    }

    #[test]
    fn report_table_spans_pages_with_arabic_names() {
        let header: Vec<String> = ["Party", "Income", "Expenditure"].map(String::from).to_vec();
        let mut rows: Vec<Vec<String>> =
            (0..90).map(|i| vec![format!("شركة الصقر {i} LLC"), "1250.00".into(), String::new()]).collect();
        rows.push(vec!["Totals".into(), String::new(), String::new()]);
        let pdf = table("Transfer Pricing Disclosure", &["Tax Period 2026".into()], &header, &rows).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(pdf.starts_with(b"%PDF"));
        assert!(text.matches("/Type/Page").count() - text.matches("/Type/Pages").count() > 1);
        // The document metadata names the build that made it (docs/RELEASES.md).
        assert!(text.contains(&format!("/Creator({})", crate::version::product())), "creator in /Info");
    }

    /// The files of a Corporate Tax return (5 columns), of a Tax Group (14, seven-digit figures) and of the transfer pricing
    /// schedule (13), and Arabic rows: no two cells overlap, none leaves the page, no figure is broken over two lines.
    #[test]
    fn wide_and_wordy_tables_stay_readable() {
        use serde_json::json;
        let owned = |cells: &[&str]| cells.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let figures = json!({
            "accounting_schedule": {
                "comprehensive_income": [{ "key": "oci_not_reclassified", "amount": "1234567.89", "aed": "1234568" }],
                "financial_position": [{ "key": "total_equity_and_liabilities", "amount": "98765432.10", "aed": "98765432" }],
            },
            "inputs": { "audited": true, "auditor": "Falcon Audit and Assurance Services (Abu Dhabi) LLC" },
            "tax_summary": [
                { "line": 5, "key": "not_recycled", "amount": "0.00", "aed": "0" },
                { "line": 23, "key": "taxable_income", "amount": "-1016000.36", "aed": "-1016000" },
            ],
        });
        let (ct_header, ct_rows) = crate::ct_schedule::table(&figures);
        let group_header = owned(&[
            "Member",
            "Ownership %",
            "Accounting income",
            "Add-backs",
            "Exempt income and deductions",
            "Intercompany income removed",
            "Intercompany costs removed",
            "Participations, realisation basis and other adjustments",
            "Transfers taken in",
            "Contribution",
            "Pre-grouping losses used",
            "Attributable income",
            "Group (AED)",
            "EmaraTax (AED)",
        ]);
        let mut member = owned(&["Falcon Holding and Investments LLC (Parent)", "100"]);
        member.resize(14, "-11016000.36".into());
        let mut transfer = owned(&[
            "Transfer of goods from Falcon Holding LLC to Falcon Services LLC, invoice INV-2025-00017: 240000.00 taken in",
        ]);
        transfer.resize(14, String::new());
        let tp_header = owned(&[
            "Party",
            "Country",
            "Relationship",
            "Type",
            "Method",
            "Documents",
            "Income",
            "Expenditure",
            "Market income",
            "Market expenditure",
            "Upward adjustment",
            "Downward adjustment",
            "Disclosed",
        ]);
        let tp = owned(&[
            "شركة الصقر للخدمات والاستشارات LLC",
            "AE",
            "Related Party, common control",
            "services",
            "cup",
            "12",
            "1250000.00",
            "980000.50",
            "1300000.00",
            "900000.00",
            "80000.50",
            "0.00",
            "yes",
        ]);
        let arabic =
            owned(&["بيان ضريبة القيمة المضافة على المشتريات المستلمة من الموردين المسجلين", "الإمارات", "12.50"]);
        for (header, rows, landscape) in [
            (ct_header, ct_rows, false),
            (group_header, vec![member.clone(), transfer, Vec::new(), member], true),
            (tp_header, vec![tp; 60], true),
            (owned(&["البند", "الدولة", "المبلغ"]), vec![arabic; 60], false),
        ] {
            let (l, size) = table_layout("Falcon - الصقر", &["Tax Period 2026".into()], &header, &rows);
            assert_eq!(size.0 > size.1, landscape, "{header:?}");
            assert_no_overlap_on(&l, size);
            let texts = layout_texts(&l);
            for cell in rows.iter().flatten().filter(|c| c.parse::<Decimal>().is_ok()) {
                assert!(texts.contains(&cell.as_str()), "{cell} is whole");
            }
        }
        // A cell taller than a page goes on to the next one.
        let (l, size) = table_layout("Notes", &[], &owned(&["Item", "Note"]), &[owned(&["A", &"word ".repeat(3000)])]);
        assert!(l.pages.len() > 1);
        assert_no_overlap_on(&l, size);
        // Notes and titles longer than a page go on to the next one, and none runs into the footer.
        let invoices: Vec<String> = (1..=70).map(|n| format!("INV-{n:03}")).collect();
        let notes = [invoices.join("\n"), "Prepared for review".into()];
        let title = "Voluntary disclosure of the return ".repeat(80);
        for title in ["Disclosure", title.trim()] {
            let (l, size) = table_layout(title, &notes, &owned(&["Item", "Note"]), &[owned(&["A", "B"])]);
            assert!(l.pages.len() > 1);
            assert_no_overlap_on(&l, size);
            let texts = layout_texts(&l);
            for text in invoices.iter().map(String::as_str).chain(["Prepared for review", "Item", "B"]) {
                assert!(texts.contains(&text), "{text}");
            }
            for op in l.pages.iter().flatten() {
                if let Op::Text { y, size: 8.5 | 14.0, .. } = op {
                    assert!(*y <= size.1 - 60.0, "{y}");
                }
            }
        }
    }

    fn layout_texts(l: &Layout) -> Vec<&str> {
        l.pages
            .iter()
            .flatten()
            .filter_map(|op| match op {
                Op::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Verifies that no two text operations on the same baseline overlap horizontally and all stay inside A4 margins.
    fn assert_no_text_overlap(l: &Layout) {
        assert_no_overlap_on(l, (W, H));
    }

    fn assert_no_overlap_on(l: &Layout, (width, height): (f32, f32)) {
        for (p, page) in l.pages.iter().enumerate() {
            let mut spans: Vec<(f32, f32, f32, &str)> = Vec::new();
            for op in page {
                if let Op::Text { x, y, size, bold, text, .. } = op {
                    let w = l.sh.width(text, *size, *bold);
                    assert!(
                        *x >= M - 0.5 && *x + w <= width - M + 0.5,
                        "page {p}: text out of horizontal margins: {text:?} x={x} w={w} right={}",
                        *x + w
                    );
                    assert!(*y >= M && *y <= height - 20.0, "page {p}: text out of vertical margins: {text:?} y={y}");
                    spans.push((*x, *x + w, *y, text.as_str()));
                }
            }
            for i in 0..spans.len() {
                for j in (i + 1)..spans.len() {
                    let (x1, r1, y1, t1) = spans[i];
                    let (x2, r2, y2, t2) = spans[j];
                    if (y1 - y2).abs() < 4.0 {
                        assert!(
                            r1 <= x2 + 0.5 || r2 <= x1 + 0.5,
                            "page {p}: overlapping text at y={y1:.1}/{y2:.1}: {t1:?} [{x1:.1}..{r1:.1}] vs {t2:?} [{x2:.1}..{r2:.1}]"
                        );
                    }
                }
            }
        }
    }

    fn sample_address(street: &str, city: &str, emirate: Option<&str>, country: &str) -> Address {
        Address {
            street: street.into(),
            city: city.into(),
            emirate: emirate.map(Into::into),
            country: country.into(),
            ..Default::default()
        }
    }

    fn sample_doc(currency: &str, fx: Decimal, lines: Vec<Line>) -> Doc {
        let totals = crate::calc::compute(&lines, &[], fx);
        Doc {
            kind: "invoice".into(),
            draft: false,
            number: "INV-2026-0042".into(),
            type_code: Some("380".into()),
            input: InvoiceInput {
                issue_date: "2026-12-10".into(),
                due_date: Some("2027-01-09".into()),
                currency: currency.into(),
                exchange_rate: (currency != "AED").then_some(fx),
                delivery: Some(crate::invoices::Delivery {
                    party_name: Some("Warehouse East LLC".into()),
                    address: Some(sample_address("Jebel Ali Free Zone", "Dubai", Some("DXB"), "AE")),
                    ..Default::default()
                }),
                lines,
                ..Default::default()
            },
            seller: CompanyProfile {
                legal_name: "Falcon Trading LLC".into(),
                legal_name_ar: Some("فالكون للتجارة ذ.م.م".into()),
                trn: Some("100123456700003".into()),
                address: sample_address("Sheikh Zayed Road", "Dubai", Some("DXB"), "AE"),
                ..Default::default()
            },
            buyer: Some(Customer {
                id: Uuid::nil(),
                data: CustomerData {
                    name: "Oasis Retail LLC".into(),
                    legal_name_ar: Some("واحة التجزئة ذ.م.م".into()),
                    trn: Some("100765432100003".into()),
                    address: sample_address("Corniche Road", "Abu Dhabi", Some("AUH"), "AE"),
                    ..Default::default()
                },
                created_at: String::new(),
                updated_at: String::new(),
            }),
            totals,
            pay_url: None,
            uuid: Some(Uuid::nil()),
            simplified: false,
            principal: None,
            fields: Vec::new(),
            proforma: false,
        }
    }

    #[test]
    fn addresses_include_country_code_for_seller_buyer_and_delivery() {
        let ae = sample_address("Sheikh Zayed Road", "Dubai", Some("DXB"), "AE");
        assert_eq!(address(&ae), "Sheikh Zayed Road, Dubai, AE");
        let gb = sample_address("10 Downing Street", "London", None, "GB");
        assert_eq!(address(&gb), "10 Downing Street, London, GB");
        let empty = sample_address("Main St", "Dubai", None, "");
        assert_eq!(address(&empty), "Main St, Dubai");

        let doc = sample_doc(
            "AED",
            Decimal::ONE,
            vec![Line {
                description: "Advisory".into(),
                quantity: Decimal::ONE,
                unit_code: "E48".into(),
                unit_price: Decimal::from(1000),
                tax_category: "S".into(),
                ..Default::default()
            }],
        );
        let (layout, _) = invoice_layout(&doc);
        let texts = layout_texts(&layout);
        assert!(texts.iter().any(|t| t.contains("Sheikh Zayed Road, Dubai, AE")), "seller AE: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("Corniche Road, Abu Dhabi, AE")), "buyer AE: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("Jebel Ali Free Zone, Dubai, AE")), "deliver-to AE: {texts:?}");
        assert_no_text_overlap(&layout);
    }

    #[test]
    fn line_vat_and_total_in_aed_appear_for_aed_and_foreign_invoices() {
        // AED invoice with mixed VAT categories.
        let lines = vec![
            Line {
                description: "Cloud hosting".into(),
                quantity: Decimal::from(2),
                unit_code: "MON".into(),
                unit_price: Decimal::from(1000),
                discount_percent: Some(Decimal::from(10)),
                tax_category: "S".into(),
                ..Default::default()
            },
            Line {
                description: "Export software".into(),
                quantity: Decimal::ONE,
                unit_code: "E48".into(),
                unit_price: Decimal::from(500),
                tax_category: "Z".into(),
                ..Default::default()
            },
            Line {
                description: "Exempt finance".into(),
                quantity: Decimal::ONE,
                unit_code: "E48".into(),
                unit_price: Decimal::from(300),
                tax_category: "E".into(),
                ..Default::default()
            },
            Line {
                description: "Out of scope".into(),
                quantity: Decimal::ONE,
                unit_code: "C62".into(),
                unit_price: Decimal::from(200),
                tax_category: "O".into(),
                ..Default::default()
            },
            Line {
                description: "Copper scrap".into(),
                quantity: Decimal::ONE,
                unit_code: "TNE".into(),
                unit_price: Decimal::from(1000),
                tax_category: "AE".into(),
                ..Default::default()
            },
        ];
        let aed_doc = sample_doc("AED", Decimal::ONE, lines.clone());
        let (aed_layout, _) = invoice_layout(&aed_doc);
        let texts = layout_texts(&aed_layout);
        for expected in [
            "380",
            "AED",
            "Net (AED)",
            "VAT (AED)",
            "Total (AED)",
            "1,800.00",
            "90.00",
            "1,890.00",
            "5% (S)",
            "0% (Z)",
            "Exempt (E)",
            "Out of scope (O)",
            "5% RC (AE)",
            "Standard 5% (S) · 1,800.00",
            "Reverse charge 5% (AE) · 1,000.00",
        ] {
            assert!(texts.contains(&expected), "AED layout missing {expected:?} in {texts:?}");
        }
        assert_no_text_overlap(&aed_layout);

        // Foreign-currency USD invoice (fx = 3.6725):
        // Line 1: net = 1,800.00 USD, net_aed = 6,610.50, tax_aed = 330.53 (BTAE-08), total_aed = 6,941.03 (BTAE-10).
        let usd_doc = sample_doc("USD", Decimal::new(36725, 4), lines);
        let (usd_layout, _) = invoice_layout(&usd_doc);
        let usd_texts = layout_texts(&usd_layout);
        for expected in [
            "USD",
            "Net (USD)",
            "VAT (AED)",
            "Total (AED)",
            "1,800.00",
            "330.53",
            "6,941.03",
            "1,836.25",
            "1 USD = 3.6725 AED",
        ] {
            assert!(usd_texts.contains(&expected), "USD layout missing {expected:?} in {usd_texts:?}");
        }
        assert_no_text_overlap(&usd_layout);
        assert!(render(&usd_doc).unwrap().starts_with(b"%PDF-"));
    }

    #[test]
    fn margin_scheme_hides_vat_amounts_and_delivery_note_hides_prices() {
        // Executive Regulation Art. 29(7): profit margin scheme never shows any VAT amount.
        let margin_lines = vec![Line {
            description: "Used vehicle".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: Decimal::from(10000),
            purchase_price: Some(Decimal::from(5000)),
            tax_category: crate::calc::MARGIN.into(),
            ..Default::default()
        }];
        let margin_doc = sample_doc("AED", Decimal::ONE, margin_lines);
        let (margin_layout, _) = invoice_layout(&margin_doc);
        let m_texts = layout_texts(&margin_layout);
        assert!(m_texts.contains(&"Margin"));
        assert!(m_texts.contains(&"Amount (AED)"));
        assert!(!m_texts.contains(&"VAT (AED)"), "margin scheme must not show VAT (AED) column");
        assert!(!m_texts.contains(&"Total (AED)"), "margin scheme must not show Total (AED) column");
        assert!(!m_texts.contains(&"238.10"), "margin VAT must never be printed");
        assert!(!m_texts.iter().any(|t| t.contains("Total excl. VAT")), "margin scheme hides net total");
        assert_no_text_overlap(&margin_layout);

        // Delivery note: no prices, no currency, no VAT or totals.
        let mut dn_doc = sample_doc(
            "AED",
            Decimal::ONE,
            vec![Line {
                description: "Office desks".into(),
                quantity: Decimal::from(12),
                unit_code: "H87".into(),
                unit_price: Decimal::from(750),
                tax_category: "S".into(),
                ..Default::default()
            }],
        );
        dn_doc.kind = "delivery_note".into();
        dn_doc.type_code = None;
        let (dn_layout, _) = invoice_layout(&dn_doc);
        let dn_texts = layout_texts(&dn_layout);
        assert!(dn_texts.contains(&"12 piece"));
        for forbidden in ["Unit price", "VAT (AED)", "Total (AED)", "750.00", "9,000.00", "450.00", "9,450.00"] {
            assert!(!dn_texts.contains(&forbidden), "delivery note must not print {forbidden:?}");
        }
        assert_no_text_overlap(&dn_layout);
    }

    #[test]
    fn large_figures_long_units_and_arabic_text_render_without_overlap() {
        let lines = vec![
            Line {
                description: "خدمات استشارية شاملة للمشروع رقم 2026 مع توريد وتركيب المعدات".into(),
                quantity: Decimal::from(1500),
                unit_code: "LS".into(),
                unit_price: Decimal::new(82_304_526, 2),
                discount_percent: Some(Decimal::new(125, 1)),
                tax_category: "S".into(),
                hs_code: Some("84713000".into()),
                ..Default::default()
            },
            Line {
                description: "Enterprise platform licence and annual maintenance package".into(),
                quantity: Decimal::from(10000),
                unit_code: "E48".into(),
                unit_price: Decimal::new(123_456_789, 2),
                tax_category: "AE".into(),
                ..Default::default()
            },
            Line {
                description: "Out-of-scope international consultancy".into(),
                quantity: Decimal::new(1255, 2),
                unit_code: "HUR".into(),
                unit_price: Decimal::new(123_456, 2),
                tax_category: "O".into(),
                ..Default::default()
            },
            Line {
                description: "Sovereign infrastructure milestone".into(),
                quantity: Decimal::from(100_000),
                unit_code: "C62".into(),
                unit_price: Decimal::new(100_000_000_000, 2),
                tax_category: "S".into(),
                ..Default::default()
            },
        ];
        let doc = sample_doc("USD", Decimal::new(36725, 4), lines);
        let (layout, _) = invoice_layout(&doc);
        assert_no_text_overlap(&layout);
        let pdf = render(&doc).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }
}
