//! Which language the panel shows.

/// A language the apps ship in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    En,
    Tr,
}

impl Language {
    /// The first language of `preferred` the apps ship in, or English when there is none. This
    /// is how a macOS bundle picks its localization, so both apps agree on the same list. Tags
    /// are BCP 47, such as `tr-TR`, and they come from the system's ordered list.
    pub fn pick<'a>(preferred: impl IntoIterator<Item = &'a str>) -> Language {
        preferred
            .into_iter()
            .find_map(Language::from_tag)
            .unwrap_or_default()
    }

    fn from_tag(tag: &str) -> Option<Language> {
        let primary = tag.split(['-', '_']).next()?;
        if primary.eq_ignore_ascii_case("en") {
            Some(Language::En)
        } else if primary.eq_ignore_ascii_case("tr") {
            Some(Language::Tr)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Language;

    #[test]
    fn the_first_shipped_language_wins() {
        assert_eq!(Language::pick(["tr-TR"]), Language::Tr);
        assert_eq!(Language::pick(["en-TR", "tr-TR"]), Language::En);
        assert_eq!(Language::pick(["fr-FR", "tr-TR"]), Language::Tr);
        assert_eq!(Language::pick(["TR_tr"]), Language::Tr);
    }

    #[test]
    fn english_is_the_fallback() {
        assert_eq!(Language::pick(["fr-FR"]), Language::En);
        assert_eq!(Language::pick([]), Language::En);
        assert_eq!(Language::pick([""]), Language::En);
    }

    #[test]
    fn only_the_primary_subtag_counts() {
        assert_eq!(Language::pick(["trv-TW", "tr"]), Language::Tr);
        assert_eq!(Language::pick(["trv"]), Language::En);
    }
}
