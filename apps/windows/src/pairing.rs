//! Pairing, the 10-minute visible mode and the settings view on Windows. The rules are
//! `osprey_ui::pair`, tested on the Mac, ports of macOS's `PairFlow` and `VisibleMode`; this
//! module holds their state on the UI thread and reaches the engine through `discovery::Core`.
//!
//! Neither the engine nor the OS says when a code or visible mode runs out, so the window keeps
//! one timer while a code is on show or visible mode is on, armed for the earlier deadline, and
//! none otherwise. `expire` runs on that timer, on resume and on every panel open, because a
//! timer can come late across a sleep.

use std::cell::RefCell;

use osprey_ui::pair::{self, Flow, Visible};
use osprey_ui::panel::{Device, Panel, Renaming, Settings};
use osprey_ui::{Key, Language};

use crate::discovery::{self, Core};

#[derive(Default)]
struct State {
    flow: Flow,
    visible: Visible,
    /// The settings view is on show in place of the idle view.
    settings: bool,
    /// A settings change that did not go through.
    notice: Option<Key>,
    /// The paired device whose name is being typed in the settings view.
    renaming: Option<Renaming>,
}

/// The most a name may hold, as the engine takes a device name (`session::name_in_range`):
/// 255 bytes of UTF-8.
const NAME_BYTES: usize = 255;

thread_local! {
    static PAIRING: RefCell<State> = RefCell::new(State::default());
}

/// Runs `action` with the state borrowed. It must not call into the window procedure; the
/// engine calls through `Core` borrow discovery's state, which is another cell.
fn with<T>(action: impl FnOnce(&mut State) -> T) -> Option<T> {
    PAIRING.with(|state| state.try_borrow_mut().ok().map(|mut state| action(&mut state)))
}

/// Add new device, and Try Again.
pub fn begin(now: u64) {
    with(|state| {
        state.settings = false;
        let State { flow, visible, .. } = state;
        flow.begin(now, &mut Core, visible);
    });
}

/// A press on a nearby device in the code view, or on an unpaired device's row in the idle view.
pub fn choose(device: &Device, now: u64) {
    with(|state| {
        state.settings = false;
        let State { flow, visible, .. } = state;
        flow.choose(device, now, &mut Core, visible);
    });
}

/// Digits typed into the code boxes. True when what shows changed.
pub fn type_text(text: &str) -> bool {
    with(|state| state.flow.type_text(text, &mut Core)).unwrap_or(false)
}

/// The clipboard's text pasted into the code boxes.
pub fn paste(text: &str) -> bool {
    with(|state| state.flow.paste(text, &mut Core)).unwrap_or(false)
}

pub fn backspace() -> bool {
    with(|state| state.flow.backspace()).unwrap_or(false)
}

/// Cancel or Close on a pairing.
pub fn cancel(now: u64) {
    with(|state| {
        let State { flow, visible, .. } = state;
        flow.cancel(now, &mut Core, visible);
    });
}

/// The engine's `paired` and `pair_failed`. True when what shows changed.
pub fn handle(event: &pair::Event, now: u64) -> bool {
    with(|state| {
        let State { flow, visible, .. } = state;
        flow.handle(event, now, &mut Core, visible)
    })
    .unwrap_or(false)
}

/// Ends a code or a visible mode that ran out. True when either did.
pub fn expire(now: u64) -> bool {
    with(|state| {
        let State { flow, visible, .. } = state;
        let code = flow.expire(now, &mut Core, visible);
        code | visible.expire(now, &mut Core)
    })
    .unwrap_or(false)
}

/// When the window's one timer should fire, if at all.
pub fn next_deadline() -> Option<u64> {
    with(|state| pair::next_deadline(&state.flow, &state.visible)).flatten()
}

/// The visible-to-everyone switch.
pub fn toggle_visible(now: u64) {
    with(|state| state.visible.toggle(now, &mut Core));
}

pub fn visible() -> bool {
    with(|state| state.visible.is_on()).unwrap_or(false)
}

pub fn show_settings(show: bool) {
    with(|state| {
        state.settings = show;
        state.notice = None;
        state.renaming = None;
    });
}

/// Rename in a paired device's row: the box starts with the name on show, and only one row is
/// renamed at a time.
pub fn start_rename(key: u64) {
    let Some(name) = discovery::paired()
        .and_then(|devices| devices.into_iter().find(|device| device.key == key))
        .map(|device| device.name.plain().to_owned())
    else {
        return;
    };
    with(|state| {
        state.notice = None;
        state.renaming = Some(Renaming { key, text: name });
    });
}

