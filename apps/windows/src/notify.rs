//! The notification area icon. Windows asks for the icon at the taskbar's scale, so it is drawn
//! from `osprey_ui::icon` at that size, in the taskbar theme's ink.

use std::ffi::c_void;

use osprey_ui::tray::Theme;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, HICON, ICONINFO, SM_CXSMICON,
};

/// The icon's id among this window's icons. There is only one.
const ID: u32 = 1;

/// Adds the icon, or updates it when the shell still has it. Tray messages arrive at `hwnd` as
/// `callback`, in the `NOTIFYICON_VERSION_4` form. False when the shell is not running yet:
/// `TaskbarCreated` comes once it is.
pub fn add(hwnd: HWND, icon: HICON, tip: &str, callback: u32) -> bool {
    let mut data = data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = callback;
    data.hIcon = icon;
    // szTip holds 127 units and a NUL.
    for (slot, unit) in data.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *slot = unit;
    }
    // SAFETY: `data` is a filled NOTIFYICONDATAW with its size set.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool()
        // An icon the shell kept, as after a DPI change, refuses NIM_ADD.
        || unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool();
    if added {
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: as above.
        let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    }
    added
}

/// Swaps the icon's image, as after a theme change.
pub fn set_icon(hwnd: HWND, icon: HICON) -> bool {
    let mut data = data(hwnd);
    data.uFlags = NIF_ICON;
    data.hIcon = icon;
    // SAFETY: `data` is a filled NOTIFYICONDATAW with its size set.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
}

/// Changes the icon's tooltip.
pub fn set_tip(hwnd: HWND, tip: &str) {
    let mut data = data(hwnd);
    data.uFlags = NIF_TIP | NIF_SHOWTIP;
    // szTip holds 127 units and a NUL.
    for (slot, unit) in data.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *slot = unit;
    }
    // SAFETY: `data` is a filled NOTIFYICONDATAW with its size set.
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

/// Shows `text` beside the icon, as Windows shows a notification. For what a key press on its
/// own cannot show, such as why Ctrl+F1 did nothing.
pub fn balloon(hwnd: HWND, text: &str) {
    let mut data = data(hwnd);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_INFO;
    // szInfo holds 255 units and a NUL, szInfoTitle 63.
    for (slot, unit) in data.szInfo.iter_mut().zip(text.encode_utf16().take(255)) {
        *slot = unit;
    }
    for (slot, unit) in data.szInfoTitle.iter_mut().zip(osprey_ui::PRODUCT.encode_utf16()) {
        *slot = unit;
    }
    // SAFETY: `data` is a filled NOTIFYICONDATAW with its size set.
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

pub fn remove(hwnd: HWND) {
    let data = data(hwnd);
    // SAFETY: `data` names this window's icon.
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
}

/// Where the icon is on screen, in physical pixels. In the overflow area, this is its place
/// there.
pub fn rect(hwnd: HWND) -> Option<RECT> {
    let identifier = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ID,
        ..Default::default()
    };
    // SAFETY: `identifier` names this window's icon, with its size set.
    unsafe { Shell_NotifyIconGetRect(&identifier) }.ok()
}

/// A transfer's ring on the icon: the step out of `osprey_ui::icon::RING_STEPS`, and its colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ring {
    pub step: u32,
    pub accent: [u8; 3],
    /// Red, green, blue and alpha.
    pub track: [u8; 4],
}

/// The glyph at the notification area's size, in the ink of `theme`, inside `ring` during a
/// transfer. The caller owns the icon and frees it with `destroy`.
pub fn make_icon(theme: Theme, ring: Option<Ring>) -> Option<HICON> {
    // The notification area follows the scale of the taskbar's monitor. The system DPI is the
    // fallback, though it stays at its sign-in value.
    // SAFETY: no pointers.
    let dpi = crate::flyout::taskbar_dpi().unwrap_or_else(|| unsafe { GetDpiForSystem() });
    // SAFETY: no pointers.
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.clamp(16, 256);
    let pixels = match ring {
        None => osprey_ui::icon::bgra(size as u32, theme.ink()),
        Some(ring) => osprey_ui::icon::bgra_busy(size as u32, theme.ink(), ring.accent, ring.track, ring.step),
    };

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            // Negative: rows run from the top, as `osprey_ui::icon` writes them.
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: `info` describes a 32-bit top-down DIB, and `bits` receives its memory.
    let color = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: `color` is a bitmap this function created.
        let _ = unsafe { DeleteObject(color.into()) };
        return None;
    }
    // SAFETY: the DIB holds size * size 32-bit pixels, which is `pixels.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len()) };

    // The AND mask is all zero: the colour bitmap's alpha decides what shows. Rows of a
    // monochrome bitmap are padded to 16 bits.
    let stride = (size as usize).div_ceil(16) * 2;
    let zeros = vec![0u8; stride * size as usize];
    // SAFETY: `zeros` holds `size` rows of `stride` bytes.
    let mask = unsafe { CreateBitmap(size, size, 1, 1, Some(zeros.as_ptr().cast())) };

    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    // SAFETY: both bitmaps are valid. CreateIconIndirect copies them, so they go right after.
    let icon = unsafe { CreateIconIndirect(&icon_info) }.ok();
    // SAFETY: bitmaps this function created and no longer uses.
    unsafe {
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
    }
    icon
}

pub fn destroy(icon: HICON) {
    if !icon.is_invalid() {
        // SAFETY: an icon from `make_icon` that nothing uses any more.
        let _ = unsafe { DestroyIcon(icon) };
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ID,
        ..Default::default()
    }
}
