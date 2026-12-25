//! Keyboard and mouse control, Windows to Mac: the input events of `docs/protocol.md` section
//! 5.11, their binary form, and the key tables both ends use.
//!
//! Pure logic with no OS calls and no `cfg`, so the Mac tests hold for Windows. A key travels as
//! its USB HID usage (keyboard page 0x07): the PC turns its scan code into one, and the Mac turns
//! it into a virtual key code. Keys are physical positions, so the Mac's own keyboard layout
//! decides which character a key types.

/// The bytes of one event on the wire.
pub const EVENT_LEN: usize = 12;

/// The most events in one data frame.
pub const MAX_EVENTS_PER_FRAME: usize = 256;

/// The largest move or wheel step in one event, either way. A real step is far smaller; the
/// limit keeps a peer's numbers from overflowing the receiver's sums.
pub const MAX_STEP: i32 = 100_000;

/// The sender sends a heartbeat when nothing else went for this long, in ms.
pub const HEARTBEAT_MS: u64 = 1_000;

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    Middle,
    /// The thumb button that means back.
    Back,
    /// The thumb button that means forward.
    Forward,
}

impl Button {
    pub const ALL: [Button; 5] =
        [Button::Left, Button::Right, Button::Middle, Button::Back, Button::Forward];

    fn code(self) -> u8 {
        match self {
            Button::Left => 0,
            Button::Right => 1,
            Button::Middle => 2,
            Button::Back => 3,
            Button::Forward => 4,
        }
    }

    fn from_code(code: u8) -> Option<Button> {
        Button::ALL.into_iter().find(|button| button.code() == code)
    }
}

/// One input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// The pointer moved by this much, in the sender's pixels, after the sender's acceleration.
    Move { dx: i32, dy: i32 },
    Button { button: Button, down: bool },
    /// Wheel steps in 1/120 of a notch, as Windows counts them: `dy` positive scrolls up (away
    /// from the person), `dx` positive scrolls right.
    Wheel { dx: i32, dy: i32 },
    /// A key went down or up, by USB HID usage on the keyboard page.
    Key { usage: u16, down: bool },
    /// Nothing happened: the link is alive.
    Heartbeat,
}

const KIND_MOVE: u8 = 1;
const KIND_BUTTON: u8 = 2;
const KIND_WHEEL: u8 = 3;
const KIND_KEY: u8 = 4;
const KIND_HEARTBEAT: u8 = 5;

/// Why a frame of events was refused. Any of these is a protocol error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputError {
    /// Not a whole number of events, none, or more than `MAX_EVENTS_PER_FRAME`.
    Length(usize),
    /// An event kind this version does not know.
    Kind(u8),
    /// A field out of its range, or padding that is not zero.
    Value,
}

impl InputEvent {
    /// Writes the event's `EVENT_LEN` bytes: the kind, then its fields, little-endian, then
    /// zeros.
    pub fn encode(self, out: &mut Vec<u8>) {
        let mut bytes = [0u8; EVENT_LEN];
        match self {
            InputEvent::Move { dx, dy } => {
                bytes[0] = KIND_MOVE;
                bytes[4..8].copy_from_slice(&dx.to_le_bytes());
                bytes[8..12].copy_from_slice(&dy.to_le_bytes());
            }
            InputEvent::Button { button, down } => {
                bytes[0] = KIND_BUTTON;
                bytes[1] = button.code();
                bytes[2] = u8::from(down);
            }
            InputEvent::Wheel { dx, dy } => {
                bytes[0] = KIND_WHEEL;
                bytes[4..8].copy_from_slice(&dx.to_le_bytes());
                bytes[8..12].copy_from_slice(&dy.to_le_bytes());
            }
            InputEvent::Key { usage, down } => {
                bytes[0] = KIND_KEY;
                bytes[1] = u8::from(down);
                bytes[2..4].copy_from_slice(&usage.to_le_bytes());
            }
            InputEvent::Heartbeat => bytes[0] = KIND_HEARTBEAT,
        }
        out.extend_from_slice(&bytes);
    }