/// Characters typed or pasted into the rename box. Control and format characters are left out,
/// as a line break of a paste is, and the name stops at what the engine takes. True when what
/// shows changed.
pub fn type_name(text: &str) -> bool {
    with(|state| {
        let Some(renaming) = state.renaming.as_mut() else {
            return false;
        };
        let before = renaming.text.len();
        for c in text.chars() {
            if c.is_control() || osprey_ui::display::is_format_control(c) {
                continue;
            }
            if renaming.text.len() + c.len_utf8() > NAME_BYTES {
                break;
            }
            renaming.text.push(c);
        }
        renaming.text.len() != before
    })
    .unwrap_or(false)
}

/// Backspace in the rename box: the last character goes.
pub fn backspace_name() -> bool {
    with(|state| state.renaming.as_mut().and_then(|renaming| renaming.text.pop()).is_some())
        .unwrap_or(false)
}

/// Escape in the rename box. True when a rename was open.
pub fn cancel_rename() -> bool {
    with(|state| state.renaming.take().is_some()).unwrap_or(false)
}

/// Enter or Save: only spaces, or the device's own name, give the device its own name back, so
/// a name it later gives itself shows here. A refused name keeps the box with what was typed,
/// and says so. True when a rename was open.
pub fn save_name() -> bool {
    let Some(Renaming { key, text }) = with(|state| state.renaming.clone()).flatten() else {
        return false;
    };
    let name = text.trim();
    let own = discovery::paired()
        .and_then(|devices| devices.into_iter().find(|device| device.key == key))
        .map(|device| device.own_name.plain().to_owned());
    let given = !name.is_empty() && own.as_deref() != Some(name);
    let worked = discovery::set_name(key, given.then_some(name));
    with(|state| {
        state.notice = (!worked).then_some(Key::SettingsChangeFailed);
        if worked {
            state.renaming = None;
        }
    });
    true
}

/// The rename box is on show in the settings view.
pub fn renaming() -> bool {
    with(|state| state.settings && state.renaming.is_some()).unwrap_or(false)
}

/// A paired device's auto-accept switch.
pub fn set_auto_accept(key: u64, on: bool) {
    let worked = discovery::set_auto_accept(key, on);
    with(|state| state.notice = (!worked).then_some(Key::SettingsChangeFailed));
}

/// A paired device's Remove.
pub fn forget(key: u64) {
    let worked = discovery::forget(key);
    with(|state| {
        state.notice = (!worked).then_some(Key::SettingsChangeFailed);
        state.renaming = None;
    });
}

/// The settings view's Remove all devices.
pub fn forget_all() {
    let worked = discovery::forget_all();
    with(|state| {
        state.notice = (!worked).then_some(Key::SettingsChangeFailed);
        state.renaming = None;
    });
}

/// Pairing or the settings view is on show, so an Ask that went must not take the panel.
pub fn has_shown() -> bool {
    with(|state| state.flow.is_active() || state.settings).unwrap_or(false)
}

/// A send took the panel, or the panel closed: a code must not stay usable with nothing on
/// show, and the next opening shows the devices.
pub fn give_way(now: u64) {
    cancel(now);
    show_settings(false);
}

/// What the panel shows for pairing or the settings view, which come after a receive and a
/// send. `devices` are the idle view's, for the code view's nearby devices. `folder` is what a
/// person reads for the receive folder. The paired list is read each time, since a pairing or a
/// removal changes it. `rows` are where the settings list and the code view's nearby list were
/// scrolled to, so a rebuild keeps them.
pub fn panel(devices: &[Device], folder: &str, rows: (usize, usize), language: Language)
    -> Option<Panel> {
    let (first_row, nearby_row) = rows;
    with(|state| {
        if let Some(mut pair) = state.flow.panel(devices, language) {
            pair.first_row = nearby_row;
            return Some(Panel::Pair(pair));
        }
        if !state.settings {
            return None;
        }
        let (devices, notice) = match discovery::paired() {
            Some(devices) => (devices, state.notice),
            None => (Vec::new(), Some(Key::FailedStore)),
        };
        Some(Panel::Settings(Settings {
            devices,
            folder: folder.to_owned(),
            notice: notice.map(|key| key.text(language).to_owned()),
            first_row,
            // The platform fills in the Run key's state, which it reads when the settings show.
            open_at_login: None,
            renaming: state.renaming.clone(),
        }))
    })
    .flatten()
}
