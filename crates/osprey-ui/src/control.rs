//! The panel's controls and how they respond: which one the pointer is over, which one is
//! pressed, which one has the keyboard focus, and what a click or a key does. `panel::layout`
//! draws these states and lists each control with its role and name, so the Windows app can hit
//! test, move the focus and expose UI Automation from one list. Nothing here touches the OS.

use crate::display::Bounds;

/// A control, by what it does. It stays the same across layouts, so hover, press and focus
/// survive a relayout, and UI Automation can find the control again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlId {
    Settings,
    /// A device row, by its device's `Device::key`, never by its place in the list: the list
    /// sorts again as devices come and go, and a press must set off the device it started on.
    Device(u64),
    AddDevice,
    ChooseFile,
    SendClipboard,
    /// The visible-to-everyone switch.
    Visibility,
    Decline,
    Accept,
    /// Cancels a transfer or a pairing.
    Cancel,
    Close,
    OpenFolder,
    Retry,
    /// Opens a received link, only on a person's press (FR-17).
    OpenLink,
    /// Back from the settings view.
    Back,
    /// The settings view's Change, for the receive folder.
    ChangeFolder,
    /// The six boxes a code is typed into.
    CodeEntry,
    /// A paired device's auto-accept switch in the settings view, by the device's key.
    AutoAccept(u64),
    /// A paired device's Remove in the settings view, by the device's key.
    Remove(u64),
    /// Opens the system's network settings, from the Public network warning.
    NetworkSettings,
    /// Adds the firewall rule, after Windows asks for elevation.
    AllowFirewall,
    /// Not now, on the first run's firewall explanation.
    Later,
    /// The settings view's Open at login switch.
    OpenAtLogin,
    /// The head's light and dark switch, beside Settings.
    Theme,
    /// The settings view's Remove all devices.
    RemoveAll,
    /// A paired device's Rename in the settings view, which saves while its name is typed.
    Rename(u64),
    /// The place a paired device's new name is typed, by the device's key.
    NameEntry(u64),
}

/// The kind codes of the keyed controls. Fixed ids are 1 to 21, in `FIXED` order, so a new one
/// goes at the end and no earlier id moves.
const DEVICE_KIND: u32 = 1000;
const AUTO_ACCEPT_KIND: u32 = 1001;
const REMOVE_KIND: u32 = 1002;
const RENAME_KIND: u32 = 1003;
const NAME_ENTRY_KIND: u32 = 1004;

