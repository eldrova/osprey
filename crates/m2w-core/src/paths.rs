//! The receive path guard (docs/protocol.md section 5.1, FR-20).
//!
//! Every `file` and `dir` path from a sender goes through this module before anything
//! touches the disk. The rules are pure string logic with no `cfg`, so a path is judged
//! the same way on both platforms and the Mac tests hold for Windows.
//!
//! The guard is lexical. It never reads the disk, because the disk can change between
//! the Ask and the end of the transfer. The code that writes must refuse a symlink or
//! junction on the way to a destination, at the moment it writes. It must also handle
//! names that already exist on disk.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::path::PathBuf;

use unicode_normalization::UnicodeNormalization;

/// The longest file name, in UTF-16 units. APFS and NTFS share this limit.
const MAX_NAME_UNITS: usize = 255;

/// The longest item path, in bytes of its UTF-8 text after NFC, components joined with `/`
/// (docs/protocol.md section 5.1). Without it, Windows' long path form let one accepted Ask
/// build some 16,000 nested folders.
pub const MAX_PATH_BYTES: usize = 1024;

/// Why a sender's path was refused. Displaying one never echoes the path itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    /// The path is empty.
    Empty,
    /// The path starts with `/` or `\`.
    Absolute,
    /// The path starts with a drive letter, such as `C:`.
    DriveLetter,
    /// The path starts with two slashes of either kind, such as `\\server\share`.
    Unc,
    /// The path contains `\`. Only `/` separates components.
    Backslash,
    /// The path contains NUL or another control character.
    ControlCharacter,
    /// The path contains a Unicode format character (category Cf), such as U+202E, which
    /// reorders or hides what a file browser shows.
    FormatCharacter,
    /// The path contains `:`, which names an NTFS alternate data stream.
    Colon,
    /// The path contains one of `< > " | ? *`, which Windows refuses in a file name.
    ReservedCharacter,
    /// A component is empty, as in `a//b` or `a/`.
    EmptyComponent,
    /// A component is `.`.
    DotComponent,
    /// A component is `..`.
    ParentComponent,
    /// A component ends in a dot or a space, which Windows would strip.
    TrailingDotOrSpace,
    /// A component is a Windows reserved device name.
    ReservedName,
    /// A component is over `MAX_NAME_UNITS`.
    NameTooLong,
    /// The whole path is over `MAX_PATH_BYTES`.
    PathTooLong,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self {
            PathError::Empty => "it is empty",
            PathError::Absolute => "it is absolute",
            PathError::DriveLetter => "it has a drive letter",
            PathError::Unc => "it is a UNC path",
            PathError::Backslash => "it contains a backslash",
            PathError::ControlCharacter => "it contains a control character",
            PathError::FormatCharacter => "it contains an invisible format character",
            PathError::Colon => "it contains a colon",
            PathError::ReservedCharacter => "it contains a character Windows refuses",
            PathError::EmptyComponent => "it has an empty component",
            PathError::DotComponent => "it has a `.` component",
            PathError::ParentComponent => "it has a `..` component",
            PathError::TrailingDotOrSpace => "a component ends in a dot or a space",
            PathError::ReservedName => "a component is a reserved device name",
            PathError::NameTooLong => "a component is too long",
            PathError::PathTooLong => "it is too long",
        };
        write!(f, "path refused: {reason}")
    }
}

impl std::error::Error for PathError {}

/// What a path names, which decides how a repeated name is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A file. Every file gets a name of its own.
    File,
    /// A folder. The same path always means the same folder.
    Dir,
}

/// A path the guard accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafePath {
    /// The assigned path, relative to the root. Use it to place a file under a temp folder.
    pub relative: PathBuf,
    /// The assigned path under the root.
    pub destination: PathBuf,
}

