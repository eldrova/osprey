//! Text a peer chose, made safe to show, and the panel's device rows. The Windows twin of
//! `PeerText.swift` and `Device.list` in `DeviceList.swift`.
//!
//! Bidirectional controls would let a sender reorder what a person reads, as in a name that
//! shows `gpj.exe` for `exe.jpg`. Removing them comes first, because an isolate alone can be
//! closed early by a PDI inside it. Line breaks and other controls become spaces, since all peer
//! text is on one line. Joiners stay: emoji and Persian need them.

use std::cmp::Ordering;

use crate::control::device_key;
use crate::panel::{Device, DeviceKind, DeviceStatus};

/// First strong isolate, left-to-right isolate and pop directional isolate.
const FSI: char = '\u{2068}';
const LRI: char = '\u{2066}';
const PDI: char = '\u{2069}';

/// How a line of peer text sets its direction, as `PeerText.Direction` on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    /// From its first strong character, as a name.
    #[default]
    FirstStrong,
    /// Always left to right, for a file name or a link, so a first Hebrew or Arabic letter
    /// cannot turn `.exe` round to the front.
    LeftToRight,
}

/// Peer text with its bidirectional and control characters dealt with. `plain` and `isolated`
/// are the only ways to read it, so a view cannot show the raw string by accident.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerText {
    plain: String,
    direction: Direction,
}

impl PeerText {
    pub fn new(raw: &str) -> PeerText {
        PeerText::with_direction(raw, Direction::FirstStrong)
    }

    /// Text that always reads left to right, such as a file name or a link.
    pub fn left_to_right(raw: &str) -> PeerText {
        PeerText::with_direction(raw, Direction::LeftToRight)
    }

    fn with_direction(raw: &str, direction: Direction) -> PeerText {
        let cleaned: String = raw
            .chars()
            .filter(|c| !is_bidi_control(*c))
            .map(|c| if is_control_like(c) { ' ' } else { c })
            .collect();
        let cleaned = cleaned.trim();
        let plain = if cleaned.chars().any(has_ink) { cleaned.to_owned() } else { String::new() };
        PeerText { plain, direction }
    }

    /// The cleaned text, for a line of its own, for sorting and for checking that anything is
    /// left. Empty when nothing in it draws, so a fallback runs for a name made of blanks.
    pub fn plain(&self) -> &str {
        &self.plain
    }

    /// In an isolate, for text placed inside a sentence or a label, so the name cannot move the
    /// words around it.
    pub fn isolated(&self) -> String {
        self.isolate(&self.plain)
    }

    /// `part`, a piece of this text such as one wrapped line, in this text's isolate.
    pub fn isolate(&self, part: &str) -> String {
        let open = match self.direction {
            Direction::FirstStrong => FSI,
            Direction::LeftToRight => LRI,
        };
        format!("{open}{part}{PDI}")
    }

    pub fn is_empty(&self) -> bool {
        self.plain.is_empty()
    }

    /// The same text cut to `TITLE_LENGTH` characters with an ellipsis, for a one-line sentence
    /// such as a title, as `PeerText.forTitle` on macOS. Turkish puts the verb after the name,
    /// so the name, not the sentence, must give way. Read it through `isolated`.
    ///
    /// Swift counts grapheme clusters and `std` has no table for them, so this counts
    /// characters, and steps back rather than cut a joined emoji or a letter from its marks.
    pub fn for_title(&self) -> PeerText {
        let chars: Vec<char> = self.plain.chars().collect();
        if chars.len() <= TITLE_LENGTH {
            return self.clone();
        }
        let mut keep = TITLE_LENGTH - 1;
        while keep > 0 && (joins_previous(chars[keep]) || chars[keep - 1] == ZWJ) {
            keep -= 1;
        }
        let mut plain: String = chars[..keep].iter().collect();
        plain.truncate(plain.trim_end().len());
        plain.push('\u{2026}');
        PeerText { plain, direction: self.direction }
    }
}

/// A title is one line, so a name in one is cut to this many characters, the ellipsis
/// included, as `PeerText.titleLength` on macOS.
pub const TITLE_LENGTH: usize = 20;

const ZWJ: char = '\u{200D}';