    fn decode(bytes: &[u8; EVENT_LEN]) -> Result<InputEvent, InputError> {
        let int = |at: usize| i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let zero = |range: std::ops::Range<usize>| bytes[range].iter().all(|b| *b == 0);
        let flag = |byte: u8| match byte {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(InputError::Value),
        };
        let step = |value: i32| {
            if (-MAX_STEP..=MAX_STEP).contains(&value) { Ok(value) } else { Err(InputError::Value) }
        };
        let event = match bytes[0] {
            KIND_MOVE | KIND_WHEEL => {
                if !zero(1..4) {
                    return Err(InputError::Value);
                }
                let (dx, dy) = (step(int(4))?, step(int(8))?);
                if bytes[0] == KIND_MOVE {
                    InputEvent::Move { dx, dy }
                } else {
                    InputEvent::Wheel { dx, dy }
                }
            }
            KIND_BUTTON => {
                if !zero(3..12) {
                    return Err(InputError::Value);
                }
                let button = Button::from_code(bytes[1]).ok_or(InputError::Value)?;
                InputEvent::Button { button, down: flag(bytes[2])? }
            }
            KIND_KEY => {
                if !zero(4..12) {
                    return Err(InputError::Value);
                }
                InputEvent::Key { usage: u16::from_le_bytes([bytes[2], bytes[3]]), down: flag(bytes[1])? }
            }
            KIND_HEARTBEAT => {
                if !zero(1..12) {
                    return Err(InputError::Value);
                }
                InputEvent::Heartbeat
            }
            kind => return Err(InputError::Kind(kind)),
        };
        Ok(event)
    }
}

/// The body of one data frame: the events in order.
pub fn encode_frame(events: &[InputEvent]) -> Vec<u8> {
    let mut out = Vec::with_capacity(events.len() * EVENT_LEN);
    for event in events {
        event.encode(&mut out);
    }
    out
}

/// The events of one data frame body, all or none.
pub fn decode_frame(body: &[u8]) -> Result<Vec<InputEvent>, InputError> {
    let (events, rest) = body.as_chunks::<EVENT_LEN>();
    if events.is_empty() || !rest.is_empty() || events.len() > MAX_EVENTS_PER_FRAME {
        return Err(InputError::Length(body.len()));
    }
    events.iter().map(InputEvent::decode).collect()
}

/// Queues events for one frame, merging moves that follow each other, so a sender that fell
/// behind sends the pointer's whole path in one step instead of a backlog.
#[derive(Debug, Default)]
pub struct Batch {
    events: Vec<InputEvent>,
}

impl Batch {
    pub fn push(&mut self, event: InputEvent) {
        if let (InputEvent::Move { dx, dy }, Some(InputEvent::Move { dx: last_x, dy: last_y })) =
            (event, self.events.last_mut())
        {
            let x = last_x.saturating_add(dx);
            let y = last_y.saturating_add(dy);
            if (-MAX_STEP..=MAX_STEP).contains(&x) && (-MAX_STEP..=MAX_STEP).contains(&y) {
                *last_x = x;
                *last_y = y;
                return;
            }
        }
        self.events.push(event);
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.events.len() >= MAX_EVENTS_PER_FRAME
    }

    /// The frames to send, each at most `MAX_EVENTS_PER_FRAME` events, and an empty batch.
    pub fn take(&mut self) -> Vec<Vec<u8>> {
        let frames = self.events.chunks(MAX_EVENTS_PER_FRAME).map(encode_frame).collect();
        self.events.clear();
        frames
    }
}

/// Tracks what the receiver holds down, so all of it can be let go when control ends.
#[derive(Debug, Default)]
pub struct Held {
    keys: Vec<u16>,
    buttons: Vec<Button>,
}

impl Held {
    /// Notes `event`. False for a key or button that goes up without having gone down, or a
    /// button that goes down again while down, which the receiver skips. A key that goes down
    /// again while down is the sending side's key repeat, and passes.
    pub fn note(&mut self, event: InputEvent) -> bool {
        match event {
            InputEvent::Key { usage, down: true } if self.keys.contains(&usage) => true,
            InputEvent::Key { usage, down } => Self::flip(&mut self.keys, usage, down),
            InputEvent::Button { button, down } => Self::flip(&mut self.buttons, button, down),
            _ => true,
        }
    }

    fn flip<T: PartialEq>(held: &mut Vec<T>, item: T, down: bool) -> bool {
        let at = held.iter().position(|h| *h == item);
        match (down, at) {
            (true, None) => {
                held.push(item);
                true
            }
            (false, Some(at)) => {
                held.remove(at);
                true
            }
            _ => false,
        }
    }

    /// Releases for everything held, keys first, the last pressed first, and nothing held after.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let keys = self.keys.drain(..).rev().map(|usage| InputEvent::Key { usage, down: false });
        let buttons = self.buttons.drain(..).rev().map(|button| InputEvent::Button { button, down: false });
        keys.chain(buttons).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }
}

