//! The system's language and number settings. Windows-only, so it type-checks here but never
//! runs. The rules that use these values live in `osprey-ui`, with their tests.

use osprey_ui::{Language, NumberStyle};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetUserPreferredUILanguages, LOCALE_SDECIMAL, LOCALE_SGROUPING,
    LOCALE_STHOUSAND, MUI_LANGUAGE_NAME,
};
use windows::core::{PCWSTR, PWSTR};

/// The language of the panel, from the user's ordered list of display languages.
pub fn language() -> Language {
    let list = preferred_languages().unwrap_or_default();
    Language::pick(list.iter().map(String::as_str))
}

/// The user's regional format, which can differ from the display language.
pub fn number_style() -> NumberStyle {
    let fallback = NumberStyle::default();
    match (
        locale_text(LOCALE_SDECIMAL),
        locale_text(LOCALE_STHOUSAND),
        locale_text(LOCALE_SGROUPING),
    ) {
        (Some(decimal), Some(group), Some(grouping)) => {
            NumberStyle::new(&decimal, &group, &grouping)
        }
        _ => fallback,
    }
}

fn preferred_languages() -> Option<Vec<String>> {
    let mut count = 0;
    let mut length = 0;
    // SAFETY: both counts are valid for the call, and no buffer asks only for the length.
    unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut length) }
        .ok()?;
    let mut buffer = vec![0u16; length as usize];
    // SAFETY: `length` is the buffer's size in characters, as the call above reported it.
    unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
        )
    }
    .ok()?;
    // The list is NUL-separated and ends in two NULs.
    Some(
        buffer
            .split(|unit| *unit == 0)
            .filter(|tag| !tag.is_empty())
            .map(String::from_utf16_lossy)
            .collect(),
    )
}

fn locale_text(item: u32) -> Option<String> {
    // Windows documents 4 characters for the separators and 10 for the grouping.
    let mut buffer = [0u16; 16];
    // SAFETY: a null name is LOCALE_NAME_USER_DEFAULT, and the slice carries its own length.
    let written = unsafe { GetLocaleInfoEx(PCWSTR::null(), item, Some(&mut buffer)) };
    let length = usize::try_from(written).ok()?.checked_sub(1)?;
    Some(String::from_utf16_lossy(&buffer[..length]))
}