/// Checks one sender path and returns its components in NFC.
///
/// Every rule runs on the normalized text, because that is the text that gets written. The
/// sender's `send::expand` runs this too, so it refuses before Ask what a receiver would.
pub fn validate(wire_path: &str) -> Result<Vec<String>, PathError> {
    let path: String = wire_path.nfc().collect();

    let mut start = path.chars();
    let (first, second) = (start.next(), start.next());
    let is_slash = |c: Option<char>| matches!(c, Some('/' | '\\'));
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    // Before the walks below, so a 1 MiB path is never split into its components.
    if path.len() > MAX_PATH_BYTES {
        return Err(PathError::PathTooLong);
    }
    if is_slash(first) && is_slash(second) {
        return Err(PathError::Unc);
    }
    if is_slash(first) {
        return Err(PathError::Absolute);
    }
    if first.is_some_and(|c| c.is_ascii_alphabetic()) && second == Some(':') {
        return Err(PathError::DriveLetter);
    }

    for c in path.chars() {
        if c.is_control() {
            return Err(PathError::ControlCharacter);
        }
        if is_format_char(c) {
            return Err(PathError::FormatCharacter);
        }
        if c == '\\' {
            return Err(PathError::Backslash);
        }
        if c == ':' {
            return Err(PathError::Colon);
        }
        if matches!(c, '<' | '>' | '"' | '|' | '?' | '*') {
            return Err(PathError::ReservedCharacter);
        }
    }

    let mut components = Vec::new();
    for component in path.split('/') {
        check_component(component)?;
        components.push(component.to_owned());
    }
    Ok(components)
}