/// What the controlling side does with one key while it captures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// Keep it from this device and send this event.
    Send(InputEvent),
    /// Let this device have it: the release of a key that was down when capture began, which
    /// this device saw go down.
    Pass,
    /// Keep it from this device and send nothing: a key with no usage, or the repeat of a key
    /// held since before capture.
    Swallow,
    /// The toggle, Control and F1: keep it from this device and stop capturing.
    Stop,
}

/// The key rules of the controlling side while it captures (section 5.11), with nothing of an
/// OS in them. A key down while it is down is a repeat, and goes as one.
#[derive(Debug, Default)]
pub struct Capture {
    /// Keys down when capture began, until they come up.
    local: Vec<u16>,
    /// Keys whose press went to the peer and whose release has not.
    sent: Vec<u16>,
}

impl Capture {
    /// `held` are the keys down as capture begins, such as the toggle's own Control and F1.
    pub fn new(held: impl IntoIterator<Item = u16>) -> Capture {
        let mut local: Vec<u16> = Vec::new();
        for usage in held {
            if !local.contains(&usage) {
                local.push(usage);
            }
        }
        Capture { local, sent: Vec::new() }
    }

    /// `usage` is None for a key with no HID usage here.
    pub fn key(&mut self, usage: Option<u16>, down: bool) -> KeyAction {
        let Some(usage) = usage else { return KeyAction::Swallow };
        if let Some(at) = self.local.iter().position(|&held| held == usage) {
            if down {
                return KeyAction::Swallow;
            }
            self.local.remove(at);
            return KeyAction::Pass;
        }
        if down && usage == usage::F1 && self.control_down() {
            return KeyAction::Stop;
        }
        if down {
            if !self.sent.contains(&usage) {
                self.sent.push(usage);
            }
        } else {
            self.sent.retain(|&sent| sent != usage);
        }
        KeyAction::Send(InputEvent::Key { usage, down })
    }

    fn control_down(&self) -> bool {
        [usage::LEFT_CONTROL, usage::RIGHT_CONTROL]
            .iter()
            .any(|control| self.local.contains(control) || self.sent.contains(control))
    }
}

/// HID usages of the modifier keys, left then right: Control, Shift, Alt, GUI (the Windows key).
/// `mac_key_code` makes Control Command and GUI Control, and Alt Option.
pub mod usage {
    pub const LEFT_CONTROL: u16 = 0xE0;
    pub const LEFT_SHIFT: u16 = 0xE1;
    pub const LEFT_ALT: u16 = 0xE2;
    pub const LEFT_GUI: u16 = 0xE3;
    pub const RIGHT_CONTROL: u16 = 0xE4;
    pub const RIGHT_SHIFT: u16 = 0xE5;
    pub const RIGHT_ALT: u16 = 0xE6;
    pub const RIGHT_GUI: u16 = 0xE7;
    pub const F1: u16 = 0x3A;
    pub const CAPS_LOCK: u16 = 0x39;
    /// The key left of 1 on a PC keyboard (grave on US, `"` on Turkish Q).
    pub const GRAVE: u16 = 0x35;
    /// The extra key right of left Shift on an ISO keyboard (`<` on Turkish Q).
    pub const NON_US_BACKSLASH: u16 = 0x64;
}

