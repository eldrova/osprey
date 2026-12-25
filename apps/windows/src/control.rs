//! Keyboard and mouse control of a paired Mac (docs/protocol.md section 5.11): Ctrl+F1 starts
//! it and Ctrl+F1 ends it.
//!
//! The rules live in `osprey_core::input::Capture` and `osprey_core::discovery::control_target`. This
//! module only feeds them: a hot key on the window, and while a session runs, low-level keyboard
//! and mouse hooks on a thread of their own, whose procedures look the key up, queue the event
//! and return, because Windows removes a hook that runs past `LowLevelHooksTimeout`.
//!
//! The person at the PC must never be left without input, so:
//! - Capture starts only once the Mac accepted (`control_started` with direction `controlling`).
//! - The hooks check `PASS` first. They set it themselves on Ctrl+F1 and whenever an event cannot
//!   be queued, which happens when the session ended or the link stalled, so input comes back
//!   even before the window thread hears of it.
//! - A switch of desktop (Ctrl+Alt+Del, a UAC prompt, the lock screen) ends the session, since
//!   keys let go on the other desktop never reach the hooks.
//! - The hot key stays registered: with an elevated window in front the hooks see nothing, but
//!   the hot key still arrives, and ends the session.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use osprey_core::engine::{Controller, Event};
use osprey_core::input::{self, Button, Capture, InputEvent, KeyAction};
use osprey_ui::Key;
use osprey_ui::Language;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MOD_CONTROL, MOD_NOREPEAT, MapVirtualKeyW, RegisterHotKey,
    UnregisterHotKey, VK_F1,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EVENT_SYSTEM_DESKTOPSWITCH, GetCursorPos, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW,
    SetCursorPos, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
    WINEVENT_OUTOFCONTEXT, WM_XBUTTONUP,
};

use crate::{discovery, notify};

/// The engine's control events and the hooks' stop, queued for the window thread.
pub const WM_CONTROL: u32 = WM_APP + 10;
/// The id of the Ctrl+F1 hot key on the window.
pub const HOTKEY: i32 = 1;

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static QUEUE: Mutex<Vec<Note>> = Mutex::new(Vec::new());
/// True while the hooks must let everything through.
static PASS: AtomicBool = AtomicBool::new(true);

