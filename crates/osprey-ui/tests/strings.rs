//! Checks `strings/*.json` itself. The tables the apps read come from these files through
//! `scripts/gen-strings.py`, which refuses the same problems.

use std::collections::{BTreeMap, BTreeSet};

use osprey_ui::{Key, Language};

const EN: &str = include_str!("../../../strings/en.json");
const TR: &str = include_str!("../../../strings/tr.json");

fn table(json: &str) -> BTreeMap<String, String> {
    serde_json::from_str(json).expect("a flat object of strings")
}

/// The keys only one of the two tables has.
fn key_difference(
    first: &BTreeMap<String, String>,
    second: &BTreeMap<String, String>,
) -> Vec<String> {
    let first: BTreeSet<_> = first.keys().cloned().collect();
    let second: BTreeSet<_> = second.keys().cloned().collect();
    first.symmetric_difference(&second).cloned().collect()
}

fn placeholders(text: &str) -> BTreeSet<&str> {
    text.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}'))
        .map(|(name, _)| name)
        .collect()
}

#[test]
fn both_languages_have_the_same_keys() {
    let difference = key_difference(&table(EN), &table(TR));
    assert!(difference.is_empty(), "keys in one language only: {difference:?}");
}

#[test]
fn a_key_in_one_language_is_reported() {
    let mut other = table(EN);
    other.remove("idle.devices");
    other.insert("idle.extra".into(), "x".into());
    assert_eq!(
        key_difference(&table(EN), &other),
        ["idle.devices", "idle.extra"]
    );
}

#[test]
fn each_key_has_the_same_placeholders_in_both_languages() {
    let (english, turkish) = (table(EN), table(TR));
    for (key, text) in &english {
        let other = turkish.get(key).map(String::as_str).unwrap_or_default();
        assert_eq!(placeholders(text), placeholders(other), "{key}");
    }
}

#[test]
fn the_generated_table_matches_the_json() {
    let (english, turkish) = (table(EN), table(TR));
    assert_eq!(Key::ALL.len(), english.len(), "run scripts/gen-strings.py");
    for key in Key::ALL {
        let name = key.name();
        assert_eq!(key.text(Language::En), english[name], "{name}");
        assert_eq!(key.text(Language::Tr), turkish[name], "{name}");
    }
}

#[test]
fn no_text_is_left_empty() {
    for key in Key::ALL {
        assert!(!key.text(Language::En).is_empty(), "{}", key.name());
        assert!(!key.text(Language::Tr).is_empty(), "{}", key.name());
    }
}