/// The keyed controls: kind code, name prefix and constructor.
type Keyed = (u32, &'static str, fn(u64) -> ControlId);

const KEYED: [Keyed; 5] = [
    (DEVICE_KIND, "device-", ControlId::Device),
    (AUTO_ACCEPT_KIND, "auto-accept-", ControlId::AutoAccept),
    (REMOVE_KIND, "remove-", ControlId::Remove),
    (RENAME_KIND, "rename-", ControlId::Rename),
    (NAME_ENTRY_KIND, "name-entry-", ControlId::NameEntry),
];

const FIXED: [(ControlId, &str); 21] = [
    (ControlId::Settings, "settings"),
    (ControlId::AddDevice, "add-device"),
    (ControlId::ChooseFile, "choose-file"),
    (ControlId::SendClipboard, "send-clipboard"),
    (ControlId::Visibility, "visibility"),
    (ControlId::Decline, "decline"),
    (ControlId::Accept, "accept"),
    (ControlId::Cancel, "cancel"),
    (ControlId::Close, "close"),
    (ControlId::OpenFolder, "open-folder"),
    (ControlId::Retry, "retry"),
    (ControlId::OpenLink, "open-link"),
    (ControlId::Back, "back"),
    (ControlId::ChangeFolder, "change-folder"),
    (ControlId::CodeEntry, "code-entry"),
    (ControlId::NetworkSettings, "network-settings"),
    (ControlId::AllowFirewall, "allow-firewall"),
    (ControlId::Later, "later"),
    (ControlId::OpenAtLogin, "open-at-login"),
    (ControlId::Theme, "theme"),
    (ControlId::RemoveAll, "forget-all"),
];

impl ControlId {
    /// The kind code and key of a keyed control, None for a fixed one.
    fn keyed(self) -> Option<(u32, u64)> {
        match self {
            ControlId::Device(key) => Some((DEVICE_KIND, key)),
            ControlId::AutoAccept(key) => Some((AUTO_ACCEPT_KIND, key)),
            ControlId::Remove(key) => Some((REMOVE_KIND, key)),
            ControlId::Rename(key) => Some((RENAME_KIND, key)),
            ControlId::NameEntry(key) => Some((NAME_ENTRY_KIND, key)),
            _ => None,
        }
    }

    /// A kind and a key that fit a posted window message's two parameters, for UI Automation's
    /// calls: the kind, never 0, and a keyed control's device key, 0 for the rest. `from_code`
    /// reverses it.
    pub fn code(self) -> (u32, u64) {
        if let Some(keyed) = self.keyed() {
            return keyed;
        }
        let index = FIXED.iter().position(|(id, _)| *id == self).unwrap_or(0);
        (index as u32 + 1, 0)
    }

    pub fn from_code(kind: u32, key: u64) -> Option<ControlId> {
        if let Some((_, _, make)) = KEYED.iter().find(|(known, _, _)| *known == kind) {
            return Some(make(key));
        }
        let index = usize::try_from(kind.checked_sub(1)?).ok()?;
        FIXED.get(index).filter(|_| key == 0).map(|(id, _)| *id)
    }

    /// UI Automation's runtime id for the control, after `UiaAppendRuntimeId`: the kind, then a
    /// device's key in two halves, so a row's id follows its device as the list sorts again.
    pub fn runtime_id(self) -> [i32; 3] {
        let (kind, key) = self.code();
        let [a, b, c, d, e, f, g, h] = key.to_be_bytes();
        [kind as i32, i32::from_be_bytes([a, b, c, d]), i32::from_be_bytes([e, f, g, h])]
    }

    /// A stable name for UI Automation's `AutomationId` and the PNG tool's options, such as
    /// `accept`, or `device-` and the key in hex. Never shown to a person.
    pub fn name(self) -> String {
        if let Some((kind, key)) = self.keyed() {
            let prefix = KEYED.iter().find(|(known, _, _)| *known == kind).map_or("", |k| k.1);
            return format!("{prefix}{key:016x}");
        }
        FIXED
            .iter()
            .find(|(id, _)| *id == self)
            .map(|(_, name)| (*name).to_owned())
            .unwrap_or_default()
    }

    /// The reverse of `name`. A device's key may have fewer than 16 hex digits.
    pub fn parse(name: &str) -> Option<ControlId> {
        for (_, prefix, make) in KEYED {
            if let Some(key) = name.strip_prefix(prefix) {
                let hex = !key.is_empty() && key.len() <= 16
                    && key.bytes().all(|b| b.is_ascii_hexdigit());
                return hex.then(|| u64::from_str_radix(key, 16).ok()).flatten().map(make);
            }
        }
        FIXED.iter().find(|(_, known)| *known == name).map(|(id, _)| *id)
    }
}

/// A device's key from its advertised id, the 16 lowercase hex characters of its TXT `id`,
/// which is exactly 64 bits. Discovery keys its rows by that id, so no two rows share a key.
pub fn device_key(advertised_id: &str) -> Option<u64> {
    let valid = advertised_id.len() == 16
        && advertised_id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    valid.then(|| u64::from_str_radix(advertised_id, 16).ok()).flatten()
}

/// What an element is, for UI Automation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Button,
    /// A switch, which reads as on or off.
    CheckBox,
    /// Text that is not part of a control.
    Text,
    ProgressBar,
    /// A place to type, such as the pairing code's boxes.
    Edit,
}

/// One element the panel exposes to assistive technology, in reading order. A control has an
/// id; text has none. The name is the whole text, never the cut one on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub role: Role,
    pub name: String,
    pub bounds: Bounds,
    pub control: Option<ControlId>,
    /// A switch's state.
    pub toggled: Option<bool>,
    /// What a place to type holds, which UI Automation reads through a read-only Value pattern:
    /// the code entry's digits so far. None for every other node.
    pub value: Option<String>,
}