enum Note {
    Started { id: u64 },
    Ended { id: u64, reason: Option<&'static str> },
    /// The hooks gave up. `asked` when the person pressed Ctrl+F1; otherwise an event could not
    /// be queued or the desktop switched, and a balloon says the session ended.
    HookStopped { asked: bool },
}

enum Phase {
    Idle,
    /// The engine dials and asks; nothing is captured yet.
    Asking { id: u64, name: String, controller: Controller },
    Capturing { id: u64, name: String, hooks: Hooks, restore: POINT },
}

struct Hooks {
    thread: u32,
    join: JoinHandle<()>,
}

thread_local! {
    static PHASE: RefCell<Phase> = const { RefCell::new(Phase::Idle) };
}

/// Registers Ctrl+F1 on the window. A key another app took leaves control off, and says nothing.
pub fn init(hwnd: HWND) {
    WINDOW.store(hwnd.0 as isize, Ordering::Release);
    // SAFETY: a window this thread owns; unregistered in `shut`.
    let _ = unsafe { RegisterHotKey(Some(hwnd), HOTKEY, MOD_CONTROL | MOD_NOREPEAT, u32::from(VK_F1.0)) };
}

/// Ends what runs and gives the hot key back, as the window goes.
pub fn shut(hwnd: HWND) {
    stop(hwnd, Language::default(), None);
    // SAFETY: the hot key `init` registered on this window.
    let _ = unsafe { UnregisterHotKey(Some(hwnd), HOTKEY) };
}

/// From the engine's thread: the events of this device's own control sessions.
pub fn post_core(event: Event) {
    let note = match event {
        Event::ControlStarted { id, direction: "controlling", .. } => Note::Started { id },
        Event::ControlEnded { id, direction: "controlling", reason, .. } => Note::Ended { id, reason },
        _ => return,
    };
    post(note);
}

fn post(note: Note) {
    QUEUE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(note);
    let hwnd = HWND(WINDOW.load(Ordering::Acquire) as *mut c_void);
    // SAFETY: posting carries numbers only; a window that is gone makes this fail.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_CONTROL, WPARAM(0), LPARAM(0)) };
}

/// Ctrl+F1: starts control of the paired Mac, or ends what runs or is being asked.
pub fn toggle(hwnd: HWND, language: Language) {
    let running = PHASE.with(|phase| !matches!(*phase.borrow(), Phase::Idle));
    if running {
        stop(hwnd, language, None);
        return;
    }
    let Some(target) = discovery::control_target() else {
        notify::balloon(hwnd, Key::ControlNoDevice.text(language));
        return;
    };
    // A look-up's `control` can be old: the Mac's switch changes no record. So this asks even
    // when it said no, and the refusal explains.
    let Some((id, controller)) = discovery::control(target.request) else {
        notify::balloon(hwnd, &Key::ControlEnded.filled(language, &[("peer", &target.name)]));
        return;
    };
    PHASE.with(|phase| *phase.borrow_mut() = Phase::Asking { id, name: target.name, controller });
}

/// Handles what the engine and the hooks queued.
pub fn drain(hwnd: HWND, language: Language) {
    let notes = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    for note in notes {
        match note {
            Note::Started { id } => accepted(hwnd, language, id),
            Note::Ended { id, reason } => {
                if current_id() == Some(id) {
                    stop(hwnd, language, Some(reason));
                }
            }
            Note::HookStopped { asked } => {
                if PHASE.with(|phase| matches!(*phase.borrow(), Phase::Capturing { .. })) {
                    // The engine's own `control_ended` comes after this, and finds nothing
                    // running, so the balloon is said here.
                    stop(hwnd, language, (!asked).then_some(None));
                }
            }
        }
    }
}

/// The session ends when the screen locks: the hooks see nothing on the secure desktop.
pub fn locked(hwnd: HWND, language: Language) {
    stop(hwnd, language, None);
}

fn current_id() -> Option<u64> {
    PHASE.with(|phase| match &*phase.borrow() {
        Phase::Idle => None,
        Phase::Asking { id, .. } | Phase::Capturing { id, .. } => Some(*id),
    })
}

/// The Mac took the session: capture from now.
fn accepted(hwnd: HWND, language: Language, id: u64) {
    let asking = PHASE.with(|phase| {
        let mut phase = phase.borrow_mut();
        match std::mem::replace(&mut *phase, Phase::Idle) {
            Phase::Asking { id: asked, name, controller } if asked == id => Some((name, controller)),
            other => {
                *phase = other;
                None
            }
        }
    });
    let Some((name, controller)) = asking else { return };
    let held = held_keys();
    let mut restore = POINT::default();
    // SAFETY: an out-parameter.
    let _ = unsafe { GetCursorPos(&mut restore) };
    let anchor = centre_of_monitor(restore);
    // The hooks measure each move from here, and keep the pointer here.
    // SAFETY: plain coordinates.
    let _ = unsafe { SetCursorPos(anchor.x, anchor.y) };
    let Some(hooks) = start_hooks(controller, Capture::new(held), anchor) else {
        // SAFETY: plain coordinates.
        let _ = unsafe { SetCursorPos(restore.x, restore.y) };
        discovery::cancel(id);
        notify::balloon(hwnd, &Key::ControlEnded.filled(language, &[("peer", &name)]));
        return;
    };
    notify::set_tip(hwnd, &Key::ControlActive.filled(language, &[("peer", &name)]));
    PHASE.with(|phase| *phase.borrow_mut() = Phase::Capturing { id, name, hooks, restore });
}

/// Lets input go back to the PC and ends the session. `ended` is the engine's reason when the
/// session ended by itself, which a balloon then explains; None when this device ended it.
fn stop(hwnd: HWND, language: Language, ended: Option<Option<&'static str>>) {
    PASS.store(true, Ordering::Release);
    let phase = PHASE.with(|phase| std::mem::replace(&mut *phase.borrow_mut(), Phase::Idle));
    let (id, name, asking) = match phase {
        Phase::Idle => return,
        // Dropping the controller ends the session.
        Phase::Asking { id, name, controller } => {
            drop(controller);
            (id, name, true)
        }
        Phase::Capturing { id, name, hooks, restore } => {
            // SAFETY: a thread this module started, with a message queue.
            let _ = unsafe { PostThreadMessageW(hooks.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = hooks.join.join();
            // SAFETY: plain coordinates.
            let _ = unsafe { SetCursorPos(restore.x, restore.y) };
            notify::set_tip(hwnd, Key::StatusOpenPanel.text(language));
            (id, name, false)
        }
    };
    discovery::cancel(id);
    if let Some(reason) = ended {
        let text = if reason == Some("not_allowed") {
            Key::ControlNotAllowed.filled(language, &[("peer", &name)])
        } else if asking {
            // Ended before the Mac said yes or no: an app on the Mac from before control closes
            // the connection at a message it does not know.
            Key::ControlNotStarted.filled(language, &[("peer", &name)])
        } else {
            Key::ControlEnded.filled(language, &[("peer", &name)])
        };
        notify::balloon(hwnd, &text);
    }
}

/// The HID usages of the keys down now, such as the hot key's own Control and F1.
fn held_keys() -> Vec<u16> {
    // 0x10 to 0x12 are Shift, Control and Alt without a side; their sided keys follow.
    (0x08u16..=0xFE)
        .filter(|vk| !(0x10..=0x12).contains(vk))
        // SAFETY: a plain key code.
        .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
        .filter_map(|vk| {
            // SAFETY: a plain key code.
            let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
            input::usage_of_scan((scan & 0xFF) as u16, scan & 0xFF00 == 0xE000)
        })
        .collect()
}

fn centre_of_monitor(point: POINT) -> POINT {
    // SAFETY: a plain point; the nearest monitor always exists.
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` has its size set.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return point;
    }
    let area = info.rcMonitor;
    POINT { x: area.left + (area.right - area.left) / 2, y: area.top + (area.bottom - area.top) / 2 }
}

// The hook thread.

struct HookState {
    controller: Controller,
    capture: Capture,
    anchor: POINT,
}

thread_local! {
    static HOOK: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Starts the hook thread and waits for its hooks. None when either hook was refused.
fn start_hooks(controller: Controller, capture: Capture, anchor: POINT) -> Option<Hooks> {
    let (ready, installed) = mpsc::channel();
    let join = thread::Builder::new()
        .name("osprey-control-hooks".to_owned())
        .spawn(move || run_hooks(HookState { controller, capture, anchor }, &ready))
        .ok()?;
    match installed.recv() {
        Ok(Some(thread)) => Some(Hooks { thread, join }),
        _ => {
            let _ = join.join();
            None
        }
    }
}

fn run_hooks(state: HookState, ready: &mpsc::Sender<Option<u32>>) {
    HOOK.with(|hook| *hook.borrow_mut() = Some(state));
    // SAFETY: this exe's own module.
    let module = unsafe { GetModuleHandleW(None) }.ok().map(Into::into);
    // SAFETY: procedures that live as long as the process; unhooked below on this thread.
    let keyboard = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0) };
    // SAFETY: as above.
    let mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0) };
    // Ctrl+Alt+Del, a UAC prompt and the lock screen switch to a desktop these hooks never see,
    // so a key let go there never reaches the Mac. The switch ends the session, and the Mac lets
    // go of everything it holds.
    // SAFETY: an out-of-context procedure that lives as long as the process, called on this
    // thread from its message loop; unhooked below on this thread.
    let switch = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_DESKTOPSWITCH,
            EVENT_SYSTEM_DESKTOPSWITCH,
            None,
            Some(desktop_switched),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    let (Ok(keyboard), Ok(mouse), false) = (keyboard.clone(), mouse.clone(), switch.is_invalid()) else {
        unhook([keyboard.ok(), mouse.ok()]);
        unhook_switch(switch);
        HOOK.with(|hook| hook.borrow_mut().take());
        let _ = ready.send(None);
        return;
    };
    let mut message = MSG::default();
    // Makes this thread's message queue, so WM_QUIT can reach it once `ready` says so.
    // SAFETY: `message` is a valid MSG.
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
    PASS.store(false, Ordering::Release);
    // SAFETY: no arguments.
    let _ = ready.send(Some(unsafe { GetCurrentThreadId() }));
    // The hooks run inside this loop.
    // SAFETY: `message` is a valid MSG. GetMessageW returns 0 on WM_QUIT and -1 on failure.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {}
    PASS.store(true, Ordering::Release);
    unhook([Some(keyboard), Some(mouse)]);
    unhook_switch(switch);
    // Drops the controller, which ends the session if nothing else did.
    HOOK.with(|hook| hook.borrow_mut().take());
}

fn unhook(hooks: [Option<HHOOK>; 2]) {
    for hook in hooks.into_iter().flatten() {
        // SAFETY: a hook this thread set.
        let _ = unsafe { UnhookWindowsHookEx(hook) };
    }
}

fn unhook_switch(switch: HWINEVENTHOOK) {
    if !switch.is_invalid() {
        // SAFETY: a hook this thread set.
        let _ = unsafe { UnhookWinEvent(switch) };
    }
}

unsafe extern "system" fn desktop_switched(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    give_up(false);
}

/// Input goes back to the PC at once, and the window thread ends the session. `asked` when the
/// person pressed Ctrl+F1.
fn give_up(asked: bool) {
    if !PASS.swap(true, Ordering::AcqRel) {
        post(Note::HookStopped { asked });
    }
}

/// Queues `event`. A full queue means the link stalled, and a closed one that the session ended:
/// either way the PC gets its input back, and the Mac lets go of what it holds.
fn send(state: &HookState, event: InputEvent) {
    if !state.controller.send(event) {
        give_up(false);
    }
}

extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && !PASS.load(Ordering::Acquire) {
        // SAFETY: for WH_KEYBOARD_LL, lParam points to a KBDLLHOOKSTRUCT for this call.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.flags.0 & LLKHF_INJECTED.0 == 0 {
            let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let usage = input::usage_of_scan(info.scanCode as u16, info.flags.0 & LLKHF_EXTENDED.0 != 0);
            let swallow = HOOK.with(|hook| {
                let mut hook = hook.borrow_mut();
                let Some(state) = hook.as_mut() else { return false };
                match state.capture.key(usage, down) {
                    KeyAction::Send(event) => {
                        send(state, event);
                        true
                    }
                    KeyAction::Swallow => true,
                    KeyAction::Pass => false,
                    KeyAction::Stop => {
                        give_up(true);
                        true
                    }
                }
            });
            if swallow {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: passes the call on with what it came with.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// The signed high word of `mouseData`: a wheel's step, or which X button.
fn high_word(data: u32) -> i16 {
    (data >> 16) as u16 as i16
}

extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && !PASS.load(Ordering::Acquire) {
        // SAFETY: for WH_MOUSE_LL, lParam points to an MSLLHOOKSTRUCT for this call.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if info.flags & LLMHF_INJECTED == 0 {
            let message = wparam.0 as u32;
            let swallow = HOOK.with(|hook| {
                let hook = hook.borrow();
                let Some(state) = hook.as_ref() else { return false };
                let button = |button, down| Some(InputEvent::Button { button, down });
                let event = match message {
                    WM_MOUSEMOVE => {
                        // Measured from where the pointer is, not from the anchor: an injected
                        // move, or one the hook never saw under an elevated window, can leave it
                        // elsewhere, and every later move would carry that distance.
                        let mut at = state.anchor;
                        // SAFETY: an out-parameter.
                        let _ = unsafe { GetCursorPos(&mut at) };
                        if at != state.anchor {
                            // SAFETY: plain coordinates. The move it makes is injected, so it
                            // passes this hook.
                            let _ = unsafe { SetCursorPos(state.anchor.x, state.anchor.y) };
                        }
                        let (dx, dy) = (info.pt.x - at.x, info.pt.y - at.y);
                        (dx != 0 || dy != 0).then_some(InputEvent::Move { dx, dy })
                    }
                    WM_LBUTTONDOWN => button(Button::Left, true),
                    WM_LBUTTONUP => button(Button::Left, false),
                    WM_RBUTTONDOWN => button(Button::Right, true),
                    WM_RBUTTONUP => button(Button::Right, false),
                    WM_MBUTTONDOWN => button(Button::Middle, true),
                    WM_MBUTTONUP => button(Button::Middle, false),
                    WM_XBUTTONDOWN | WM_XBUTTONUP => {
                        let which = if high_word(info.mouseData) == 1 { Button::Back } else { Button::Forward };
                        button(which, message == WM_XBUTTONDOWN)
                    }
                    WM_MOUSEWHEEL => Some(InputEvent::Wheel { dx: 0, dy: i32::from(high_word(info.mouseData)) }),
                    WM_MOUSEHWHEEL => Some(InputEvent::Wheel { dx: i32::from(high_word(info.mouseData)), dy: 0 }),
                    _ => return false,
                };
                if let Some(event) = event {
                    send(state, event);
                }
                true
            });
            if swallow {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: passes the call on with what it came with.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