/// The HID usage of a key Windows reports by its set 1 scan code, with `extended` for the `E0`
/// prefix (`LLKHF_EXTENDED`). None for a key with no usage here.
///
/// From Microsoft's "USB HID to PS/2 Scan Code Translation Table". Windows reports Pause as scan
/// code 0x45 without the flag and Num Lock as 0x45 with it, the reverse of the table's bytes.
pub fn usage_of_scan(scan: u16, extended: bool) -> Option<u16> {
    let usage = if extended {
        match scan {
            0x1C => 0x58, // keypad Enter
            0x1D => usage::RIGHT_CONTROL,
            0x20 => 0x7F, // mute
            0x2E => 0x81, // volume down
            0x30 => 0x80, // volume up
            0x35 => 0x54, // keypad /
            0x37 => 0x46, // Print Screen
            0x38 => usage::RIGHT_ALT,
            0x45 => 0x53, // Num Lock
            0x47 => 0x4A, // Home
            0x48 => 0x52, // up
            0x49 => 0x4B, // Page Up
            0x4B => 0x50, // left
            0x4D => 0x4F, // right
            0x4F => 0x4D, // End
            0x50 => 0x51, // down
            0x51 => 0x4E, // Page Down
            0x52 => 0x49, // Insert
            0x53 => 0x4C, // Delete
            0x5B => usage::LEFT_GUI,
            0x5C => usage::RIGHT_GUI,
            0x5D => 0x65, // Application (menu)
            _ => return None,
        }
    } else {
        match scan {
            0x01 => 0x29,                       // Escape
            0x02..=0x0B => 0x1E + (scan - 0x02), // 1 to 0
            0x0C => 0x2D,                       // -
            0x0D => 0x2E,                       // =
            0x0E => 0x2A,                       // Backspace
            0x0F => 0x2B,                       // Tab
            0x10 => 0x14,                       // Q
            0x11 => 0x1A,                       // W
            0x12 => 0x08,                       // E
            0x13 => 0x15,                       // R
            0x14 => 0x17,                       // T
            0x15 => 0x1C,                       // Y
            0x16 => 0x18,                       // U
            0x17 => 0x0C,                       // I
            0x18 => 0x12,                       // O
            0x19 => 0x13,                       // P
            0x1A => 0x2F,                       // [
            0x1B => 0x30,                       // ]
            0x1C => 0x28,                       // Enter
            0x1D => usage::LEFT_CONTROL,
            0x1E => 0x04, // A
            0x1F => 0x16, // S
            0x20 => 0x07, // D
            0x21 => 0x09, // F
            0x22 => 0x0A, // G
            0x23 => 0x0B, // H
            0x24 => 0x0D, // J
            0x25 => 0x0E, // K
            0x26 => 0x0F, // L
            0x27 => 0x33, // ;
            0x28 => 0x34, // '
            0x29 => usage::GRAVE,
            0x2A => usage::LEFT_SHIFT,
            // US backslash, and the ISO key left of Enter, which has the same scan code.
            0x2B => 0x31,
            0x2C => 0x1D, // Z
            0x2D => 0x1B, // X
            0x2E => 0x06, // C
            0x2F => 0x19, // V
            0x30 => 0x05, // B
            0x31 => 0x11, // N
            0x32 => 0x10, // M
            0x33 => 0x36, // ,
            0x34 => 0x37, // .
            0x35 => 0x38, // /
            0x36 => usage::RIGHT_SHIFT,
            0x37 => 0x55, // keypad *
            0x38 => usage::LEFT_ALT,
            0x39 => 0x2C, // Space
            0x3A => usage::CAPS_LOCK,
            0x3B..=0x44 => usage::F1 + (scan - 0x3B), // F1 to F10
            0x45 => 0x48,                            // Pause
            0x46 => 0x47,                            // Scroll Lock
            0x47 => 0x5F,                            // keypad 7
            0x48 => 0x60,                            // keypad 8
            0x49 => 0x61,                            // keypad 9
            0x4A => 0x56,                            // keypad -
            0x4B => 0x5C,                            // keypad 4
            0x4C => 0x5D,                            // keypad 5
            0x4D => 0x5E,                            // keypad 6
            0x4E => 0x57,                            // keypad +
            0x4F => 0x59,                            // keypad 1
            0x50 => 0x5A,                            // keypad 2
            0x51 => 0x5B,                            // keypad 3
            0x52 => 0x62,                            // keypad 0
            0x53 => 0x63,                            // keypad .
            0x56 => usage::NON_US_BACKSLASH,
            0x57 => 0x44,                       // F11
            0x58 => 0x45,                       // F12
            0x59 => 0x67,                       // keypad =
            0x64..=0x6E => 0x68 + (scan - 0x64), // F13 to F23
            0x73 => 0x87,                       // JIS Ro
            0x76 => 0x73,                       // F24
            0x7D => 0x89,                       // JIS Yen
            _ => return None,
        }
    };
    Some(usage)
}

