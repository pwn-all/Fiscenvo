//! Amounts in words for printed documents (B086): tax invoices, credit and debit notes, quotes and orders when the
//! company asks for it (`CompanyProfile::amount_in_words`), and always on receipt and payment vouchers and cheques.
//! English uses the international scale (thousand, million, billion) with the British "and", closed by "Only"; Arabic
//! is tafqit framed «فقط ... لا غير», the counted noun agreeing with the number: one and two follow the noun («درهم
//! واحد», «درهمان»), three to ten take the noun's opposite gender and a genitive plural («ثلاثة دراهم»), eleven to
//! ninety-nine an accusative singular («أحد عشر درهماً»), a round hundred or more a genitive singular («مائة درهم»).
//! Thousands, millions and billions are counted nouns of their own (masculine), so «ثلاثة آلاف», «أحد عشر ألفاً».
//! A hundred, thousand or million and one or two joins the noun itself, not «واحد»/«اثنان» (one and two take no counted
//! noun): «مائة ودرهم», «ألف ودرهمان» (al-Radi, Sharh al-Kafiya, «وفي المعلوم: مئة ورجل، ألف ورجلان، مئة وثلاثة رجال»).
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

/// An Arabic counted noun: singular, dual, plural (after 3-10), accusative singular (after 11-99), and its gender.
struct Noun {
    sg: &'static str,
    dual: &'static str,
    pl: &'static str,
    acc: &'static str,
    feminine: bool,
}

const fn noun(sg: &'static str, dual: &'static str, pl: &'static str, acc: &'static str, feminine: bool) -> Noun {
    Noun { sg, dual, pl, acc, feminine }
}

/// A currency's units: English singular and plural of the main and the minor unit, the Arabic nouns, and how many
/// minor units make one (100, or 1000 for the Gulf dinars and the Omani rial).
struct Unit {
    en: (&'static str, &'static str),
    en_minor: (&'static str, &'static str),
    ar: Noun,
    ar_minor: Noun,
    minor: u32,
}

const FILS: Noun = noun("فلس", "فلسان", "فلوس", "فلساً", false);

fn unit(currency: &str) -> Option<Unit> {
    let u = |en, en_minor, ar, ar_minor, minor| Some(Unit { en, en_minor, ar, ar_minor, minor });
    match currency {
        "AED" => u(("Dirham", "Dirhams"), ("Fils", "Fils"), noun("درهم", "درهمان", "دراهم", "درهماً", false), FILS, 100),
        "USD" => u(
            ("US Dollar", "US Dollars"),
            ("Cent", "Cents"),
            noun("دولار أمريكي", "دولاران أمريكيان", "دولارات أمريكية", "دولاراً أمريكياً", false),
            noun("سنت", "سنتان", "سنتات", "سنتاً", false),
            100,
        ),
        "EUR" => u(
            ("Euro", "Euros"),
            ("Cent", "Cents"),
            noun("يورو", "يوروان", "يورو", "يورو", false),
            noun("سنت", "سنتان", "سنتات", "سنتاً", false),
            100,
        ),
        "GBP" => u(
            ("Pound Sterling", "Pounds Sterling"),
            ("Penny", "Pence"),
            noun("جنيه إسترليني", "جنيهان إسترلينيان", "جنيهات إسترلينية", "جنيهاً إسترلينياً", false),
            noun("بنس", "بنسان", "بنسات", "بنساً", false),
            100,
        ),
        "SAR" => u(
            ("Saudi Riyal", "Saudi Riyals"),
            ("Halala", "Halalas"),
            noun("ريال سعودي", "ريالان سعوديان", "ريالات سعودية", "ريالاً سعودياً", false),
            noun("هللة", "هللتان", "هللات", "هللة", true),
            100,
        ),
        "QAR" => u(
            ("Qatari Riyal", "Qatari Riyals"),
            ("Dirham", "Dirhams"),
            noun("ريال قطري", "ريالان قطريان", "ريالات قطرية", "ريالاً قطرياً", false),
            noun("درهم", "درهمان", "دراهم", "درهماً", false),
            100,
        ),
        "OMR" => u(
            ("Omani Rial", "Omani Rials"),
            ("Baisa", "Baisa"),
            noun("ريال عماني", "ريالان عمانيان", "ريالات عمانية", "ريالاً عمانياً", false),
            noun("بيسة", "بيستان", "بيسات", "بيسة", true),
            1000,
        ),
        "KWD" => u(
            ("Kuwaiti Dinar", "Kuwaiti Dinars"),
            ("Fils", "Fils"),
            noun("دينار كويتي", "ديناران كويتيان", "دنانير كويتية", "ديناراً كويتياً", false),
            FILS,
            1000,
        ),
        "BHD" => u(
            ("Bahraini Dinar", "Bahraini Dinars"),
            ("Fils", "Fils"),
            noun("دينار بحريني", "ديناران بحرينيان", "دنانير بحرينية", "ديناراً بحرينياً", false),
            FILS,
            1000,
        ),
        "INR" => u(
            ("Indian Rupee", "Indian Rupees"),
            ("Paisa", "Paise"),
            noun("روبية هندية", "روبيتان هنديتان", "روبيات هندية", "روبية هندية", true),
            noun("بيسة", "بيستان", "بيسات", "بيسة", true),
            100,
        ),
        _ => None,
    }
}

