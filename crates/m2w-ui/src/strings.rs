//! Text by key. `table.rs` is generated from `strings/*.json` by `scripts/gen-strings.py`.

use crate::format::{NumberStyle, count};
use crate::language::Language;
use crate::table::{EN, Key, NAMES, TR};

impl Key {
    /// The key as `strings/*.json` spells it.
    pub fn name(self) -> &'static str {
        NAMES[self as usize]
    }

    pub fn text(self, language: Language) -> &'static str {
        match language {
            Language::En => EN[self as usize],
            Language::Tr => TR[self as usize],
        }
    }

    /// The text with its placeholders filled.
    pub fn filled(self, language: Language, values: &[(&str, &str)]) -> String {
        fill(self.text(language), values)
    }
}

/// Replaces each `{name}` of `template` with its value, in one pass, so a value that came from a
/// peer and holds `{size}` stays as it is. A name with no value stays too.
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let (before, tail) = rest.split_at(open);
        out.push_str(before);
        let value = tail.find('}').and_then(|close| {
            let name = &tail[1..close];
            let value = values.iter().find(|(key, _)| *key == name)?.1;
            Some((value, close))
        });
        match value {
            Some((value, close)) => {
                out.push_str(value);
                rest = &tail[close + 1..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `{count}` in the singular form for one and the plural form otherwise, as both apps do it.
pub fn plural(language: Language, style: &NumberStyle, n: u64, one: Key, other: Key) -> String {
    let key = if n == 1 { one } else { other };
    key.filled(language, &[("count", &count(n, style))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_replaces_every_use_of_a_name() {
        assert_eq!(fill("{a} and {b}, {a}", &[("a", "1"), ("b", "2")]), "1 and 2, 1");
    }

    #[test]
    fn a_value_is_not_expanded_again() {
        let filled = fill("{peer}: {size}", &[("peer", "{size}"), ("size", "5 MB")]);
        assert_eq!(filled, "{size}: 5 MB");
    }

    #[test]
    fn fill_keeps_what_it_cannot_fill() {
        assert_eq!(fill("{a} {b}", &[("a", "1")]), "1 {b}");
        assert_eq!(fill("open { only", &[("a", "1")]), "open { only");
        assert_eq!(fill("", &[]), "");
    }

    #[test]
    fn fill_keeps_non_ascii_text_around_a_name() {
        assert_eq!(fill("ç{a}ş", &[("a", "ğ")]), "çğş");
    }

    #[test]
    fn a_text_reads_in_its_language() {
        assert_eq!(Key::IdleDevices.text(Language::En), "Devices");
        assert_eq!(Key::IdleDevices.text(Language::Tr), "Cihazlar");
        assert_eq!(Key::IdleDevices.name(), "idle.devices");
    }

    #[test]
    fn turkish_can_put_a_value_first() {
        let values = [("summary", "3 fotoğraf")];
        assert_eq!(
            Key::IncomingWantsToSend.filled(Language::Tr, &values),
            "3 fotoğraf göndermek istiyor"
        );
    }

    #[test]
    fn plural_picks_the_form_and_formats_the_count() {
        let (one, other) = (Key::ItemsPhotoOne, Key::ItemsPhotoOther);
        let style = NumberStyle::default();
        assert_eq!(plural(Language::En, &style, 1, one, other), "1 photo");
        assert_eq!(plural(Language::En, &style, 0, one, other), "0 photos");
        assert_eq!(plural(Language::En, &style, 1200, one, other), "1,200 photos");
        let turkish = NumberStyle::new(",", ".", "3;0");
        assert_eq!(plural(Language::Tr, &turkish, 1200, one, other), "1.200 fotoğraf");
    }
}
