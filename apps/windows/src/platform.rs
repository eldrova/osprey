//! Win32 platform layer: one instance, one tray icon, one flyout, drawn with Direct2D.
//!
//! The flyout window also owns the tray icon. It is a hidden top-level window, never a
//! message-only one, because only top-level windows get the shell's `TaskbarCreated` and
//! `WM_SETTINGCHANGE` broadcasts. The window procedure keeps its state in `Cell`s and never
//! holds a borrow across a Win32 call, since `ShowWindow`, `SetWindowPos` and the like call back
//! into it before they return. The panel's content lives in `VIEW`, under the same rule.
//!
//! The flyout paints only from `WM_PAINT`, and only a change asks for one: a show, a change of
//! the system's look or scale, new content, or a change of hover, press or focus. Nothing runs
//! on a timer, except one one-shot timer while a pairing code is on show or the 10-minute
//! visible mode is on, which ends them (`pairing`): neither the engine nor the OS says when
//! they run out. Idle, no timer is armed.
//!
//! The pointer and keyboard rules live in `osprey_ui::control`, and the panel lists its controls
//! with their roles and names, which `uia` exposes to UI Automation.
//!
//! The flyout closes when it loses the focus, but a press in another window that may start a
//! drag to it waits for its release (`osprey_ui::tray::Linger`). Only while it waits, or while the
//! flyout shows without the focus, does the window ask for raw mouse button input.

use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use osprey_core::engine::Event;
use osprey_ui::control::{self, ControlId, Interaction, Node, Response};
use osprey_ui::display::Color;
use osprey_ui::draw::{self, Frame};
use osprey_ui::look::Look;
use osprey_ui::network::{self, FirstRun, Warning};
use osprey_ui::panel::{self, Context, Device, DeviceStatus, Idle, PairPhase, Palette, Panel, Wheel};
use osprey_ui::receive::{APP_ID, Change as Received};
use osprey_ui::send::{Items, Routed};
use osprey_ui::tray::{self, Change, Linger, Theme, Toggle};
use osprey_ui::{Key, Language, NumberStyle, sendto};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT,
    RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BLACK_BRUSH, BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetStockObject,
    HBRUSH, HDC, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VK_DOWN, VK_END, VK_HOME, VK_LBUTTON, VK_LEFT, VK_MBUTTON, VK_RBUTTON,
    VK_BACK, VK_CONTROL, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP, VK_XBUTTON1,
    VK_XBUTTON2,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::Shell::{NIN_SELECT, NINF_KEY};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CS_HREDRAW, CS_VREDRAW, ChangeWindowMessageFilterEx,
    CreatePopupMenu, DestroyMenu, DestroyWindow, GetSystemMetrics, MF_STRING,
    SM_MENUDROPALIGNMENT, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, WM_CONTEXTMENU, WM_NULL,
    CreateWindowExW, DefWindowProcW, KillTimer, PBT_APMRESUMEAUTOMATIC, SetTimer, WM_CHAR,
    WM_POWERBROADCAST, WM_TIMER,
    DispatchMessageW, FindWindowW, GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowRect, GetWindowThreadProcessId, HICON, IDC_ARROW, IsWindowVisible, LoadCursorW, MSG,
    MSGFLT_ALLOW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow, TranslateMessage,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_INPUT,
    WM_CAPTURECHANGED, WM_CLOSE, WM_HOTKEY, WM_DESTROY, WM_DPICHANGED, WM_DWMCOLORIZATIONCOLORCHANGED,
    WM_ENDSESSION, WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETTINGCHANGE, WM_THEMECHANGED,
    WM_WTSSESSION_CHANGE, WNDCLASSEXW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::idle;
use crate::render::{Painted, Renderer, Rough};
use crate::control as remote;
use crate::discovery::{self, WM_DISCOVERY};
use crate::sending::{self, WM_SENDING};
use crate::firewall::{self, WM_FIREWALL};
use crate::toast::{self, WM_TOAST};
use crate::{
    dnd, flyout, locale, login, media, notify, pairing, pipe, receiving, shell, system, uia,
};

/// The flyout's window class. A second launch finds the first instance's window by it.
const CLASS: PCWSTR = w!("Osprey.Flyout");
/// Held for the life of the process. `Local\` makes it one instance per signed-in user.
const INSTANCE_MUTEX: PCWSTR = w!("Local\\Osprey.Instance");
/// Tray icon messages, in the `NOTIFYICON_VERSION_4` form.
const WM_TRAY: u32 = WM_APP + 1;
/// A second launch asks the running instance to open its flyout.
const WM_OPEN_PANEL: u32 = WM_APP + 2;
/// UI Automation's Invoke or Toggle on the control whose `ControlId::code` is in wParam (the
/// kind) and lParam (a device row's key).
pub(crate) const WM_ACTIVATE_CONTROL: u32 = WM_APP + 3;
/// UI Automation's SetFocus on the control whose code is in wParam and lParam.
pub(crate) const WM_FOCUS_CONTROL: u32 = WM_APP + 4;
// A device row's 64-bit key travels whole in lParam.
const _: () = assert!(size_of::<LPARAM>() == size_of::<u64>());
/// Enter or Space on the tray icon.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
const VK_ESCAPE: usize = 0x1B;
/// The sketch's idle panel height in DIPs, for a flyout whose content could not be laid out.
const FALLBACK_HEIGHT: f32 = 312.0;
/// The one timer, armed only while a pairing code is on show or visible mode is on.
const PAIRING_TIMER: usize = 1;
/// Ctrl+V in the code boxes.
const VK_V: usize = 0x56;
/// Where a Public network's warning leads: Windows 11's Network & internet page, which shows the
/// network in use with its Properties, where the profile is set.
const NETWORK_SETTINGS: &str = "ms-settings:network-status";

struct State {
    toggle: Cell<Toggle>,
    language: Cell<Language>,
    /// The message id of the shell's `TaskbarCreated` broadcast, 0 until registered.
    taskbar_created: Cell<u32>,
    /// The image the tray icon was last given. The shell keeps its own copy.
    icon: Cell<HICON>,
    /// Whether the system backdrop took, so the client area paints black to show it.
    backdrop: Cell<bool>,
    /// The theme changed while the flyout showed. DWM keeps a backdrop on show in the old
    /// theme, a pale mix, until the window shows again, so the flyout is the solid panel colour
    /// until then.
    solid: Cell<bool>,
    /// The system's look: themes, accent and the effects switches, with the app's own theme
    /// choice in place of the apps' theme. The content, the frame and the icon follow it.
    look: Cell<Look>,
    /// The head's light or dark choice, None to follow the system. Kept in `THEME_SETTING`.
    theme: Cell<Option<Theme>>,
    /// Whether a `WM_MOUSELEAVE` is asked for.
    tracking: Cell<bool>,
    /// The DPI the flyout was last sized for, 0 before the first placing. The content is
    /// drawn at it, so it fills the window even if the window's own DPI lags behind a move.
    dpi: Cell<u32>,
    /// The panel colour, for a flyout with no backdrop.
    brush: Cell<HBRUSH>,
    /// Where the pointer last was over the flyout, in client pixels, None once it left. Rows
    /// move under a still pointer when the list sorts again or scrolls, so hover is found
    /// again here.
    pointer: Cell<Option<LPARAM>>,
    /// Keeps the flyout through a press elsewhere that may start a drag to it.
    linger: Cell<Linger>,
    /// Whether raw mouse button input is asked for, which only lingering needs.
    watching: Cell<bool>,
    /// The tray ring's step during a transfer, None without one.
    ring: Cell<Option<u32>>,
    /// The session is locked: an open panel cannot be seen, so Asks get toasts.
    locked: Cell<bool>,
    /// Whether this quiet spell already gave the working set back.
    quiet: Cell<idle::Quiet>,
    /// The first half of a character outside the BMP, which `WM_CHAR` brings in two messages.
    high_surrogate: Cell<Option<u16>>,
}