/// The amount in words, `(English, Arabic)`. The sign is ignored (a credit note's total is printed as it is). A
/// currency without a table entry keeps its code and prints its minor part as a fraction of 100.
pub fn amount_words(amount: Decimal, currency: &str) -> (String, String) {
    let amount = amount.abs();
    let unit = unit(currency);
    let minor_units = unit.as_ref().map_or(100, |u| u.minor);
    let mut major = amount.trunc().to_u128().unwrap_or(0);
    let mut minor = ((amount - amount.trunc()) * Decimal::from(minor_units)).round().to_u32().unwrap_or(0);
    if minor >= minor_units {
        (major, minor) = (major + 1, 0);
    }
    // Beyond the trillions (no document reaches them) the figures stand in for the words.
    if major >= 1_000_000_000_000_000 {
        return (format!("{amount} {currency}"), format!("{amount} {currency}"));
    }
    let Some(u) = unit else {
        let (en, ar) =
            (format!("{} {currency}", en_number(major)), format!("{} {currency}", ar_number(major, false, true)));
        return match minor {
            0 => (format!("{en} Only"), format!("فقط {ar} لا غير")),
            f => (format!("{en} {f:02}/100 Only"), format!("فقط {ar} و{f:02}/100 لا غير")),
        };
    };
    let en_part = |n: u128, (one, many): (&str, &str)| format!("{} {}", en_number(n), if n == 1 { one } else { many });
    let en = match (major, minor) {
        (0, 0) => format!("Zero {}", u.en.1),
        (m, 0) => en_part(m, u.en),
        (0, f) => en_part(f.into(), u.en_minor),
        (m, f) => format!("{} and {}", en_part(m, u.en), en_part(f.into(), u.en_minor)),
    };
    let ar = match (major, minor) {
        (0, 0) => format!("صفر {}", u.ar.sg),
        (m, 0) => ar_counted(m, &u.ar),
        (0, f) => ar_counted(f.into(), &u.ar_minor),
        (m, f) => format!("{} و{}", ar_counted(m, &u.ar), ar_counted(f.into(), &u.ar_minor)),
    };
    (format!("{en} Only"), format!("فقط {ar} لا غير"))
}

/// A document's `totals` JSON with its total in words (`words: {en, ar}`): the printed view shows what the PDF prints.
pub fn with_words(mut totals: serde_json::Value, currency: &str) -> serde_json::Value {
    if let Some(total) = totals["tax_inclusive"].as_str().and_then(|s| s.parse::<Decimal>().ok()) {
        let (en, ar) = amount_words(total, currency);
        totals["words"] = serde_json::json!({ "en": en, "ar": ar });
    }
    totals
}

// ---------------------------------------------------------------------------
// English
// ---------------------------------------------------------------------------

const EN_ONES: [&str; 20] = [
    "Zero",
    "One",
    "Two",
    "Three",
    "Four",
    "Five",
    "Six",
    "Seven",
    "Eight",
    "Nine",
    "Ten",
    "Eleven",
    "Twelve",
    "Thirteen",
    "Fourteen",
    "Fifteen",
    "Sixteen",
    "Seventeen",
    "Eighteen",
    "Nineteen",
];
const EN_TENS: [&str; 10] = ["", "", "Twenty", "Thirty", "Forty", "Fifty", "Sixty", "Seventy", "Eighty", "Ninety"];
const EN_SCALES: [&str; 5] = ["", "Thousand", "Million", "Billion", "Trillion"];

