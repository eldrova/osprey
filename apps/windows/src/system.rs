//! Values the tray host reads from Windows: the themes, the accent, the effects switches and a
//! clock. The rules that use them live in `osprey_ui::tray` and `osprey_ui::look`, with their tests.

use std::ffi::c_void;

use osprey_ui::display::Color;
use osprey_ui::look::{Accent, Look};
use osprey_ui::tray::Theme;
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR, w};

const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

/// The taskbar's theme, which the tray icon sits on. It can differ from the apps' theme: Windows
/// lets a person pick a dark taskbar with light apps.
pub fn taskbar_theme() -> Theme {
    Theme::from_light_flag(personalize(w!("SystemUsesLightTheme")))
}

/// The apps' theme, which the flyout follows, as other app windows do.
pub fn app_theme() -> Theme {
    Theme::from_light_flag(personalize(w!("AppsUseLightTheme")))
}

/// Everything the panel's look follows, read afresh. It is cheap enough to read on every
/// `WM_SETTINGCHANGE`, so the app compares readings instead of guessing which broadcast names
/// which setting.
pub fn look() -> Look {
    Look {
        apps: app_theme(),
        taskbar: taskbar_theme(),
        accent: accent(),
        animations: animations(),
        transparency: transparency(),
    }
}

/// The accent shades Windows 11 controls fill with, from the documented `UISettings`. None when
/// WinRT is not there: the sketch's accent stands in.
fn accent() -> Option<Accent> {
    let settings = UISettings::new().ok()?;
    let shade = |kind: UIColorType| {
        settings
            .GetColorValue(kind)
            .ok()
            .map(|c| Color::rgb(c.R, c.G, c.B))
    };
    Some(Accent {
        dark1: shade(UIColorType::AccentDark1)?,
        light2: shade(UIColorType::AccentLight2)?,
    })
}

/// Settings, Accessibility, Visual effects, Animation effects, which is `SPI_GETCLIENTAREAANIMATION`.
/// On when it cannot be read, which is the system's default.
fn animations() -> bool {
    let mut on = BOOL::from(true);
    // SAFETY: the action documents a BOOL output, and `on` is one.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_err() || on.as_bool()
}

/// Settings, Accessibility, Visual effects, Transparency effects. On when the value is missing,
/// which is the system's default.
fn transparency() -> bool {
    personalize(w!("EnableTransparency")).is_none_or(|value| value != 0)
}

/// Milliseconds since the system started. It never goes back, and it does not wrap in practice.
pub fn now_ms() -> u64 {
    // SAFETY: no arguments.
    unsafe { GetTickCount64() }
}

fn personalize(name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the buffer is a u32, and `size` says so. RRF_RT_REG_DWORD refuses any other type.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PERSONALIZE,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast::<c_void>()),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    Some(value)
}
