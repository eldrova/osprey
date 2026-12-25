//! Numbers and sizes for people. The caller passes the system's separators, so the same code
//! runs on this Mac in tests and on Windows with `GetLocaleInfoEx` values.

use crate::language::Language;
use crate::strings::plural;
use crate::table::Key;

/// How the system writes numbers, from `LOCALE_SDECIMAL`, `LOCALE_STHOUSAND` and
/// `LOCALE_SGROUPING`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberStyle {
    decimal: String,
    group: String,
    /// Digits per group, from the right.
    sizes: Vec<usize>,
    /// Whether the last size repeats. If not, the digits left of it stay together.
    repeat: bool,
}

impl NumberStyle {
    /// `grouping` is the Windows form: `3;0` is 1,234,567, `3;2;0` is 12,34,567, `3` is
    /// 1234,567, and `0` or an empty text is no grouping.
    pub fn new(decimal: &str, group: &str, grouping: &str) -> NumberStyle {
        let mut sizes: Vec<usize> = grouping
            .split(';')
            .map_while(|part| part.parse().ok())
            .collect();
        let repeat = sizes.last() == Some(&0);
        if repeat {
            sizes.pop();
        }
        NumberStyle {
            decimal: decimal.to_owned(),
            group: group.to_owned(),
            sizes,
            repeat,
        }
    }
}

impl Default for NumberStyle {
    fn default() -> NumberStyle {
        NumberStyle::new(".", ",", "3;0")
    }
}

/// A whole number with the system's digit groups.
pub fn count(n: u64, style: &NumberStyle) -> String {
    let digits = n.to_string();
    let mut groups: Vec<&str> = Vec::new();
    let mut end = digits.len();
    let mut sizes = style.sizes.iter();
    let mut size = sizes.next().copied().unwrap_or(0);
    while size > 0 && end > size {
        groups.push(&digits[end - size..end]);
        end -= size;
        size = match sizes.next() {
            Some(next) => *next,
            None if style.repeat => size,
            None => 0,
        };
    }
    groups.push(&digits[..end]);
    groups.reverse();
    groups.join(&style.group)
}

/// A size as Explorer shows it: 1024 to a unit, three significant digits, cut rather than
/// rounded, so a file shows the same number in its properties and in the panel. The Mac app uses
/// Finder's rule instead, through Foundation.
pub fn size(bytes: u64, language: Language, style: &NumberStyle) -> String {
    const UNITS: [Key; 4] = [Key::SizeKb, Key::SizeMb, Key::SizeGb, Key::SizeTb];
    if bytes < 1024 {
        return plural(
            language,
            style,
            bytes,
            Key::SizeBytesOne,
            Key::SizeBytesOther,
        );
    }
    let mut unit = 0;
    let mut divisor = 1024u128;
    // At 1,000 of a unit Explorer moves on, so it never shows four digits.
    while unit + 1 < UNITS.len() && u128::from(bytes) >= 1000 * divisor {
        unit += 1;
        divisor *= 1024;
    }
    let hundredths = u128::from(bytes) * 100 / divisor;
    let whole = (hundredths / 100) as u64;
    let value = match whole {
        0..=9 => decimals(whole, (hundredths % 100) as u64, 2, style),
        10..=99 => decimals(whole, (hundredths % 100 / 10) as u64, 1, style),
        _ => count(whole, style),
    };
    UNITS[unit].filled(language, &[("value", &value)])
}

fn decimals(whole: u64, fraction: u64, digits: usize, style: &NumberStyle) -> String {
    format!("{}{}{fraction:0digits$}", count(whole, style), style.decimal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turkish() -> NumberStyle {
        NumberStyle::new(",", ".", "3;0")
    }

    #[test]
    fn groups_follow_the_style() {
        assert_eq!(count(1_234_567, &NumberStyle::default()), "1,234,567");
        assert_eq!(count(1_234_567, &turkish()), "1.234.567");
    }

    #[test]
    fn short_numbers_have_no_group() {
        assert_eq!(count(0, &turkish()), "0");
        assert_eq!(count(999, &turkish()), "999");
        assert_eq!(count(1000, &turkish()), "1.000");
    }

    #[test]
    fn the_grouping_forms_windows_documents() {
        let with = |grouping| NumberStyle::new(".", ",", grouping);
        assert_eq!(count(123_456_789, &with("3;2;0")), "12,34,56,789");
        assert_eq!(count(123_456_789, &with("3")), "123456,789");
        assert_eq!(count(123_456_789, &with("3;2")), "1234,56,789");
        assert_eq!(count(123_456_789, &with("0")), "123456789");
        assert_eq!(count(123_456_789, &with("0;0")), "123456789");
        assert_eq!(count(123_456_789, &with("")), "123456789");
    }

    #[test]
    fn a_separator_may_be_longer_than_a_character() {
        let style = NumberStyle::new(",", "\u{202f}", "3;0");
        assert_eq!(count(1_234_567, &style), "1\u{202f}234\u{202f}567");
    }

    #[test]
    fn the_largest_number_fits() {
        let text = count(u64::MAX, &NumberStyle::default());
        assert_eq!(text, "18,446,744,073,709,551,615");
    }

    #[test]
    fn bytes_have_their_own_words() {
        let english = NumberStyle::default();
        assert_eq!(size(0, Language::En, &english), "0 bytes");
        assert_eq!(size(1, Language::En, &english), "1 byte");
        assert_eq!(size(1023, Language::En, &english), "1,023 bytes");
        assert_eq!(size(512, Language::Tr, &turkish()), "512 bayt");
    }

    #[test]
    fn sizes_keep_three_digits_and_cut_the_rest() {
        let style = NumberStyle::default();
        assert_eq!(size(1024, Language::En, &style), "1.00 KB");
        assert_eq!(size(1535, Language::En, &style), "1.49 KB");
        assert_eq!(size(10 * 1024, Language::En, &style), "10.0 KB");
        assert_eq!(size(100 * 1024, Language::En, &style), "100 KB");
        assert_eq!(size(999 * 1024, Language::En, &style), "999 KB");
        assert_eq!(size(1_000 * 1024, Language::En, &style), "0.97 MB");
        assert_eq!(size(1 << 30, Language::En, &style), "1.00 GB");
        assert_eq!(size(1 << 40, Language::En, &style), "1.00 TB");
    }

    #[test]
    fn the_sketch_size_follows_the_locale() {
        let bytes = 25_794_560;
        assert_eq!(size(bytes, Language::Tr, &turkish()), "24,5 MB");
        assert_eq!(size(bytes, Language::En, &NumberStyle::default()), "24.5 MB");
        // English text with a Turkish region keeps the region's comma.
        assert_eq!(size(bytes, Language::En, &turkish()), "24,5 MB");
    }

    #[test]
    fn the_largest_unit_keeps_counting() {
        let text = size(u64::MAX, Language::En, &NumberStyle::default());
        assert_eq!(text, "16,777,215 TB");
    }
}