/// True for Unicode's format characters (category Cf, as of Unicode 16): bidi controls,
/// zero-width characters, joiners and tags. A name is not prose, so every one is refused,
/// U+200C and U+200D included: `photo\u{202E}gpj.exe` shows as `photoexe.jpg` in Explorer
/// and Finder, and a zero-width character makes two names that read the same. The table is
/// `wire::is_format_char`'s, which a test here keeps in step.
pub(crate) fn is_format_char(c: char) -> bool {
    matches!(
        u32::from(c),
        0xAD | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

fn check_component(component: &str) -> Result<(), PathError> {
    match component {
        "" => Err(PathError::EmptyComponent),
        "." => Err(PathError::DotComponent),
        ".." => Err(PathError::ParentComponent),
        _ if component.ends_with(['.', ' ']) => Err(PathError::TrailingDotOrSpace),
        _ if is_reserved(component) => Err(PathError::ReservedName),
        _ if utf16_units(component) > MAX_NAME_UNITS => Err(PathError::NameTooLong),
        _ => Ok(()),
    }
}

fn utf16_units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Windows matches device names on the text before the first dot, ignoring trailing
/// spaces, so `nul.tar.gz` and `con .txt` both name a device.
fn is_reserved(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component).trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    // Windows reads a superscript digit as a digit here.
    port.is_some_and(|digit| {
        let mut digits = digit.chars();
        matches!((digits.next(), digits.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
    })
}

/// The form two names share if a case-insensitive file system could treat them as one.
///
/// A plain `to_lowercase` is not enough: it maps a final sigma by context, so `ΣΑΣ` and
/// `σασ` would differ while NTFS and APFS see one name. Mapping each character down, up
/// and down again merges those. Merging too much only costs a needless `(2)`, while
/// merging too little would make one file overwrite another.
fn fold(name: &str) -> String {
    name.chars()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .nfc()
        .collect()
}

/// `name (2).ext`, split on the last dot. A leading dot is part of the name, so a
/// dotfile becomes `.bashrc (2)`. The stem gives way when the result would pass
/// `MAX_NAME_UNITS`, and an "extension" too long to keep counts as part of the stem.
pub(crate) fn numbered(name: &str, number: u64) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && utf16_units(&name[dot..]) <= MAX_NAME_UNITS / 2 => name.split_at(dot),
        _ => (name, ""),
    };
    let suffix = format!(" ({number}){extension}");
    let room = MAX_NAME_UNITS - utf16_units(&suffix);
    let mut units = 0;
    let end = stem.char_indices().find_map(|(index, c)| {
        units += c.len_utf16();
        (units > room).then_some(index)
    });
    format!("{}{suffix}", &stem[..end.unwrap_or(stem.len())])
}

/// A valid path of exactly `bytes` bytes: copies of `unit` in components of 50, with `a`s
/// to make up the rest. For tests here and in `send` and `receive`.
#[cfg(test)]
pub(crate) fn path_of_bytes(unit: &str, bytes: usize) -> String {
    let mut path = String::new();
    let mut in_name = 0;
    loop {
        let separator = usize::from(in_name == 50);
        if path.len() + separator + unit.len() > bytes {
            break;
        }
        if separator == 1 {
            path.push('/');
            in_name = 0;
        }
        path.push_str(unit);
        in_name += 1;
    }
    path.push_str(&"a".repeat(bytes - path.len()));
    path
}

const ROOT_FOLDER: usize = 0;

/// Assigns the paths of one transfer, under one root.
///
/// Names are distinct per folder, ignoring case and Unicode normalization form:
///
/// - The same `dir` path, or a folder implied by a file path, is one folder, whether it
///   arrives before or after its children.
/// - A file always gets a new name, so a repeated file path gets `name (2).ext`.
/// - A file and a folder with the same name get distinct names. Whichever comes second
///   is numbered, and `a` as a file followed by `a/b` gives `a (2)/b`.
/// - Folders that differ only by case stay separate: `Foo/a` and `foo/b` give
///   `Foo/a` and `foo (2)/b`. Children follow their folder's assigned name.
///
/// The maps are flat, because a sender controls the depth. `MAX_PATH_BYTES` holds a path to
/// 512 components, and the flat maps keep the guard from depending on that limit.
pub struct PathGuard {
    root: PathBuf,
    /// (folder, folded name) to the next number to try for that name.
    taken: HashMap<(usize, String), u64>,
    /// (folder, name as sent) to the folder's id and assigned name.
    folders: HashMap<(usize, String), (usize, String)>,
    folder_count: usize,
}

impl PathGuard {
    /// Starts a transfer into `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        PathGuard {
            root: root.into(),
            taken: HashMap::new(),
            folders: HashMap::new(),
            folder_count: 1,
        }
    }

    /// Checks `wire_path` and assigns its destination. A refused path changes nothing.
    pub fn resolve(&mut self, wire_path: &str, kind: EntryKind) -> Result<SafePath, PathError> {
        let components = validate(wire_path)?;
        let last = components.len() - 1;
        let mut folder = ROOT_FOLDER;
        let mut relative = PathBuf::new();
        for (index, name) in components.iter().enumerate() {
            if index == last && kind == EntryKind::File {
                relative.push(self.claim(folder, name));
            } else {
                let (id, assigned) = self.enter(folder, name);
                folder = id;
                relative.push(assigned);
            }
        }
        let destination = self.root.join(&relative);
        Ok(SafePath { relative, destination })
    }

    /// Returns the folder that `name` means inside `parent`, creating it on first use.
    fn enter(&mut self, parent: usize, name: &str) -> (usize, String) {
        let key = (parent, name.to_owned());
        if let Some(existing) = self.folders.get(&key) {
            return existing.clone();
        }
        let assigned = self.claim(parent, name);
        let id = self.folder_count;
        self.folder_count += 1;
        self.folders.insert(key, (id, assigned.clone()));
        (id, assigned)
    }

    /// Returns a name in `folder` that nothing else in this transfer has.
    ///
    /// The stored number means a repeated name resumes where the last one stopped, so a
    /// sender cannot make the search quadratic by repeating one name.
    fn claim(&mut self, folder: usize, name: &str) -> String {
        let key = (folder, fold(name));
        let Some(&first_try) = self.taken.get(&key) else {
            self.taken.insert(key, 2);
            return name.to_owned();
        };
        let mut number = first_try;
        let assigned = loop {
            let candidate = numbered(name, number);
            number += 1;
            if let Entry::Vacant(free) = self.taken.entry((folder, fold(&candidate))) {
                free.insert(2);
                break candidate;
            }
        };
        self.taken.insert(key, number);
        assigned
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Component, Path};

    use super::*;

    const ROOT: &str = "/receiver/Downloads";

    use EntryKind::{Dir, File};

    #[test]
    fn refused_paths_name_the_rule_they_broke() {
        use PathError::*;
        let too_long = "n".repeat(256);
        let too_long_folder = format!("{}/file", "n".repeat(256));
        // 128 emoji are 256 units in 512 bytes.
        let too_long_wide = "😀".repeat(128);
        let table: &[(&str, PathError)] = &[
            ("", Empty),
            ("/", Absolute),
            ("/etc/passwd", Absolute),
            ("\\windows\\system32", Absolute),
            ("C:\\Windows\\win.ini", DriveLetter),
            ("c:/windows/win.ini", DriveLetter),
            ("Z:relative.txt", DriveLetter),
            ("C:", DriveLetter),
            ("\\\\server\\share\\file", Unc),
            ("//server/share/file", Unc),
            ("\\/server/share", Unc),
            ("/\\server\\share", Unc),
            ("\\\\?\\C:\\Windows", Unc),
            ("a\\b", Backslash),
            ("..\\escape.txt", Backslash),
            ("safe/..\\..\\escape.txt", Backslash),
            ("nul\0byte.txt", ControlCharacter),
            ("\0", ControlCharacter),
            ("dir/\0/file", ControlCharacter),
            ("tab\tname", ControlCharacter),
            ("line\nbreak", ControlCharacter),
            ("unit\u{1f}separator", ControlCharacter),
            ("delete\u{7f}char", ControlCharacter),
            ("c1\u{80}control", ControlCharacter),
            ("c1\u{9f}control", ControlCharacter),
            ("photo\u{202E}gpj.exe", FormatCharacter),
            ("dir\u{202E}/file", FormatCharacter),
            ("a\u{200B}b.txt", FormatCharacter),
            ("\u{FEFF}bom.txt", FormatCharacter),
            ("soft\u{AD}hyphen", FormatCharacter),
            ("isolate\u{2066}x\u{2069}.txt", FormatCharacter),
            ("tag\u{E0041}.txt", FormatCharacter),
            // Persian text and emoji sequences use these, and a name still may not.
            ("\u{645}\u{6CC}\u{200C}\u{62E}\u{648}\u{627}\u{647}\u{645}.txt", FormatCharacter),
            ("\u{1F468}\u{200D}\u{1F4BB}.png", FormatCharacter),
            ("file.txt:stream", Colon),
            ("file.txt::$DATA", Colon),
            ("dir/file.txt:stream:$DATA", Colon),
            ("ab:c", Colon),
            ("1:2", Colon),
            ("What?.pdf", ReservedCharacter),
            ("a*b.txt", ReservedCharacter),
            ("a<b.txt", ReservedCharacter),
            ("a>b.txt", ReservedCharacter),
            ("a|b.txt", ReservedCharacter),
            ("say \"hi\".txt", ReservedCharacter),
            ("dir?/file", ReservedCharacter),
            (&too_long, NameTooLong),
            (&too_long_folder, NameTooLong),
            (&too_long_wide, NameTooLong),
            ("a//b", EmptyComponent),
            ("a/", EmptyComponent),
            ("a/b/", EmptyComponent),
            (".", DotComponent),
            ("./a", DotComponent),
            ("a/./b", DotComponent),
            ("a/.", DotComponent),
            ("..", ParentComponent),
            ("../a", ParentComponent),
            ("a/../b", ParentComponent),
            ("a/..", ParentComponent),
            ("a/../../../etc/passwd", ParentComponent),
            ("name.", TrailingDotOrSpace),
            ("name ", TrailingDotOrSpace),
            ("name. ", TrailingDotOrSpace),
            ("name .", TrailingDotOrSpace),
            ("...", TrailingDotOrSpace),
            (" ", TrailingDotOrSpace),
            ("dir./file", TrailingDotOrSpace),
            ("dir /file", TrailingDotOrSpace),
            ("a/dir./file", TrailingDotOrSpace),
        ];
        for (path, expected) in table {
            assert_eq!(validate(path), Err(*expected), "path {path:?}");
            let mut guard = PathGuard::new(ROOT);
            assert_eq!(guard.resolve(path, File).err(), Some(*expected), "file {path:?}");
            assert_eq!(guard.resolve(path, Dir).err(), Some(*expected), "dir {path:?}");
        }
    }

    #[test]
    fn every_reserved_name_is_refused_in_any_case_with_any_extension() {
        let mut names: Vec<String> = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        for digit in ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³'] {
            names.push(format!("COM{digit}"));
            names.push(format!("LPT{digit}"));
        }
        assert_eq!(names.len(), 32);

        for name in &names {
            let lower = name.to_ascii_lowercase();
            let mut mixed = name.clone();
            mixed[..1].make_ascii_lowercase();
            for spelling in [name, &lower, &mixed] {
                for path in [
                    spelling.clone(),
                    format!("{spelling}.txt"),
                    format!("{spelling}.tar.gz"),
                    format!("{spelling} .txt"),
                    format!("dir/{spelling}"),
                    format!("{spelling}/file.txt"),
                    format!("a/{spelling}.log/b.txt"),
                ] {
                    assert_eq!(validate(&path), Err(PathError::ReservedName), "path {path:?}");
                }
            }
        }
    }

    #[test]
    fn a_numbered_name_stays_within_the_name_limit() {
        let long = "a".repeat(255);
        assert_eq!(numbered(&long, 2), format!("{} (2)", "a".repeat(251)));

        let with_extension = format!("{}.txt", "b".repeat(251));
        assert_eq!(numbered(&with_extension, 2), format!("{} (2).txt", "b".repeat(247)));

        // The limit counts UTF-16 units, so these keep more than 255 bytes.
        let wide = format!("{}.txt", "語".repeat(251));
        let shortened = numbered(&wide, 2);
        assert_eq!(shortened, format!("{} (2).txt", "語".repeat(247)));
        assert!(validate(&shortened).is_ok());

        // Two units each, so the cut must not split a pair.
        let astral = format!("{}.txt", "😀".repeat(125));
        let shortened = numbered(&astral, 2);
        assert_eq!(shortened, format!("{} (2).txt", "😀".repeat(123)));
        assert!(validate(&shortened).is_ok());

        let long_extension = format!("a.{}", "c".repeat(253));
        let shortened = numbered(&long_extension, 2);
        assert_eq!(utf16_units(&shortened), 255);
        assert!(shortened.ends_with(" (2)"));
        assert!(validate(&shortened).is_ok());

        assert_eq!(numbered("short.txt", 2), "short (2).txt");
        assert_eq!(numbered(".bashrc", 2), ".bashrc (2)");
    }

    #[test]
    fn long_names_that_share_a_stem_stay_distinct() {
        let mut guard = PathGuard::new(ROOT);
        let name = "d".repeat(255);
        let first = guard.resolve(&name, File).unwrap().relative;
        let second = guard.resolve(&name, File).unwrap().relative;
        let third = guard.resolve(&name, File).unwrap().relative;
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert!(utf16_units(third.to_str().unwrap()) <= MAX_NAME_UNITS);
    }

    #[test]
    fn near_miss_names_are_accepted_unchanged() {
        let table = [
            "file.txt",
            "folder/file.txt",
            "a/b/c/d.tar.gz",
            ".bashrc",
            ".config/settings",
            "..hidden",
            "a..b",
            "con1.txt",
            "console.txt",
            "icon",
            "null",
            "auxiliary.txt",
            "prn-report.pdf",
            "COM.txt",
            "COM10",
            "COM¹²",
            "LPT.txt",
            "LPT10.txt",
            "CONIN",
            "CONOUT$$",
            "my con",
            " leading space",
            "with space.txt",
            "ümlaut.txt",
            "日本語/ファイル.txt",
            "emoji 😀.png",
            // A macOS screenshot name: U+202F is a space (Zs), not a format character.
            "Screenshot 2026-11-03 at 9.41.07\u{202F}PM.png",
            "\u{645}\u{6CC}\u{62E}\u{648}\u{627}\u{647}\u{645}.txt",
            "a",
        ];
        for path in table {
            let mut guard = PathGuard::new(ROOT);
            let safe = guard.resolve(path, File).unwrap();
            assert_eq!(safe.relative, Path::new(path), "path {path:?}");
            assert_eq!(safe.destination, Path::new(ROOT).join(path), "path {path:?}");
            assert_only_normal_components(&safe);
        }
    }

    fn assert_only_normal_components(safe: &SafePath) {
        assert!(safe.destination.starts_with(ROOT), "{safe:?}");
        assert!(safe.relative.components().all(|c| matches!(c, Component::Normal(_))), "{safe:?}");
    }

    #[test]
    fn names_are_normalized_to_nfc() {
        let table = [
            ("e\u{301}.txt", "\u{e9}.txt"),
            ("\u{e9}.txt", "\u{e9}.txt"),
            ("Cafe\u{301}/Re\u{301}sume\u{301}.pdf", "Caf\u{e9}/R\u{e9}sum\u{e9}.pdf"),
            ("\u{1100}\u{1161}\u{11a8}", "\u{ac01}"),
            ("A\u{30a}.png", "\u{c5}.png"),
            ("\u{212b}.png", "\u{c5}.png"),
        ];
        for (sent, expected) in table {
            let safe = PathGuard::new(ROOT).resolve(sent, File).unwrap();
            assert_eq!(safe.relative, Path::new(expected), "path {sent:?}");
            assert_eq!(validate(sent).unwrap().join("/"), expected, "path {sent:?}");
        }
    }

    #[test]
    fn rules_run_on_the_normalized_text() {
        // U+037E is a Greek question mark and NFC turns it into `;`, so the name the
        // disk sees differs from the name that arrived.
        assert_eq!(validate("a\u{37e}b").unwrap(), ["a;b"]);
        // The Kelvin sign becomes `K`, so these two are one name after normalization.
        let mut guard = PathGuard::new(ROOT);
        assert_eq!(guard.resolve("\u{212a}.txt", File).unwrap().relative, Path::new("K.txt"));
        assert_eq!(guard.resolve("k.txt", File).unwrap().relative, Path::new("k (2).txt"));
    }

    #[test]
    fn collisions_get_distinct_names() {
        type Row<'a> = (&'a str, &'a [(EntryKind, &'a str, &'a str)]);
        let table: &[Row] = &[
            ("case", &[(File, "Readme.md", "Readme.md"), (File, "README.MD", "README (2).MD")]),
            (
                "three spellings",
                &[
                    (File, "a.txt", "a.txt"),
                    (File, "A.txt", "A (2).txt"),
                    (File, "a.TXT", "a (3).TXT"),
                ],
            ),
            (
                "non-ASCII case",
                &[(File, "Ä.txt", "Ä.txt"), (File, "ä.txt", "ä (2).txt")],
            ),
            (
                "final sigma",
                &[(File, "ΣΑΣ", "ΣΑΣ"), (File, "σας", "σας (2)"), (File, "σασ", "σασ (3)")],
            ),
            (
                "sharp s",
                &[
                    (File, "STRASSE", "STRASSE"),
                    (File, "straße", "straße (2)"),
                    (File, "STRAẞE", "STRAẞE (3)"),
                ],
            ),
            (
                "NFD and NFC are one name",
                &[(File, "e\u{301}.txt", "\u{e9}.txt"), (File, "\u{e9}.txt", "\u{e9} (2).txt")],
            ),
            (
                "NFD and NFC with case",
                &[(File, "E\u{301}.txt", "\u{c9}.txt"), (File, "\u{e9}.txt", "\u{e9} (2).txt")],
            ),
            (
                "case mapping breaks composition",
                &[
                    (File, "\u{1f0}\u{323}", "\u{1f0}\u{323}"),
                    (File, "J\u{323}\u{30c}", "J\u{323}\u{30c} (2)"),
                ],
            ),
            ("exact duplicate", &[(File, "a.txt", "a.txt"), (File, "a.txt", "a (2).txt")]),
            (
                "generated name meets a later item",
                &[
                    (File, "x.txt", "x.txt"),
                    (File, "X.txt", "X (2).txt"),
                    (File, "x (2).txt", "x (2) (2).txt"),
                ],
            ),
            (
                "generated name meets an earlier item",
                &[
                    (File, "x (2).txt", "x (2).txt"),
                    (File, "x.txt", "x.txt"),
                    (File, "X.txt", "X (3).txt"),
                ],
            ),
            (
                "generated name meets an earlier item in another case",
                &[
                    (File, "X (2).TXT", "X (2).TXT"),
                    (File, "x.txt", "x.txt"),
                    (File, "x.txt", "x (3).txt"),
                ],
            ),
            ("dotfile", &[(File, ".bashrc", ".bashrc"), (File, ".BASHRC", ".BASHRC (2)")]),
            ("no extension", &[(File, "notes", "notes"), (File, "Notes", "Notes (2)")]),
            (
                "last dot",
                &[(File, "a.tar.gz", "a.tar.gz"), (File, "A.tar.gz", "A.tar (2).gz")],
            ),
            (
                "same name in two folders is no collision",
                &[(File, "a/x.txt", "a/x.txt"), (File, "b/x.txt", "b/x.txt")],
            ),
            (
                "dir before its children",
                &[(Dir, "Photos", "Photos"), (File, "Photos/a.jpg", "Photos/a.jpg")],
            ),
            (
                "dir after its children",
                &[
                    (File, "Photos/a.jpg", "Photos/a.jpg"),
                    (Dir, "Photos", "Photos"),
                    (File, "Photos/b.jpg", "Photos/b.jpg"),
                ],
            ),
            (
                "nested dirs",
                &[
                    (Dir, "a", "a"),
                    (Dir, "a/b", "a/b"),
                    (File, "a/b/c.txt", "a/b/c.txt"),
                    (Dir, "a/b", "a/b"),
                ],
            ),
            ("repeated dir", &[(Dir, "a", "a"), (Dir, "a", "a")]),
            ("dirs by case", &[(Dir, "Foo", "Foo"), (Dir, "foo", "foo (2)")]),
            (
                "children follow their folder",
                &[
                    (File, "Foo/a.txt", "Foo/a.txt"),
                    (File, "foo/b.txt", "foo (2)/b.txt"),
                    (File, "foo/c.txt", "foo (2)/c.txt"),
                    (File, "Foo/d.txt", "Foo/d.txt"),
                    (File, "foo/sub/e.txt", "foo (2)/sub/e.txt"),
                ],
            ),
            (
                "children of a renamed nested folder",
                &[
                    (File, "top/Foo/a.txt", "top/Foo/a.txt"),
                    (File, "top/foo/a.txt", "top/foo (2)/a.txt"),
                    (File, "Top/foo/a.txt", "Top (2)/foo/a.txt"),
                ],
            ),
            (
                "same case-different files in a renamed folder",
                &[
                    (File, "foo/a.txt", "foo/a.txt"),
                    (File, "Foo/a.txt", "Foo (2)/a.txt"),
                    (File, "Foo/A.txt", "Foo (2)/A (2).txt"),
                ],
            ),
            ("file then folder", &[(File, "a", "a"), (File, "a/b", "a (2)/b")]),
            ("folder then file", &[(File, "a/b", "a/b"), (File, "a", "a (2)")]),
            ("file then dir", &[(File, "a", "a"), (Dir, "a", "a (2)")]),
            ("dir then file", &[(Dir, "a", "a"), (File, "A", "A (2)")]),
            (
                "generated folder name meets a later folder",
                &[
                    (Dir, "a", "a"),
                    (Dir, "A", "A (2)"),
                    (Dir, "a (2)", "a (2) (2)"),
                    (File, "A/x", "A (2)/x"),
                    (File, "a (2)/x", "a (2) (2)/x"),
                ],
            ),
        ];
        for (name, rows) in table {
            let mut guard = PathGuard::new(ROOT);
            let mut seen = Vec::new();
            for (kind, sent, expected) in rows.iter() {
                let safe = guard.resolve(sent, *kind).unwrap();
                assert_eq!(safe.relative, Path::new(expected), "{name}: path {sent:?}");
                assert_eq!(safe.destination, Path::new(ROOT).join(expected), "{name}: {sent:?}");
                assert_only_normal_components(&safe);
                if *kind == File {
                    seen.push(fold(&safe.relative.to_string_lossy()));
                }
            }
            let count = seen.len();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), count, "{name}: two files share a name");
        }
    }

    #[test]
    fn assigned_names_pass_the_rules() {
        let mut guard = PathGuard::new(ROOT);
        for sent in [".a", ".A", "a.b.c", "A.b.c", "COM (1)", "com (1)", "x y.z", "X y.z"] {
            let safe = guard.resolve(sent, File).unwrap();
            let relative = safe.relative.to_string_lossy();
            assert_eq!(validate(&relative).map(|_| ()), Ok(()), "assigned {relative:?}");
        }
    }

    #[test]
    fn a_refused_path_claims_nothing() {
        let mut guard = PathGuard::new(ROOT);
        assert_eq!(guard.resolve("a/../b", File), Err(PathError::ParentComponent));
        assert_eq!(guard.resolve("a/nul", File), Err(PathError::ReservedName));
        assert_eq!(guard.resolve("a", File).unwrap().relative, Path::new("a"));
    }

    #[test]
    fn repeating_one_name_stays_linear() {
        // A 1 MiB Ask holds about this many items. A search from 2 each time would need
        // some 400 million steps here and would not finish in a test run.
        const ITEMS: u64 = 30_000;
        let mut guard = PathGuard::new(ROOT);
        assert_eq!(guard.resolve("a.txt", File).unwrap().relative, Path::new("a.txt"));
        for number in 2..=ITEMS {
            let expected = format!("a ({number}).txt");
            assert_eq!(guard.resolve("a.txt", File).unwrap().relative, Path::new(&expected));
        }
    }

    #[test]
    fn a_path_may_hold_1024_bytes_and_no_more() {
        // One byte, two (Turkish) and four (emoji): the limit counts bytes, not characters.
        for unit in ["a", "\u{11f}", "\u{1f600}"] {
            let longest = path_of_bytes(unit, MAX_PATH_BYTES);
            let over = path_of_bytes(unit, MAX_PATH_BYTES + 1);
            assert_eq!((longest.len(), over.len()), (MAX_PATH_BYTES, MAX_PATH_BYTES + 1));
            assert_eq!(validate(&longest).map(|parts| parts.join("/")), Ok(longest.clone()));
            assert_eq!(validate(&over), Err(PathError::PathTooLong), "{unit:?}");
        }
        let wide = path_of_bytes("\u{1f600}", MAX_PATH_BYTES + 1);
        assert!(wide.chars().count() < 300, "short in characters, long in bytes");
    }

    #[test]
    fn the_path_limit_counts_the_nfc_text() {
        let longest: String = path_of_bytes("\u{e9}", MAX_PATH_BYTES);
        let decomposed: String = longest.nfd().collect();
        assert!(decomposed.len() > MAX_PATH_BYTES);
        assert_eq!(validate(&decomposed).map(|parts| parts.join("/")), Ok(longest));

        let over: String = path_of_bytes("\u{e9}", MAX_PATH_BYTES + 1).nfd().collect();
        assert_eq!(validate(&over), Err(PathError::PathTooLong));
    }

    #[test]
    fn the_deepest_path_the_limit_allows_resolves() {
        let depth = MAX_PATH_BYTES.div_ceil(2);
        let path = vec!["a"; depth].join("/");
        let mut guard = PathGuard::new(ROOT);
        let safe = guard.resolve(&path, File).unwrap();
        assert_eq!(safe.relative.components().count(), depth);
        let deeper = format!("{path}/a");
        assert_eq!(guard.resolve(&deeper, File), Err(PathError::PathTooLong));
    }

    #[test]
    fn a_path_of_a_whole_control_frame_is_refused_at_once() {
        let depth = crate::wire::MAX_FRAME_LEN as usize / 2;
        let path = vec!["a"; depth].join("/");
        assert_eq!(validate(&path), Err(PathError::PathTooLong));
    }

    #[test]
    fn fold_merges_every_character_with_its_case_variants() {
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            let key = fold(c.encode_utf8(&mut [0; 4]));
            let upper: String = c.to_uppercase().collect();
            let lower: String = c.to_lowercase().collect();
            assert_eq!(fold(&upper), key, "upper case of {c:?}");
            assert_eq!(fold(&lower), key, "lower case of {c:?}");
        }
    }

    /// Edges of every range, as `wire`'s test checks them for links.
    #[test]
    fn every_format_character_is_refused_and_its_neighbours_are_not() {
        let edges: &[(u32, u32)] = &[
            (0xAD, 0xAD),
            (0x600, 0x605),
            (0x61C, 0x61C),
            (0x6DD, 0x6DD),
            (0x70F, 0x70F),
            (0x890, 0x891),
            (0x8E2, 0x8E2),
            (0x180E, 0x180E),
            (0x200B, 0x200F),
            (0x202A, 0x202E),
            (0x2060, 0x2064),
            (0x2066, 0x206F),
            (0xFEFF, 0xFEFF),
            (0xFFF9, 0xFFFB),
            (0x110BD, 0x110BD),
            (0x110CD, 0x110CD),
            (0x13430, 0x1343F),
            (0x1BCA0, 0x1BCA3),
            (0x1D173, 0x1D17A),
            (0xE0001, 0xE0001),
            (0xE0020, 0xE007F),
        ];
        let name = |code: u32| format!("a{}b.txt", char::from_u32(code).unwrap());
        for &(first, last) in edges {
            for code in [first, last] {
                assert_eq!(validate(&name(code)), Err(PathError::FormatCharacter), "U+{code:04X}");
            }
            assert!(!is_format_char(char::from_u32(first - 1).unwrap()), "U+{:04X}", first - 1);
            assert!(!is_format_char(char::from_u32(last + 1).unwrap()), "U+{:04X}", last + 1);
        }
    }

    /// One table for names and links: every character a link may not hold for no other reason
    /// is a format character here, and the other way round.
    #[test]
    fn the_format_table_is_the_one_links_use() {
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            if c.is_control() || c.is_whitespace() || matches!(c, '\\' | '/' | '?' | '#') {
                continue;
            }
            let url = format!("https://example.com/a{c}b");
            let code = u32::from(c);
            assert_eq!(is_format_char(c), !crate::wire::is_valid_url(&url), "U+{code:04X}");
        }
    }

    /// The NFC step and the length limit run before this rule, as before.
    #[test]
    fn the_format_rule_keeps_the_order_of_the_other_rules() {
        let over = format!("{}\u{202E}", path_of_bytes("a", MAX_PATH_BYTES - 2));
        assert_eq!(over.len(), MAX_PATH_BYTES + 1);
        assert_eq!(validate(&over), Err(PathError::PathTooLong));

        let decomposed: String = "e\u{301}\u{202E}gpj.exe".nfd().collect();
        assert_eq!(validate(&decomposed), Err(PathError::FormatCharacter));
        let longest = format!("{}\u{202E}", path_of_bytes("a", MAX_PATH_BYTES - 3));
        assert_eq!(longest.len(), MAX_PATH_BYTES);
        assert_eq!(validate(&longest), Err(PathError::FormatCharacter));
        assert!(!PathError::FormatCharacter.to_string().contains('\u{202E}'));
    }

    #[test]
    fn errors_do_not_echo_the_path() {
        let err = validate("secret-name/..").unwrap_err();
        assert!(!err.to_string().contains("secret-name"));
    }
}