/// True for a character that belongs to the one before it: a joiner, a combining mark, a
/// variation selector, a skin tone, an emoji tag.
fn joins_previous(c: char) -> bool {
    matches!(
        c,
        ZWJ | '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
            | '\u{E0020}'..='\u{E007F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

impl From<&str> for PeerText {
    fn from(raw: &str) -> PeerText {
        PeerText::new(raw)
    }
}

fn is_bidi_control(c: char) -> bool {
    // 2066 to 2069 are the isolates, and 206A to 206F are deprecated format controls that
    // nothing has a use for.
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{206F}')
}

/// General categories Cc, Zl and Zp.
fn is_control_like(c: char) -> bool {
    c.is_control() || c == '\u{2028}' || c == '\u{2029}'
}

/// False for what draws nothing. `std` has no general category table, so this is close to
/// Swift's rule rather than equal to it: white space, controls, the default-ignorable code
/// points, the Braille blank, the object replacement character and the combining marks most
/// used alone are blank, and everything else counts as ink.
fn has_ink(c: char) -> bool {
    !(c.is_whitespace()
        || c.is_control()
        || is_default_ignorable(c)
        || matches!(c, '\u{2800}' | '\u{FFFC}')
        || matches!(c, '\u{0300}'..='\u{036F}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}'))
}

/// Unicode's Default_Ignorable_Code_Point property.
fn is_default_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// What a look-up proved about a device, as the panel needs it. `name` and `model` are raw
/// peer text.
#[derive(Clone, Copy, Debug)]
pub struct Found<'a> {
    /// The advertised id, which keys the row.
    pub id: &'a str,
    pub device_id: &'a str,
    pub name: &'a str,
    pub model: &'a str,
    pub windows: bool,
    pub paired: bool,
}

/// The rows for the devices discovery proved, each keyed by its advertised id. The name falls
/// back to the model, then to the start of the device id. Paired devices come first, then by
/// name without case, so the order does not depend on the order the devices appeared in. The
/// sketch has a desktop for a Windows PC and a laptop for a Mac. An id that is not 16 lowercase
/// hex characters has no row, since discovery never proves one.
pub fn rows<'a>(found: impl IntoIterator<Item = Found<'a>>) -> Vec<Device> {
    let mut rows: Vec<Device> = found
        .into_iter()
        .filter_map(|found| {
            let key = device_key(found.id)?;
            let name = device_name([found.name, found.model], found.device_id);
            Some(Device {
                key,
                name,
                kind: if found.windows { DeviceKind::Desktop } else { DeviceKind::Laptop },
                status: if found.paired { DeviceStatus::Paired } else { DeviceStatus::Visible },
            })
        })
        .collect();
    rows.sort_by(|first, second| {
        let paired = |device: &Device| device.status != DeviceStatus::Paired;
        paired(first)
            .cmp(&paired(second))
            .then_with(|| compare_names(first.name.plain(), second.name.plain()))
            .then_with(|| first.key.cmp(&second.key))
    });
    rows
}

fn compare_names(first: &str, second: &str) -> Ordering {
    first.to_lowercase().cmp(&second.to_lowercase())
}

