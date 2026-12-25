//! The flyout window's look and place: the transient system backdrop, rounded corners, and a
//! position next to the tray at the scale of the monitor it opens on.

use std::ffi::c_void;

use osprey_ui::tray::{self, PANEL_MARGIN, PANEL_WIDTH, Rect, Screen, Taskbar, Theme};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{ABM_GETTASKBARPOS, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, SWP_NOACTIVATE, SetWindowPos,
};
use windows::core::BOOL;

/// Rounded corners, the dark or light frame of `theme`, and, when `backdrop` asks for it, the
/// transient backdrop that Windows 11 22H2 flyouts use. True when the backdrop took: the client
/// area then shows it wherever the window paints black. False when transparency effects are
/// off or the build has no system backdrops, so the window paints the opaque panel colour. A
/// change from on to off at run time takes the backdrop and the extended frame away again.
pub fn style(hwnd: HWND, theme: Theme, backdrop: bool) -> bool {
    let _ = set_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
    let dark = BOOL::from(theme == Theme::Dark);
    let _ = set_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark);
    if backdrop && set_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_TRANSIENTWINDOW) {
        // The backdrop only shows through a frame that covers the whole client area.
        if extend_frame(hwnd, -1) {
            return true;
        }
    }
    let _ = set_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE);
    let _ = extend_frame(hwnd, 0);
    false
}

/// Extends the frame `margin` pixels into the client area on every side; -1 covers all of it.
fn extend_frame(hwnd: HWND, margin: i32) -> bool {
    let margins = MARGINS {
        cxLeftWidth: margin,
        cxRightWidth: margin,
        cyTopHeight: margin,
        cyBottomHeight: margin,
    };
    // SAFETY: `margins` is a valid MARGINS for this window.
    unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) }.is_ok()
}

/// Sizes and moves the flyout to open next to the tray icon at `anchor`, on the monitor that
/// holds the icon, at that monitor's scale, `height` DIPs tall. Run it again on `WM_DPICHANGED`,
/// instead of taking the suggested rectangle, which is scaled from the old size. Returns the DPI
/// it sized the flyout for, which the content must be drawn at to fill it.
pub fn place(hwnd: HWND, anchor: Option<RECT>, height: f32) -> Option<u32> {
    let taskbar = taskbar();
    let probe = anchor
        .or(taskbar.map(|taskbar| to_win(taskbar.rect)))
        .unwrap_or_else(cursor);
    // SAFETY: `probe` is a valid RECT.
    let monitor = unsafe { MonitorFromRect(&probe, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` has its size set, and MONITOR_DEFAULTTONEAREST always gives a monitor.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let dpi_x = monitor_dpi(monitor).unwrap_or(96);
    let screen = Screen {
        monitor: from_win(info.rcMonitor),
        work: from_win(info.rcWork),
        taskbar,
        anchor: anchor.map(from_win),
    };
    let rect = tray::flyout_rect(
        &screen,
        tray::scale(PANEL_WIDTH, dpi_x),
        tray::scale_up(height, dpi_x),
        tray::scale(PANEL_MARGIN, dpi_x),
    );
    // SAFETY: a window this thread owns.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOACTIVATE,
        )
    };
    Some(dpi_x)
}

/// The scale of the monitor that holds the taskbar, which the notification area follows. Unlike
/// `GetDpiForSystem`, which is fixed at sign-in, it follows a scale change.
pub fn taskbar_dpi() -> Option<u32> {
    let rect = to_win(taskbar()?.rect);
    // SAFETY: `rect` is a valid RECT.
    monitor_dpi(unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) })
}

fn monitor_dpi(monitor: HMONITOR) -> Option<u32> {
    let (mut dpi_x, mut dpi_y) = (0, 0);
    // SAFETY: both outputs are valid u32s.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.ok()?;
    (dpi_x != 0).then_some(dpi_x)
}

/// The taskbar's edge and rectangle, as the shell reports them.
fn taskbar() -> Option<Taskbar> {
    let mut data = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    // SAFETY: `data` has its size set. A zero return means the shell gave nothing.
    if unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut data) } == 0 {
        return None;
    }
    Some(Taskbar {
        edge: tray::Edge::from_abe(data.uEdge)?,
        rect: from_win(data.rc),
    })
}

fn cursor() -> RECT {
    let mut point = POINT::default();
    // SAFETY: `point` is a valid POINT. On failure it stays at the origin.
    let _ = unsafe { GetCursorPos(&mut point) };
    RECT {
        left: point.x,
        top: point.y,
        right: point.x + 1,
        bottom: point.y + 1,
    }
}

fn set_attribute<T>(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: &T) -> bool {
    // SAFETY: `value` points at a `T` of the size passed, the type each attribute documents.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attribute,
            (value as *const T).cast::<c_void>(),
            size_of::<T>() as u32,
        )
    }
    .is_ok()
}

fn from_win(rect: RECT) -> Rect {
    Rect::new(rect.left, rect.top, rect.right, rect.bottom)
}

fn to_win(rect: Rect) -> RECT {
    RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}
