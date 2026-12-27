//! The Umm al-Qura calendar (the Hijri calendar Saudi Arabia publishes, as the ICU library ships it) for 1440–1500 AH:
//! the expected Gregorian dates of the Islamic public holidays. The UAE announces each after the moon sighting, so
//! they stay suggestions an admin confirms (`attendance::holidays`).
use time::{Date, Duration, Month};

const FIRST: i32 = 1440;

/// Per Hijri year from 1440: the Gregorian date of 1 Muharram, and its months of 30 days (bit 0 = Muharram).
const YEARS: [(i32, u8, u8, u16); 61] = [
    (2018, 9, 11, 0b001010111010),
    (2019, 8, 31, 0b010110110101),
    (2020, 8, 20, 0b010110101010),
    (2021, 8, 9, 0b110101010101),
    (2022, 7, 30, 0b101010011010),
    (2023, 7, 19, 0b100100101110),
    (2024, 7, 7, 0b001001101110),
    (2025, 6, 26, 0b010101011101),
    (2026, 6, 16, 0b101011011010),
    (2027, 6, 6, 0b011011010100),
    (2028, 5, 25, 0b011010100101),
    (2029, 5, 14, 0b101100100111),
    (2030, 5, 4, 0b101001001101),
    (2031, 4, 23, 0b010010101101),
    (2032, 4, 11, 0b010101101101),
    (2033, 4, 1, 0b101101011010),
    (2034, 3, 22, 0b011101010100),
    (2035, 3, 11, 0b111101001001),
    (2036, 2, 29, 0b111010010010),
    (2037, 2, 17, 0b110100100110),
    (2038, 2, 6, 0b101001010110),
    (2039, 1, 26, 0b001101010110),
    (2040, 1, 15, 0b011010110101),
    (2041, 1, 4, 0b101110101010),
    (2041, 12, 25, 0b101110010010),
    (2042, 12, 14, 0b101100100101),
    (2043, 12, 3, 0b011010001011),
    (2044, 11, 21, 0b101010011011),
    (2045, 11, 11, 0b010101011010),
    (2046, 10, 31, 0b101011011010),
    (2047, 10, 21, 0b010110110100),
    (2048, 10, 9, 0b110110101001),
    (2049, 9, 29, 0b101101010010),
    (2050, 9, 18, 0b101010011010),
    (2051, 9, 7, 0b010100110110),
    (2052, 8, 26, 0b001001110110),
    (2053, 8, 15, 0b010101110101),
    (2054, 8, 5, 0b101011110010),
    (2055, 7, 26, 0b011011010100),
    (2056, 7, 14, 0b011010101001),
    (2057, 7, 3, 0b010101010101),
    (2058, 6, 22, 0b001010101101),
    (2059, 6, 11, 0b010010111101),
    (2060, 5, 31, 0b100110111010),
    (2061, 5, 21, 0b010101110100),
    (2062, 5, 10, 0b101101101001),
    (2063, 4, 30, 0b101101010010),
    (2064, 4, 18, 0b101010010101),
    (2065, 4, 7, 0b010100101101),
    (2066, 3, 27, 0b101001011101),
    (2067, 3, 17, 0b010011011010),
    (2068, 3, 5, 0b101011011001),
    (2069, 2, 23, 0b011010110010),
    (2070, 2, 12, 0b111010010101),
    (2071, 2, 2, 0b111000101010),
    (2072, 1, 22, 0b110010010110),
    (2073, 1, 10, 0b100100101110),
    (2073, 12, 30, 0b101010101101),
    (2074, 12, 20, 0b010101101010),
    (2075, 12, 9, 0b110101100101),
    (2076, 11, 28, 0b110101001010),
];

/// The Hijri years the table holds.
pub fn years() -> std::ops::Range<i32> {
    FIRST..FIRST + YEARS.len() as i32
}