/// A key the panel acts on. The Windows app maps virtual keys to these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab,
    ShiftTab,
    /// Down and Right.
    Next,
    /// Up and Left.
    Previous,
    Home,
    End,
    Enter,
    Space,
}

/// The result of an input: whether the panel looks different, whether the focus moved (UI
/// Automation then raises its focus event), and the control a click or key set off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Response {
    pub changed: bool,
    pub focus_moved: bool,
    pub activated: Option<ControlId>,
}

impl Response {
    fn changed(changed: bool) -> Response {
        Response {
            changed,
            ..Response::default()
        }
    }
}

/// The pointer and keyboard state of the open panel. A press by the pointer shows only while
/// the pointer is over its control, as Windows buttons do, and sets the control off only if the
/// pointer is released over it. The focus ring shows only after keyboard use, like CSS
/// `:focus-visible`: a click moves the focus but hides the ring.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Interaction {
    pub hover: Option<ControlId>,
    pointer_press: Option<ControlId>,
    key_press: Option<ControlId>,
    pub focus: Option<ControlId>,
    pub focus_visible: bool,
}

impl Interaction {
    pub fn is_hovered(&self, id: ControlId) -> bool {
        self.hover == Some(id)
    }

    pub fn is_pressed(&self, id: ControlId) -> bool {
        self.key_press == Some(id) || (self.pointer_press == Some(id) && self.hover == Some(id))
    }

    /// Whether the focus ring shows on `id`.
    pub fn shows_focus(&self, id: ControlId) -> bool {
        self.focus_visible && self.focus == Some(id)
    }

    /// The panel opened. From the keyboard, as Enter on the tray icon, the first control takes
    /// the focus with its ring, so a keyboard user starts inside the panel.
    pub fn opened(&mut self, by_keyboard: bool, order: &[ControlId]) -> Response {
        *self = Interaction::default();
        if by_keyboard && let Some(first) = order.first() {
            self.focus = Some(*first);
            self.focus_visible = true;
            return Response {
                changed: true,
                focus_moved: true,
                activated: None,
            };
        }
        Response::default()
    }

    /// The panel closed: nothing stays hovered, pressed or focused.
    pub fn closed(&mut self) {
        *self = Interaction::default();
    }

    pub fn pointer_move(&mut self, at: Option<ControlId>) -> Response {
        let changed = self.hover != at;
        self.hover = at;
        Response::changed(changed)
    }

    pub fn pointer_leave(&mut self) -> Response {
        self.pointer_move(None)
    }

    /// The primary button went down over `at`. The control takes the focus, without its ring.
    pub fn pointer_down(&mut self, at: Option<ControlId>) -> Response {
        let before = self.clone();
        self.hover = at;
        self.pointer_press = at;
        let mut focus_moved = false;
        if let Some(id) = at {
            focus_moved = self.focus != Some(id);
            self.focus = Some(id);
        }
        self.focus_visible = false;
        Response {
            changed: *self != before,
            focus_moved,
            activated: None,
        }
    }

    /// The primary button came up over `at`.
    pub fn pointer_up(&mut self, at: Option<ControlId>) -> Response {
        let before = self.clone();
        let pressed = self.pointer_press.take();
        self.hover = at;
        Response {
            changed: *self != before,
            focus_moved: false,
            activated: pressed.filter(|id| Some(*id) == at),
        }
    }

    /// The pointer press ended without a release, as when the window lost the capture.
    pub fn pointer_cancel(&mut self) -> Response {
        Response::changed(self.pointer_press.take().is_some())
    }

    /// A key went down. `order` is the panel's focus order, from `panel::focus_order`. Tab
    /// wraps around; arrows, Home and End stop at the ends. Enter sets the focused control off
    /// at once; Space presses it until `key_up`, as Windows buttons do. `repeat` is a key held
    /// down, which moves the focus again but does not press again.
    pub fn key_down(&mut self, key: Key, repeat: bool, order: &[ControlId]) -> Response {
        let before = self.clone();
        let response = match key {
            Key::Tab => self.step(order, Step::Forward, true),
            Key::ShiftTab => self.step(order, Step::Back, true),
            Key::Next => self.step(order, Step::Forward, false),
            Key::Previous => self.step(order, Step::Back, false),
            Key::Home => self.jump(order.first().copied()),
            Key::End => self.jump(order.last().copied()),
            Key::Enter => {
                self.focus_visible = true;
                Response {
                    activated: self.focus.filter(|id| order.contains(id)),
                    ..Response::default()
                }
            }
            Key::Space => {
                self.focus_visible = true;
                if !repeat {
                    self.key_press = self.focus.filter(|id| order.contains(id));
                }
                Response::default()
            }
        };
        Response {
            changed: *self != before,
            ..response
        }
    }