fn en_below_100(n: u32) -> String {
    match n {
        0..20 => EN_ONES[n as usize].to_string(),
        _ if n % 10 == 0 => EN_TENS[(n / 10) as usize].to_string(),
        _ => format!("{}-{}", EN_TENS[(n / 10) as usize], EN_ONES[(n % 10) as usize]),
    }
}

fn en_below_1000(n: u32) -> String {
    match (n / 100, n % 100) {
        (0, r) => en_below_100(r),
        (h, 0) => format!("{} Hundred", EN_ONES[h as usize]),
        (h, r) => format!("{} Hundred and {}", EN_ONES[h as usize], en_below_100(r)),
    }
}

/// `n` in words: groups of three digits with their scale; a last group below a hundred after higher ones takes "and"
/// (one thousand and five).
fn en_number(n: u128) -> String {
    let groups = groups(n);
    if groups.is_empty() {
        return EN_ONES[0].into();
    }
    let mut out: Vec<String> = Vec::new();
    for &(g, scale) in &groups {
        let words = en_below_1000(g);
        let words = if scale == 0 && g < 100 && groups.len() > 1 { format!("and {words}") } else { words };
        out.push(if scale == 0 { words } else { format!("{words} {}", EN_SCALES[scale]) });
    }
    out.join(" ")
}

/// The non-zero groups of three digits of `n`, highest first, with their scale (0 units, 1 thousands, …).
fn groups(n: u128) -> Vec<(u32, usize)> {
    let mut out = Vec::new();
    let (mut rest, mut scale) = (n, 0);
    while rest > 0 {
        if rest % 1000 != 0 {
            out.push(((rest % 1000) as u32, scale));
        }
        rest /= 1000;
        scale += 1;
    }
    out.reverse();
    out
}

// ---------------------------------------------------------------------------
// Arabic
// ---------------------------------------------------------------------------

/// Units counting a masculine noun (three to ten take the feminine form) and a feminine one.
const AR_ONES_M: [&str; 11] = ["", "واحد", "اثنان", "ثلاثة", "أربعة", "خمسة", "ستة", "سبعة", "ثمانية", "تسعة", "عشرة"];
const AR_ONES_F: [&str; 11] = ["", "واحدة", "اثنتان", "ثلاث", "أربع", "خمس", "ست", "سبع", "ثماني", "تسع", "عشر"];
const AR_TENS: [&str; 10] = ["", "", "عشرون", "ثلاثون", "أربعون", "خمسون", "ستون", "سبعون", "ثمانون", "تسعون"];
/// The hundreds; two hundred directly before the noun it counts is «مائتا» (in construct, `ar_below_1000`).
const AR_HUNDREDS: [&str; 10] =
    ["", "مائة", "مائتان", "ثلاثمائة", "أربعمائة", "خمسمائة", "ستمائة", "سبعمائة", "ثمانمائة", "تسعمائة"];
/// Thousand, million, billion, trillion: masculine counted nouns.
const AR_SCALES: [Noun; 4] = [
    noun("ألف", "ألفان", "آلاف", "ألفاً", false),
    noun("مليون", "مليونان", "ملايين", "مليوناً", false),
    noun("مليار", "ملياران", "مليارات", "ملياراً", false),
    noun("تريليون", "تريليونان", "تريليونات", "تريليوناً", false),
];

fn ar_below_100(n: u32, feminine: bool) -> String {
    let ones = if feminine { &AR_ONES_F } else { &AR_ONES_M };
    match n {
        0..=10 => ones[n as usize].to_string(),
        11 => (if feminine { "إحدى عشرة" } else { "أحد عشر" }).to_string(),
        12 => (if feminine { "اثنتا عشرة" } else { "اثنا عشر" }).to_string(),
        13..=19 => format!("{} {}", ones[(n - 10) as usize], if feminine { "عشرة" } else { "عشر" }),
        _ if n % 10 == 0 => AR_TENS[(n / 10) as usize].to_string(),
        _ => {
            let unit = match (n % 10, feminine) {
                (1, true) => "إحدى",
                (u, _) => ones[u as usize],
            };
            format!("{unit} و{}", AR_TENS[(n / 10) as usize])
        }
    }
}