thread_local! {
    static STATE: State = State {
        toggle: Cell::new(Toggle::default()),
        language: Cell::new(Language::default()),
        taskbar_created: Cell::new(0),
        icon: Cell::new(HICON::default()),
        backdrop: Cell::new(false),
        solid: Cell::new(false),
        look: Cell::new(Look::default()),
        theme: Cell::new(None),
        tracking: Cell::new(false),
        dpi: Cell::new(0),
        brush: Cell::new(HBRUSH::default()),
        pointer: Cell::new(None),
        linger: Cell::new(Linger::default()),
        watching: Cell::new(false),
        ring: Cell::new(None),
        locked: Cell::new(false),
        quiet: Cell::new(idle::Quiet::default()),
        high_surrogate: Cell::new(None),
    };
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

/// What the flyout shows and how it draws it.
struct View {
    /// What is laid out: a sample, or what `sending` makes of `idle`.
    panel: Panel,
    /// The devices and the idle view's own state. Sending decides when it shows.
    idle: Idle,
    /// False for `--sample`, whose panel never changes.
    live: bool,
    /// The engine did not start, which the idle view says in place of the drop hint.
    not_started: bool,
    /// The panel shows receiving: an Ask, a receive or its result. Sending runs behind it.
    receiving: bool,
    numbers: NumberStyle,
    /// The laid-out content and the scale it was painted at.
    frame: Frame,
    /// Hover, press and focus while the flyout is open.
    interaction: Interaction,
    /// Wheel movement short of a row.
    wheel: Wheel,
    /// None when Direct2D or DirectWrite could not start: the flyout then shows its backdrop.
    renderer: Option<Renderer>,
    /// The first run's explanation of the firewall prompt, which holds the engine back.
    first_run: FirstRun,
    /// What the engine starts with, kept while the explanation holds it back.
    pending: Option<(PathBuf, bool)>,
    /// Why devices may be missing, from the last firewall check.
    warning: Option<Warning>,
    /// The Open at login switch, read when the settings show; None when it cannot be read.
    login: Option<bool>,
    /// The last press on Open at login did not take.
    login_failed: bool,
}

pub fn run() {
    // The elevated copy that adds the firewall rule does only that: no instance, no window, no
    // engine. It runs in the same session, so it must not take the instance mutex either.
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.len() == 2 && args[1] == OsStr::new(network::ADD_RULE_ARG) {
        std::process::exit(firewall::add_rule());
    }
    // OLE, and with it a single-threaded apartment, for this UI thread before any window:
    // drag and drop needs OLE, UI Automation's providers use COM threading, and WinRT's
    // UISettings needs COM too.
    // SAFETY: once, before any COM use on this thread.
    let _ = unsafe { OleInitialize(None) };
    // Before any window exists, as the call requires. Per-monitor v2 gives the flyout each
    // monitor's own scale and real pixel coordinates.
    // SAFETY: a documented constant.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

    // Arguments may hold paths that are not valid Unicode, so they are read as they are.
    let send_paths = sendto::paths(args.iter().cloned());
    let _instance = match claim_instance() {
        Claim::First(instance) => Some(instance),
        Claim::Second => {
            // Send To: the paths go to the running instance, which opens its panel. If it is
            // not listening, its panel opens with nothing in it.
            let handed = send_paths
                .filter(|paths| !paths.is_empty())
                .zip(first_instance_window())
                .is_some_and(|(paths, flyout)| pipe::hand_over(flyout, &paths));
            if !handed {
                open_first_instance();
            }
            return;
        }
        // No mutex at all: running twice is better than not running.
        Claim::Unknown => None,
    };

    let language = locale::language();
    STATE.with(|state| state.language.set(language));
    let numbers = locale::number_style();
    // `--sample <name>` shows one of the sketch's states with its sample data, to compare the
    // panel on the PC with `scripts/render-panel.sh`. It starts no core, so discovery cannot
    // change it and no firewall prompt comes with it.
    let texts = args.into_iter().filter_map(|arg| arg.into_string().ok());
    let sample = panel::sample::from_args(texts, language, &numbers);
    let live = sample.is_none();
    let panel = sample.unwrap_or_else(|| Panel::Idle(Idle::default()));
    VIEW.with(|view| {
        view.replace(Some(View {
            panel,
            idle: Idle::default(),
            live,
            not_started: false,
            receiving: false,
            numbers,
            frame: Frame::default(),
            interaction: Interaction::default(),
            wheel: Wheel::default(),
            renderer: Renderer::new(language),
            first_run: FirstRun::Done,
            pending: None,
            warning: None,
            login: None,
            login_failed: false,
        }))
    });
    if live {
        // Before any window, so the windows and toasts go under the Start menu entry's id.
        toast::set_app_id();
    }
    let Some(hwnd) = create_window() else {
        return;
    };

    // SAFETY: a static name.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    STATE.with(|state| state.taskbar_created.set(taskbar_created));
    if taskbar_created != 0 {
        // An elevated run would otherwise never hear from a non-elevated Explorer.
        // SAFETY: a window this thread owns.
        let _ = unsafe { ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None) };
    }

    // Lock and unlock, so an Ask on a locked screen gets its toast. A registration that fails,
    // as one very early at sign-in can, leaves the panel the only place an Ask shows.
    // SAFETY: a window this thread owns, unregistered in WM_DESTROY.
    let _ = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) };
    STATE.with(|state| {
        state.theme.set(load_theme());
        state.look.set(read_look());
    });
    restyle(hwnd);
    // A shell that is not up yet, as at sign-in, sends TaskbarCreated once it is.
    show_icon(hwnd);
    // A sample starts no core, takes no drops and listens for no Send To.
    if live {
        sending::init(hwnd);
        dnd::register(hwnd);
        let data_dir = discovery::data_dir();
        let folder = receiving::init(&data_dir, discovery::downloads());
        // Asked once, before the engine starts, since the Discover answer carries it.
        let heif = media::reads_heif();
        let first_run = FirstRun::new(firewall::explained(&data_dir));
        with_view(|view| {
            view.first_run = first_run;
            view.pending = Some((folder.path, heif));
        });
        if first_run.shows() {
            // The engine's first listen is what makes Windows ask, so the explanation comes
            // first, and the engine waits for its answer.
            refresh(hwnd);
            apply(hwnd, update(Toggle::open), Open::Pointer);
        } else {
            start_core(hwnd);
        }
        remote::init(hwnd);
        pipe::listen();
        shell::ensure_send_to(&data_dir);
        shell::ensure_start_menu(APP_ID);
        toast::init(hwnd);
        if let Some(paths) = send_paths.filter(|paths| !paths.is_empty()) {
            route_outside(hwnd, paths.into_iter().map(PathBuf::from).collect());
        }
    }
    // A start with nothing on show is the first way into quiet: give the start-up pages back.
    trim_if_quiet();

    // Nothing runs between messages: no timers and no render loop while idle.
    let mut message = MSG::default();
    // SAFETY: `message` is a valid MSG. GetMessageW returns 0 on WM_QUIT and -1 on failure.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        // SAFETY: a message GetMessageW just filled.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Starts the engine and discovery with what `run` kept, once, then checks the firewall.
fn start_core(hwnd: HWND) {
    let Some((destination, heif)) = with_view(|view| view.pending.take()).flatten() else {
        return;
    };
    if !discovery::start(hwnd, destination, heif) {
        with_view(|view| view.not_started = true);
    }
    refresh(hwnd);
    firewall::check(hwnd);
}

/// The first run's explanation was answered: it never shows again, and the engine starts.
fn explanation_answered(hwnd: HWND) {
    firewall::mark_explained(&discovery::data_dir());
    start_core(hwnd);
}

/// What a firewall check found, or how an elevation ended.
fn firewall_reported(hwnd: HWND, kind: usize, value: isize) {
    match kind {
        firewall::CHECKED => {
            let warning = match value {
                firewall::PUBLIC => Some(Warning::PublicNetwork),
                firewall::BLOCKED => Some(Warning::Firewall),
                _ => None,
            };
            let changed = with_view(|view| std::mem::replace(&mut view.warning, warning) != warning)
                .unwrap_or(false);
            if changed {
                refresh(hwnd);
            }
        }
        firewall::ELEVATED => {
            // With the rule or without it: without, Windows' own prompt follows, as the
            // explanation said.
            if with_view(|view| view.first_run.elevated()).unwrap_or(false) {
                explanation_answered(hwnd);
            } else {
                firewall::check(hwnd);
            }
        }
        _ => {}
    }
}

/// Open at login pressed: the switch turns over, and reads again what the registry now holds.
fn toggle_login() {
    let Some(was) = with_view(|view| view.login).flatten() else {
        return;
    };
    let worked = login::set(!was);
    let now = login::opens_at_login();
    with_view(|view| {
        view.login_failed = !worked || now != Some(!was);
        view.login = now;
    });
}

struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the mutex handle this process created.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

enum Claim {
    First(Instance),
    Second,
    Unknown,
}

fn claim_instance() -> Claim {
    // SAFETY: default security and a static name.
    match unsafe { CreateMutexW(None, false, INSTANCE_MUTEX) } {
        Ok(handle) => {
            // The successful call reports an existing mutex through the last error, so read it
            // before anything else can change it.
            // SAFETY: no arguments.
            let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            let instance = Instance(handle);
            if existed { Claim::Second } else { Claim::First(instance) }
        }
        Err(_) => Claim::Unknown,
    }
}

/// The first instance's flyout window, found by its class.
fn first_instance_window() -> Option<HWND> {
    // SAFETY: a static class name and no title.
    unsafe { FindWindowW(CLASS, PCWSTR::null()) }.ok()
}

/// Opens the first instance's flyout, so launching the app again shows it. This is also the
/// way to open the panel with the tray icon out of view, to drag files onto it.
fn open_first_instance() {
    let Some(hwnd) = first_instance_window() else {
        return;
    };
    let mut process = 0;
    // SAFETY: `process` is a valid u32.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
    if process != 0 {
        // A launch a person started may take the foreground, and this hands that right on, so
        // the flyout can take focus and close when it loses it.
        // SAFETY: a process id.
        let _ = unsafe { AllowSetForegroundWindow(process) };
    }
    // SAFETY: posting carries no pointers.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_OPEN_PANEL, WPARAM(0), LPARAM(0)) };
}

fn create_window() -> Option<HWND> {
    // SAFETY: no name asks for this executable's module.
    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        // Any change of size repaints the whole panel, which is drawn as one piece.
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        // SAFETY: a system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `class` is filled, and its strings are static.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return None;
    }
    // A borderless popup with no taskbar button. It stays hidden until a click on the icon.
    // SAFETY: the class registered above.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .ok()
}

extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_TRAY => {
            // Version 4 puts the event in the low word of lParam.
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == NIN_SELECT || event == NIN_KEYSELECT {
                let now = system::now_ms();
                let open = if event == NIN_KEYSELECT { Open::Keyboard } else { Open::Pointer };
                apply(hwnd, update(|toggle| toggle.select(now)), open);
            } else if event == WM_CONTEXTMENU {
                // A right-click, Shift+F10 or the menu key on the icon.
                tray_menu(hwnd, tray::menu_anchor(wparam.0));
            }
            LRESULT(0)
        }
        WM_DISCOVERY => {
            let drained = discovery::drain();
            if let Some(rows) = drained.rows {
                show_devices(hwnd, rows);
            }
            let now = system::now_ms();
            let mut changed = false;
            for event in &drained.pairing {
                changed |= pairing::handle(event, now);
            }
            if changed {
                refresh(hwnd);
            }
            arm_timer(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PAIRING_TIMER => {
            pairing_expired(hwnd);
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            // A timer can come late after a sleep; the deadlines count the sleep.
            if wparam.0 as u32 == PBT_APMRESUMEAUTOMATIC {
                pairing_expired(hwnd);
            }
            default(hwnd, message, wparam, lparam)
        }
        // While a paired device's name is typed and its box has the focus, characters,
        // Backspace, Ctrl+V, Enter and Space belong to the box, ahead of the code boxes and the
        // keys of the controls; elsewhere they act on the focused control. Escape closes the box
        // wherever the focus is, and not the flyout.
        WM_CHAR if typing_in_name() => {
            if let Some(text) = typed_char(wparam.0 as u16)
                && pairing::type_name(&text)
            {
                refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == usize::from(VK_BACK.0) && typing_in_name() => {
            if pairing::backspace_name() {
                refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_V && ctrl_down() && typing_in_name() => {
            paste_name(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == usize::from(VK_RETURN.0) && typing_in_name() => {
            save_name(hwnd);
            LRESULT(0)
        }
        // A space comes as a character; the key itself must not press the focused control.
        WM_KEYDOWN | WM_KEYUP if wparam.0 == usize::from(VK_SPACE.0) && typing_in_name() => {
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE && rename_on_show() => {
            if pairing::cancel_rename() {
                let focus = focus_off_name_entry();
                refresh(hwnd);
                announce_focus(hwnd, focus);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            // Digits for the code boxes. Anything else, a pasted control code included, is
            // left out by the flow.
            if let Some(text) = char::from_u32(wparam.0 as u32).filter(char::is_ascii_digit)
                && entry_on_show()
                && pairing::type_text(&text.to_string())
            {
                refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == usize::from(VK_BACK.0) && entry_on_show() => {
            if pairing::backspace() {
                refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_V && ctrl_down() && entry_on_show() => {
            paste_code(hwnd);
            LRESULT(0)
        }
        WM_SENDING => {
            sending_drained(hwnd);
            LRESULT(0)
        }
        WM_TOAST => {
            toast_pressed(hwnd, wparam.0, lparam.0 as u64);
            LRESULT(0)
        }
        WM_FIREWALL => {
            firewall_reported(hwnd, wparam.0, lparam.0);
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == remote::HOTKEY as usize => {
            remote::toggle(hwnd, language());
            LRESULT(0)
        }
        remote::WM_CONTROL => {
            remote::drain(hwnd, language());
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            match wparam.0 as u32 {
                WTS_SESSION_LOCK => {
                    STATE.with(|state| state.locked.set(true));
                    remote::locked(hwnd, language());
                }
                WTS_SESSION_UNLOCK => STATE.with(|state| state.locked.set(false)),
                _ => {}
            }
            update_toasts();
            LRESULT(0)
        }
        WM_OPEN_PANEL => {
            apply(hwnd, update(Toggle::open), Open::Pointer);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 as u32) & 0xFFFF == WA_INACTIVE {
                focus_lost(hwnd);
            } else {
                // The flyout has the focus again: losing it is the plain rule once more.
                stop_lingering(hwnd);
            }
            default(hwnd, message, wparam, lparam)
        }
        WM_INPUT => {
            if let Some(flags) = raw_buttons(lparam) {
                raw_mouse(hwnd, flags);
            }
            // Raw input needs the default handling to free what it holds.
            default(hwnd, message, wparam, lparam)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE => {
            apply(hwnd, update(Toggle::close), Open::Pointer);
            LRESULT(0)
        }
        WM_KEYDOWN => match key(wparam) {
            Some(key) => {
                // Bit 30 says the key was already down: a held key repeating.
                let repeat = lparam.0 & (1 << 30) != 0;
                // Enter or Space on a focused row off screen only brings it back into view.
                interact(hwnd, |view| {
                    panel::key_down(&mut view.panel, &mut view.interaction, key, repeat)
                });
                LRESULT(0)
            }
            None => default(hwnd, message, wparam, lparam),
        },
        WM_KEYUP if key(wparam) == Some(control::Key::Space) => {
            interact(hwnd, |view| {
                panel::key_up(&mut view.panel, &mut view.interaction, control::Key::Space)
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            track_leave(hwnd);
            STATE.with(|state| state.pointer.set(Some(lparam)));
            let (x, y) = pointer(lparam);
            interact(hwnd, |view| {
                let at = view.frame.list().control_at(x, y);
                view.interaction.pointer_move(at)
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            STATE.with(|state| {
                state.tracking.set(false);
                state.pointer.set(None);
            });
            interact(hwnd, |view| view.interaction.pointer_leave());
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // The high word of wParam is the signed delta; the rules are `panel::Wheel`.
            let delta = i32::from(((wparam.0 >> 16) & 0xFFFF) as u16 as i16);
            scroll_rows(hwnd, delta);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // The capture brings the release back here even off the window, so a press
            // dragged away ends there.
            // SAFETY: a window this thread owns.
            unsafe { SetCapture(hwnd) };
            let (x, y) = pointer(lparam);
            interact(hwnd, |view| {
                let at = view.frame.list().control_at(x, y);
                view.interaction.pointer_down(at)
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = pointer(lparam);
            interact(hwnd, |view| {
                let at = view.frame.list().control_at(x, y);
                view.interaction.pointer_up(at)
            });
            // After the release is handled: releasing sends WM_CAPTURECHANGED, which cancels
            // a press still held.
            // SAFETY: no arguments.
            let _ = unsafe { ReleaseCapture() };
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            interact(hwnd, |view| view.interaction.pointer_cancel());
            LRESULT(0)
        }
        WM_ACTIVATE_CONTROL => {
            if let Some(id) = shown_control(wparam, lparam) {
                activate(hwnd, id);
            }
            LRESULT(0)
        }
        WM_FOCUS_CONTROL => {
            if let Some(id) = shown_control(wparam, lparam) {
                interact(hwnd, |view| view.interaction.focus_on(id));
            }
            LRESULT(0)
        }
        WM_GETOBJECT => uia::get_object(hwnd, wparam, lparam)
            .unwrap_or_else(|| default(hwnd, message, wparam, lparam)),
        // Alt+F4 closes the flyout, not the app.
        WM_CLOSE => {
            apply(hwnd, update(Toggle::close), Open::Pointer);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // The suggested rectangle scales the old size, so place the flyout afresh, and
            // paint at the new scale. A hidden flyout is placed and painted on its next show.
            // SAFETY: a window this thread owns.
            if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                let dpi = place(hwnd, height()).unwrap_or((wparam.0 & 0xFFFF) as u32);
                if with_view(|view| view.frame.set_scale(draw::scale(dpi))).unwrap_or(true) {
                    invalidate(hwnd);
                }
            }
            LRESULT(0)
        }
        // Light and dark, the accent, and the transparency and animation switches each come
        // with one of these. Which broadcast names which setting is not documented for all of
        // them, so every one reads the look again and redoes only what changed.
        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED | WM_THEMECHANGED => {
            refresh_look(hwnd);
            default(hwnd, message, wparam, lparam)
        }
        WM_ERASEBKGND => {
            erase(hwnd, HDC(wparam.0 as _));
            LRESULT(1)
        }
        WM_PAINT => {
            // Validating the region is what stops WM_PAINT coming back.
            let mut region = PAINTSTRUCT::default();
            // SAFETY: a window this thread owns, inside WM_PAINT.
            unsafe { BeginPaint(hwnd, &mut region) };
            let painted = paint(hwnd);
            // SAFETY: the paint BeginPaint started.
            let _ = unsafe { EndPaint(hwnd, &region) };
            if painted == Some(Painted::Lost) {
                // The graphics device was reset: one more paint makes a new target.
                invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                remote::shut(hwnd);
                toast::clear();
                notify::remove(hwnd);
                discovery::stop();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            dnd::revoke(hwnd);
            // SAFETY: the window registered in `run`; a failed registration makes this a no-op.
            let _ = unsafe { WTSUnRegisterSessionNotification(hwnd) };
            watch(hwnd, false);
            uia::disconnect(hwnd);
            remote::shut(hwnd);
            toast::clear();
            notify::remove(hwnd);
            discovery::stop();
            let (icon, brush) = STATE.with(|state| {
                (state.icon.take(), state.brush.take())
            });
            drop(VIEW.with(|view| view.try_borrow_mut().ok().and_then(|mut view| view.take())));
            notify::destroy(icon);
            delete_brush(brush);
            // SAFETY: no arguments.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ if message != 0 && message == STATE.with(|state| state.taskbar_created.get()) => {
            // Explorer restarted, or the taskbar's scale changed: add the icon again, drawn at
            // the scale of the taskbar's monitor.
            show_icon(hwnd);
            LRESULT(0)
        }
        _ => default(hwnd, message, wparam, lparam),
    }
}

/// Shows the tray icon's menu at `anchor` and acts on the item chosen.
///
/// The menu runs its own message loop, which calls back into the window procedure, so no
/// borrow is held across it.
fn tray_menu(hwnd: HWND, (x, y): (i32, i32)) {
    apply(hwnd, update(Toggle::close), Open::Pointer);
    let language = STATE.with(|state| state.language.get());
    // SAFETY: no arguments; the menu is destroyed below.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    for item in tray::MenuItem::ALL {
        let text: Vec<u16> = item.key().text(language).encode_utf16().chain([0]).collect();
        // SAFETY: the menu made above and a NUL-terminated string that outlives the call.
        let _ = unsafe {
            AppendMenuW(menu, MF_STRING, item.id() as usize, PCWSTR(text.as_ptr()))
        };
    }
    // SAFETY: a documented metric.
    let side = if unsafe { GetSystemMetrics(SM_MENUDROPALIGNMENT) } != 0 {
        TPM_RIGHTALIGN
    } else {
        TPM_LEFTALIGN
    };
    // Without the foreground the menu would not close on a click elsewhere, and the posted
    // message after it is the documented way to let it close on the next one.
    // SAFETY: a window this thread owns and the menu made above.
    let chosen = unsafe {
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            side | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            x,
            y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        chosen.0
    };
    match u32::try_from(chosen).ok().and_then(tray::MenuItem::from_id) {
        // WM_DESTROY does the cleanup: the engine stops, which cancels every transfer and
        // tells the peer, and the icon goes. WM_CLOSE only closes the flyout.
        // SAFETY: a window this thread owns, with no borrow held.
        Some(tray::MenuItem::Quit) => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        None => {}
    }
}

fn default(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the arguments this window procedure received.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Runs `change` on the toggle and stores it before any Win32 call, so a message sent back
/// during that call sees the new state.
fn update(change: impl FnOnce(&mut Toggle) -> Change) -> Change {
    STATE.with(|state| {
        let mut toggle = state.toggle.get();
        let result = change(&mut toggle);
        state.toggle.set(toggle);
        result
    })
}

/// How the flyout opens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    /// A click, a launch or Send To: it takes the focus.
    Pointer,
    /// Enter or Space on the tray icon, which also puts the focus, with its ring, on the first
    /// control.
    Keyboard,
    /// Without the focus, for a result a person should see while working elsewhere. What they
    /// type stays where it was, and must not land on a button.
    Quiet,
}

/// Shows or hides the flyout.
fn apply(hwnd: HWND, change: Change, open: Open) {
    match change {
        Change::Show => {
            discovery::panel_opened();
            // The network or the firewall may have changed since: no timer watches them.
            let core = with_view(|view| view.live && !view.first_run.shows()).unwrap_or(false);
            if core {
                firewall::check(hwnd);
            }
            // A code or visible mode that ran out while the timer was late ends before it shows.
            if pairing::expire(system::now_ms()) {
                refresh(hwnd);
            }
            arm_timer(hwnd);
            let opened = with_view(|view| {
                let order = panel::focus_order(&view.panel);
                let response = view.interaction.opened(open == Open::Keyboard, &order);
                (response.focus_moved, view.interaction.focus)
            });
            // A show builds the backdrop afresh, so one left off for a theme change comes back.
            if STATE.with(|state| state.solid.replace(false)) {
                restyle(hwnd);
            }
            let height = relayout(hwnd).map_or(FALLBACK_HEIGHT, |laid| laid.height);
            place(hwnd, height);
            // The target was let go on hide, so the first paint after a show draws it all.
            invalidate(hwnd);
            if open == Open::Quiet {
                // SAFETY: a window this thread owns.
                let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
            } else {
                // A tray click gives this process the foreground, so the flyout takes focus
                // and can close when it loses it.
                // SAFETY: a window this thread owns.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            // SAFETY: no arguments.
            if unsafe { GetForegroundWindow() } != hwnd {
                // Shown without the focus, by choice or because the system kept it: no loss of
                // focus will close it, so the next press outside does.
                update_linger(|linger| linger.shown_inactive());
                watch(hwnd, true);
            }
            if let Some((true, Some(id))) = opened {
                uia::focus_changed(hwnd, id);
            }
            // The panel stands for every Ask now.
            update_toasts();
            // The toggle reads open now, so this only ends the quiet spell: without it the
            // next hide would find the spell already trimmed and give nothing back.
            trim_if_quiet();
        }
        Change::Hide => {
            // SAFETY: a window this thread owns.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            STATE.with(|state| {
                state.tracking.set(false);
                state.pointer.set(None);
            });
            stop_lingering(hwnd);
            // Items waiting for a device and a result on show go with the panel; a running
            // send stays, with its ring. Closing never answers an Ask, and a received link
            // stays, since nothing else can open it.
            if with_view(|view| view.receiving).unwrap_or(false) {
                sending::panel_closed_behind();
                if !receiving::has_asks() {
                    receiving::panel_closed(system::now_ms());
                }
            } else {
                sending::panel_closed();
            }
            with_view(|view| view.idle.drop_hot = false);
            // Closing the explanation answers nothing: any loss of focus closes the flyout, and
            // only Not now or Allow may start the engine. The `refresh` below keeps it on show
            // for the next open.
            let _ = with_view(|view| view.first_run.closed());
            // A code must not stay usable with nothing on show, and the panel opens again on
            // the devices, not on the settings.
            pairing::give_way(system::now_ms());
            arm_timer(hwnd);
            refresh(hwnd);
            // A hidden flyout holds no graphics device, and opens again with nothing hovered,
            // pressed or focused.
            with_view(|view| {
                view.interaction.closed();
                view.wheel.reset();
                if let Some(renderer) = view.renderer.as_mut() {
                    renderer.release_target();
                }
            });
            trim_if_quiet();
        }
        Change::Stay => {}
    }
}

/// Puts discovery's rows in the idle panel. An open flyout lays out again and changes height; a
/// closed one only keeps the model, for its next show. Any other state on show keeps them for
/// later stories, which bring the idle view back. Rows are keyed by their device, so hover,
/// press and focus stay with it when the list sorts again, and leave with it.
fn show_devices(hwnd: HWND, devices: Vec<Device>) {
    let changed = with_view(|view| {
        if view.idle.devices == devices {
            return false;
        }
        view.idle.devices = devices;
        true
    })
    .unwrap_or(false);
    if changed {
        refresh(hwnd);
    }
}

/// Makes the panel again from the idle view and what sending shows, and, when it changed and
/// the flyout is open, lays it out, places and repaints it. The tray ring follows. A sample's
/// panel never changes.
fn refresh(hwnd: HWND) {
    let language = STATE.with(|state| state.language.get());
    let now = system::now_ms();
    let (changed, preview) = with_view(|view| {
        if !view.live {
            return (false, false);
        }
        // An Ask or a receive beats a send, which runs on behind it with its ring.
        let receive = sending::with_coordinator(|send| {
            receiving::panel(send, language, &view.numbers, now)
        })
        .flatten();
        view.receiving = receive.is_some();
        let shown = if view.receiving { receiving::shown_preview() } else { None };
        let preview = view.renderer.as_mut().is_some_and(|renderer| renderer.set_preview(shown));
        // Then a send, then pairing or the settings view, then the idle view, as on macOS.
        let sends = sending::with_coordinator(|send| send.flow.status().is_some()).unwrap_or(false);
        // The panel is made again on every refresh, so a scrolled list keeps its place.
        let settings_row = match &view.panel {
            Panel::Settings(settings) => settings.first_row,
            _ => 0,
        };
        let nearby_row = match &view.panel {
            Panel::Pair(pair) => pair.first_row,
            _ => 0,
        };
        let folder = receiving::folder_name(language);
        let login = view.login;
        let login_failed = view.login_failed;
        let explanation = view.first_run.shows().then_some(Panel::Firewall);
        let next = explanation
            .or(receive)
            .or_else(|| (!sends).then(|| {
                pairing::panel(&view.idle.devices, &folder, (settings_row, nearby_row), language).map(|panel| {
                    match panel {
                        Panel::Settings(mut settings) => {
                            settings.open_at_login = login;
                            if login_failed && settings.notice.is_none() {
                                settings.notice =
                                    Some(Key::SettingsLoginFailed.text(language).to_owned());
                            }
                            Panel::Settings(settings)
                        }
                        other => other,
                    }
                })
            }).flatten())
            .unwrap_or_else(|| {
                let mut idle = view.idle.clone();
                idle.warning = view.warning;
                idle.visible_to_everyone = pairing::visible();
                if view.not_started && idle.notice.is_none() {
                    idle.notice = Some(Key::IdleNotStarted.text(language).to_owned());
                }
                sending::panel(&idle, language, &view.numbers)
            });
        if next == view.panel {
            return (false, preview);
        }
        // The code boxes take the focus when they come, without the ring unless the keyboard
        // was in use, so what a person types goes there and a screen reader says so.
        let entry = |panel: &Panel| {
            matches!(panel, Panel::Pair(pair) if matches!(pair.phase, PairPhase::Entry { .. }))
        };
        if entry(&next) && !entry(&view.panel) {
            view.interaction.focus = Some(ControlId::CodeEntry);
        }
        if std::mem::discriminant(&next) != std::mem::discriminant(&view.panel) {
            view.wheel.reset();
        }
        view.panel = next;
        // A control that went away can no longer be hovered, pressed or focused.
        let order = panel::focus_order(&view.panel);
        view.interaction.retain(&order);
        (true, preview)
    })
    .unwrap_or((false, false));
    // SAFETY: a window this thread owns.
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    if changed && visible
        && let Some(laid) = relayout(hwnd)
    {
        place(hwnd, laid.height);
        invalidate(hwnd);
        rehover(hwnd);
    } else if preview && visible {
        invalidate(hwnd);
    }
    update_ring(hwnd);
    update_toasts();
}

/// One toast for each Ask while nobody can see the panel, because it is closed or the session
/// is locked, as macOS keeps one notification.
fn update_toasts() {
    let Some(launch) = toast::launch() else {
        return;
    };
    let language = STATE.with(|state| state.language.get());
    let seen = STATE.with(|state| state.toggle.get().is_open() && !state.locked.get());
    let Some(numbers) = with_view(|view| view.numbers.clone()) else {
        return;
    };
    let wanted = receiving::toasts(seen, &launch, language, &numbers);
    let ids: Vec<u64> = wanted.iter().map(|(id, _)| *id).collect();
    toast::sync(&ids, |id| wanted.iter().find(|(wanted, _)| *wanted == id).map(|(_, xml)| xml.clone()));
}

/// What a change of receiving does to the panel. An Ask or a result opens it without the
/// focus, so what a person types cannot land on Accept. An Ask that went with nothing else on
/// show takes the panel with it.
fn receive_changed(hwnd: HWND, change: Received) {
    let open = STATE.with(|state| state.toggle.get().is_open());
    match change {
        Received::Attention if !open => apply(hwnd, update(Toggle::open), Open::Quiet),
        Received::Gone
            if open && !receiving::has_shown() && !sending::has_shown()
                && !pairing::has_shown() =>
        {
            apply(hwnd, update(Toggle::close), Open::Pointer);
        }
        _ => {}
    }
}

/// A press on a toast.
fn toast_pressed(hwnd: HWND, action: usize, id: u64) {
    match action {
        toast::OPEN => apply(hwnd, update(Toggle::open), Open::Pointer),
        toast::ACCEPT | toast::DECLINE => {
            let accept = action == toast::ACCEPT;
            if let Some(change) = receiving::answer(id, accept, system::now_ms()) {
                discovery::respond(id, accept);
                refresh(hwnd);
                receive_changed(hwnd, change);
            }
        }
        _ => {}
    }
}

/// Accept or Decline on the panel, for the Ask on show, once it has been on show long enough.
fn answer_shown(hwnd: HWND, accept: bool) {
    if let Some((id, change)) = receiving::press(accept, system::now_ms()) {
        discovery::respond(id, accept);
        refresh(hwnd);
        receive_changed(hwnd, change);
    }
}

fn receiving_on_show() -> bool {
    with_view(|view| view.receiving).unwrap_or(false)
}

/// Keeps the idle view's scroll when the panel on show scrolled, since the panel is made again
/// from it.
fn keep_scroll(view: &mut View) {
    if let Panel::Idle(idle) = &view.panel {
        view.idle.first_row = idle.first_row;
    }
}

/// Scrolls the device rows for a wheel delta, repaints, and finds what is under the pointer now.
fn scroll_rows(hwnd: HWND, delta: i32) {
    let moved = with_view(|view| {
        let rows = view.wheel.turn(delta);
        let moved = rows != 0 && panel::scroll(&mut view.panel, rows);
        keep_scroll(view);
        moved
    })
    .unwrap_or(false);
    if !moved {
        return;
    }
    if relayout(hwnd).is_some_and(|laid| laid.changed) {
        invalidate(hwnd);
    }
    rehover(hwnd);
}

/// Finds what is under a still pointer after the rows moved under it.
fn rehover(hwnd: HWND) {
    let Some(lparam) = STATE.with(|state| state.pointer.get()) else {
        return;
    };
    let (x, y) = pointer(lparam);
    interact(hwnd, |view| {
        let at = view.frame.list().control_at(x, y);
        view.interaction.pointer_move(at)
    });
}

/// Runs an input through the view's interaction state, then scrolls a newly focused row into
/// view, repaints only if the drawing changed, tells UI Automation where the focus went, and
/// acts on a control that was set off.
fn interact(hwnd: HWND, input: impl FnOnce(&mut View) -> Response) {
    let Some((response, focus)) = with_view(|view| {
        let response = input(view);
        if response.focus_moved
            && let Some(id) = view.interaction.focus
        {
            panel::reveal(&mut view.panel, id);
        }
        // A key may have scrolled the list too, to bring a focused row back into view.
        keep_scroll(view);
        (response, view.interaction.focus)
    }) else {
        return;
    };
    if (response.changed || response.focus_moved)
        && relayout(hwnd).is_some_and(|laid| laid.changed)
    {
        invalidate(hwnd);
    }
    if response.focus_moved
        && let Some(id) = focus
    {
        uia::focus_changed(hwnd, id);
    }
    if let Some(id) = response.activated {
        activate(hwnd, id);
    }
}

/// What a control does when it is set off. Pairing and the settings view take every press
/// while they show, since their Close, Cancel, Retry and device rows mean something else
/// there. Close lets a result go and closes the panel, unless something else waited behind a
/// received result.
fn activate(hwnd: HWND, id: ControlId) {
    let live = with_view(|view| view.live).unwrap_or(false);
    if live && activate_pairing(hwnd, id) {
        return;
    }
    if id == ControlId::Close {
        if receiving_on_show() && receiving::has_result() {
            receiving::dismiss(system::now_ms());
            refresh(hwnd);
            // Another Ask or result, or a send that waited behind this one, shows now.
            if !matches!(with_view(|view| view.panel.clone()), Some(Panel::Idle(_)) | None) {
                return;
            }
        }
        apply(hwnd, update(Toggle::close), Open::Pointer);
        return;
    }
    // A sample only shows a state: no dialog, no clipboard, no send.
    if !live {
        return;
    }
    let now = system::now_ms();
    match id {
        ControlId::ChooseFile => choose_file(hwnd),
        ControlId::SendClipboard => send_clipboard(hwnd),
        ControlId::Theme => flip_theme(hwnd),
        ControlId::Settings => {
            let login = login::opens_at_login();
            with_view(|view| {
                view.login = login;
                view.login_failed = false;
            });
            pairing::show_settings(true);
            refresh(hwnd);
        }
        ControlId::Later => {
            if with_view(|view| view.first_run.later()).unwrap_or(false) {
                explanation_answered(hwnd);
            }
        }
        // On the explanation, it holds the engine back until the elevated copy ends; on the
        // firewall warning, the check after it says whether the warning goes.
        ControlId::AllowFirewall => {
            let explaining = with_view(|view| view.first_run.shows()).unwrap_or(false);
            if !explaining || with_view(|view| view.first_run.allow()).unwrap_or(false) {
                firewall::elevate(hwnd);
            }
        }
        ControlId::NetworkSettings => {
            shell::open(OsStr::new(NETWORK_SETTINGS));
            apply(hwnd, update(Toggle::close), Open::Pointer);
        }
        ControlId::AddDevice => {
            pairing::begin(now);
            arm_timer(hwnd);
            refresh(hwnd);
        }
        ControlId::Visibility => {
            pairing::toggle_visible(now);
            arm_timer(hwnd);
            refresh(hwnd);
        }
        // A row click sends what waits for a device. With nothing waiting, an unpaired device's
        // row asks for its code, since a person who sees it show one reaches for its row.
        ControlId::Device(key) if sending::pick(key, &devices()) => refresh(hwnd),
        ControlId::Device(key) => {
            let unpaired = devices()
                .into_iter()
                .find(|device| device.key == key && device.status == DeviceStatus::Visible);
            if let Some(device) = unpaired {
                pairing::choose(&device, now);
                arm_timer(hwnd);
                refresh(hwnd);
            }
        }
        ControlId::Accept => answer_shown(hwnd, true),
        ControlId::Decline => answer_shown(hwnd, false),
        // Whichever transfer is on show gets the press. A receive's `ended` closes it.
        ControlId::Cancel if receiving_on_show() => {
            if let Some(id) = receiving::cancel() {
                discovery::cancel(id);
            }
        }
        ControlId::Cancel if sending::cancel() => refresh(hwnd),
        ControlId::Retry if sending::retry() => refresh(hwnd),
        ControlId::OpenFolder => {
            shell::open(receiving::shown_folder().as_os_str());
            apply(hwnd, update(Toggle::close), Open::Pointer);
        }
        // A link opens only on a person's press (FR-17), and not a press that came before the
        // link could be read.
        ControlId::OpenLink => {
            if let Some(link) = receiving::open_link(system::now_ms()) {
                shell::open(OsStr::new(&link));
                if receiving::shows_link() {
                    refresh(hwnd);
                } else {
                    apply(hwnd, update(Toggle::close), Open::Pointer);
                }
            }
        }
        _ => {}
    }
}

/// A press while pairing or the settings view shows. False when neither shows.
fn activate_pairing(hwnd: HWND, id: ControlId) -> bool {
    let Some(panel) = with_view(|view| view.panel.clone()) else {
        return false;
    };
    let now = system::now_ms();
    // A focus this press moves itself, told to UI Automation once the content holds it.
    let mut focus = None;
    match (&panel, id) {
        (Panel::Pair(_), ControlId::Cancel | ControlId::Close) => pairing::cancel(now),
        (Panel::Pair(_), ControlId::Retry) => pairing::begin(now),
        (Panel::Pair(pair), ControlId::Device(key)) => {
            if let Some(device) = pair.nearby.iter().find(|device| device.key == key) {
                pairing::choose(device, now);
            }
        }
        (Panel::Pair(_), _) => {}
        (Panel::Settings(_), ControlId::Back) => pairing::show_settings(false),
        (Panel::Settings(_), ControlId::ChangeFolder) => {
            choose_folder(hwnd);
            return true;
        }
        (Panel::Settings(settings), ControlId::AutoAccept(key)) => {
            if let Some(device) = settings.devices.iter().find(|device| device.key == key) {
                pairing::set_auto_accept(key, !device.auto_accept);
            }
        }
        (Panel::Settings(_), ControlId::Remove(key)) => pairing::forget(key),
        // Rename opens the row's box, and saves while it is open.
        (Panel::Settings(settings), ControlId::Rename(key)) => {
            if settings.renaming.as_ref().is_some_and(|renaming| renaming.key == key) {
                if pairing::save_name() && !pairing::renaming() {
                    focus = focus_off_name_entry();
                }
            } else {
                pairing::start_rename(key);
                if pairing::renaming() {
                    with_view(|view| view.interaction.focus = Some(ControlId::NameEntry(key)));
                    focus = Some(ControlId::NameEntry(key));
                }
            }
        }
        (Panel::Settings(_), ControlId::RemoveAll) => pairing::forget_all(),
        (Panel::Settings(_), ControlId::OpenAtLogin) => toggle_login(),
        (Panel::Settings(_), _) => {}
        _ => return false,
    }
    arm_timer(hwnd);
    // A removal changes the device rows too.
    let rows = discovery::rows();
    show_devices(hwnd, rows);
    refresh(hwnd);
    announce_focus(hwnd, focus);
    true
}

/// Arms the one timer for the earlier of the code's and visible mode's deadlines, or stops it
/// when neither runs.
fn arm_timer(hwnd: HWND) {
    match pairing::next_deadline() {
        Some(at) => {
            // At least 1 ms, at most what SetTimer takes; a late or early wake checks again.
            let wait = at.saturating_sub(system::now_ms()).clamp(1, 0x7FFF_FFFF) as u32;
            // SAFETY: a window this thread owns; the same id replaces the earlier timer.
            unsafe { SetTimer(Some(hwnd), PAIRING_TIMER, wait, None) };
        }
        None => {
            // SAFETY: as above; stopping a timer that is not set does nothing.
            let _ = unsafe { KillTimer(Some(hwnd), PAIRING_TIMER) };
        }
    }
}

/// The timer fired or the PC woke: end what ran out, and arm for what is left.
fn pairing_expired(hwnd: HWND) {
    if pairing::expire(system::now_ms()) {
        refresh(hwnd);
    }
    arm_timer(hwnd);
}

/// A paired device's rename box is on show in the settings view, with nothing over it.
fn rename_on_show() -> bool {
    pairing::renaming()
        && with_view(|view| {
            matches!(&view.panel, Panel::Settings(settings) if settings.renaming.is_some())
        })
        .unwrap_or(false)
}

/// The text of one `WM_CHAR` unit, holding back the first half of a surrogate pair until the
/// second comes. A lone half is dropped.
fn typed_char(unit: u16) -> Option<String> {
    STATE.with(|state| {
        if (0xD800..0xDC00).contains(&unit) {
            state.high_surrogate.set(Some(unit));
            return None;
        }
        let units = match state.high_surrogate.take() {
            Some(high) if (0xDC00..0xE000).contains(&unit) => vec![high, unit],
            _ => vec![unit],
        };
        String::from_utf16(&units).ok()
    })
}

/// Ctrl+V in the rename box: the clipboard's first line, read with nothing borrowed.
fn paste_name(hwnd: HWND) {
    let shell::Clipboard::Read { text: Some(text), .. } = shell::read_clipboard(hwnd) else {
        return;
    };
    let line = text.lines().next().unwrap_or_default();
    if pairing::type_name(line) {
        refresh(hwnd);
    }
}

/// Enter or Save in the rename box. The rows take the new name from a look-up made after it.
fn save_name(hwnd: HWND) {
    if pairing::save_name() {
        let focus = if pairing::renaming() { None } else { focus_off_name_entry() };
        let rows = discovery::rows();
        show_devices(hwnd, rows);
        refresh(hwnd);
        announce_focus(hwnd, focus);
    }
}

/// The rename box is on show and has the keyboard focus, or nothing has.
fn typing_in_name() -> bool {
    rename_on_show()
        && with_view(|view| {
            matches!(view.interaction.focus, None | Some(ControlId::NameEntry(_)))
        })
        .unwrap_or(false)
}

/// Tells UI Automation of a focus the app moved itself, after the content that holds it.
/// Never inside `with_view`.
fn announce_focus(hwnd: HWND, focus: Option<ControlId>) {
    if let Some(id) = focus {
        uia::focus_changed(hwnd, id);
    }
}

/// A closed rename box gives the focus to its row's Rename, so the keyboard keeps its place.
/// Returns the new focus, if it moved, for `announce_focus`.
fn focus_off_name_entry() -> Option<ControlId> {
    with_view(|view| match view.interaction.focus {
        Some(ControlId::NameEntry(key)) => {
            view.interaction.focus = Some(ControlId::Rename(key));
            view.interaction.focus
        }
        _ => None,
    })
    .flatten()
}

/// The code boxes are on show, so digits, Backspace and Ctrl+V go to them. An Ask can stand
/// over a pairing, and then they must not.
fn entry_on_show() -> bool {
    with_view(|view| {
        matches!(&view.panel, Panel::Pair(pair) if matches!(pair.phase, PairPhase::Entry { .. }))
    })
    .unwrap_or(false)
}

fn ctrl_down() -> bool {
    // SAFETY: no pointers. The high bit says the key is down.
    let state = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) };
    state < 0
}

/// Ctrl+V in the code boxes: the clipboard's digits, read with nothing borrowed, since the
/// clipboard can wait on another program while messages run.
fn paste_code(hwnd: HWND) {
    let shell::Clipboard::Read { text: Some(text), .. } = shell::read_clipboard(hwnd) else {
        return;
    };
    if pairing::paste(&text) {
        refresh(hwnd);
    }
}

/// Settings' Change: the folder received files go to, through the system's folder dialog, as
/// Choose File works. Asks from now on land there; one already running keeps its folder. The
/// panel closes for the dialog and comes back on the settings view.
fn choose_folder(hwnd: HWND) {
    apply(hwnd, update(Toggle::close), Open::Pointer);
    let language = STATE.with(|state| state.language.get());
    // A dialog given up comes back on the settings view too, as on macOS.
    if let Some(path) = shell::choose_folder(hwnd, Key::SettingsReceiveFolder.text(language)) {
        // What lands may be another folder than the one chosen, as for the exe's own.
        if let Some(path) = receiving::set_folder(&discovery::data_dir(), path, discovery::downloads()) {
            discovery::set_destination(path);
        }
    }
    pairing::show_settings(true);
    refresh(hwnd);
    apply(hwnd, update(Toggle::open), Open::Pointer);
}

/// Routes items to sending. A send that took them takes the panel from pairing and the
/// settings view, as on macOS, which also withdraws a code on show.
fn route(items: Items) -> Routed {
    let routed = sending::route(items, &devices());
    if routed != Routed::Refused {
        pairing::give_way(system::now_ms());
    }
    routed
}

/// The devices the idle view lists.
fn devices() -> Vec<Device> {
    with_view(|view| view.idle.devices.clone()).unwrap_or_default()
}

/// Choose File: the panel closes first, because the dialog takes the keyboard from it, and opens
/// again with the send. The dialog runs a message loop of its own, so drops, Send To and
/// discovery can all happen before it returns; routing checks again then.
fn choose_file(hwnd: HWND) {
    apply(hwnd, update(Toggle::close), Open::Pointer);
    let language = STATE.with(|state| state.language.get());
    let paths = shell::choose_files(hwnd, Key::IdleChooseFile.text(language));
    if paths.is_empty() {
        return;
    }
    route(Items::files(paths));
    refresh(hwnd);
    apply(hwnd, update(Toggle::open), Open::Pointer);
}

/// Send Clipboard: files, else a link, else text, else a picture. A clipboard another program holds open is
/// not empty, so it says nothing then.
fn send_clipboard(hwnd: HWND) {
    let shell::Clipboard::Read { files, text, image } = shell::read_clipboard(hwnd) else {
        return;
    };
    match Items::clipboard(files, text.as_deref(), image) {
        Some(items) => {
            route(items);
        }
        None => sending::clipboard_empty(),
    }
    refresh(hwnd);
}

/// Paths from Send To or a launch. As everything routed, they go straight out only to a lone
/// paired device; otherwise they wait for a row click. The panel opens either
/// way, on a running transfer too, since nothing else would say why nothing was sent.
fn route_outside(hwnd: HWND, paths: Vec<PathBuf>) {
    route(Items::files(paths));
    refresh(hwnd);
    apply(hwnd, update(Toggle::open), Open::Pointer);
}

/// What the other threads queued for sending: paths from Send To, the engine's events and
/// preparations.
fn sending_drained(hwnd: HWND) {
    let drained = sending::drain();
    let images_copied = drained.images_copied;
    let now = system::now_ms();
    let mut received = Vec::new();
    // Progress never opens the panel: it only redraws what shows, and the ring.
    let mut moved = false;
    for event in drained.received {
        let change = match event {
            Event::Progress { id, bytes_done, bytes_total, current_name, seconds_left } => {
                moved |= receiving::progress(id, bytes_done, bytes_total, current_name.as_deref(),
                    seconds_left);
                None
            }
            Event::Ask(ask) => {
                let kind = discovery::kind_of(&ask.device_id);
                receiving::ask(ask, false, kind, now)
            }
            Event::AutoAccepted(ask) => {
                let kind = discovery::kind_of(&ask.device_id);
                receiving::ask(ask, true, kind, now)
            }
            // An image goes to the clipboard first, off this thread, and comes back here with
            // the answer. Only an accepted receive's image is copied.
            Event::Ended(ended) if ended.image.is_some() && receiving::is_running(ended.id) => {
                sending::copy_image(ended);
                None
            }
            // Accepted text goes to the clipboard here, unseen, as FR-17 has it.
            Event::Ended(mut ended) => {
                ended.image = None;
                let copied = images_copied.iter().find(|(id, _)| *id == ended.id).map(|(_, copied)| *copied);
                receiving::ended(&ended, now, copied, |text| shell::write_clipboard(hwnd, text))
            }
            _ => None,
        };
        received.extend(change);
    }
    if !received.is_empty() {
        refresh(hwnd);
        for change in received {
            receive_changed(hwnd, change);
        }
    } else if moved {
        // Lays the panel out again only while it is open and its content changed, and redraws
        // the tray icon only when the ring's step did.
        refresh(hwnd);
    }
    if drained.changed {
        refresh(hwnd);
        // A send that did not go needs a person's attention: the panel opens without taking
        // the focus. A sent one can wait for the next opening.
        if sending::needs_attention() && !STATE.with(|state| state.toggle.get().is_open()) {
            apply(hwnd, update(Toggle::open), Open::Quiet);
        }
    }
    for paths in drained.paths {
        route_outside(hwnd, paths);
    }
    trim_if_quiet();
}

/// Gives the working set back once on each way into quiet (`idle::Quiet`): after a hide, and
/// after the last transfer ends behind a hidden flyout. A trim frees nothing: the pages go to
/// the system's standby list and fault back in when touched. No timer and no thread.
fn trim_if_quiet() {
    let now = idle::Activity {
        panel_open: STATE.with(|state| state.toggle.get().is_open()),
        transfer: sending::ring().is_some() || receiving::ring().is_some(),
        ask: receiving::has_asks(),
        pairing: pairing::next_deadline().is_some(),
    };
    let trim = STATE.with(|state| {
        let mut quiet = state.quiet.get();
        let trim = quiet.settle(now);
        state.quiet.set(quiet);
        trim
    });
    if trim {
        // SAFETY: the pseudo handle needs no closing, and (-1, -1) only asks for a trim.
        let _ = unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
    }
}

/// Whether a drag over the flyout could start a send now.
pub(crate) fn accepts_drop() -> bool {
    with_view(|view| view.live).unwrap_or(false) && sending::accepts_drop()
}

/// A drag came over the flyout. The drop zone lights up when files can go.
pub(crate) fn drag_entered(hwnd: HWND, accepted: bool) {
    update_linger(|linger| linger.drag_enter());
    if accepted {
        with_view(|view| view.idle.drop_hot = true);
        refresh(hwnd);
    }
}

/// The drag left the flyout, or was given up over it.
pub(crate) fn drag_left(hwnd: HWND) {
    with_view(|view| view.idle.drop_hot = false);
    refresh(hwnd);
    if update_linger(|linger| linger.drag_leave()) {
        close_for_focus(hwnd);
    }
}

/// Files were dropped on the flyout, None when the drop carried none that could go.
pub(crate) fn dropped(hwnd: HWND, paths: Option<Vec<PathBuf>>) {
    update_linger(|linger| linger.dropped());
    with_view(|view| view.idle.drop_hot = false);
    if let Some(paths) = paths {
        route(Items::files(paths));
    }
    refresh(hwnd);
}

/// Runs `change` on the linger state and stores it before any Win32 call.
fn update_linger<T>(change: impl FnOnce(&mut Linger) -> T) -> T {
    STATE.with(|state| {
        let mut linger = state.linger.get();
        let result = change(&mut linger);
        state.linger.set(linger);
        result
    })
}

/// The flyout lost the focus. A press elsewhere that may start a drag to it waits for its
/// release; anything else closes it at once.
fn focus_lost(hwnd: HWND) {
    if !STATE.with(|state| state.toggle.get().is_open()) {
        return;
    }
    let held = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .iter()
        // SAFETY: documented virtual keys. The high bit says the button is down now.
        .any(|button| unsafe { GetAsyncKeyState(i32::from(button.0)) } < 0);
    if update_linger(|linger| linger.focus_lost(held)) {
        close_for_focus(hwnd);
    } else {
        watch(hwnd, true);
    }
}

/// Closes the flyout as a loss of focus does, so the tray click that caused it does not open
/// it again.
fn close_for_focus(hwnd: HWND) {
    let now = system::now_ms();
    apply(hwnd, update(|toggle| toggle.focus_lost(now)), Open::Pointer);
}

fn stop_lingering(hwnd: HWND) {
    update_linger(|linger| linger.reset());
    watch(hwnd, false);
}

/// A mouse button went down or came up anywhere while lingering.
fn raw_mouse(hwnd: HWND, flags: u16) {
    if !update_linger(|linger| linger.watching()) {
        return;
    }
    let (down, up) = tray::raw_buttons(flags);
    if down && pointer_outside(hwnd) && update_linger(|linger| linger.pressed_outside()) {
        close_for_focus(hwnd);
        return;
    }
    if up && update_linger(|linger| linger.button_up()) {
        close_for_focus(hwnd);
    }
}

/// Whether the pointer is outside the flyout now.
fn pointer_outside(hwnd: HWND) -> bool {
    let mut point = windows::Win32::Foundation::POINT::default();
    let mut rect = RECT::default();
    // SAFETY: valid out pointers and a window this thread owns.
    unsafe {
        if GetCursorPos(&mut point).is_err() || GetWindowRect(hwnd, &mut rect).is_err() {
            return true;
        }
    }
    point.x < rect.left || point.x >= rect.right || point.y < rect.top || point.y >= rect.bottom
}

/// Asks for raw mouse input, even with the focus elsewhere, or stops it.
fn watch(hwnd: HWND, on: bool) {
    if STATE.with(|state| state.watching.get()) == on {
        return;
    }
    let device = RAWINPUTDEVICE {
        // Generic desktop controls, mouse.
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { hwnd } else { HWND::default() },
    };
    // SAFETY: one filled device entry and its size.
    let done = unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok();
    if done {
        STATE.with(|state| state.watching.set(on));
    }
}

/// The mouse button flags of a `WM_INPUT`, None for other input.
fn raw_buttons(lparam: LPARAM) -> Option<u16> {
    let mut input = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: a RAWINPUT buffer and its size; mouse input fits in it.
    let copied = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as _),
            RID_INPUT,
            Some((&mut input as *mut RAWINPUT).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if copied == u32::MAX || copied == 0 || input.header.dwType != RIM_TYPEMOUSE.0 {
        return None;
    }
    // SAFETY: a mouse event fills the mouse variant.
    Some(unsafe { input.data.mouse.Anonymous.Anonymous.usButtonFlags })
}

/// The control a posted code names, if the panel has it on show.
fn shown_control(wparam: WPARAM, lparam: LPARAM) -> Option<ControlId> {
    let id = ControlId::from_code(u32::try_from(wparam.0).ok()?, lparam.0 as u64)?;
    with_view(|view| view.frame.list().control(id).is_some())
        .unwrap_or(false)
        .then_some(id)
}

/// The panel key a virtual key stands for.
fn key(wparam: WPARAM) -> Option<control::Key> {
    let vk = u16::try_from(wparam.0).ok()?;
    Some(match vk {
        _ if vk == VK_TAB.0 => {
            // SAFETY: a documented virtual key. The high bit says it is down.
            if unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0 {
                control::Key::ShiftTab
            } else {
                control::Key::Tab
            }
        }
        _ if vk == VK_DOWN.0 || vk == VK_RIGHT.0 => control::Key::Next,
        _ if vk == VK_UP.0 || vk == VK_LEFT.0 => control::Key::Previous,
        _ if vk == VK_HOME.0 => control::Key::Home,
        _ if vk == VK_END.0 => control::Key::End,
        _ if vk == VK_RETURN.0 => control::Key::Enter,
        _ if vk == VK_SPACE.0 => control::Key::Space,
        _ => return None,
    })
}

/// The pointer's place in DIPs, from a mouse message's client coordinates, at the scale the
/// content was drawn at.
fn pointer(lparam: LPARAM) -> (f32, f32) {
    let x = f32::from((lparam.0 & 0xFFFF) as u16 as i16);
    let y = f32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
    let scale = scale();
    (x / scale, y / scale)
}

/// The scale the content is drawn at.
fn scale() -> f32 {
    match STATE.with(|state| state.dpi.get()) {
        0 => 1.0,
        dpi => draw::scale(dpi),
    }
}

/// Asks for one `WM_MOUSELEAVE`, so hover ends when the pointer leaves the flyout.
fn track_leave(hwnd: HWND) {
    if STATE.with(|state| state.tracking.replace(true)) {
        return;
    }
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: `track` has its size set, for a window this thread owns.
    if unsafe { TrackMouseEvent(&mut track) }.is_err() {
        STATE.with(|state| state.tracking.set(false));
    }
}

/// What UI Automation reads: the elements on show, the focused control and the scale.
pub(crate) struct Access<'a> {
    pub nodes: &'a [Node],
    pub focus: Option<ControlId>,
    pub scale: f32,
}

/// Runs `read` on the panel's elements, unless the view is being changed. Never call Win32 or
/// UI Automation inside it.
pub(crate) fn access<T>(read: impl FnOnce(&Access) -> T) -> Option<T> {
    let scale = scale();
    VIEW.with(|view| {
        let view = view.try_borrow().ok()?;
        let view = view.as_ref()?;
        Some(read(&Access {
            nodes: &view.frame.list().nodes,
            focus: view.interaction.focus,
            scale,
        }))
    })
}

/// The language of the app's text.
fn language() -> Language {
    STATE.with(|state| state.language.get())
}

/// Draws the icon in the taskbar's theme and adds it to the notification area.
fn show_icon(hwnd: HWND) {
    let fresh = make_icon();
    let (icon, old) = STATE.with(|state| match fresh {
        Some(icon) => (icon, state.icon.replace(icon)),
        None => (state.icon.get(), HICON::default()),
    });
    let tip = Key::StatusOpenPanel.text(STATE.with(|state| state.language.get()));
    notify::add(hwnd, icon, tip, WM_TRAY);
    notify::destroy(old);
}

/// The tray icon in the taskbar's theme, with the transfer's ring when one runs.
fn make_icon() -> Option<HICON> {
    let (look, step) = STATE.with(|state| (state.look.get(), state.ring.get()));
    let ring = step.map(|step| {
        let accent = Palette::with_accent(look.taskbar, look.accent).accent;
        let line = Palette::new(look.taskbar).line;
        notify::Ring {
            step,
            accent: [accent.r, accent.g, accent.b],
            track: [line.r, line.g, line.b, line.a],
        }
    });
    notify::make_icon(look.taskbar, ring)
}

/// Shows the transfer's progress on the tray icon, redrawing it only when the ring's step
/// changes.
fn update_ring(hwnd: HWND) {
    // A running send keeps the ring, as it did before receives had numbers; a receive fills it
    // when no send runs.
    let step = sending::ring().or_else(receiving::ring).map(osprey_ui::icon::ring_step);
    if STATE.with(|state| state.ring.replace(step)) == step {
        return;
    }
    if let Some(icon) = make_icon() {
        notify::set_icon(hwnd, icon);
        let old = STATE.with(|state| state.icon.replace(icon));
        notify::destroy(old);
    }
}

/// The app's light or dark choice, in the data folder: `light` or `dark`. No file, or anything
/// else, follows the system.
const THEME_SETTING: &str = "theme";

fn load_theme() -> Option<Theme> {
    let text = std::fs::read_to_string(discovery::data_dir().join(THEME_SETTING)).ok()?;
    Theme::from_setting(&text)
}

/// Saves the choice, or removes the file to follow the system. A failed write leaves the choice
/// for this run only.
fn save_theme(choice: Option<Theme>) {
    let dir = discovery::data_dir();
    let path = dir.join(THEME_SETTING);
    let _ = match choice {
        Some(theme) => std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(path, theme.setting())),
        None => std::fs::remove_file(path),
    };
}

/// The system's look, with the app's theme choice over the apps' theme. The tray icon keeps
/// the taskbar's theme.
fn read_look() -> Look {
    let mut look = system::look();
    look.apps = Theme::shown(look.apps, STATE.with(|state| state.theme.get()));
    look
}

/// The head's theme button: the panel turns to the other theme, and a choice equal to the
/// system's is dropped, so the panel follows the system again.
fn flip_theme(hwnd: HWND) {
    let system = system::app_theme();
    let choice = Theme::flipped(system, STATE.with(|state| state.theme.get()));
    STATE.with(|state| state.theme.set(choice));
    save_theme(choice);
    refresh_look(hwnd);
}

/// Reads the system's look again and redoes what changed: the icon, the frame, the content.
fn refresh_look(hwnd: HWND) {
    let new = read_look();
    let old = STATE.with(|state| state.look.replace(new));
    let redo = old.changes(&new);
    // SAFETY: a window this thread owns.
    if old.apps != new.apps && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        STATE.with(|state| state.solid.set(true));
    }
    // A ring also follows the accent.
    let ringed = STATE.with(|state| state.ring.get()).is_some();
    if (redo.icon || ringed && redo.any())
        && let Some(icon) = make_icon()
    {
        notify::set_icon(hwnd, icon);
        let old = STATE.with(|state| state.icon.replace(icon));
        notify::destroy(old);
    }
    if redo.frame {
        restyle(hwnd);
    } else if redo.layout && relayout(hwnd).is_some_and(|laid| laid.changed) {
        invalidate(hwnd);
    }
}

/// Applies the look to the flyout's frame, backdrop and fallback colour, and lays the content
/// out in it.
fn restyle(hwnd: HWND) {
    let (look, solid) = STATE.with(|state| (state.look.get(), state.solid.get()));
    let backdrop = flyout::style(hwnd, look.apps, look.backdrop() && !solid);
    let [red, green, blue] = look.apps.panel();
    let colour = COLORREF(u32::from(red) | u32::from(green) << 8 | u32::from(blue) << 16);
    // SAFETY: a plain colour.
    let brush = unsafe { CreateSolidBrush(colour) };
    let old = STATE.with(|state| {
        state.backdrop.set(backdrop);
        state.brush.replace(brush)
    });
    delete_brush(old);
    // The palette follows the look, so the content changes with it.
    let _ = relayout(hwnd);
    // SAFETY: a window this thread owns.
    let _ = unsafe { InvalidateRect(Some(hwnd), None, true) };
}

/// Runs `action` on the view, unless something already holds it. Never call Win32 inside it.
fn with_view<T>(action: impl FnOnce(&mut View) -> T) -> Option<T> {
    VIEW.with(|view| {
        let mut view = view.try_borrow_mut().ok()?;
        view.as_mut().map(action)
    })
}

/// The result of a layout.
struct Laid {
    /// The panel's height in DIPs.
    height: f32,
    /// Whether the drawing changed, so only a change asks for a paint.
    changed: bool,
}

/// Lays the panel out again in the system's look and language, with its hover, press and
/// focus. When its elements changed, UI Automation hears of it.
fn relayout(hwnd: HWND) -> Option<Laid> {
    let (language, look) = STATE.with(|state| (state.language.get(), state.look.get()));
    let (laid, elements_changed) = with_view(|view| {
        let measure: &dyn osprey_ui::display::Measure = match &view.renderer {
            Some(renderer) => renderer.measure(),
            None => &Rough,
        };
        let context = Context {
            language,
            numbers: &view.numbers,
            palette: look.palette(),
            measure,
            interaction: &view.interaction,
            reduce_motion: look.reduce_motion(),
        };
        let list = panel::layout(&view.panel, &context);
        let elements_changed = list.nodes != view.frame.list().nodes;
        let changed = view.frame.set_list(list);
        let laid = Laid {
            height: view.frame.list().height,
            changed,
        };
        (laid, elements_changed)
    })?;
    if elements_changed {
        uia::structure_changed(hwnd);
    }
    Some(laid)
}

/// Places the flyout by the tray and keeps the DPI it was sized for.
fn place(hwnd: HWND, height: f32) -> Option<u32> {
    let dpi = flyout::place(hwnd, notify::rect(hwnd), height)?;
    STATE.with(|state| state.dpi.set(dpi));
    Some(dpi)
}

/// The laid-out panel's height in DIPs.
fn height() -> f32 {
    with_view(|view| view.frame.list().height)
        .filter(|height| *height > 0.0)
        .unwrap_or(FALLBACK_HEIGHT)
}

/// Draws the panel. Clears to transparent where the backdrop shows through, and to the panel
/// colour where there is no backdrop, since there the frame is not extended and transparent
/// pixels would show black.
fn paint(hwnd: HWND) -> Option<Painted> {
    let (backdrop, look, dpi) =
        STATE.with(|state| (state.backdrop.get(), state.look.get(), state.dpi.get()));
    let background = if backdrop {
        None
    } else {
        let [red, green, blue] = look.apps.panel();
        Some(Color::rgb(red, green, blue))
    };
    with_view(|view| {
        let View {
            frame, renderer, ..
        } = view;
        let dpi = (dpi != 0).then_some(dpi);
        let painted = renderer.as_mut()?.paint(hwnd, frame.list(), dpi, background);
        if let Painted::Done { scale } = painted {
            frame.set_scale(scale);
        }
        Some(painted)
    })
    .flatten()
}

fn invalidate(hwnd: HWND) {
    // SAFETY: a window this thread owns. Leaving the background alone avoids a flash, since
    // the paint covers the whole client area.
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

/// Black where the backdrop shows through, else the panel colour.
fn erase(hwnd: HWND, hdc: HDC) {
    let (backdrop, brush) = STATE.with(|state| (state.backdrop.get(), state.brush.get()));
    let brush = if backdrop || brush.is_invalid() {
        // SAFETY: a stock object, never freed.
        HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0)
    } else {
        brush
    };
    let mut client = RECT::default();
    // SAFETY: a window this thread owns, and the DC Windows passed with WM_ERASEBKGND.
    unsafe {
        if GetClientRect(hwnd, &mut client).is_ok() {
            FillRect(hdc, &client, brush);
        }
    }
}

fn delete_brush(brush: HBRUSH) {
    if !brush.is_invalid() {
        // SAFETY: a brush `restyle` created that nothing selects.
        let _ = unsafe { DeleteObject(brush.into()) };
    }
}