    /// A key came up. Space sets off the control it pressed if that control still has the focus.
    pub fn key_up(&mut self, key: Key) -> Response {
        if key != Key::Space {
            return Response::default();
        }
        let Some(pressed) = self.key_press.take() else {
            return Response::default();
        };
        Response {
            changed: true,
            focus_moved: false,
            activated: (self.focus == Some(pressed)).then_some(pressed),
        }
    }

    /// The focus moved to `id` by UI Automation's `SetFocus`, which counts as keyboard use.
    pub fn focus_on(&mut self, id: ControlId) -> Response {
        let before = self.clone();
        let focus_moved = self.focus != Some(id);
        self.focus = Some(id);
        self.focus_visible = true;
        Response {
            changed: *self != before,
            focus_moved,
            activated: None,
        }
    }

    /// The panel's content changed: forget controls that no longer exist.
    pub fn retain(&mut self, order: &[ControlId]) -> Response {
        let before = self.clone();
        let keep = |id: &mut Option<ControlId>| {
            if id.is_some_and(|id| !order.contains(&id)) {
                *id = None;
            }
        };
        keep(&mut self.hover);
        keep(&mut self.pointer_press);
        keep(&mut self.key_press);
        keep(&mut self.focus);
        Response::changed(*self != before)
    }

    fn step(&mut self, order: &[ControlId], step: Step, wrap: bool) -> Response {
        let Some(last) = order.len().checked_sub(1) else {
            return Response::default();
        };
        let current = self.focus.and_then(|id| order.iter().position(|known| *known == id));
        let next = match (current, step) {
            (None, Step::Forward) => 0,
            (None, Step::Back) => last,
            (Some(index), Step::Forward) if index == last => {
                if wrap { 0 } else { last }
            }
            (Some(0), Step::Back) => {
                if wrap { last } else { 0 }
            }
            (Some(index), Step::Forward) => index + 1,
            (Some(index), Step::Back) => index - 1,
        };
        self.jump(Some(order[next]))
    }