/// 1-999 counting a noun of that gender; `construct`: the noun it counts follows directly, so a round two hundred is
/// «مائتا» («مائتا درهم», «مائتا ألف»), else «مائتان» («مائتان ودرهم»).
fn ar_below_1000(n: u32, feminine: bool, construct: bool) -> String {
    match (n / 100, n % 100) {
        (0, r) => ar_below_100(r, feminine),
        (2, 0) if construct => "مائتا".into(),
        (h, 0) => AR_HUNDREDS[h as usize].into(),
        (h, r) => format!("{} و{}", AR_HUNDREDS[h as usize], ar_below_100(r, feminine)),
    }
}

/// A group of thousands, millions… with its scale noun: one alone is the noun («ألف»), two its dual («ألفان», «ألفا»
/// when nothing follows before the currency), three to ten the plural, a round hundred the singular, a hundred and one
/// or two the noun joined («مائة ألف وألف»), eleven to ninety-nine the accusative («أحد عشر ألفاً»), which loses its
/// tanween before the currency.
fn ar_scaled(g: u32, s: &Noun, last: bool) -> String {
    let r = g % 100;
    match g {
        1 => s.sg.into(),
        2 if last => s.dual.trim_end_matches('ن').into(),
        2 => s.dual.into(),
        3..=10 => format!("{} {}", ar_below_100(g, s.feminine), s.pl),
        _ if g > 100 && (1..=2).contains(&r) => format!("{} و{}", ar_scaled(g - r, s, false), ar_scaled(r, s, last)),
        _ if r == 0 => format!("{} {}", ar_below_1000(g, s.feminine, true), s.sg),
        _ if (3..=10).contains(&r) => format!("{} {}", ar_below_1000(g, s.feminine, true), s.pl),
        _ => format!("{} {}", ar_below_1000(g, s.feminine, true), if last { s.sg } else { s.acc }),
    }
}

/// `n` in words, its units group counting a noun of that gender; `construct`: that noun follows directly.
fn ar_number(n: u128, feminine: bool, construct: bool) -> String {
    let groups = groups(n);
    if groups.is_empty() {
        return "صفر".into();
    }
    let lowest = groups.last().map_or(0, |g| g.1);
    groups
        .iter()
        .map(|&(g, scale)| match scale {
            0 => ar_below_1000(g, feminine, construct),
            s => ar_scaled(g, &AR_SCALES[(s - 1).min(3)], construct && s == lowest),
        })
        .collect::<Vec<_>>()
        .join(" و")
}