/// The macOS virtual key code (`kVK_*` in HIToolbox's `Events.h`) for a HID usage, or None.
///
/// Ctrl becomes Command and the Windows key Control, so Ctrl+C
/// copies on the Mac as it does on the PC. Alt becomes Option.
///
/// `iso` is the Mac's keyboard type (`KBGetLayoutType(LMGetKbdType()) == kKeyboardISO`): on an
/// ISO keyboard macOS reports the key left of 1 as `kVK_ISO_Section` and the key right of left
/// Shift as `kVK_ANSI_Grave`, the other way round from ANSI, so the layout reads them right only
/// when the codes follow the type.
pub fn mac_key_code(usage: u16, iso: bool) -> Option<u16> {
    let code = match usage {
        0x04 => 0x00, // A
        0x05 => 0x0B, // B
        0x06 => 0x08, // C
        0x07 => 0x02, // D
        0x08 => 0x0E, // E
        0x09 => 0x03, // F
        0x0A => 0x05, // G
        0x0B => 0x04, // H
        0x0C => 0x22, // I
        0x0D => 0x26, // J
        0x0E => 0x28, // K
        0x0F => 0x25, // L
        0x10 => 0x2E, // M
        0x11 => 0x2D, // N
        0x12 => 0x1F, // O
        0x13 => 0x23, // P
        0x14 => 0x0C, // Q
        0x15 => 0x0F, // R
        0x16 => 0x01, // S
        0x17 => 0x11, // T
        0x18 => 0x20, // U
        0x19 => 0x09, // V
        0x1A => 0x0D, // W
        0x1B => 0x07, // X
        0x1C => 0x10, // Y
        0x1D => 0x06, // Z
        0x1E => 0x12, // 1
        0x1F => 0x13, // 2
        0x20 => 0x14, // 3
        0x21 => 0x15, // 4
        0x22 => 0x17, // 5
        0x23 => 0x16, // 6
        0x24 => 0x1A, // 7
        0x25 => 0x1C, // 8
        0x26 => 0x19, // 9
        0x27 => 0x1D, // 0
        0x28 => 0x24, // Return
        0x29 => 0x35, // Escape
        0x2A => 0x33, // Delete (backspace)
        0x2B => 0x30, // Tab
        0x2C => 0x31, // Space
        0x2D => 0x1B, // -
        0x2E => 0x18, // =
        0x2F => 0x21, // [
        0x30 => 0x1E, // ]
        0x31 | 0x32 => 0x2A, // backslash, and the ISO key left of Enter
        0x33 => 0x29, // ;
        0x34 => 0x27, // '
        usage::GRAVE => {
            if iso {
                0x0A
            } else {
                0x32
            }
        }
        0x36 => 0x2B, // ,
        0x37 => 0x2F, // .
        0x38 => 0x2C, // /
        usage::CAPS_LOCK => 0x39,
        0x3A => 0x7A, // F1
        0x3B => 0x78, // F2
        0x3C => 0x63, // F3
        0x3D => 0x76, // F4
        0x3E => 0x60, // F5
        0x3F => 0x61, // F6
        0x40 => 0x62, // F7
        0x41 => 0x64, // F8
        0x42 => 0x65, // F9
        0x43 => 0x6D, // F10
        0x44 => 0x67, // F11
        0x45 => 0x6F, // F12
        0x49 => 0x72, // Insert, as Help
        0x4A => 0x73, // Home
        0x4B => 0x74, // Page Up
        0x4C => 0x75, // forward delete
        0x4D => 0x77, // End
        0x4E => 0x79, // Page Down
        0x4F => 0x7C, // right
        0x50 => 0x7B, // left
        0x51 => 0x7D, // down
        0x52 => 0x7E, // up
        0x53 => 0x47, // Num Lock, as keypad Clear
        0x54 => 0x4B, // keypad /
        0x55 => 0x43, // keypad *
        0x56 => 0x4E, // keypad -
        0x57 => 0x45, // keypad +
        0x58 => 0x4C, // keypad Enter
        0x59 => 0x53, // keypad 1
        0x5A => 0x54, // keypad 2
        0x5B => 0x55, // keypad 3
        0x5C => 0x56, // keypad 4
        0x5D => 0x57, // keypad 5
        0x5E => 0x58, // keypad 6
        0x5F => 0x59, // keypad 7
        0x60 => 0x5B, // keypad 8
        0x61 => 0x5C, // keypad 9
        0x62 => 0x52, // keypad 0
        0x63 => 0x41, // keypad .
        usage::NON_US_BACKSLASH => {
            if iso {
                0x32
            } else {
                0x0A
            }
        }
        0x67 => 0x51, // keypad =
        0x68 => 0x69, // F13
        0x69 => 0x6B, // F14
        0x6A => 0x71, // F15
        0x6B => 0x6A, // F16
        0x6C => 0x40, // F17
        0x6D => 0x4F, // F18
        0x6E => 0x50, // F19
        0x6F => 0x5A, // F20
        0x7F => 0x4A, // mute
        0x80 => 0x48, // volume up
        0x81 => 0x49, // volume down
        0x87 => 0x5E, // JIS underscore (Ro)
        0x89 => 0x5D, // JIS Yen
        usage::LEFT_CONTROL => 0x37, // Command
        usage::LEFT_SHIFT => 0x38,
        usage::LEFT_ALT => 0x3A, // Option
        usage::LEFT_GUI => 0x3B, // Control
        usage::RIGHT_CONTROL => 0x36, // right Command
        usage::RIGHT_SHIFT => 0x3C,
        usage::RIGHT_ALT => 0x3D, // right Option
        usage::RIGHT_GUI => 0x3E, // right Control
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<InputEvent> {
        vec![
            InputEvent::Move { dx: -3, dy: 7 },
            InputEvent::Move { dx: MAX_STEP, dy: -MAX_STEP },
            InputEvent::Button { button: Button::Left, down: true },
            InputEvent::Button { button: Button::Forward, down: false },
            InputEvent::Wheel { dx: 0, dy: -120 },
            InputEvent::Key { usage: 0x04, down: true },
            InputEvent::Key { usage: usage::RIGHT_GUI, down: false },
            InputEvent::Heartbeat,
        ]
    }

    #[test]
    fn every_event_round_trips_in_twelve_bytes() {
        for event in samples() {
            let body = encode_frame(&[event]);
            assert_eq!(body.len(), EVENT_LEN);
            assert_eq!(decode_frame(&body), Ok(vec![event]));
        }
        let body = encode_frame(&samples());
        assert_eq!(decode_frame(&body), Ok(samples()));
    }

    #[test]
    fn the_layout_is_fixed() {
        assert_eq!(
            encode_frame(&[InputEvent::Move { dx: -2, dy: 258 }]),
            [1, 0, 0, 0, 0xFE, 0xFF, 0xFF, 0xFF, 2, 1, 0, 0]
        );
        assert_eq!(
            encode_frame(&[InputEvent::Key { usage: 0xE3, down: true }]),
            [4, 1, 0xE3, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            encode_frame(&[InputEvent::Button { button: Button::Right, down: true }]),
            [2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn lengths_other_than_whole_events_are_refused() {
        assert_eq!(decode_frame(&[]), Err(InputError::Length(0)));
        assert_eq!(decode_frame(&[5; 13]), Err(InputError::Length(13)));
        let too_many = vec![InputEvent::Heartbeat; MAX_EVENTS_PER_FRAME + 1];
        let body = encode_frame(&too_many);
        assert_eq!(decode_frame(&body), Err(InputError::Length(body.len())));
        assert!(decode_frame(&encode_frame(&too_many[1..])).is_ok());
    }

    #[test]
    fn unknown_kinds_and_bad_fields_are_refused() {
        let mut event = [0u8; EVENT_LEN];
        event[0] = 9;
        assert_eq!(decode_frame(&event), Err(InputError::Kind(9)));
        event[0] = 0;
        assert_eq!(decode_frame(&event), Err(InputError::Kind(0)));

        let mut button = encode_frame(&[InputEvent::Button { button: Button::Left, down: true }]);
        button[1] = 5;
        assert_eq!(decode_frame(&button), Err(InputError::Value));
        let mut button = encode_frame(&[InputEvent::Button { button: Button::Left, down: true }]);
        button[2] = 2;
        assert_eq!(decode_frame(&button), Err(InputError::Value));

        let mut padded = encode_frame(&[InputEvent::Heartbeat]);
        padded[11] = 1;
        assert_eq!(decode_frame(&padded), Err(InputError::Value));
        let mut key = encode_frame(&[InputEvent::Key { usage: 4, down: true }]);
        key[4] = 1;
        assert_eq!(decode_frame(&key), Err(InputError::Value));

        let far = encode_frame(&[InputEvent::Move { dx: MAX_STEP + 1, dy: 0 }]);
        assert_eq!(decode_frame(&far), Err(InputError::Value));
        let far = encode_frame(&[InputEvent::Wheel { dx: 0, dy: i32::MIN }]);
        assert_eq!(decode_frame(&far), Err(InputError::Value));
    }

    #[test]
    fn one_bad_event_refuses_the_whole_frame() {
        let mut body = encode_frame(&samples());
        body[EVENT_LEN * 3] = 77;
        assert_eq!(decode_frame(&body), Err(InputError::Kind(77)));
    }

    #[test]
    fn a_batch_merges_moves_that_follow_each_other() {
        let mut batch = Batch::default();
        batch.push(InputEvent::Move { dx: 1, dy: 2 });
        batch.push(InputEvent::Move { dx: 3, dy: -5 });
        batch.push(InputEvent::Button { button: Button::Left, down: true });
        batch.push(InputEvent::Move { dx: 1, dy: 1 });
        batch.push(InputEvent::Move { dx: 1, dy: 1 });
        let frames = batch.take();
        assert!(batch.is_empty());
        assert_eq!(frames.len(), 1);
        assert_eq!(
            decode_frame(&frames[0]).unwrap(),
            vec![
                InputEvent::Move { dx: 4, dy: -3 },
                InputEvent::Button { button: Button::Left, down: true },
                InputEvent::Move { dx: 2, dy: 2 },
            ]
        );
    }

    #[test]
    fn a_batch_never_merges_past_the_step_limit_and_splits_into_frames() {
        let mut batch = Batch::default();
        batch.push(InputEvent::Move { dx: MAX_STEP, dy: 0 });
        batch.push(InputEvent::Move { dx: 1, dy: 0 });
        for _ in 0..MAX_EVENTS_PER_FRAME {
            batch.push(InputEvent::Heartbeat);
        }
        assert!(batch.is_full());
        let frames = batch.take();
        assert_eq!(frames.len(), 2);
        let first = decode_frame(&frames[0]).unwrap();
        assert_eq!(first.len(), MAX_EVENTS_PER_FRAME);
        assert_eq!(first[..2], [InputEvent::Move { dx: MAX_STEP, dy: 0 }, InputEvent::Move { dx: 1, dy: 0 }]);
        assert_eq!(decode_frame(&frames[1]).unwrap().len(), 2);
    }

    #[test]
    fn held_keys_and_buttons_are_let_go_last_first() {
        let mut held = Held::default();
        assert!(held.note(InputEvent::Key { usage: usage::LEFT_GUI, down: true }));
        assert!(held.note(InputEvent::Key { usage: 0x06, down: true }));
        // A repeat passes and still needs only one release.
        assert!(held.note(InputEvent::Key { usage: 0x06, down: true }));
        assert!(held.note(InputEvent::Button { button: Button::Left, down: true }));
        assert!(!held.note(InputEvent::Key { usage: 0x07, down: false }));
        assert!(held.note(InputEvent::Move { dx: 1, dy: 1 }));
        assert_eq!(
            held.release_all(),
            vec![
                InputEvent::Key { usage: 0x06, down: false },
                InputEvent::Key { usage: usage::LEFT_GUI, down: false },
                InputEvent::Button { button: Button::Left, down: false },
            ]
        );
        assert!(held.is_empty());
        assert!(held.release_all().is_empty());
    }

    #[test]
    fn scan_codes_reach_their_usages() {
        assert_eq!(usage_of_scan(0x1E, false), Some(0x04)); // A
        assert_eq!(usage_of_scan(0x02, false), Some(0x1E)); // 1
        assert_eq!(usage_of_scan(0x0B, false), Some(0x27)); // 0
        assert_eq!(usage_of_scan(0x3B, false), Some(usage::F1));
        assert_eq!(usage_of_scan(0x44, false), Some(0x43)); // F10
        assert_eq!(usage_of_scan(0x57, false), Some(0x44)); // F11
        assert_eq!(usage_of_scan(0x64, false), Some(0x68)); // F13
        assert_eq!(usage_of_scan(0x6E, false), Some(0x72)); // F23
        assert_eq!(usage_of_scan(0x1D, false), Some(usage::LEFT_CONTROL));
        assert_eq!(usage_of_scan(0x1D, true), Some(usage::RIGHT_CONTROL));
        assert_eq!(usage_of_scan(0x5B, true), Some(usage::LEFT_GUI));
        assert_eq!(usage_of_scan(0x38, true), Some(usage::RIGHT_ALT));
        assert_eq!(usage_of_scan(0x1C, true), Some(0x58)); // keypad Enter
        assert_eq!(usage_of_scan(0x48, true), Some(0x52)); // up arrow
        assert_eq!(usage_of_scan(0x48, false), Some(0x60)); // keypad 8
        assert_eq!(usage_of_scan(0x45, false), Some(0x48)); // Pause
        assert_eq!(usage_of_scan(0x45, true), Some(0x53)); // Num Lock
        assert_eq!(usage_of_scan(0x56, false), Some(usage::NON_US_BACKSLASH));
        assert_eq!(usage_of_scan(0x29, false), Some(usage::GRAVE));
        assert_eq!(usage_of_scan(0x00, false), None);
        assert_eq!(usage_of_scan(0x7F, true), None);
    }

    /// Keys a Mac keyboard has no code for. The Mac drops them.
    const NOT_ON_A_MAC: [u16; 8] = [0x46, 0x47, 0x48, 0x65, 0x70, 0x71, 0x72, 0x73];

    #[test]
    fn every_scan_code_lands_on_a_distinct_usage_the_mac_knows() {
        let mut seen = std::collections::HashMap::new();
        for extended in [false, true] {
            for scan in 0..=0xFFu16 {
                let Some(usage) = usage_of_scan(scan, extended) else { continue };
                assert!(
                    mac_key_code(usage, false).is_some() || NOT_ON_A_MAC.contains(&usage),
                    "scan {scan:#x} ext {extended} gives usage {usage:#x} with no Mac key"
                );
                assert_eq!(seen.insert(usage, (scan, extended)), None, "usage {usage:#x} twice");
            }
        }
        // Letters, digits, F1 to F12, the modifiers and the arrows at least.
        assert!(seen.len() > 100, "{}", seen.len());
        for usage in NOT_ON_A_MAC {
            assert_eq!(mac_key_code(usage, false), None);
        }
    }

    #[test]
    fn mac_codes_are_distinct_for_one_keyboard_type() {
        for iso in [false, true] {
            let mut seen = std::collections::HashMap::new();
            for usage in 0..=0xFFu16 {
                let Some(code) = mac_key_code(usage, iso) else { continue };
                // HID has two usages for the key at backslash; macOS has one code.
                if usage == 0x32 {
                    continue;
                }
                assert_eq!(seen.insert(code, usage), None, "code {code:#x} twice (iso {iso})");
            }
        }
    }

    #[test]
    fn the_iso_keys_follow_the_keyboard_type() {
        assert_eq!(mac_key_code(usage::GRAVE, false), Some(0x32));
        assert_eq!(mac_key_code(usage::NON_US_BACKSLASH, false), Some(0x0A));
        assert_eq!(mac_key_code(usage::GRAVE, true), Some(0x0A));
        assert_eq!(mac_key_code(usage::NON_US_BACKSLASH, true), Some(0x32));
    }

    #[test]
    fn ctrl_is_command_and_the_windows_key_is_control() {
        assert_eq!(mac_key_code(usage::LEFT_CONTROL, false), Some(0x37)); // Command
        assert_eq!(mac_key_code(usage::RIGHT_CONTROL, false), Some(0x36)); // right Command
        assert_eq!(mac_key_code(usage::LEFT_GUI, false), Some(0x3B)); // Control
        assert_eq!(mac_key_code(usage::RIGHT_GUI, false), Some(0x3E)); // right Control
        assert_eq!(mac_key_code(usage::LEFT_ALT, false), Some(0x3A)); // Option
        assert_eq!(mac_key_code(usage::RIGHT_ALT, false), Some(0x3D)); // right Option
    }

    #[test]
    fn capture_keeps_the_toggle_on_this_device_and_sends_the_rest() {
        let a = 0x04;
        let mut capture = Capture::new([usage::LEFT_CONTROL, usage::F1]);
        // The toggle's own keys: repeats stay here, releases go back to this device.
        assert_eq!(capture.key(Some(usage::LEFT_CONTROL), true), KeyAction::Swallow);
        assert_eq!(capture.key(Some(usage::F1), false), KeyAction::Pass);
        assert_eq!(capture.key(Some(usage::LEFT_CONTROL), false), KeyAction::Pass);
        // From here on everything goes to the peer, repeats too.
        assert_eq!(capture.key(Some(a), true), KeyAction::Send(InputEvent::Key { usage: a, down: true }));
        assert_eq!(capture.key(Some(a), true), KeyAction::Send(InputEvent::Key { usage: a, down: true }));
        assert_eq!(capture.key(Some(a), false), KeyAction::Send(InputEvent::Key { usage: a, down: false }));
        assert_eq!(capture.key(None, true), KeyAction::Swallow);
        // F1 alone goes to the peer.
        assert_eq!(capture.key(Some(usage::F1), true), KeyAction::Send(InputEvent::Key { usage: usage::F1, down: true }));
        assert_eq!(capture.key(Some(usage::F1), false), KeyAction::Send(InputEvent::Key { usage: usage::F1, down: false }));
        // Control and F1 stops, with either Control.
        assert!(matches!(capture.key(Some(usage::RIGHT_CONTROL), true), KeyAction::Send(_)));
        assert_eq!(capture.key(Some(usage::F1), true), KeyAction::Stop);
    }

    #[test]
    fn capture_stops_on_f1_while_the_toggle_control_is_still_held() {
        let mut capture = Capture::new([usage::LEFT_CONTROL, usage::F1]);
        assert_eq!(capture.key(Some(usage::F1), false), KeyAction::Pass);
        assert_eq!(capture.key(Some(usage::F1), true), KeyAction::Stop);
        // A release no press went out for still goes, and the peer drops it.
        let mut capture = Capture::new([]);
        assert_eq!(capture.key(Some(0x04), false), KeyAction::Send(InputEvent::Key { usage: 0x04, down: false }));
    }
}