/// The Gregorian date of `day` of Hijri `month` (1–12) of `year`; `None` outside the table.
pub fn to_gregorian(year: i32, month: u8, day: u8) -> Option<Date> {
    let &(y, m, d, mask) = YEARS.get(usize::try_from(year - FIRST).ok()?)?;
    let first = Date::from_calendar_date(y, Month::try_from(m).ok()?, d).ok()?;
    let before: i64 = (0..month.checked_sub(1)?).map(|i| 29 + i64::from(mask >> i & 1)).sum();
    Some(first + Duration::days(before + i64::from(day) - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn months_follow_the_umm_al_qura_calendar() {
        // Every year starts where the one before ends: twelve months of 29 or 30 days, 354 or 355 days in all.
        for y in years().skip(1) {
            let days = (to_gregorian(y, 1, 1).unwrap() - to_gregorian(y - 1, 1, 1).unwrap()).whole_days();
            assert!((354..=355).contains(&days), "{y}: {days}");
        }
        // 1 Ramadan 1447 (18 February 2026) and the dates the UAE announced for 1447 that matched it.
        assert_eq!(to_gregorian(1447, 9, 1), Some(date!(2026 - 02 - 18)));
        assert_eq!(to_gregorian(1447, 12, 9), Some(date!(2026 - 05 - 26)));
        assert_eq!(to_gregorian(1440, 1, 1), Some(date!(2018 - 09 - 11)));
        assert_eq!(to_gregorian(1439, 1, 1), None);
        assert_eq!(to_gregorian(1501, 1, 1), None);
    }

    #[test]
    fn public_holidays_are_suggested_for_any_year() {
        let of = |year: i32| -> Vec<(String, String, String, bool)> {
            crate::attendance::holidays(year)
                .iter()
                .map(|h| {
                    let s = |k: &str| h[k].as_str().unwrap().to_string();
                    (s("name"), s("from"), s("to"), h["moon"] == true)
                })
                .collect()
        };
        let row = |name: &str, from: &str, to: &str, moon: bool| (name.to_string(), from.into(), to.into(), moon);
        // 2027: the dates suggested before the table (1448 AH, as the press reported them).
        assert_eq!(
            of(2027),
            [
                row("New Year's Day", "2027-01-01", "2027-01-01", false),
                row("Ramadan", "2027-02-08", "2027-03-08", true),
                row("Eid Al Fitr", "2027-03-09", "2027-03-11", true),
                row("Arafah Day", "2027-05-15", "2027-05-15", true),
                row("Eid Al Adha", "2027-05-16", "2027-05-18", true),
                row("Hijri New Year", "2027-06-06", "2027-06-06", true),
                row("Prophet's Birthday", "2027-08-14", "2027-08-14", true),
                row("National Day", "2027-12-02", "2027-12-03", false),
            ]
        );
        // 2028 and 2030 (the Umm al-Qura dates): the six Islamic holidays, each to be confirmed after the moon
        // sighting; 2030 also sees the next Ramadan start.
        let islamic = |year: i32| of(year).into_iter().filter(|h| h.3).map(|h| (h.0, h.1, h.2)).collect::<Vec<_>>();
        let x = |name: &str, from: &str, to: &str| (name.to_string(), from.to_string(), to.to_string());
        assert_eq!(
            islamic(2028),
            [
                x("Ramadan", "2028-01-28", "2028-02-25"),
                x("Eid Al Fitr", "2028-02-26", "2028-02-28"),
                x("Arafah Day", "2028-05-04", "2028-05-04"),
                x("Eid Al Adha", "2028-05-05", "2028-05-07"),
                x("Hijri New Year", "2028-05-25", "2028-05-25"),
                x("Prophet's Birthday", "2028-08-03", "2028-08-03"),
            ]
        );
        assert_eq!(
            islamic(2030),
            [
                x("Ramadan", "2030-01-05", "2030-02-03"),
                // Ramadan has 30 days: the 30th is a holiday too (Cabinet Resolution 27/2024 Art. 1).
                x("Eid Al Fitr", "2030-02-03", "2030-02-06"),
                x("Arafah Day", "2030-04-12", "2030-04-12"),
                x("Eid Al Adha", "2030-04-13", "2030-04-15"),
                x("Hijri New Year", "2030-05-04", "2030-05-04"),
                x("Prophet's Birthday", "2030-07-13", "2030-07-13"),
                x("Ramadan", "2030-12-26", "2031-01-23"),
            ]
        );
        // Beyond the table: the fixed holidays only.
        assert_eq!(of(2090).len(), 2);
    }
}