/// `n` units of `noun`: «درهم واحد», «درهمان», then the number and the noun in the form its last two digits ask for.
fn ar_counted(n: u128, noun: &Noun) -> String {
    let r = n % 100;
    match n {
        1 => format!("{} {}", noun.sg, if noun.feminine { "واحدة" } else { "واحد" }),
        2 => noun.dual.into(),
        // A hundred, thousand… and one or two: the noun itself is joined («مائة ودرهم», «ألف ودرهمان»).
        _ if n > 100 && (1..=2).contains(&r) => {
            format!("{} و{}", ar_number(n - r, noun.feminine, false), if r == 1 { noun.sg } else { noun.dual })
        }
        // After a round hundred, thousand or million the currency is that noun's genitive («ألف درهم»).
        _ if r == 0 => format!("{} {}", ar_number(n, noun.feminine, true), noun.sg),
        _ if (3..=10).contains(&r) => format!("{} {}", ar_number(n, noun.feminine, true), noun.pl),
        _ => format!("{} {}", ar_number(n, noun.feminine, true), noun.acc),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn w(s: &str, c: &str) -> (String, String) {
        amount_words(Decimal::from_str(s).unwrap(), c)
    }

    /// The amounts of the acceptance list in both languages (golden strings).
    #[test]
    fn dirhams_in_english_and_arabic() {
        let cases = [
            ("0.50", "Fifty Fils Only", "فقط خمسون فلساً لا غير"),
            ("1", "One Dirham Only", "فقط درهم واحد لا غير"),
            ("2", "Two Dirhams Only", "فقط درهمان لا غير"),
            ("3", "Three Dirhams Only", "فقط ثلاثة دراهم لا غير"),
            ("10", "Ten Dirhams Only", "فقط عشرة دراهم لا غير"),
            ("11", "Eleven Dirhams Only", "فقط أحد عشر درهماً لا غير"),
            ("100", "One Hundred Dirhams Only", "فقط مائة درهم لا غير"),
            ("101", "One Hundred and One Dirhams Only", "فقط مائة ودرهم لا غير"),
            ("1000", "One Thousand Dirhams Only", "فقط ألف درهم لا غير"),
            ("2000", "Two Thousand Dirhams Only", "فقط ألفا درهم لا غير"),
            ("11000", "Eleven Thousand Dirhams Only", "فقط أحد عشر ألف درهم لا غير"),
            ("1000000", "One Million Dirhams Only", "فقط مليون درهم لا غير"),
            (
                "1234567.89",
                "One Million Two Hundred and Thirty-Four Thousand Five Hundred and Sixty-Seven Dirhams and Eighty-Nine Fils Only",
                "فقط مليون ومائتان وأربعة وثلاثون ألفاً وخمسمائة وسبعة وستون درهماً وتسعة وثمانون فلساً لا غير",
            ),
        ];
        for (amount, en, ar) in cases {
            assert_eq!(w(amount, "AED"), (en.to_string(), ar.to_string()), "{amount}");
        }
    }

    /// Modern Standard Arabic amounts against the grammar of number and counted noun (العدد والمعدود): one and two
    /// follow the noun and agree with it; three to ten take the opposite gender and a genitive plural; eleven to
    /// ninety-nine a singular accusative; a hundred, thousand or million a singular genitive, their duals losing the
    /// nun before it («مائتا درهم», «ألفا درهم»); after a joined number the noun follows the last number named
    /// (M. al-Ghalayini, Jami' al-Durus al-Arabiyya, vol. 2, "al-'Adad"). A hundred or thousand and one or two joins
    /// the noun itself: «وفي المعلوم: مئة ورجل، ألف ورجلان، مئة وثلاثة رجال» (al-Radi, Sharh al-Kafiya, part 2 vol. 1
    /// pp. 565-566, ed. Yahya Bashir Misri; quoted in the Virtual Arabic Language Academy's resolution 29, 2018,
    /// almajma3.blogspot.com/2018/04/blog-post_20.html). Dirham and fils are masculine.
    #[test]
    fn arabic_amounts_follow_the_counted_noun_rules() {
        let cases = [
            ("1", "درهم واحد"),
            ("2", "درهمان"),
            ("3", "ثلاثة دراهم"),
            ("10", "عشرة دراهم"),
            ("11", "أحد عشر درهماً"),
            ("12", "اثنا عشر درهماً"),
            ("19", "تسعة عشر درهماً"),
            ("20", "عشرون درهماً"),
            ("21", "واحد وعشرون درهماً"),
            ("99", "تسعة وتسعون درهماً"),
            ("100", "مائة درهم"),
            ("101", "مائة ودرهم"),
            ("102", "مائة ودرهمان"),
            ("103", "مائة وثلاثة دراهم"),
            ("200", "مائتا درهم"),
            ("201", "مائتان ودرهم"),
            ("1000", "ألف درهم"),
            ("1001", "ألف ودرهم"),
            ("1002", "ألف ودرهمان"),
            ("2000", "ألفا درهم"),
            ("2001", "ألفان ودرهم"),
            ("3000", "ثلاثة آلاف درهم"),
            ("11000", "أحد عشر ألف درهم"),
            ("11001", "أحد عشر ألفاً ودرهم"),
            ("100000", "مائة ألف درهم"),
            ("101000", "مائة ألف وألف درهم"),
            ("1000000", "مليون درهم"),
            ("2000000", "مليونا درهم"),
            ("1000001", "مليون ودرهم"),
            ("2500000.75", "مليونان وخمسمائة ألف درهم وخمسة وسبعون فلساً"),
            ("0.01", "فلس واحد"),
            ("0.02", "فلسان"),
            ("0.03", "ثلاثة فلوس"),
            ("0.11", "أحد عشر فلساً"),
            ("5.10", "خمسة دراهم وعشرة فلوس"),
        ];
        for (amount, ar) in cases {
            assert_eq!(w(amount, "AED").1, format!("فقط {ar} لا غير"), "{amount}");
        }
        // Other nouns join the same way, a feminine one as it is: «مائة وبيسة», «مائة وريالان».
        assert_eq!(w("0.101", "OMR").1, "فقط مائة وبيسة لا غير");
        assert_eq!(w("102", "SAR").1, "فقط مائة وريالان سعوديان لا غير");
    }

    #[test]
    fn edges_from_a_fils_to_a_billion() {
        assert_eq!(w("0.01", "AED"), ("One Fils Only".into(), "فقط فلس واحد لا غير".into()));
        assert_eq!(w("0.02", "AED").1, "فقط فلسان لا غير");
        assert_eq!(w("0.03", "AED").1, "فقط ثلاثة فلوس لا غير");
        assert_eq!(w("0", "AED"), ("Zero Dirhams Only".into(), "فقط صفر درهم لا غير".into()));
        assert_eq!(w("-25", "AED"), w("25", "AED"), "the sign is not printed");
        assert_eq!(w("200", "AED").1, "فقط مائتا درهم لا غير");
        assert_eq!(w("250", "AED").1, "فقط مائتان وخمسون درهماً لا غير");
        assert_eq!(w("2500", "AED").1, "فقط ألفان وخمسمائة درهم لا غير");
        assert_eq!(w("3000", "AED").1, "فقط ثلاثة آلاف درهم لا غير");
        assert_eq!(w("103", "AED").1, "فقط مائة وثلاثة دراهم لا غير");
        assert_eq!(w("1005", "AED").0, "One Thousand and Five Dirhams Only");
        assert_eq!(w("1100", "AED").0, "One Thousand One Hundred Dirhams Only");
        assert_eq!(w("21", "AED").1, "فقط واحد وعشرون درهماً لا غير");
        assert_eq!(w("250000", "AED").1, "فقط مائتان وخمسون ألف درهم لا غير");
        assert_eq!(w("11500", "AED").1, "فقط أحد عشر ألفاً وخمسمائة درهم لا غير");
        assert_eq!(
            w("25000", "AED"),
            ("Twenty-Five Thousand Dirhams Only".into(), "فقط خمسة وعشرون ألف درهم لا غير".into())
        );
        assert_eq!(
            w("999999999.99", "AED"),
            (
                "Nine Hundred and Ninety-Nine Million Nine Hundred and Ninety-Nine Thousand Nine Hundred and Ninety-Nine \
                 Dirhams and Ninety-Nine Fils Only"
                    .into(),
                "فقط تسعمائة وتسعة وتسعون مليوناً وتسعمائة وتسعة وتسعون ألفاً وتسعمائة وتسعة وتسعون درهماً وتسعة وتسعون فلساً لا غير"
                    .into()
            )
        );
        assert_eq!(w("2000000", "AED").1, "فقط مليونا درهم لا غير");
        assert_eq!(w("1000000000", "AED").0, "One Billion Dirhams Only");
        // A third decimal rounds: 0.995 is a whole dirham.
        assert_eq!(w("0.995", "AED").0, "One Dirham Only");
    }

    #[test]
    fn other_currencies_use_their_own_units() {
        assert_eq!(w("1.01", "USD").0, "One US Dollar and One Cent Only");
        assert_eq!(w("12.50", "USD").0, "Twelve US Dollars and Fifty Cents Only");
        assert_eq!(w("12.50", "USD").1, "فقط اثنا عشر دولاراً أمريكياً وخمسون سنتاً لا غير");
        // A feminine minor unit: «إحدى عشرة هللة», «ثلاث هللات».
        assert_eq!(w("0.11", "SAR").1, "فقط إحدى عشرة هللة لا غير");
        assert_eq!(w("0.03", "SAR").1, "فقط ثلاث هللات لا غير");
        assert_eq!(w("0.01", "SAR").1, "فقط هللة واحدة لا غير");
        // Three-decimal currencies count a thousand minor units.
        assert_eq!(w("1.250", "KWD").0, "One Kuwaiti Dinar and Two Hundred and Fifty Fils Only");
        assert_eq!(w("5.5", "GBP").0, "Five Pounds Sterling and Fifty Pence Only");
        assert_eq!(w("105.5", "CHF").0, "One Hundred and Five CHF 50/100 Only");
    }
}