    fn jump(&mut self, to: Option<ControlId>) -> Response {
        self.focus_visible = true;
        let Some(to) = to else {
            return Response::default();
        };
        let focus_moved = self.focus != Some(to);
        if focus_moved {
            // A key press belongs to the control that had the focus.
            self.key_press = None;
        }
        self.focus = Some(to);
        Response {
            changed: false,
            focus_moved,
            activated: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Step {
    Forward,
    Back,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [ControlId; 4] = [
        ControlId::Settings,
        ControlId::Device(0x0123_4567_89ab_cdef),
        ControlId::AddDevice,
        ControlId::Visibility,
    ];

    #[test]
    fn codes_and_names_round_trip() {
        let mut every: Vec<ControlId> = FIXED.iter().map(|(id, _)| *id).collect();
        for make in [ControlId::Device, ControlId::AutoAccept, ControlId::Remove, ControlId::Rename,
            ControlId::NameEntry] {
            every.extend([0, 1, 7, 511, 0x8000_0000_0000_0000, u64::MAX].map(make));
        }
        for id in &every {
            let (kind, key) = id.code();
            assert_eq!(ControlId::from_code(kind, key), Some(*id), "{id:?}");
            assert_eq!(ControlId::parse(&id.name()), Some(*id), "{id:?}");
            assert!(kind != 0, "{id:?}: 0 is no control");
        }
        assert_eq!(ControlId::from_code(0, 0), None);
        assert_eq!(ControlId::from_code(999, 0), None);
        assert_eq!(ControlId::from_code(1, 5), None, "a fixed control has no key");
        assert_eq!(ControlId::parse("bogus"), None);
        assert_eq!(ControlId::parse("device-"), None);
        assert_eq!(ControlId::parse("device-+1"), None);
        assert_eq!(ControlId::parse("device-10000000000000000"), None);
        assert_eq!(ControlId::parse("device-1"), Some(ControlId::Device(1)));
        let codes: std::collections::HashSet<(u32, u64)> = every.iter().map(|id| id.code()).collect();
        assert_eq!(codes.len(), every.len(), "codes are distinct");
        let runtime: std::collections::HashSet<[i32; 3]> =
            every.iter().map(|id| id.runtime_id()).collect();
        assert_eq!(runtime.len(), every.len(), "runtime ids are distinct");
    }

    #[test]
    fn a_device_key_is_its_advertised_id() {
        assert_eq!(device_key("0123456789abcdef"), Some(0x0123_4567_89ab_cdef));
        assert_eq!(device_key("ffffffffffffffff"), Some(u64::MAX));
        for bad in ["", "0123456789ABCDEF", "0123456789abcde", "0123456789abcdef0", "+123456789abcdef"] {
            assert_eq!(device_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hover_follows_the_pointer() {
        let mut state = Interaction::default();
        assert!(state.pointer_move(Some(ControlId::Accept)).changed);
        assert!(state.is_hovered(ControlId::Accept));
        assert!(!state.pointer_move(Some(ControlId::Accept)).changed, "no repaint for no change");
        assert!(state.pointer_leave().changed);
        assert_eq!(state.hover, None);
    }

    #[test]
    fn a_click_sets_off_the_control_it_started_and_ended_on() {
        let mut state = Interaction::default();
        let down = state.pointer_down(Some(ControlId::Accept));
        assert!(down.changed && down.focus_moved);
        assert!(state.is_pressed(ControlId::Accept));
        assert_eq!(state.focus, Some(ControlId::Accept));
        assert!(!state.shows_focus(ControlId::Accept), "a click hides the focus ring");
        let up = state.pointer_up(Some(ControlId::Accept));
        assert_eq!(up.activated, Some(ControlId::Accept));
        assert!(!state.is_pressed(ControlId::Accept));
    }

    #[test]
    fn a_press_dragged_off_shows_unpressed_and_does_nothing() {
        let mut state = Interaction::default();
        state.pointer_down(Some(ControlId::Accept));
        state.pointer_move(Some(ControlId::Decline));
        assert!(!state.is_pressed(ControlId::Accept), "off the control it looks unpressed");
        assert!(!state.is_pressed(ControlId::Decline), "a press belongs to one control");
        state.pointer_move(Some(ControlId::Accept));
        assert!(state.is_pressed(ControlId::Accept), "back over it, pressed again");
        assert_eq!(state.pointer_up(Some(ControlId::Decline)).activated, None);
        state.pointer_down(Some(ControlId::Accept));
        assert_eq!(state.pointer_up(None).activated, None);
        state.pointer_down(Some(ControlId::Accept));
        assert!(state.pointer_cancel().changed);
        assert_eq!(state.pointer_up(Some(ControlId::Accept)).activated, None,
            "a lost capture ends the press");
    }

    #[test]
    fn tab_visits_every_control_in_order_and_wraps() {
        let mut state = Interaction::default();
        let mut seen = Vec::new();
        for _ in 0..ORDER.len() {
            let response = state.key_down(Key::Tab, false, &ORDER);
            assert!(response.focus_moved && response.changed);
            seen.push(state.focus.unwrap());
        }
        assert_eq!(seen, ORDER);
        assert!(state.shows_focus(ControlId::Visibility));
        state.key_down(Key::Tab, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::Settings), "Tab wraps");
        state.key_down(Key::ShiftTab, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::Visibility), "Shift+Tab wraps back");
    }

    #[test]
    fn shift_tab_from_nothing_starts_at_the_end() {
        let mut state = Interaction::default();
        state.key_down(Key::ShiftTab, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::Visibility));
    }

    #[test]
    fn arrows_home_and_end_stop_at_the_ends() {
        let mut state = Interaction::default();
        state.key_down(Key::Home, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::Settings));
        let response = state.key_down(Key::Previous, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::Settings));
        assert!(!response.focus_moved);
        state.key_down(Key::Next, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::Device(0x0123_4567_89ab_cdef)));
        state.key_down(Key::End, false, &ORDER);
        state.key_down(Key::Next, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::Visibility));
    }

    #[test]
    fn a_keyboard_user_after_a_click_gets_the_ring_back() {
        let mut state = Interaction::default();
        state.pointer_down(Some(ControlId::Device(0x0123_4567_89ab_cdef)));
        state.pointer_up(Some(ControlId::Device(0x0123_4567_89ab_cdef)));
        assert!(!state.shows_focus(ControlId::Device(0x0123_4567_89ab_cdef)));
        state.key_down(Key::Tab, false, &ORDER);
        assert_eq!(state.focus, Some(ControlId::AddDevice), "Tab goes on from the clicked one");
        assert!(state.shows_focus(ControlId::AddDevice));
    }

    #[test]
    fn enter_sets_off_the_focused_control_at_once() {
        let mut state = Interaction::default();
        assert_eq!(state.key_down(Key::Enter, false, &ORDER).activated, None, "no focus");
        state.key_down(Key::Tab, false, &ORDER);
        assert_eq!(state.key_down(Key::Enter, false, &ORDER).activated,
            Some(ControlId::Settings));
    }

    #[test]
    fn space_presses_until_released() {
        let mut state = Interaction::default();
        state.key_down(Key::Tab, false, &ORDER);
        let down = state.key_down(Key::Space, false, &ORDER);
        assert!(down.changed && down.activated.is_none());
        assert!(state.is_pressed(ControlId::Settings), "pressed with no pointer over it");
        assert!(!state.key_down(Key::Space, true, &ORDER).changed, "a held key repeats nothing");
        assert_eq!(state.key_up(Key::Space).activated, Some(ControlId::Settings));
        assert!(!state.is_pressed(ControlId::Settings));
        assert_eq!(state.key_up(Key::Space), Response::default());
    }

    #[test]
    fn space_released_after_the_focus_moved_does_nothing() {
        let mut state = Interaction::default();
        state.key_down(Key::Tab, false, &ORDER);
        state.key_down(Key::Space, false, &ORDER);
        state.key_down(Key::Tab, false, &ORDER);
        assert!(!state.is_pressed(ControlId::Settings));
        assert_eq!(state.key_up(Key::Space).activated, None);
    }

    #[test]
    fn a_keyboard_open_focuses_the_first_control() {
        let mut state = Interaction::default();
        state.pointer_move(Some(ControlId::Accept));
        let response = state.opened(true, &ORDER);
        assert!(response.focus_moved);
        assert!(state.shows_focus(ControlId::Settings));
        assert_eq!(state.hover, None, "opening starts afresh");
        assert_eq!(state.opened(false, &ORDER), Response::default());
        assert_eq!(state, Interaction::default(), "a click open shows no focus");
        assert_eq!(state.opened(true, &[]), Response::default());
    }

    #[test]
    fn a_relayout_forgets_controls_that_went_away() {
        let mut state = Interaction::default();
        state.key_down(Key::End, false, &ORDER);
        state.pointer_move(Some(ControlId::Device(0x0123_4567_89ab_cdef)));
        assert!(state.retain(&[ControlId::Settings, ControlId::Visibility]).changed);
        assert_eq!(state.hover, None);
        assert_eq!(state.focus, Some(ControlId::Visibility), "a control that stays keeps it");
        assert!(!state.retain(&[ControlId::Visibility]).changed);
        state.retain(&[]);
        assert_eq!(state.focus, None);
    }

    #[test]
    fn automation_focus_shows_the_ring() {
        let mut state = Interaction::default();
        let response = state.focus_on(ControlId::Accept);
        assert!(response.focus_moved && response.changed);
        assert!(state.shows_focus(ControlId::Accept));
        assert!(!state.focus_on(ControlId::Accept).focus_moved);
    }

    #[test]
    fn closing_clears_everything() {
        let mut state = Interaction::default();
        state.key_down(Key::Tab, false, &ORDER);
        state.key_down(Key::Space, false, &ORDER);
        state.closed();
        assert_eq!(state, Interaction::default());
    }
}