/// A peer's name: the first of `names` that draws anything, else the first 8 characters of its
/// device id, so a blank or format-only name never leaves a row, a title or a prompt empty. The
/// one fallback for every place a peer's name shows.
pub fn device_name<'a>(names: impl IntoIterator<Item = &'a str>, device_id: &str) -> PeerText {
    names
        .into_iter()
        .map(PeerText::new)
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| PeerText::new(&device_id.chars().take(8).collect::<String>()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_draws_nothing_falls_back_to_the_device_id() {
        let id = "0123456789abcdef".repeat(4);
        assert_eq!(device_name(["Desk"], &id).plain(), "Desk");
        assert_eq!(device_name(["", "PC"], &id).plain(), "PC", "the next candidate first");
        for blank in ["", "  ", "\u{200B}", "\u{202E}", "\u{2066}\u{2069}", "\n\t"] {
            assert_eq!(device_name([blank], &id).plain(), "01234567", "{blank:?}");
        }
        assert_eq!(device_name([], "abc").plain(), "abc", "a short id whole");
    }

    #[test]
    fn bidi_controls_go_and_controls_become_spaces() {
        let text = PeerText::new("exe\u{202E}gpj.\u{2066}x\u{2069}");
        assert_eq!(text.plain(), "exegpj.x");
        assert_eq!(PeerText::new("a\nb\tc\u{2028}d").plain(), "a b c d");
        assert_eq!(PeerText::new("  Desk  ").plain(), "Desk");
        // A PDI inside cannot close the isolate early.
        assert_eq!(PeerText::new("a\u{2069}b").isolated(), "\u{2068}ab\u{2069}");
    }

    #[test]
    fn a_title_cuts_a_long_name_to_twenty_characters() {
        let short = PeerText::new("MacBook Air");
        assert_eq!(short.for_title(), short);
        let twenty = PeerText::new(&"a".repeat(20));
        assert_eq!(twenty.for_title(), twenty, "twenty fit");
        let long = PeerText::new("A device name of more than thirty characters");
        assert_eq!(long.for_title().plain(), "A device name of mo…");
        assert_eq!(long.for_title().plain().chars().count(), TITLE_LENGTH);
        // The isolate stays around the cut name, and a space before the ellipsis goes.
        assert_eq!(long.for_title().isolated(), "\u{2068}A device name of mo…\u{2069}");
        assert_eq!(PeerText::new("Abcdefghijklmnopq   rstuvwxyz").for_title().plain(), "Abcdefghijklmnopq…");
    }

    #[test]
    fn a_title_never_splits_a_joined_character() {
        // A family emoji across the cut goes whole.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let name = format!("{}{family}abc", "a".repeat(17));
        assert_eq!(PeerText::new(&name).for_title().plain(), format!("{}…", "a".repeat(17)));
        // A letter keeps its mark.
        let marked = format!("{}e\u{0301}xyz", "a".repeat(18));
        assert_eq!(PeerText::new(&marked).for_title().plain(), format!("{}…", "a".repeat(18)));
    }

    #[test]
    fn joiners_stay() {
        let family = "\u{1F468}\u{200D}\u{1F469}";
        assert_eq!(PeerText::new(family).plain(), family);
        assert_eq!(PeerText::new("می\u{200C}خواهم").plain(), "می\u{200C}خواهم");
    }

    #[test]
    fn a_name_of_blanks_is_empty() {
        for blank in ["", "   ", "\u{200B}\u{2800}", "\u{3164}", "\u{FFFC}", "\u{0301}", "\u{202E}\n"] {
            assert!(PeerText::new(blank).is_empty(), "{blank:?}");
        }
        assert!(!PeerText::new("\u{2800}a").is_empty());
    }

    const IDS: [&str; 4] =
        ["0000000000000001", "0000000000000002", "0000000000000003", "0000000000000004"];

    fn found<'a>(id: &'a str, name: &'a str, paired: bool) -> Found<'a> {
        Found { id, device_id: "abcdef0123456789", name, model: "PC", windows: true, paired }
    }

    #[test]
    fn rows_put_paired_first_then_sort_by_name() {
        let rows = rows([
            found(IDS[0], "zeta", false),
            found(IDS[1], "Beta", true),
            found(IDS[2], "alpha", false),
            found(IDS[3], "Alpha", true),
        ]);
        let order: Vec<u64> = rows.iter().map(|device| device.key).collect();
        assert_eq!(order, [4, 2, 3, 1]);
        assert_eq!(rows[0].status, DeviceStatus::Paired);
        assert_eq!(rows[3].status, DeviceStatus::Visible);
    }

    #[test]
    fn a_row_is_keyed_by_its_advertised_id() {
        let rows = rows([found("0123456789abcdef", "Desk", true), found("not an id", "X", true)]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, 0x0123_4567_89ab_cdef);
    }

    #[test]
    fn a_name_falls_back_to_the_model_then_the_id() {
        let mut mac = found(IDS[0], "\u{200B}", false);
        mac.windows = false;
        mac.model = "Mac15,3";
        let rows = rows([mac, Found { model: " ", ..found(IDS[1], "", false) }]);
        let row = |key: u64| rows.iter().find(|row| row.key == key).unwrap();
        assert_eq!(row(1).name.plain(), "Mac15,3");
        assert_eq!(row(1).kind, DeviceKind::Laptop);
        assert_eq!(row(2).name.plain(), "abcdef01");
        assert_eq!(row(2).kind, DeviceKind::Desktop);
    }

    #[test]
    fn row_names_are_cleaned() {
        let rows = rows([found(IDS[0], "\u{202E}cod.exe", true)]);
        assert_eq!(rows[0].name.plain(), "cod.exe");
    }
}
