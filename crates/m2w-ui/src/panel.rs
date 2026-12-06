//! The Windows panel's states, laid out from `docs/ui-sketch.html` into a display list. Sizes
//! are the sketch's Windows values in DIPs: text 14, small text 12.88, both on 1.45 line boxes,
//! controls 32 high, corners 4. The Chrome layout of the sketch is what the tests check against.

use crate::control::{self, ControlId, Interaction, Node, Response, Role};
use crate::display::{Bounds, Color, DisplayList, Font, Icon, Item, Measure, Shape, Stroke, Text,
    Tile, TileFill, Weight};
use crate::format::{self, NumberStyle};
use crate::glyph::Glyph;
use crate::language::Language;
use crate::network::Warning;
use crate::peer::PeerText;
use crate::strings::plural;
use crate::table::Key;
use crate::tray::Theme;

/// Sizes from the sketch's Windows tokens.
pub mod metrics {
    pub const WIDTH: f32 = 340.0;
    pub const PADDING: f32 = 14.0;
    pub const TEXT: f32 = 14.0;
    /// `.sub` is `.92em`.
    pub const SMALL: f32 = TEXT * 0.92;
    pub const LINE: f32 = TEXT * 1.45;
    pub const SMALL_LINE: f32 = SMALL * 1.45;
    pub const HEAD: f32 = 26.0;
    pub const GAP: f32 = 10.0;
    pub const ICON_BUTTON: f32 = 26.0;
    pub const ICON_BUTTON_GLYPH: f32 = 16.0;
    /// Between the head's icon buttons, the sketch's `.head-btns` gap.
    pub const HEAD_BUTTON_GAP: f32 = 4.0;
    pub const ROW_INSET: f32 = 8.0;
    /// The name line and the sub line under it. The sub line is taller than its own line box,
    /// because the row's 14-DIP strut sets the second line's baseline.
    pub const ROW_TEXT: f32 = 40.95;
    pub const ROW: f32 = ROW_INSET * 2.0 + ROW_TEXT;
    pub const ROW_GAP: f32 = 2.0;
    pub const ROW_RADIUS: f32 = 4.0;
    /// The sub line's middle, from the top of the row's text.
    pub const ROW_SUB_MIDDLE: f32 = 30.8;
    /// Device rows shown at once, as macOS's `Metrics.visibleRows`. Anyone on the network can
    /// advertise a device, so past this the rows scroll and the panel stops growing. Add new
    /// device stays below them, outside the scroll.
    pub const VISIBLE_ROWS: usize = 5;
    /// The scroll cue: a thin bar in the right padding beside the rows, the share of the list
    /// on show, where it is. Like Windows 11's collapsed scroll bar.
    pub const CUE_WIDTH: f32 = 3.0;
    /// From the panel's right edge to the cue's right edge.
    pub const CUE_INSET: f32 = 5.0;
    pub const CUE_MIN: f32 = 16.0;
    /// One wheel notch, Win32's `WHEEL_DELTA`, scrolls one row.
    pub const WHEEL_NOTCH: i32 = 120;
    pub const AVATAR: f32 = 38.0;
    pub const AVATAR_GLYPH: f32 = 20.0;
    pub const AVATAR_GAP: f32 = 11.0;
    pub const ASK_GAP: f32 = 12.0;
    pub const DOT: f32 = 6.0;
    pub const DOT_GAP: f32 = 5.0;
    pub const DROP_PADDING: f32 = 16.0;
    pub const CONTROL: f32 = 32.0;
    pub const CONTROL_RADIUS: f32 = 4.0;
    pub const BUTTON_GAP: f32 = 8.0;
    pub const BUTTON_GLYPH: f32 = 15.0;
    pub const BUTTON_GLYPH_GAP: f32 = 6.0;
    pub const FOOT_PADDING: f32 = 8.0;
    pub const SWITCH_WIDTH: f32 = 30.0;
    pub const SWITCH_HEIGHT: f32 = 18.0;
    pub const KNOB: f32 = 14.0;
    pub const THUMBS: f32 = 58.0;
    pub const THUMB: f32 = 48.0;
    pub const THUMB_STEP: f32 = 5.0;
    pub const THUMB_RADIUS: f32 = 7.0;
    /// The kind's glyph on a tile with no preview, as macOS's `IncomingView.tileIcon`.
    pub const THUMB_GLYPH: f32 = 24.0;
    /// A peer's text sits in a well, so it cannot pass for the app's own words, as macOS's
    /// `PeerWell`: up to three lines inside these insets.
    pub const WELL_X: f32 = 8.0;
    pub const WELL_Y: f32 = 6.0;
    pub const WELL_LINES: usize = 3;
    /// A failure's reason or a result's sub line wraps to at most this many lines.
    pub const SUB_LINES: usize = 3;
    pub const BAR: f32 = 4.0;
    pub const BAR_GAP: f32 = 12.0;
    pub const META_GAP: f32 = 6.0;
    pub const CODE_CELL_WIDTH: f32 = 40.0;
    pub const CODE_CELL_HEIGHT: f32 = 46.0;
    pub const CODE_GAP: f32 = 6.0;
    /// The extra space after the third digit.
    pub const CODE_SPLIT: f32 = 8.0;
    pub const CODE_TEXT: f32 = 22.0;
    pub const CODE_ABOVE: f32 = 14.0;
    pub const CODE_BELOW: f32 = 6.0;
    /// The accent line under the code box to fill next, as a focused Windows 11 text box's.
    pub const CODE_CARET: f32 = 2.0;
    /// The sketch's `:active` shrink, `scale(.97)`.
    pub const PRESSED_SCALE: f32 = 0.97;
    /// The sketch's focus ring: `outline: 2px solid var(--accent); outline-offset: 1px`.
    pub const FOCUS_WIDTH: f32 = 2.0;
    pub const FOCUS_OFFSET: f32 = 1.0;
    /// How much wider a pressed switch's knob gets, as Windows 11 switches stretch it.
    pub const KNOB_STRETCH: f32 = 3.0;
    /// The settings view, which the sketch lacks, in macOS's `SettingsView` proportions: the
    /// space after Back, under the section's label, between a row's switch and Remove, and
    /// the width of Change.
    pub const SETTINGS_TITLE_GAP: f32 = 4.0;
    pub const SETTINGS_SECTION_GAP: f32 = 4.0;
    pub const SETTINGS_CONTROL_GAP: f32 = 6.0;
    /// The rename box reaches this far left of the name's text, as macOS's does.
    pub const NAME_BOX_INSET: f32 = 5.0;
    /// The rename box's caret: a line this wide, as tall as most of the line.
    pub const NAME_CARET: f32 = 1.0;
    pub const SETTINGS_CHANGE_WIDTH: f32 = 92.0;
    /// A warning's link: the space between its text and the line above, and the hover fill's
    /// reach beyond the text on each side.
    pub const LINK_GAP: f32 = 2.0;
    pub const LINK_PAD: f32 = 4.0;
}

use metrics::*;

/// The sketch's Windows colours for one theme. `accent` and `on_accent` are the sketch's until
/// the app passes the system's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// The theme these colours are for, which the head's theme button names its press by.
    pub theme: Theme,
    pub ink: Color,
    pub mute: Color,
    pub line: Color,
    pub control: Color,
    pub control_hover: Color,
    /// A pressed button. The sketch has none; this is lighter than at rest, as Windows 11's
    /// pressed controls are, so a press shows without the shrink.
    pub control_pressed: Color,
    /// The sketch's `--hover`: a row or the icon button under the pointer.
    pub hover: Color,
    /// A pressed row or icon button, lighter than hover, which the sketch leaves undefined.
    pub pressed: Color,
    pub danger: Color,
    pub ok: Color,
    pub panel_edge: Color,
    pub accent: Color,
    pub on_accent: Color,
    /// The focus ring and the hot drop zone's border: the accent, unless it stands out less
    /// than 3:1 from the panel (WCAG 1.4.11), as a pale system accent on light apps does. Then
    /// the ink. `Palette::with_accent` decides.
    pub ring: Color,
    /// The switch's knob.
    pub knob: Color,
    /// A preview tile with no image: the control fill over the panel colour, as macOS draws it.
    pub tile: Color,
}

impl Palette {
    pub fn new(theme: Theme) -> Palette {
        match theme {
            Theme::Light => Palette {
                theme,
                ink: Color::rgb(0x1c, 0x1c, 0x1e),
                mute: Color::rgb(0x6c, 0x6c, 0x72),
                line: Color::rgba(0, 0, 0, 0.08),
                control: Color::rgba(0, 0, 0, 0.055),
                control_hover: Color::rgba(0, 0, 0, 0.09),
                control_pressed: Color::rgba(0, 0, 0, 0.035),
                hover: Color::rgba(0, 0, 0, 0.05),
                pressed: Color::rgba(0, 0, 0, 0.03),
                danger: Color::rgb(0xc4, 0x2b, 0x1c),
                ok: Color::rgb(0x0f, 0x7b, 0x3f),
                panel_edge: Color::rgba(255, 255, 255, 0.65),
                accent: Color::rgb(0x00, 0x67, 0xc0),
                on_accent: Color::rgb(0xff, 0xff, 0xff),
                ring: Color::rgb(0x00, 0x67, 0xc0),
                knob: Color::rgb(0xff, 0xff, 0xff),
                // rgba(0, 0, 0, .055) over #f3f3f3.
                tile: Color::rgb(0xe6, 0xe6, 0xe6),
            },
            Theme::Dark => Palette {
                theme,
                ink: Color::rgb(0xf3, 0xf3, 0xf4),
                mute: Color::rgb(0xa2, 0xa2, 0xa9),
                line: Color::rgba(255, 255, 255, 0.1),
                control: Color::rgba(255, 255, 255, 0.09),
                control_hover: Color::rgba(255, 255, 255, 0.14),
                control_pressed: Color::rgba(255, 255, 255, 0.06),
                hover: Color::rgba(255, 255, 255, 0.07),
                pressed: Color::rgba(255, 255, 255, 0.04),
                danger: Color::rgb(0xff, 0x8f, 0x80),
                ok: Color::rgb(0x6f, 0xd4, 0x9a),
                panel_edge: Color::rgba(255, 255, 255, 0.1),
                accent: Color::rgb(0x4c, 0xc2, 0xff),
                on_accent: Color::rgb(0x04, 0x26, 0x3b),
                ring: Color::rgb(0x4c, 0xc2, 0xff),
                knob: Color::rgb(0xff, 0xff, 0xff),
                // rgba(255, 255, 255, .09) over #262626.
                tile: Color::rgb(0x3a, 0x3a, 0x3a),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Desktop,
    Laptop,
}

impl DeviceKind {
    fn glyph(self) -> Glyph {
        match self {
            DeviceKind::Desktop => Glyph::Desktop,
            DeviceKind::Laptop => Glyph::Laptop,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceStatus {
    Paired,
    /// An unpaired device in its 10-minute visible mode.
    Visible,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// The device's advertised id as a number (`control::device_key`), which keys its row's
    /// control, so hover, press, focus and UI Automation stay with the device as the list sorts.
    pub key: u64,
    /// Peer text: a row shows it plain, a label around it reads it isolated.
    pub name: PeerText,
    pub kind: DeviceKind,
    pub status: DeviceStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Idle {
    pub devices: Vec<Device>,
    pub visible_to_everyone: bool,
    /// Files are being dragged over the panel.
    pub drop_hot: bool,
    /// Stands in for the drop hint, such as a request to pick a device.
    pub notice: Option<String>,
    /// The first device row on show, when there are more than `VISIBLE_ROWS`. Layout clamps it.
    pub first_row: usize,
    /// Why devices may be missing: a Public network or the firewall, above the devices.
    pub warning: Option<Warning>,
}

/// What the tiles of an Ask show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    /// The sketch's stand-in gradients.
    Sample,
    /// The Ask's preview image, on every tile, as on macOS: an Ask holds one image.
    Preview,
    /// Plain tiles with the kind's glyph on the front one.
    Kind(Glyph),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    pub sender: PeerText,
    pub kind: DeviceKind,
    /// Such as "3 photos", already in the panel's language.
    pub summary: String,
    /// 0 for an Ask of only links, which then shows no size.
    pub size: u64,
    pub paired: bool,
    /// Preview tiles in the stack, 0 to 3. With none, the sender's avatar stands there.
    pub tiles: u8,
    pub face: Face,
    /// A text's start, a link or a single file name, which shows in a well.
    pub line: Option<PeerText>,
    /// The app's own warning that accepting puts text nobody saw on the clipboard (FR-17).
    pub warning: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Preparing,
    /// HEIC photos turning into JPEG before the Ask.
    Converting { done: u64, total: u64 },
    Waiting,
    /// Receiving before the core's first progress, which comes after the accept: no bar yet.
    Receiving { summary: String },
    Moving {
        direction: Direction,
        /// The file in flight, or a summary.
        item: String,
        done: u64,
        total: u64,
        /// None until the core can tell.
        seconds_left: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub device: Device,
    pub phase: Phase,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent { summary: String, peer: PeerText },
    /// `folder` is None when only text and links came, `copied` says the text reached the
    /// clipboard, and `link` is the received link on show, which Open opens. With neither a
    /// folder nor copied text, the sub line names the sender, `peer`.
    Received {
        summary: String,
        folder: Option<String>,
        copied: bool,
        link: Option<PeerText>,
        peer: PeerText,
    },
    /// Declined, unanswered or cancelled by the other side: nothing went wrong to try again.
    /// `title` is the sentence, which the panel shows with the peer's name cut for a title, and
    /// `whole` the same sentence with the whole name, which assistive technology reads.
    Stopped { title: String, whole: String, summary: String },
    Failed { reason: String, can_retry: bool },
}

/// Where a pairing stands, as macOS's `PairFlow.Phase`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairPhase {
    /// A code on show for the other device to type. `peer` is the device that will type it,
    /// when this side knows it, as in the sketch. Without one the title is Add new device, as
    /// on macOS.
    Code { peer: Option<PeerText>, code: [u8; 6] },
    /// This side types the code `peer` shows: the digits so far, and why the last try failed.
    Entry { peer: PeerText, typed: Vec<u8>, notice: Option<String> },
    /// The typed code went to `peer`, and its answer is awaited.
    Pairing { peer: PeerText, code: [u8; 6] },
    Paired { peer: PeerText },
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub phase: PairPhase,
    /// Devices in their visible mode, which the code view lists so a person can type one's
    /// code instead. Empty in every other phase.
    pub nearby: Vec<Device>,
    /// The first nearby row on show, when there are more than `VISIBLE_ROWS`. Layout clamps it.
    pub first_row: usize,
}

/// A paired device in the settings view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedDevice {
    /// The key of its advertised id, as a device row's, for its switch, Rename and Remove.
    pub key: u64,
    /// The name on show: one a person here gave it, or its own.
    pub name: PeerText,
    /// The name the device sent, which an empty rename gives back, shown in an empty box.
    pub own_name: PeerText,
    pub kind: DeviceKind,
    pub auto_accept: bool,
}

/// A paired device's name being typed in the settings view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Renaming {
    pub key: u64,
    /// What the box holds so far. A person typed it, so it is no peer text.
    pub text: String,
}

/// The settings view: paired devices with auto-accept and Remove, and the receive folder. The
/// sketch has none, so it takes the sketch's head, rows and foot line, as macOS's does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub devices: Vec<PairedDevice>,
    /// What a person reads for the receive folder.
    pub folder: String,
    /// A change that did not go through.
    pub notice: Option<String>,
    /// The first device row on show, when there are more than `VISIBLE_ROWS`.
    pub first_row: usize,
    /// The Open at login switch at the foot, None where the app cannot offer it.
    pub open_at_login: Option<bool>,
    /// The row whose name is being typed, if any.
    pub renaming: Option<Renaming>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Panel {
    Idle(Idle),
    Incoming(Incoming),
    Transfer(Transfer),
    Done(Outcome),
    Pair(Pair),
    Settings(Settings),
    /// The first run's explanation of the firewall prompt, with Not now and Allow.
    Firewall,
}

/// What layout needs from the system.
pub struct Context<'a> {
    pub language: Language,
    pub numbers: &'a NumberStyle,
    pub palette: Palette,
    pub measure: &'a dyn Measure,
    /// Hover, press and focus. `Interaction::default()` draws every control at rest.
    pub interaction: &'a Interaction,
    /// Leave movement out: a pressed control does not shrink. Its colour still changes.
    pub reduce_motion: bool,
}

/// The panel's content for `panel`, at the sketch's width, with its height.
pub fn layout(panel: &Panel, context: &Context) -> DisplayList {
    let mut painter = Painter {
        context,
        items: Vec::new(),
        nodes: Vec::new(),
        silent: false,
    };
    let height = match panel {
        Panel::Idle(idle) => painter.idle(idle),
        Panel::Incoming(incoming) => painter.incoming(incoming),
        Panel::Transfer(transfer) => painter.transfer(transfer),
        Panel::Done(outcome) => painter.done(outcome),
        Panel::Pair(pair) => painter.pair(pair),
        Panel::Settings(settings) => painter.settings(settings),
        Panel::Firewall => painter.firewall(),
    };
    DisplayList {
        width: WIDTH,
        height,
        items: painter.items,
        nodes: painter.nodes,
    }
}

/// Every control of `panel` in focus order, including device rows scrolled out of view, so the
/// keyboard reaches them all. `layout` lists the ones on show in the same order.
pub fn focus_order(panel: &Panel) -> Vec<ControlId> {
    match panel {
        Panel::Idle(idle) => {
            let mut order = vec![ControlId::Theme, ControlId::Settings];
            order.extend(idle.warning.map(warning_control));
            order.extend(idle.devices.iter().map(|device| ControlId::Device(device.key)));
            order.extend([ControlId::AddDevice, ControlId::ChooseFile, ControlId::SendClipboard,
                ControlId::Visibility]);
            order
        }
        Panel::Incoming(_) => vec![ControlId::Decline, ControlId::Accept],
        Panel::Transfer(_) => vec![ControlId::Cancel],
        Panel::Pair(pair) => match &pair.phase {
            PairPhase::Code { .. } => {
                let mut order: Vec<ControlId> = pair.nearby.iter()
                    .map(|device| ControlId::Device(device.key)).collect();
                order.push(ControlId::Cancel);
                order
            }
            PairPhase::Entry { .. } => vec![ControlId::CodeEntry, ControlId::Cancel],
            PairPhase::Pairing { .. } => vec![ControlId::Cancel],
            PairPhase::Paired { .. } => vec![ControlId::Close],
            PairPhase::Failed { .. } => vec![ControlId::Close, ControlId::Retry],
        },
        Panel::Settings(settings) => {
            let mut order = vec![ControlId::Back];
            for device in &settings.devices {
                if settings.renaming.as_ref().is_some_and(|renaming| renaming.key == device.key) {
                    order.push(ControlId::NameEntry(device.key));
                }
                order.extend([ControlId::AutoAccept(device.key), ControlId::Rename(device.key),
                    ControlId::Remove(device.key)]);
            }
            if !settings.devices.is_empty() {
                order.push(ControlId::RemoveAll);
            }
            order.push(ControlId::ChangeFolder);
            if settings.open_at_login.is_some() {
                order.push(ControlId::OpenAtLogin);
            }
            order
        }
        Panel::Firewall => vec![ControlId::Later, ControlId::AllowFirewall],
        Panel::Done(Outcome::Sent { .. } | Outcome::Stopped { .. }) => vec![ControlId::Close],
        Panel::Done(Outcome::Received { folder, link, .. }) => {
            let mut order = vec![ControlId::Close];
            if folder.is_some() {
                order.push(ControlId::OpenFolder);
            }
            if link.is_some() {
                order.push(ControlId::OpenLink);
            }
            order
        }
        Panel::Done(Outcome::Failed { can_retry, .. }) => {
            let mut order = vec![ControlId::Close];
            if *can_retry {
                order.push(ControlId::Retry);
            }
            order
        }
    }
}

/// The control a warning offers: the network settings for a Public network, the rule for the
/// firewall.
fn warning_control(warning: Warning) -> ControlId {
    match warning {
        Warning::PublicNetwork => ControlId::NetworkSettings,
        Warning::Firewall => ControlId::AllowFirewall,
    }
}

/// The rows on show of a list of `len` that scrolls: the first one and how many, from
/// `first_row` clamped to the list.
fn window_of(first_row: usize, len: usize) -> (usize, usize) {
    let shown = len.min(VISIBLE_ROWS);
    (first_row.min(len - shown), shown)
}

fn window(idle: &Idle) -> (usize, usize) {
    window_of(idle.first_row, idle.devices.len())
}

/// The scrolling list of `panel`: where it starts, and the device keys in it.
fn rows_of(panel: &mut Panel) -> Option<(&mut usize, Vec<u64>)> {
    match panel {
        Panel::Idle(idle) => {
            Some((&mut idle.first_row, idle.devices.iter().map(|device| device.key).collect()))
        }
        Panel::Settings(settings) => Some((&mut settings.first_row,
            settings.devices.iter().map(|device| device.key).collect())),
        Panel::Pair(pair) if matches!(pair.phase, PairPhase::Code { .. }) => Some((
            &mut pair.first_row,
            pair.nearby.iter().map(|device| device.key).collect(),
        )),
        _ => None,
    }
}

/// The key of the row `id` stands for in the scrolling list of `panel`, if it is one.
fn list_key(panel: &Panel, id: ControlId) -> Option<u64> {
    match (panel, id) {
        (Panel::Idle(_) | Panel::Pair(_), ControlId::Device(key)) => Some(key),
        (Panel::Settings(_), ControlId::AutoAccept(key) | ControlId::Remove(key)
            | ControlId::Rename(key) | ControlId::NameEntry(key)) => Some(key),
        _ => None,
    }
}

/// Scrolls the device list so the row of `id` is on show, when the focus moves to it. Returns
/// whether the list moved.
pub fn reveal(panel: &mut Panel, id: ControlId) -> bool {
    let Some(key) = list_key(panel, id) else {
        return false;
    };
    let Some((first_row, keys)) = rows_of(panel) else {
        return false;
    };
    let Some(row) = keys.iter().position(|known| *known == key) else {
        return false;
    };
    let (first, shown) = window_of(*first_row, keys.len());
    let first = if row < first {
        row
    } else if row >= first + shown {
        row + 1 - shown
    } else {
        first
    };
    let moved = first != *first_row;
    *first_row = first;
    moved
}

/// Whether `id` is on show: false only for a row of a scrolling list outside its window, as a
/// wheel scroll or a re-sort can leave the focused row.
pub fn on_show(panel: &Panel, id: ControlId) -> bool {
    let Some(key) = list_key(panel, id) else {
        return true;
    };
    let (first_row, keys) = match panel {
        Panel::Idle(idle) => (idle.first_row, idle.devices.iter().map(|device| device.key).collect()),
        Panel::Settings(settings) => {
            (settings.first_row, settings.devices.iter().map(|device| device.key).collect())
        }
        Panel::Pair(pair) if matches!(pair.phase, PairPhase::Code { .. }) => {
            (pair.first_row, pair.nearby.iter().map(|device| device.key).collect::<Vec<u64>>())
        }
        _ => return true,
    };
    let Some(row) = keys.iter().position(|known| *known == key) else {
        return true;
    };
    let (first, shown) = window_of(first_row, keys.len());
    (first..first + shown).contains(&row)
}

/// A key went down, as `Interaction::key_down` takes it, except that Enter or Space on a
/// focused row off screen only brings it back into view: a row press sends, so nothing is set
/// off that a person cannot see. The next key sets it off.
pub fn key_down(panel: &mut Panel, interaction: &mut Interaction, key: control::Key,
    repeat: bool) -> Response {
    let activates = matches!(key, control::Key::Enter | control::Key::Space);
    if activates
        && let Some(id) = interaction.focus
        && !on_show(panel, id)
    {
        reveal(panel, id);
        interaction.focus_visible = true;
        return Response {
            changed: true,
            ..Response::default()
        };
    }
    let order = focus_order(panel);
    interaction.key_down(key, repeat, &order)
}

/// A key came up, as `Interaction::key_up` takes it, except that a Space press whose row went
/// off screen while held only brings it back into view.
pub fn key_up(panel: &mut Panel, interaction: &mut Interaction, key: control::Key) -> Response {
    let response = interaction.key_up(key);
    match response.activated {
        Some(id) if !on_show(panel, id) => {
            reveal(panel, id);
            Response {
                changed: true,
                activated: None,
                ..response
            }
        }
        _ => response,
    }
}

/// Scrolls the device list by `rows`, down for more than 0, stopping at the ends. Returns
/// whether the list moved.
pub fn scroll(panel: &mut Panel, rows: i32) -> bool {
    let Some((first_row, keys)) = rows_of(panel) else {
        return false;
    };
    let (first, shown) = window_of(*first_row, keys.len());
    let last = keys.len() - shown;
    let step = usize::try_from(rows.unsigned_abs()).unwrap_or(usize::MAX);
    let next = if rows < 0 { first.saturating_sub(step) } else { first.saturating_add(step).min(last) };
    let moved = next != *first_row;
    *first_row = next;
    moved
}

/// Turns mouse wheel movement into rows. A notch is `WHEEL_NOTCH`; a fine wheel or a touchpad
/// sends less, which adds up until it makes a row. A turn the other way drops what was left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wheel {
    rest: i32,
}

impl Wheel {
    /// The rows to scroll for a `WM_MOUSEWHEEL` delta: a turn away from the person (above 0)
    /// shows earlier rows, so it gives rows below 0, as `scroll` takes them.
    pub fn turn(&mut self, delta: i32) -> i32 {
        if (delta > 0 && self.rest < 0) || (delta < 0 && self.rest > 0) {
            self.rest = 0;
        }
        self.rest = self.rest.saturating_add(delta);
        let notches = self.rest / WHEEL_NOTCH;
        self.rest -= notches * WHEEL_NOTCH;
        -notches
    }

    /// The panel closed or its content changed: nothing carries over.
    pub fn reset(&mut self) {
        self.rest = 0;
    }
}

/// The time left as the panel says it: seconds under a minute, whole minutes rounded up above.
pub fn time_left(seconds: u64, language: Language, numbers: &NumberStyle) -> String {
    if seconds < 60 {
        let value = format::count(seconds, numbers);
        return Key::TransferSecondsLeft.filled(language, &[("seconds", &value)]);
    }
    let value = format::count(seconds.div_ceil(60), numbers);
    Key::TransferMinutesLeft.filled(language, &[("minutes", &value)])
}

const ELLIPSIS: char = '\u{2026}';
const PDI: char = '\u{2069}';

/// `text` cut at the end with an ellipsis so it fits `width`. An isolate the cut leaves open,
/// such as one around a peer's name, is closed before the ellipsis, so the ellipsis follows the
/// sentence's direction and nothing after the text can fall inside the isolate.
pub fn fit_end(text: &str, font: Font, width: f32, measure: &dyn Measure) -> String {
    if measure.width(text, font) <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let candidate = |keep: usize| {
        let mut out: String = chars[..keep].iter().collect();
        out.truncate(out.trim_end().len());
        let open = out.chars().fold(0usize, |open, c| match c {
            '\u{2066}'..='\u{2068}' => open + 1,
            PDI => open.saturating_sub(1),
            _ => open,
        });
        out.extend(std::iter::repeat_n(PDI, open));
        out.push(ELLIPSIS);
        out
    };
    let (mut low, mut high) = (0, chars.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        if measure.width(&candidate(mid), font) <= width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    candidate(low)
}

/// `text` cut at the start with an ellipsis so its end fits `width`, as a text box scrolled to
/// its caret at the end shows it.
pub fn fit_start(text: &str, font: Font, width: f32, measure: &dyn Measure) -> String {
    if measure.width(text, font) <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let candidate = |skip: usize| {
        let mut out = String::from(ELLIPSIS);
        out.extend(&chars[skip..]);
        out
    };
    let (mut low, mut high) = (1, chars.len());
    while low < high {
        let mid = (low + high) / 2;
        if measure.width(&candidate(mid), font) <= width {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    candidate(low)
}

/// `make(value)`, with `value` cut in the middle so the whole fits `width`. A file keeps its
/// extension in view this way. If even an ellipsis alone does not fit, the whole is cut at the end.
pub fn fit_middle(
    make: impl Fn(&str) -> String,
    value: &str,
    font: Font,
    width: f32,
    measure: &dyn Measure,
) -> String {
    let whole = make(value);
    if measure.width(&whole, font) <= width {
        return whole;
    }
    let chars: Vec<char> = value.chars().collect();
    let candidate = |keep: usize| {
        let front = keep.div_ceil(2);
        let back = keep - front;
        let mut cut: String = chars[..front].iter().collect();
        cut.push(ELLIPSIS);
        cut.extend(&chars[chars.len() - back..]);
        make(&cut)
    };
    let (mut low, mut high) = (0, chars.len().saturating_sub(1));
    while low < high {
        let mid = (low + high).div_ceil(2);
        if measure.width(&candidate(mid), font) <= width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let best = candidate(low);
    if measure.width(&best, font) <= width {
        best
    } else {
        fit_end(&best, font, width, measure)
    }
}

/// `text` broken into lines that fit `width`, at spaces where it can and inside a word that is
/// wider than a line. Past `max_lines` the last line is cut with an ellipsis.
pub fn wrap(text: &str, font: Font, width: f32, max_lines: usize, measure: &dyn Measure)
    -> Vec<String> {
    let mut lines = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && lines.len() < max_lines.max(1) {
        if lines.len() + 1 == max_lines.max(1) || measure.width(rest, font) <= width {
            lines.push(fit_end(rest, font, width, measure));
            break;
        }
        let mut cut = None;
        for (index, c) in rest.char_indices() {
            if c == ' ' && index > 0 {
                if measure.width(&rest[..index], font) <= width {
                    cut = Some(index);
                } else {
                    break;
                }
            }
        }
        let cut = cut.unwrap_or_else(|| {
            // No space fits: as much of the word as fits, at least one character, and after a
            // slash or other mark of a link or a file name when one is in reach.
            let ends: Vec<usize> = rest.char_indices().map(|(index, c)| index + c.len_utf8())
                .collect();
            let (mut low, mut high) = (0, ends.len() - 1);
            while low < high {
                let mid = (low + high).div_ceil(2);
                if measure.width(&rest[..ends[mid]], font) <= width {
                    low = mid;
                } else {
                    high = mid - 1;
                }
            }
            let fits = ends[low];
            rest[..fits]
                .char_indices()
                .filter(|(index, c)| *index > 0 && "/?&=#-_.".contains(*c))
                .map(|(index, c)| index + c.len_utf8())
                .next_back()
                .filter(|after| *after < rest.len())
                .unwrap_or(fits)
        });
        lines.push(rest[..cut].trim_end().to_owned());
        rest = rest[cut..].trim_start();
    }
    lines
}

const TITLE: Font = Font {
    size: TEXT,
    weight: Weight::Semibold,
};
const NAME: Font = Font {
    size: TEXT,
    weight: Weight::Medium,
};
const BODY: Font = Font {
    size: TEXT,
    weight: Weight::Regular,
};
const SUB: Font = Font {
    size: SMALL,
    weight: Weight::Regular,
};
/// The sketch's `.foot .link`: the foot's small size, weight 500.
const LINK: Font = Font {
    size: SMALL,
    weight: Weight::Medium,
};
const CODE: Font = Font {
    size: CODE_TEXT,
    weight: Weight::Semibold,
};

/// How a line of text looks: its line box height, font and colour.
#[derive(Clone, Copy)]
struct Style {
    line: f32,
    font: Font,
    color: Color,
}

fn style(line: f32, font: Font, color: Color) -> Style {
    Style { line, font, color }
}

/// One button of a row of actions.
struct Button {
    id: ControlId,
    label: String,
    glyph: Option<Glyph>,
    primary: bool,
}

impl Button {
    fn plain(id: ControlId, key: Key, language: Language) -> Button {
        Button {
            id,
            label: key.text(language).to_owned(),
            glyph: None,
            primary: false,
        }
    }

    fn primary(id: ControlId, key: Key, language: Language) -> Button {
        Button {
            primary: true,
            ..Button::plain(id, key, language)
        }
    }
}

/// How a control is drawn right now.
#[derive(Clone, Copy)]
struct State {
    hovered: bool,
    pressed: bool,
}

/// A control's look, for `Painter::control`.
struct Spec {
    id: ControlId,
    role: Role,
    name: String,
    bounds: Bounds,
    /// The control's corner radius, which the focus ring follows.
    radius: f32,
    toggled: Option<bool>,
    /// What a place to type holds, for `Node::value`.
    value: Option<String>,
}

/// `color` with its alpha times `factor`, for a fill a step stronger than the sketch's.
fn denser(color: Color, factor: f32) -> Color {
    Color {
        a: (f32::from(color.a) * factor).round().clamp(0.0, 255.0) as u8,
        ..color
    }
}

/// `value` moved toward `center` to `scale` of its distance.
fn toward(value: f32, center: f32, scale: f32) -> f32 {
    center + (value - center) * scale
}

/// `bounds` shrunk to `scale` about the point `(cx, cy)`.
fn shrunk(bounds: Bounds, cx: f32, cy: f32, scale: f32) -> Bounds {
    Bounds::new(toward(bounds.x, cx, scale), toward(bounds.y, cy, scale), bounds.width * scale,
        bounds.height * scale)
}

/// `item` shrunk to `scale` about the middle of `about`, as a CSS `transform: scale()` on the
/// control that holds it. Text shrinks with its font, as the browser draws it.
fn shrink(item: &mut Item, about: Bounds, scale: f32) {
    let (cx, cy) = (about.center_x(), about.center_y());
    match item {
        Item::Shape(shape) => {
            shape.bounds = shrunk(shape.bounds, cx, cy, scale);
            shape.radius *= scale;
        }
        Item::Text(text) => {
            text.x = toward(text.x, cx, scale);
            text.y = toward(text.y, cy, scale);
            text.line *= scale;
            text.width *= scale;
            text.font.size *= scale;
        }
        Item::Icon(icon) => icon.bounds = shrunk(icon.bounds, cx, cy, scale),
        Item::Tile(tile) => {
            tile.bounds = shrunk(tile.bounds, cx, cy, scale);
            tile.radius *= scale;
        }
    }
}

/// The left side of an ask row: a device's avatar or a status mark.
enum Mark {
    Avatar(Glyph),
    Ok,
    Bad,
}

struct Painter<'a> {
    context: &'a Context<'a>,
    items: Vec<Item>,
    nodes: Vec<Node>,
    /// Text placed now is part of a control or a node of its own, so it adds no text node.
    silent: bool,
}

impl Painter<'_> {
    fn language(&self) -> Language {
        self.context.language
    }

    fn palette(&self) -> Palette {
        self.context.palette
    }

    fn width(&self, text: &str, font: Font) -> f32 {
        self.context.measure.width(text, font)
    }

    fn fill(&mut self, bounds: Bounds, radius: f32, color: Color) {
        self.items.push(Item::Shape(Shape {
            bounds,
            radius,
            fill: Some(color),
            stroke: None,
        }));
    }

    fn outline(&mut self, bounds: Bounds, radius: f32, fill: Option<Color>, stroke: Stroke) {
        self.items.push(Item::Shape(Shape {
            bounds,
            radius,
            fill,
            stroke: Some(stroke),
        }));
    }

    fn icon(&mut self, glyph: Glyph, bounds: Bounds, color: Color) {
        self.items.push(Item::Icon(Icon {
            glyph,
            bounds,
            color,
        }));
    }

    /// Text from `x`, cut at the end to `width`.
    fn text(&mut self, x: f32, y: f32, width: f32, style: Style, text: &str) {
        self.text_named(x, y, width, style, text, text);
    }

    /// Text from `x`, cut at the end to `width`, which assistive technology reads as `name`.
    fn text_named(&mut self, x: f32, y: f32, width: f32, style: Style, text: &str, name: &str) {
        let cut = fit_end(text, style.font, width, self.context.measure);
        self.place(x, y, style, cut, name);
    }

    /// Text centred between `left` and `left + width`, cut at the end if it does not fit.
    fn centered(&mut self, left: f32, width: f32, y: f32, style: Style, text: &str) {
        self.centered_named(left, width, y, style, text, text);
    }

    /// `centered`, which assistive technology reads as `name`.
    fn centered_named(&mut self, left: f32, width: f32, y: f32, style: Style, text: &str,
        name: &str) {
        let cut = fit_end(text, style.font, width, self.context.measure);
        let measured = self.width(&cut, style.font);
        self.place(left + (width - measured) / 2.0, y, style, cut, name);
    }

    /// Text that ends at `right`.
    fn trailing(&mut self, right: f32, y: f32, width: f32, style: Style, text: &str) {
        let cut = fit_end(text, style.font, width, self.context.measure);
        let measured = self.width(&cut, style.font);
        self.place(right - measured, y, style, cut, text);
    }

    /// Draws `text` and, outside a control, lists it for assistive technology as `name`, the
    /// whole text before any cut.
    fn place(&mut self, x: f32, y: f32, style: Style, text: String, name: &str) {
        if text.is_empty() {
            return;
        }
        let width = self.width(&text, style.font);
        if !self.silent {
            self.node(Role::Text, name.to_owned(), Bounds::new(x, y, width, style.line));
        }
        self.items.push(Item::Text(Text {
            x,
            y,
            line: style.line,
            width,
            font: style.font,
            color: style.color,
            text,
        }));
    }

    /// An element that is not a control, such as a progress bar or the pairing code.
    fn node(&mut self, role: Role, name: String, bounds: Bounds) {
        self.nodes.push(Node {
            role,
            name,
            bounds,
            control: None,
            toggled: None,
            value: None,
        });
    }

    /// Runs `body` with text nodes off, for text that a node of its own will describe.
    fn quietly(&mut self, body: impl FnOnce(&mut Self)) {
        let was = std::mem::replace(&mut self.silent, true);
        body(self);
        self.silent = was;
    }

    /// Draws a control with `body`, which gets its hover and press state, then shrinks it when
    /// pressed, rings it when it shows the focus, and lists it with its role and name. The
    /// switch keeps its size when pressed, as its knob stretches instead, and so does a place
    /// to type.
    fn control(&mut self, spec: Spec, body: impl FnOnce(&mut Self, State)) {
        let interaction = self.context.interaction;
        let state = State {
            hovered: interaction.is_hovered(spec.id),
            pressed: interaction.is_pressed(spec.id),
        };
        let start = self.items.len();
        self.quietly(|painter| body(painter, state));
        let shrinks = spec.role != Role::CheckBox && spec.role != Role::Edit;
        if state.pressed && !self.context.reduce_motion && shrinks {
            for item in &mut self.items[start..] {
                shrink(item, spec.bounds, PRESSED_SCALE);
            }
        }
        if interaction.shows_focus(spec.id) {
            let ring = FOCUS_OFFSET + FOCUS_WIDTH;
            let stroke = Stroke {
                width: FOCUS_WIDTH,
                color: self.palette().ring,
                dashed: false,
            };
            self.outline(spec.bounds.outset(ring), spec.radius + ring, None, stroke);
        }
        self.nodes.push(Node {
            role: spec.role,
            name: spec.name,
            bounds: spec.bounds,
            control: Some(spec.id),
            toggled: spec.toggled,
            value: spec.value,
        });
    }

    /// A row's or the icon button's fill: the sketch's `--hover` under the pointer.
    fn subtle(&mut self, bounds: Bounds, radius: f32, state: State) {
        let palette = self.palette();
        if state.pressed {
            self.fill(bounds, radius, palette.pressed);
        } else if state.hovered {
            self.fill(bounds, radius, palette.hover);
        }
    }

    /// A row of equal buttons from `y`, and the bottom of the panel under it.
    fn actions(&mut self, y: f32, buttons: &[Button]) -> f32 {
        let count = buttons.len().max(1) as f32;
        let inner = WIDTH - 2.0 * PADDING;
        let width = (inner - BUTTON_GAP * (count - 1.0)) / count;
        for (index, button) in buttons.iter().enumerate() {
            let x = PADDING + index as f32 * (width + BUTTON_GAP);
            self.button(Bounds::new(x, y, width, CONTROL), button);
        }
        y + CONTROL + PADDING
    }

    /// One button on `bounds`.
    fn button(&mut self, bounds: Bounds, button: &Button) {
        let palette = self.palette();
        let (x, y, width) = (bounds.x, bounds.y, bounds.width);
        let spec = Spec {
            id: button.id,
            role: Role::Button,
            name: button.label.clone(),
            bounds,
            radius: CONTROL_RADIUS,
            toggled: None,
            value: None,
        };
        self.control(spec, |painter, state| {
            // Hover is the sketch's; pressed is lighter, with dimmer text, as on Windows 11.
            let (fill, ink) = match (button.primary, state.pressed, state.hovered) {
                (true, true, _) => (palette.accent.faded(0.8), palette.on_accent.faded(0.8)),
                (true, false, true) => (palette.accent.brightened(1.07), palette.on_accent),
                (true, false, false) => (palette.accent, palette.on_accent),
                (false, true, _) => (palette.control_pressed, palette.mute),
                (false, false, true) => (palette.control_hover, palette.ink),
                (false, false, false) => (palette.control, palette.ink),
            };
            painter.fill(bounds, CONTROL_RADIUS, fill);
            // The glyph and the label are centred together.
            let glyph_space = if button.glyph.is_some() {
                BUTTON_GLYPH + BUTTON_GLYPH_GAP
            } else {
                0.0
            };
            let label = fit_end(&button.label, NAME, width - glyph_space - 2.0 * ROW_INSET,
                painter.context.measure);
            let label_width = painter.width(&label, NAME);
            let start = x + (width - glyph_space - label_width) / 2.0;
            if let Some(glyph) = button.glyph {
                let top = y + (CONTROL - BUTTON_GLYPH) / 2.0;
                painter.icon(glyph, Bounds::new(start, top, BUTTON_GLYPH, BUTTON_GLYPH), ink);
            }
            let label_top = y + (CONTROL - LINE) / 2.0;
            painter.place(start + glyph_space, label_top, style(LINE, NAME, ink), label,
                &button.label);
        });
    }

    fn avatar(&mut self, x: f32, y: f32, glyph: Glyph, plain: bool) {
        let palette = self.palette();
        let bounds = Bounds::new(x, y, AVATAR, AVATAR);
        if plain {
            let stroke = Stroke {
                width: 1.0,
                color: palette.mute,
                dashed: true,
            };
            self.outline(bounds, AVATAR / 2.0, None, stroke);
            self.icon(glyph, inset(bounds, AVATAR_GLYPH), palette.mute);
        } else {
            self.fill(bounds, AVATAR / 2.0, palette.control);
            self.icon(glyph, inset(bounds, AVATAR_GLYPH), palette.ink);
        }
    }

    fn mark(&mut self, x: f32, y: f32, mark: &Mark) {
        let palette = self.palette();
        let bounds = Bounds::new(x, y, AVATAR, AVATAR);
        match *mark {
            Mark::Avatar(glyph) => self.avatar(x, y, glyph, false),
            // `color-mix(in srgb, var(--ok) 15%, transparent)`, and 14% for danger.
            Mark::Ok => {
                self.fill(bounds, AVATAR / 2.0, palette.ok.faded(0.15));
                self.icon(Glyph::Check, inset(bounds, AVATAR_GLYPH), palette.ok);
            }
            Mark::Bad => {
                self.fill(bounds, AVATAR / 2.0, palette.danger.faded(0.14));
                self.icon(Glyph::Warning, inset(bounds, AVATAR_GLYPH), palette.danger);
            }
        }
    }

    /// The sketch's `.ask` with a mark: a name line and a sub line beside it. Returns its bottom.
    fn ask(&mut self, mark: &Mark, title: &str, title_font: Font, sub: &str) -> f32 {
        self.ask_named(mark, title, title_font, sub, sub)
    }

    /// `ask`, with a sub line that was cut already, which assistive technology reads as
    /// `sub_name`.
    fn ask_named(&mut self, mark: &Mark, title: &str, title_font: Font, sub: &str,
        sub_name: &str) -> f32 {
        self.ask_wrapped(mark, title, title_font, sub, sub_name, 1)
    }

    /// `ask`, with a sub line that wraps to up to `lines` lines, for a reason a person must
    /// read in full, as macOS wraps it. The mark stays in the middle of the text beside it.
    fn ask_wrapped(&mut self, mark: &Mark, title: &str, title_font: Font, sub: &str,
        sub_name: &str, lines: usize) -> f32 {
        let palette = self.palette();
        let x = PADDING + AVATAR + ASK_GAP;
        let width = WIDTH - PADDING - x;
        let wrapped = if lines > 1 {
            wrap(sub, SUB, width, lines, self.context.measure)
        } else {
            vec![sub.to_owned()]
        };
        let sub_height = wrapped.len().max(1) as f32 * SMALL_LINE;
        let text_height = LINE + sub_height;
        let height = text_height.max(AVATAR);
        self.mark(PADDING, PADDING + (height - AVATAR) / 2.0, mark);
        let top = PADDING + (height - text_height) / 2.0;
        self.text(x, top, width, style(LINE, title_font, palette.ink), title);
        let sub_style = style(SMALL_LINE, SUB, palette.mute);
        if wrapped.len() <= 1 {
            self.text_named(x, top + LINE, width, sub_style, sub, sub_name);
        } else {
            self.quietly(|painter| {
                for (index, line) in wrapped.iter().enumerate() {
                    painter.text(x, top + LINE + index as f32 * SMALL_LINE, width, sub_style,
                        line);
                }
            });
            self.node(Role::Text, sub_name.to_owned(),
                Bounds::new(x, top + LINE, width, sub_height));
        }
        PADDING + height
    }

    /// A peer's text in a well across the panel, from `y`, up to `WELL_LINES` lines, each in the
    /// text's own isolate. Returns the well's bottom.
    fn well(&mut self, y: f32, text: &PeerText) -> f32 {
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;
        let lines = wrap(text.plain(), SUB, inner - 2.0 * WELL_X, WELL_LINES,
            self.context.measure);
        let height = lines.len() as f32 * SMALL_LINE + 2.0 * WELL_Y;
        let bounds = Bounds::new(PADDING, y, inner, height);
        self.fill(bounds, CONTROL_RADIUS, palette.control);
        self.quietly(|painter| {
            for (index, line) in lines.iter().enumerate() {
                let isolated = text.isolate(line);
                painter.place(PADDING + WELL_X, y + WELL_Y + index as f32 * SMALL_LINE,
                    style(SMALL_LINE, SUB, palette.ink), isolated.clone(), &isolated);
            }
        });
        self.node(Role::Text, text.isolated(), bounds);
        y + height
    }

    /// The app's own lines across the panel, from `y`. Returns their bottom.
    fn note(&mut self, y: f32, text: &str) -> f32 {
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;
        let lines = wrap(text, SUB, inner, usize::MAX, self.context.measure);
        let height = lines.len() as f32 * SMALL_LINE;
        self.quietly(|painter| {
            for (index, line) in lines.iter().enumerate() {
                painter.text(PADDING, y + index as f32 * SMALL_LINE, inner,
                    style(SMALL_LINE, SUB, palette.mute), line);
            }
        });
        self.node(Role::Text, text.to_owned(), Bounds::new(PADDING, y, inner, height));
        y + height
    }

    /// A device row at `top`: its avatar, its name and its sub line, with the green dot of a
    /// paired device. Assistive technology reads `spoken`, then the sub line.
    #[allow(clippy::too_many_arguments)]
    fn device_row(&mut self, top: f32, id: ControlId, avatar: (Glyph, bool), dot: bool,
        name: &str, spoken: &str, detail: &str) {
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;
        let avatar_y = top + (ROW - AVATAR) / 2.0;
        let text_top = top + ROW_INSET;
        let x = PADDING + ROW_INSET + AVATAR + AVATAR_GAP;
        let width = WIDTH - PADDING - ROW_INSET - x;
        let sub_top = text_top + ROW_SUB_MIDDLE - SMALL_LINE / 2.0;
        let bounds = Bounds::new(PADDING, top, inner, ROW);
        let spec = Spec {
            id,
            role: Role::Button,
            name: format!("{spoken}, {detail}"),
            bounds,
            radius: ROW_RADIUS,
            toggled: None,
            value: None,
        };
        self.control(spec, |painter, state| {
            painter.subtle(bounds, ROW_RADIUS, state);
            painter.avatar(PADDING + ROW_INSET, avatar_y, avatar.0, avatar.1);
            painter.text(x, text_top, width, style(LINE, NAME, palette.ink), name);
            if dot {
                // The dot sits 1 DIP above the text's middle, `vertical-align: 1px`.
                let middle = text_top + ROW_SUB_MIDDLE + 0.5;
                let dot = Bounds::new(x, middle - DOT / 2.0, DOT, DOT);
                painter.fill(dot, DOT / 2.0, palette.ok);
                let after = DOT + DOT_GAP;
                painter.text(x + after, sub_top, width - after,
                    style(SMALL_LINE, SUB, palette.mute), detail);
            } else {
                painter.text(x, sub_top, width, style(SMALL_LINE, SUB, palette.mute), detail);
            }
        });
    }

    /// A switch on `track`, which reads as `name`, on or off.
    fn switch(&mut self, id: ControlId, name: String, track: Bounds, on: bool) {
        let palette = self.palette();
        let spec = Spec {
            id,
            role: Role::CheckBox,
            name,
            bounds: track,
            radius: SWITCH_HEIGHT / 2.0,
            toggled: Some(on),
            value: None,
        };
        self.control(spec, |painter, state| {
            // The sketch gives the switch no hover or press: a denser track under the pointer,
            // and a stretched knob while pressed, as on Windows 11.
            let fill = match (on, state.pressed, state.hovered) {
                (true, true, _) => palette.accent.faded(0.8),
                (true, false, true) => palette.accent.brightened(1.07),
                (true, false, false) => palette.accent,
                (false, true, _) => denser(palette.control_hover, 1.8),
                (false, false, true) => denser(palette.control_hover, 1.4),
                (false, false, false) => palette.control_hover,
            };
            painter.fill(track, SWITCH_HEIGHT / 2.0, fill);
            let knob = if state.pressed { KNOB + KNOB_STRETCH } else { KNOB };
            let knob_x = if on { track.right() - 2.0 - knob } else { track.x + 2.0 };
            painter.fill(Bounds::new(knob_x, track.y + 2.0, knob, KNOB), KNOB / 2.0,
                palette.knob);
        });
    }

    /// An icon button such as the gear, which reads as `name`.
    fn icon_button(&mut self, id: ControlId, name: String, bounds: Bounds, glyph: Glyph) {
        let palette = self.palette();
        let spec = Spec {
            id,
            role: Role::Button,
            name,
            bounds,
            radius: CONTROL_RADIUS,
            toggled: None,
            value: None,
        };
        self.control(spec, |painter, state| {
            painter.subtle(bounds, CONTROL_RADIUS, state);
            painter.icon(glyph, inset(bounds, ICON_BUTTON_GLYPH), palette.mute);
        });
    }

    fn idle(&mut self, idle: &Idle) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;

        // Head: the title, the theme button and the settings button.
        let head_middle = PADDING + HEAD / 2.0;
        self.text(PADDING, head_middle - LINE / 2.0, inner - 2.0 * ICON_BUTTON - HEAD_BUTTON_GAP,
            style(LINE, TITLE, palette.ink), Key::IdleDevices.text(language));
        let gear = Bounds::new(WIDTH - PADDING - ICON_BUTTON, PADDING, ICON_BUTTON, ICON_BUTTON);
        let theme = Bounds { x: gear.x - HEAD_BUTTON_GAP - ICON_BUTTON, ..gear };
        let theme_name = match palette.theme {
            Theme::Dark => Key::IdleThemeToLight,
            Theme::Light => Key::IdleThemeToDark,
        };
        self.icon_button(ControlId::Theme, theme_name.text(language).to_owned(), theme,
            Glyph::Sun);
        self.icon_button(ControlId::Settings, Key::IdleSettings.text(language).to_owned(), gear,
            Glyph::Gear);

        // A warning, then device rows scrolled to `first_row`, or the empty notice, then Add new
        // device, which stays on show.
        let mut rows_top = PADDING + HEAD + GAP;
        if let Some(warning) = idle.warning {
            rows_top = self.warning(rows_top, warning) + GAP;
        }
        if idle.devices.is_empty() {
            rows_top = self.empty_notice(rows_top) + ROW_GAP;
        }
        let (first, shown) = window(idle);
        let mut y = rows_top;
        let add_row = idle.devices.len();
        for index in (first..first + shown).chain([add_row]) {
            let top = y;
            let device = idle.devices.get(index);
            // A row reads as its name and its sub line, as on macOS, where a peer's name is
            // isolated so it cannot reorder the words after it.
            match device {
                Some(device) => {
                    let detail = match device.status {
                        DeviceStatus::Paired => Key::IdlePairedReady,
                        DeviceStatus::Visible => Key::IdleVisibleReady,
                    }
                    .text(language);
                    self.device_row(top, ControlId::Device(device.key),
                        (device.kind.glyph(), false), device.status == DeviceStatus::Paired,
                        device.name.plain(), &device.name.isolated(), detail);
                }
                None => {
                    let name = Key::IdleAddDevice.text(language);
                    self.device_row(top, ControlId::AddDevice, (Glyph::Plus, true), false, name,
                        name, Key::IdleAddDeviceHint.text(language));
                }
            }
            y = top + ROW + ROW_GAP;
        }
        y -= ROW_GAP;
        if idle.devices.len() > shown {
            // A quiet cue that more rows scroll, beside the device rows.
            let area = shown as f32 * (ROW + ROW_GAP) - ROW_GAP;
            self.cue(rows_top, area, (first, shown), idle.devices.len());
        }

        // The drop zone.
        let drop_top = y + GAP;
        let drop = Bounds::new(PADDING, drop_top, inner, DROP_PADDING * 2.0 + LINE + 2.0);
        let (fill, stroke, ink) = if idle.drop_hot {
            let stroke = Stroke {
                width: 1.0,
                color: palette.ring,
                dashed: false,
            };
            (Some(palette.accent.faded(0.12)), stroke, palette.ink)
        } else {
            let stroke = Stroke {
                width: 1.0,
                color: palette.line,
                dashed: true,
            };
            (None, stroke, palette.mute)
        };
        self.outline(drop, ROW_RADIUS, fill, stroke);
        let hint = idle
            .notice
            .as_deref()
            .unwrap_or(Key::IdleDropHint.text(language));
        // Inside the 1-DIP border and the sketch's 12-DIP side padding.
        self.centered(PADDING + 1.0 + 12.0, inner - 2.0 - 24.0, drop_top + 1.0 + DROP_PADDING,
            style(LINE, BODY, ink), hint);

        // Choose File and Send Clipboard.
        let buttons = [
            Button {
                glyph: Some(Glyph::File),
                ..Button::plain(ControlId::ChooseFile, Key::IdleChooseFile, language)
            },
            Button {
                glyph: Some(Glyph::Clipboard),
                ..Button::plain(ControlId::SendClipboard, Key::IdleSendClipboard, language)
            },
        ];
        let foot_top = self.actions(drop.bottom() + GAP, &buttons);
        self.foot(foot_top, ControlId::Visibility, Key::IdleVisibleToEveryone.text(language),
            idle.visible_to_everyone)
    }

    /// The sketch's foot from `top`: a line, then a label and its switch. Returns the bottom.
    fn foot(&mut self, top: f32, id: ControlId, label: &str, on: bool) -> f32 {
        let palette = self.palette();
        self.fill(Bounds::new(0.0, top, WIDTH, 1.0), 0.0, palette.line);
        let content = top + 1.0 + FOOT_PADDING;
        let switch_x = WIDTH - PADDING - SWITCH_WIDTH;
        // The switch takes this text as its name, so the text is no node of its own.
        self.quietly(|painter| {
            painter.text(PADDING, content, switch_x - 6.0 - PADDING,
                style(SMALL_LINE, SUB, palette.mute), label);
        });
        let track = Bounds::new(switch_x, content + (SMALL_LINE - SWITCH_HEIGHT) / 2.0,
            SWITCH_WIDTH, SWITCH_HEIGHT);
        self.switch(id, label.to_owned(), track, on);
        content + SMALL_LINE + FOOT_PADDING
    }

    /// No device found, as macOS's `EmptyNotice`: the title and the hint centred in a block the
    /// width of a row, from `top`. Returns its bottom.
    fn empty_notice(&mut self, top: f32) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;
        let width = inner - 2.0 * ROW_INSET;
        let title = Key::EmptyTitle.text(language);
        let hint = Key::EmptyHint.text(language);
        let lines = wrap(hint, SUB, width, usize::MAX, self.context.measure);
        let height = (2.0 * ROW_INSET + LINE + lines.len() as f32 * SMALL_LINE).ceil();
        let left = PADDING + ROW_INSET;
        self.quietly(|painter| {
            painter.centered(left, width, top + ROW_INSET, style(LINE, NAME, palette.ink), title);
            for (index, line) in lines.iter().enumerate() {
                painter.centered(left, width, top + ROW_INSET + LINE + index as f32 * SMALL_LINE,
                    style(SMALL_LINE, SUB, palette.mute), line);
            }
        });
        self.node(Role::Text, format!("{title}, {hint}"), Bounds::new(PADDING, top, inner, height));
        top + height
    }

    /// Why devices may be missing, from `top`: the sketch's `.ask` with its warning mark, a title,
    /// the reason, and a link in the sketch's `.foot .link` look that acts on it. Returns its
    /// bottom.
    fn warning(&mut self, top: f32, warning: Warning) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let (title, reason, action) = match warning {
            Warning::PublicNetwork => {
                (Key::NetworkPublicTitle, Key::NetworkPublic, Key::NetworkOpenSettings)
            }
            Warning::Firewall => {
                (Key::NetworkFirewallTitle, Key::NetworkFirewall, Key::FirewallAllow)
            }
        };
        let (title, reason, action) =
            (title.text(language), reason.text(language), action.text(language));
        let x = PADDING + AVATAR + ASK_GAP;
        let width = WIDTH - PADDING - x;
        let lines = wrap(reason, SUB, width, usize::MAX, self.context.measure);
        let reason_height = lines.len() as f32 * SMALL_LINE;
        let text_height = LINE + reason_height + LINK_GAP + SMALL_LINE;
        let height = text_height.max(AVATAR);
        self.mark(PADDING, top + (height - AVATAR) / 2.0, &Mark::Bad);
        let text_top = top + (height - text_height) / 2.0;
        self.text(x, text_top, width, style(LINE, NAME, palette.ink), title);
        let reason_top = text_top + LINE;
        let sub = style(SMALL_LINE, SUB, palette.mute);
        self.quietly(|painter| {
            for (index, line) in lines.iter().enumerate() {
                painter.text(x, reason_top + index as f32 * SMALL_LINE, width, sub, line);
            }
        });
        self.node(Role::Text, reason.to_owned(), Bounds::new(x, reason_top, width, reason_height));

        let link_top = reason_top + reason_height + LINK_GAP;
        let label = fit_end(action, LINK, width - LINK_PAD, self.context.measure);
        let label_width = self.width(&label, LINK);
        let bounds = Bounds::new(x - LINK_PAD, link_top, label_width + 2.0 * LINK_PAD, SMALL_LINE);
        let spec = Spec {
            id: warning_control(warning),
            role: Role::Button,
            name: action.to_owned(),
            bounds,
            radius: CONTROL_RADIUS,
            toggled: None,
            value: None,
        };
        self.control(spec, |painter, state| {
            painter.subtle(bounds, CONTROL_RADIUS, state);
            painter.place(x, link_top, style(SMALL_LINE, LINK, palette.ink), label, action);
        });
        top + height
    }

    /// The first run's explanation of the firewall prompt: a title, the explanation, then Not now
    /// and Allow. The sketch has none, so it takes the settings view's head and the sketch's
    /// `.sub` text and actions.
    fn firewall(&mut self) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;
        let head_middle = PADDING + HEAD / 2.0;
        self.text(PADDING, head_middle - LINE / 2.0, inner, style(LINE, TITLE, palette.ink),
            Key::FirewallTitle.text(language));
        let bottom = self.note(PADDING + HEAD + SETTINGS_SECTION_GAP,
            Key::FirewallExplain.text(language));
        let buttons = [
            Button::plain(ControlId::Later, Key::FirewallLater, language),
            Button::primary(ControlId::AllowFirewall, Key::FirewallAllow, language),
        ];
        self.actions(bottom + GAP, &buttons)
    }

    fn incoming(&mut self, incoming: &Incoming) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let sub = size_line(incoming.size, incoming.paired, language, self.context.numbers);
        let text_height = LINE * 2.0 + if sub.is_some() { SMALL_LINE } else { 0.0 };
        let tiles = incoming.tiles.min(3);
        let lead = text_height.max(if tiles == 0 { AVATAR } else { THUMBS });
        let x = if tiles == 0 {
            self.mark(PADDING, PADDING + (lead - AVATAR) / 2.0,
                &Mark::Avatar(incoming.kind.glyph()));
            PADDING + AVATAR + ASK_GAP
        } else {
            // Back to front, each 5 DIPs along the sketch's diagonal: the back tile sits right
            // and high, the front one left and low, and fewer tiles sit in the middle, as on
            // macOS. The front tile is always the sketch's third.
            let top = PADDING + (lead - THUMBS) / 2.0;
            let count = f32::from(tiles);
            let margin = (THUMBS - THUMB - (count - 1.0) * THUMB_STEP) / 2.0;
            let fill = match incoming.face {
                Face::Sample => TileFill::Sample,
                Face::Preview => TileFill::Preview,
                Face::Kind(_) => TileFill::Plain,
            };
            let mut front = Bounds::new(PADDING, top, THUMB, THUMB);
            for index in 0..tiles {
                let along = f32::from(index);
                front = Bounds::new(PADDING + margin + (count - 1.0 - along) * THUMB_STEP,
                    top + margin + along * THUMB_STEP, THUMB, THUMB);
                self.items.push(Item::Tile(Tile {
                    bounds: front,
                    radius: THUMB_RADIUS,
                    slot: 3 - tiles + index,
                    edge: palette.panel_edge,
                    fill,
                    plain: palette.tile,
                }));
            }
            if let Face::Kind(glyph) = incoming.face {
                self.icon(glyph, inset(front, THUMB_GLYPH), palette.mute);
            }
            PADDING + THUMBS + ASK_GAP
        };
        let width = WIDTH - PADDING - x;
        let top = PADDING + (lead - text_height) / 2.0;
        self.text(x, top, width, style(LINE, NAME, palette.ink), incoming.sender.plain());
        let wants = Key::IncomingWantsToSend.filled(language, &[("summary", &incoming.summary)]);
        self.text(x, top + LINE, width, style(LINE, BODY, palette.ink), &wants);
        if let Some(sub) = &sub {
            self.text(x, top + LINE * 2.0, width, style(SMALL_LINE, SUB, palette.mute), sub);
        }
        let mut bottom = PADDING + lead;
        if let Some(line) = &incoming.line {
            bottom = self.well(bottom + GAP, line);
        }
        if let Some(warning) = &incoming.warning {
            bottom = self.note(bottom + GAP, warning);
        }
        let buttons = [
            Button::plain(ControlId::Decline, Key::IncomingDecline, language),
            Button::primary(ControlId::Accept, Key::IncomingAccept, language),
        ];
        self.actions(bottom + GAP, &buttons)
    }

    fn transfer(&mut self, transfer: &Transfer) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let numbers = self.context.numbers;
        let mark = Mark::Avatar(transfer.device.kind.glyph());
        let name = transfer.device.name.plain();
        let x = PADDING + AVATAR + ASK_GAP;
        let width = WIDTH - PADDING - x;
        // The sub line, and the bar's share with its two meta texts.
        let (bottom, bar) = match &transfer.phase {
            Phase::Preparing => (self.ask(&mark, name, NAME, Key::TransferPreparing.text(language)),
                None),
            Phase::Waiting => (self.ask(&mark, name, NAME, Key::TransferWaiting.text(language)),
                None),
            Phase::Receiving { summary } => {
                let key = Key::TransferReceivingFile;
                let sub = fit_middle(|file| key.filled(language, &[("file", file)]), summary, SUB,
                    width, self.context.measure);
                let whole = key.filled(language, &[("file", summary)]);
                (self.ask_named(&mark, name, NAME, &sub, &whole), None)
            }
            Phase::Converting { done, total } => {
                let bottom = self.ask(&mark, name, NAME, Key::TransferConverting.text(language));
                let meta = (Key::TransferPreparing.text(language).to_owned(), String::new());
                (bottom, Some((share(*done, *total), meta)))
            }
            Phase::Moving {
                direction,
                item,
                done,
                total,
                seconds_left,
            } => {
                let key = match direction {
                    Direction::Send => Key::TransferSendingFile,
                    Direction::Receive => Key::TransferReceivingFile,
                };
                let sub = fit_middle(|file| key.filled(language, &[("file", file)]), item, SUB,
                    width, self.context.measure);
                let whole = key.filled(language, &[("file", item)]);
                let bottom = self.ask_named(&mark, name, NAME, &sub, &whole);
                let count = Key::TransferCount.filled(language, &[
                    ("done", &format::size(*done, language, numbers)),
                    ("total", &format::size(*total, language, numbers)),
                ]);
                let left = seconds_left
                    .map(|seconds| time_left(seconds, language, numbers))
                    .unwrap_or_default();
                (bottom, Some((share(*done, *total), (count, left))))
            }
        };
        let cancel = [Button::plain(ControlId::Cancel, Key::TransferCancel, language)];
        let Some((fraction, (count, left))) = bar else {
            return self.actions(bottom + GAP, &cancel);
        };
        let inner = WIDTH - 2.0 * PADDING;
        let bar_top = bottom + BAR_GAP;
        self.fill(Bounds::new(PADDING, bar_top, inner, BAR), BAR / 2.0, palette.control);
        if fraction > 0.0 {
            self.fill(Bounds::new(PADDING, bar_top, inner * fraction, BAR), BAR / 2.0,
                palette.accent);
        }
        let meta = bar_top + BAR + META_GAP;
        let left_width = self.width(&left, SUB);
        let count_width = (inner - left_width - GAP).max(0.0);
        // The bar and its two texts read as one progress bar.
        self.quietly(|painter| {
            painter.text(PADDING, meta, count_width, style(SMALL_LINE, SUB, palette.mute),
                &count);
            painter.trailing(WIDTH - PADDING, meta, inner, style(SMALL_LINE, SUB, palette.mute),
                &left);
        });
        let name = if left.is_empty() { count } else { format!("{count}, {left}") };
        self.node(Role::ProgressBar, name,
            Bounds::new(PADDING, bar_top, inner, BAR + META_GAP + SMALL_LINE));
        self.actions(meta + SMALL_LINE + GAP, &cancel)
    }

    fn done(&mut self, outcome: &Outcome) -> f32 {
        let language = self.language();
        let (bottom, buttons) = match outcome {
            Outcome::Sent { summary, peer } => {
                let title = Key::DoneSent.filled(language, &[("summary", summary)]);
                // The name gives way, not the verb after it; the whole name is read.
                let received = |peer: &PeerText| {
                    Key::DonePeerReceived.filled(language, &[("peer", &peer.isolated())])
                };
                let bottom = self.ask_named(&Mark::Ok, &title, NAME, &received(&peer.for_title()),
                    &received(peer));
                (bottom, vec![Button::plain(ControlId::Close, Key::DoneClose, language)])
            }
            Outcome::Received { summary, folder, copied, link, peer } => {
                let title = Key::DoneReceived.filled(language, &[("summary", summary)]);
                let (sub, lines) = match (folder, copied) {
                    (Some(folder), true) => (Key::DoneInFolderTextCopied
                        .filled(language, &[("folder", folder)]), SUB_LINES),
                    (Some(folder), false) => {
                        (Key::DoneInFolder.filled(language, &[("folder", folder)]), 1)
                    }
                    (None, true) => (Key::DoneTextCopied.text(language).to_owned(), 1),
                    (None, false) => (peer.plain().to_owned(), 1),
                };
                let mut bottom = self.ask_wrapped(&Mark::Ok, &title, NAME, &sub, &sub, lines);
                if let Some(link) = link {
                    bottom = self.well(bottom + GAP, link);
                }
                let mut buttons = vec![Button::plain(ControlId::Close, Key::DoneClose, language)];
                if folder.is_some() {
                    let key = Key::DoneOpenFolder;
                    buttons.push(if link.is_some() {
                        Button::plain(ControlId::OpenFolder, key, language)
                    } else {
                        Button::primary(ControlId::OpenFolder, key, language)
                    });
                }
                if link.is_some() {
                    buttons.push(Button::primary(ControlId::OpenLink, Key::DoneOpenLink, language));
                }
                (bottom, buttons)
            }
            Outcome::Stopped { title, whole, summary } => {
                // The mark and the sub line of a failure, with the sentence as the title, as on
                // macOS.
                let palette = self.palette();
                let height = LINE + SMALL_LINE;
                self.mark(PADDING, PADDING + (height - AVATAR) / 2.0, &Mark::Bad);
                let x = PADDING + AVATAR + ASK_GAP;
                let width = WIDTH - PADDING - x;
                self.text_named(x, PADDING, width, style(LINE, NAME, palette.ink), title, whole);
                self.text(x, PADDING + LINE, width, style(SMALL_LINE, SUB, palette.mute), summary);
                (PADDING + height, vec![Button::plain(ControlId::Close, Key::DoneClose, language)])
            }
            Outcome::Failed { reason, can_retry } => {
                let title = Key::FailedTitle.text(language);
                let bottom = self.ask_wrapped(&Mark::Bad, title, NAME, reason, reason, SUB_LINES);
                let mut buttons = vec![Button::plain(ControlId::Close, Key::DoneClose, language)];
                if *can_retry {
                    buttons.push(Button::primary(ControlId::Retry, Key::FailedRetry, language));
                }
                (bottom, buttons)
            }
        };
        self.actions(bottom + GAP, &buttons)
    }

    fn pair(&mut self, pair: &Pair) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;
        // A result reads as a transfer's result does: a mark, a name line and a sub line.
        match &pair.phase {
            PairPhase::Paired { peer } => {
                let ready = Key::IdlePairedReady.text(language);
                let bottom = self.ask_wrapped(&Mark::Ok, peer.plain(), NAME, ready, ready,
                    SUB_LINES);
                return self.actions(bottom + GAP,
                    &[Button::plain(ControlId::Close, Key::DoneClose, language)]);
            }
            PairPhase::Failed { reason } => {
                let bottom = self.ask_wrapped(&Mark::Bad, Key::PairFailedTitle.text(language),
                    NAME, reason, reason, SUB_LINES);
                return self.actions(bottom + GAP, &[
                    Button::plain(ControlId::Close, Key::DoneClose, language),
                    Button::primary(ControlId::Retry, Key::FailedRetry, language),
                ]);
            }
            _ => {}
        }
        // The name gives way, not the verb after it; the whole name is read.
        let title = |peer: &PeerText| Key::PairTitle.filled(language, &[("peer", &peer.isolated())]);
        let (peer, hint) = match &pair.phase {
            PairPhase::Code { peer, .. } => (peer.as_ref(), Key::PairShowCodeHint),
            PairPhase::Entry { peer, .. } | PairPhase::Pairing { peer, .. } => {
                (Some(peer), Key::PairEnterCodeHint)
            }
            PairPhase::Paired { .. } | PairPhase::Failed { .. } => (None, Key::PairShowCodeHint),
        };
        let (shown, whole) = match peer {
            Some(peer) => (title(&peer.for_title()), title(peer)),
            None => {
                let text = Key::IdleAddDevice.text(language).to_owned();
                (text.clone(), text)
            }
        };
        self.centered_named(PADDING, inner, PADDING, style(LINE, TITLE, palette.ink), &shown,
            &whole);
        self.centered(PADDING, inner, PADDING + LINE, style(SMALL_LINE, SUB, palette.mute),
            hint.text(language));
        let cells_top = PADDING + LINE + SMALL_LINE + CODE_ABOVE;
        let row = 6.0 * CODE_CELL_WIDTH + 5.0 * CODE_GAP + CODE_SPLIT;
        let start = PADDING + (inner - row) / 2.0;
        let cells = Bounds::new(start, cells_top, row, CODE_CELL_HEIGHT);
        match &pair.phase {
            PairPhase::Code { code, .. } | PairPhase::Pairing { code, .. } => {
                let digits: Vec<String> = code
                    .iter()
                    .map(|digit| char::from(b'0' + digit % 10).to_string())
                    .collect();
                // The six cells read as one text, digit by digit.
                self.quietly(|painter| painter.code_cells(start, cells_top, &digits, None));
                let code = digits.join(" ");
                self.node(Role::Text, Key::PairCodeLabel.filled(language, &[("code", &code)]),
                    cells);
            }
            PairPhase::Entry { typed, .. } => {
                let digits: Vec<String> = typed
                    .iter()
                    .take(6)
                    .map(|digit| char::from(b'0' + digit % 10).to_string())
                    .collect();
                let spec = Spec {
                    id: ControlId::CodeEntry,
                    role: Role::Edit,
                    name: Key::PairEnterCodeHint.text(language).to_owned(),
                    bounds: cells,
                    radius: CONTROL_RADIUS,
                    toggled: None,
                    // The digits so far, as a text box holds them, read-only to assistive
                    // technology: digits come in through the window's keys.
                    value: Some(digits.concat()),
                };
                // The next box to fill is underlined in the accent, as a Windows 11 text box
                // that has the focus. The boxes darken under the pointer, as a text box does,
                // and keep their size when pressed.
                let next = digits.len();
                self.control(spec, |painter, state| {
                    let palette = painter.palette();
                    let fill = if state.pressed {
                        palette.control_pressed
                    } else if state.hovered {
                        palette.control_hover
                    } else {
                        palette.control
                    };
                    painter.code_cells(start, cells_top, &digits, Some((next, fill)));
                });
            }
            PairPhase::Paired { .. } | PairPhase::Failed { .. } => {}
        }
        let below = cells_top + CODE_CELL_HEIGHT + CODE_BELOW;
        let (line, color) = match &pair.phase {
            PairPhase::Entry { notice: Some(notice), .. } => (notice.as_str(), palette.danger),
            PairPhase::Pairing { .. } => (Key::PairWorking.text(language), palette.mute),
            _ => (Key::PairCodeValidity.text(language), palette.mute),
        };
        self.centered(PADDING, inner, below, style(SMALL_LINE, SUB, color), line);
        let mut y = below + SMALL_LINE;
        if matches!(pair.phase, PairPhase::Code { .. }) && !pair.nearby.is_empty() {
            // Who could be typed for instead: as the idle view's rows, scrolled to `first_row`,
            // with the same cue past `VISIBLE_ROWS`, so a crowd of names that sort first cannot
            // push a device out of reach.
            y += GAP;
            let rows_top = y;
            let (first, shown) = window_of(pair.first_row, pair.nearby.len());
            for device in &pair.nearby[first..first + shown] {
                self.device_row(y, ControlId::Device(device.key), (device.kind.glyph(), false),
                    false, device.name.plain(), &device.name.isolated(),
                    Key::PairEnterItsCode.text(language));
                y += ROW + ROW_GAP;
            }
            y -= ROW_GAP;
            if pair.nearby.len() > shown {
                let area = shown as f32 * (ROW + ROW_GAP) - ROW_GAP;
                self.cue(rows_top, area, (first, shown), pair.nearby.len());
            }
        }
        self.actions(y + GAP, &[Button::plain(ControlId::Cancel, Key::PairCancel, language)])
    }

    /// The quiet cue beside a list of `len` rows that scrolls, from `rows_top` over `area`, for
    /// the window `(first, shown)`: a 3-DIP bar in the right padding, the share and place of the
    /// rows on show. It is drawn, not a control.
    fn cue(&mut self, rows_top: f32, area: f32, (first, shown): (usize, usize), len: usize) {
        let palette = self.palette();
        let total = len as f32;
        let thumb = (area * shown as f32 / total).max(CUE_MIN);
        let travel = (len - shown) as f32;
        let top = rows_top + (area - thumb) * first as f32 / travel;
        let cue = Bounds::new(WIDTH - CUE_INSET - CUE_WIDTH, top, CUE_WIDTH, thumb);
        self.fill(cue, CUE_WIDTH / 2.0, palette.mute.faded(0.5));
    }

    /// The sketch's six code cells from `start`, with a gap after the third. For an entry,
    /// `entry` holds the cell to fill next, which gets the caret, and the cells' fill.
    fn code_cells(&mut self, start: f32, top: f32, digits: &[String],
        entry: Option<(usize, Color)>) {
        let palette = self.palette();
        let code_line = CODE_TEXT * 1.45;
        let fill = entry.map_or(palette.control, |(_, fill)| fill);
        let mut x = start;
        for index in 0..6 {
            let cell = Bounds::new(x, top, CODE_CELL_WIDTH, CODE_CELL_HEIGHT);
            self.fill(cell, CONTROL_RADIUS, fill);
            if entry.is_some_and(|(caret, _)| caret == index) {
                let caret = Bounds::new(x + CONTROL_RADIUS, cell.bottom() - CODE_CARET,
                    CODE_CELL_WIDTH - 2.0 * CONTROL_RADIUS, CODE_CARET);
                self.fill(caret, CODE_CARET / 2.0, palette.ring);
            }
            if let Some(digit) = digits.get(index) {
                self.centered(x, CODE_CELL_WIDTH, cell.center_y() - code_line / 2.0,
                    style(code_line, CODE, palette.ink), digit);
            }
            x += CODE_CELL_WIDTH + CODE_GAP + if index == 2 { CODE_SPLIT } else { 0.0 };
        }
    }

    fn settings(&mut self, settings: &Settings) -> f32 {
        let language = self.language();
        let palette = self.palette();
        let inner = WIDTH - 2.0 * PADDING;

        // Head: Back and the title.
        let back = Bounds::new(PADDING, PADDING, ICON_BUTTON, ICON_BUTTON);
        self.icon_button(ControlId::Back, Key::SettingsBack.text(language).to_owned(), back,
            Glyph::Back);
        let head_middle = PADDING + HEAD / 2.0;
        let title_x = back.right() + SETTINGS_TITLE_GAP;
        self.text(title_x, head_middle - LINE / 2.0, WIDTH - PADDING - title_x,
            style(LINE, TITLE, palette.ink), Key::IdleSettings.text(language));

        // Paired devices, each with its switch and Remove.
        let mut y = PADDING + HEAD + GAP;
        self.text(PADDING, y, inner, style(SMALL_LINE, SUB, palette.mute),
            Key::SettingsPairedDevices.text(language));
        y += SMALL_LINE + SETTINGS_SECTION_GAP;
        if settings.devices.is_empty() {
            self.text(PADDING, y, inner, style(LINE, BODY, palette.ink),
                Key::SettingsNoDevices.text(language));
            y += LINE;
        } else {
            let (first, shown) = window_of(settings.first_row, settings.devices.len());
            let rows_top = y;
            for device in &settings.devices[first..first + shown] {
                let typed = settings.renaming.as_ref()
                    .filter(|renaming| renaming.key == device.key)
                    .map(|renaming| renaming.text.as_str());
                self.paired_row(y, device, typed);
                y += ROW + ROW_GAP;
            }
            y -= ROW_GAP;
            if settings.devices.len() > shown {
                let area = y - rows_top;
                self.cue(rows_top, area, (first, shown), settings.devices.len());
            }
            // Remove all stays under the rows, outside the scrolling, whatever is on show.
            y += GAP;
            let remove_all = Bounds::new(PADDING, y, inner, CONTROL);
            self.button(remove_all, &Button::plain(ControlId::RemoveAll, Key::SettingsRemoveAll,
                language));
            y += CONTROL;
        }
        if let Some(notice) = &settings.notice {
            y += ROW_GAP;
            self.text(PADDING, y, inner, style(SMALL_LINE, SUB, palette.danger), notice);
            y += SMALL_LINE;
        }

        // The receive folder, under a line, with Change beside it.
        y += GAP;
        self.fill(Bounds::new(0.0, y, WIDTH, 1.0), 0.0, palette.line);
        let folder_top = y + 1.0 + GAP;
        let block = SMALL_LINE + LINE;
        let change = Bounds::new(WIDTH - PADDING - SETTINGS_CHANGE_WIDTH,
            folder_top + (block - CONTROL) / 2.0, SETTINGS_CHANGE_WIDTH, CONTROL);
        let text_width = change.x - BUTTON_GAP - PADDING;
        self.text(PADDING, folder_top, text_width, style(SMALL_LINE, SUB, palette.mute),
            Key::SettingsReceiveFolder.text(language));
        self.text(PADDING, folder_top + SMALL_LINE, text_width, style(LINE, NAME, palette.ink),
            &settings.folder);
        self.button(change, &Button::plain(ControlId::ChangeFolder, Key::SettingsChange,
            language));
        let bottom = folder_top + block + PADDING;
        match settings.open_at_login {
            Some(on) => {
                self.foot(bottom, ControlId::OpenAtLogin, Key::SettingsOpenAtLogin.text(language),
                    on)
            }
            None => bottom,
        }
    }

    /// A paired device: its avatar, name and "Accept without asking", with the switch, an icon
    /// Rename and an icon Remove at the right. The row itself is no control, as on macOS. While
    /// `typed` is the name being typed, a box takes the name's place, the hint the line under
    /// it, and Rename saves.
    fn paired_row(&mut self, top: f32, device: &PairedDevice, typed: Option<&str>) {
        let language = self.language();
        let palette = self.palette();
        let avatar_y = top + (ROW - AVATAR) / 2.0;
        let text_top = top + ROW_INSET;
        let x = PADDING + ROW_INSET + AVATAR + AVATAR_GAP;
        let remove = Bounds::new(WIDTH - PADDING - ICON_BUTTON, top + (ROW - ICON_BUTTON) / 2.0,
            ICON_BUTTON, ICON_BUTTON);
        let rename = Bounds::new(remove.x - SETTINGS_CONTROL_GAP - ICON_BUTTON, remove.y,
            ICON_BUTTON, ICON_BUTTON);
        let track = Bounds::new(rename.x - SETTINGS_CONTROL_GAP - SWITCH_WIDTH,
            top + (ROW - SWITCH_HEIGHT) / 2.0, SWITCH_WIDTH, SWITCH_HEIGHT);
        let width = track.x - SETTINGS_CONTROL_GAP - x;
        let sub_top = text_top + ROW_SUB_MIDDLE - SMALL_LINE / 2.0;
        self.avatar(PADDING + ROW_INSET, avatar_y, device.kind.glyph(), false);
        let peer = device.name.isolated();
        match typed {
            Some(text) => {
                self.name_entry(device, text, Bounds::new(x - NAME_BOX_INSET, text_top - 2.0,
                    width + NAME_BOX_INSET, LINE + 4.0));
                self.text(x, sub_top, width, style(SMALL_LINE, SUB, palette.mute),
                    Key::SettingsRenameHint.text(language));
            }
            None => {
                // The name is a line of its own; the controls' names read it isolated.
                self.text(x, text_top, width, style(LINE, NAME, palette.ink), device.name.plain());
                self.quietly(|painter| {
                    painter.text(x, sub_top, width, style(SMALL_LINE, SUB, palette.mute),
                        Key::SettingsAutoAccept.text(language));
                });
            }
        }
        self.switch(ControlId::AutoAccept(device.key),
            Key::SettingsAutoAcceptDevice.filled(language, &[("peer", &peer)]), track,
            device.auto_accept);
        let (name, glyph) = match typed {
            Some(_) => (Key::SettingsSaveName.text(language).to_owned(), Glyph::Check),
            None => (Key::SettingsRenameDevice.filled(language, &[("peer", &peer)]), Glyph::Pencil),
        };
        self.icon_button(ControlId::Rename(device.key), name, rename, glyph);
        self.icon_button(ControlId::Remove(device.key),
            Key::SettingsRemoveDevice.filled(language, &[("peer", &peer)]), remove, Glyph::Close);
    }

    /// The box a new name is typed into, with its caret after the text, which is cut at the
    /// start once it is longer than the box. Empty, it shows the device's own name, which an
    /// empty name gives back. Its value is the text so far, read-only to assistive technology,
    /// as the code entry's: characters come in through the window's keys.
    fn name_entry(&mut self, device: &PairedDevice, text: &str, bounds: Bounds) {
        let language = self.language();
        let spec = Spec {
            id: ControlId::NameEntry(device.key),
            role: Role::Edit,
            name: Key::SettingsNameEntry.text(language).to_owned(),
            bounds,
            radius: CONTROL_RADIUS,
            toggled: None,
            value: Some(text.to_owned()),
        };
        let text_x = bounds.x + NAME_BOX_INSET;
        let room = bounds.width - 2.0 * NAME_BOX_INSET - NAME_CARET;
        let line_top = bounds.y + 2.0;
        self.control(spec, |painter, state| {
            let palette = painter.palette();
            let fill = if state.pressed {
                palette.control_pressed
            } else if state.hovered {
                palette.control_hover
            } else {
                palette.control
            };
            let stroke = Stroke { width: 1.0, color: palette.ring, dashed: false };
            painter.outline(bounds, CONTROL_RADIUS, Some(fill), stroke);
            let shown = if text.is_empty() {
                painter.text(text_x, line_top, room, style(LINE, NAME, palette.mute),
                    device.own_name.plain());
                0.0
            } else {
                let fitted = fit_start(text, NAME, room, painter.context.measure);
                let width = painter.width(&fitted, NAME);
                painter.text(text_x, line_top, room, style(LINE, NAME, palette.ink), &fitted);
                width
            };
            let caret_height = LINE * 0.75;
            painter.fill(Bounds::new(text_x + shown, line_top + (LINE - caret_height) / 2.0,
                NAME_CARET, caret_height), 0.0, palette.ring);
        });
    }
}

/// The line under an Ask's summary: its size, and whether the sender is paired. None for a
/// paired sender of only links, which have no size.
pub(crate) fn size_line(size: u64, paired: bool, language: Language, numbers: &NumberStyle)
    -> Option<String> {
    if size == 0 {
        return (!paired).then(|| Key::IncomingNotPaired.text(language).to_owned());
    }
    let size = format::size(size, language, numbers);
    Some(if paired { size } else { Key::IncomingSizeNotPaired.filled(language, &[("size", &size)]) })
}

/// A square of `side` in the middle of `bounds`.
fn inset(bounds: Bounds, side: f32) -> Bounds {
    Bounds::new(bounds.x + (bounds.width - side) / 2.0, bounds.y + (bounds.height - side) / 2.0,
        side, side)
}

fn share(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).clamp(0.0, 1.0) as f32
    }
}

/// The states of `docs/ui-sketch.html`, with its sample data, for the PNG tool and the tests.
/// The Windows side's peer is the sketch's MacBook Air.
pub mod sample {
    use super::*;

    /// Every sample by name, in the sketch's order, then the idle view with five devices, the
    /// most that show without scrolling, and with eight, which scroll, then a send in progress
    /// and a declined send, then the receiving states macOS adds: an Ask of a short text, which
    /// shows only its kind and size and the warning, an Ask of a link, a receive running, a
    /// received text and a received link, then pairing and the settings view under macOS's
    /// `--render-state` names. The sketch has none of the last twenty, and only `pair` of the
    /// pairing states: a code shown to a known device. Then the Windows network states: no
    /// device found, a Public network with nothing found, the firewall keeping a found device
    /// from connecting, and the first run's firewall explanation, none of them in the sketch.
    /// Then a code view with nine nearby devices, whose rows scroll. Last, a receive with the
    /// core's progress, made by `receive::Flow`, which the sketch's `transfer` shows by hand.
    /// Then the settings view with the first paired device's name being typed. Last, a
    /// clipboard picture asked for, with its preview, and received onto the clipboard.
    pub const NAMES: [&str; 39] = [
        "idle", "idle-hot", "incoming", "waiting", "converting", "transfer", "sent", "received",
        "failed", "pair", "idle-five", "idle-many", "sending", "declined", "incoming-text",
        "incoming-link", "receiving", "received-text", "received-link", "pair-code",
        "pair-nearby", "pair-entry", "pair-entry-partial", "pair-entry-failed", "pair-working",
        "pair-done", "pair-failed", "settings", "settings-empty", "settings-failed", "empty",
        "network-public", "network-firewall", "firewall", "pair-nearby-many", "receiving-progress",
        "settings-rename", "incoming-image", "received-image",
    ];

    /// The link of the link samples, as macOS's `ReceivedLink.sample`.
    pub const LINK: &str = "https://example.com/a/rather/long/path/to/something?with=a&query=string";

    /// 24.6 MB in Explorer's units.
    pub const TOTAL: u64 = 25_794_970;

    /// The sample device's key, `device-1` to the PNG tool.
    pub const MAC_KEY: u64 = 1;

    fn mac() -> Device {
        Device {
            key: MAC_KEY,
            name: "MacBook Air".into(),
            kind: DeviceKind::Laptop,
            status: DeviceStatus::Paired,
        }
    }

    /// `count` devices: the MacBook Air first, then other paired ones, then visible ones.
    fn devices(count: usize) -> Vec<Device> {
        let others = [
            ("iMac", DeviceKind::Laptop, DeviceStatus::Paired),
            ("Mac mini", DeviceKind::Laptop, DeviceStatus::Paired),
            ("Studio PC", DeviceKind::Desktop, DeviceStatus::Paired),
            ("Surface Laptop", DeviceKind::Desktop, DeviceStatus::Visible),
            ("MacBook Pro", DeviceKind::Laptop, DeviceStatus::Visible),
            ("Gaming PC", DeviceKind::Desktop, DeviceStatus::Visible),
            ("Office PC", DeviceKind::Desktop, DeviceStatus::Visible),
        ];
        let mut list = vec![mac()];
        list.extend(others.iter().zip(MAC_KEY + 1..).map(|((name, kind, status), key)| Device {
            key,
            name: (*name).into(),
            kind: *kind,
            status: *status,
        }));
        list.truncate(count);
        list
    }

    /// `count` devices in their visible mode, up to nine, as the code view lists them.
    fn nearby(count: usize) -> Vec<Device> {
        let names = [
            ("Ayşe's MacBook", DeviceKind::Laptop),
            ("Büro PC", DeviceKind::Desktop),
            ("Conference Room", DeviceKind::Desktop),
            ("Design iMac", DeviceKind::Laptop),
            ("Emre's Laptop", DeviceKind::Laptop),
            ("Front Desk", DeviceKind::Desktop),
            ("Guest MacBook", DeviceKind::Laptop),
            ("MacBook Air", DeviceKind::Laptop),
            ("Studio PC", DeviceKind::Desktop),
        ];
        names
            .iter()
            .zip(MAC_KEY + 100..)
            .take(count)
            .map(|((name, kind), key)| Device {
                key,
                name: (*name).into(),
                kind: *kind,
                status: DeviceStatus::Visible,
            })
            .collect()
    }

    /// The sketch's code.
    const CODE: [u8; 6] = [4, 8, 1, 2, 0, 6];

    /// The settings samples' paired devices, as macOS's `SettingsModel.sample`: one with
    /// auto-accept, a long name, and a name that tries to turn itself round.
    fn paired() -> Vec<PairedDevice> {
        [
            ("MacBook Air", DeviceKind::Laptop, true),
            ("İSTANBUL-ŞİŞLİ-OFİS-BİLGİSAYARI-ÇOK-UZUN-BİR-İSİM", DeviceKind::Desktop, false),
            ("\u{202E}gpj.exe", DeviceKind::Laptop, false),
        ]
        .into_iter()
        .zip(MAC_KEY..)
        .map(|((name, kind, auto_accept), key)| PairedDevice {
            key,
            name: PeerText::new(name),
            own_name: PeerText::new(name),
            kind,
            auto_accept,
        })
        .collect()
    }

    fn photos(language: Language, numbers: &NumberStyle) -> String {
        plural(language, numbers, 3, Key::ItemsPhotoOne, Key::ItemsPhotoOther)
    }

    /// A receive of three photos three quarters through, made by `receive::Flow` from an
    /// accepted Ask and the core's progress, so it shows what the app would.
    fn receiving_progress(language: Language, numbers: &NumberStyle) -> Option<Panel> {
        use crate::receive::{Ask, AskItem, Flow, IncomingModel};
        let photo = |name: &str| AskItem {
            kind: "file".to_owned(),
            path: Some(name.to_owned()),
            ..AskItem::default()
        };
        let ask = Ask {
            id: 1,
            device_id: "ab".repeat(32),
            sender_name: mac().name.plain().to_owned(),
            paired: true,
            items: vec![photo("IMG_2839.jpg"), photo("IMG_2840.jpg"), photo("IMG_2841.jpg")],
            total_size: TOTAL,
            preview: false,
            kind: Some(DeviceKind::Laptop),
        };
        let mut flow = Flow::default();
        flow.auto_accepted(IncomingModel::new(&ask));
        flow.progress(1, TOTAL / 4 * 3, TOTAL, Some("IMG_2841.jpg"), Some(75));
        flow.panel(language, numbers)
    }

    /// The sample a command line asks for with `--sample <name>`, so the Windows app can show
    /// each state on the PC for a side-by-side look with `scripts/render-panel.sh`. None when
    /// the line names none or an unknown one.
    pub fn from_args(
        args: impl IntoIterator<Item = String>,
        language: Language,
        numbers: &NumberStyle,
    ) -> Option<Panel> {
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--sample" {
                return panel(&args.next()?, language, numbers);
            }
        }
        None
    }

    pub fn panel(name: &str, language: Language, numbers: &NumberStyle) -> Option<Panel> {
        let idle = Idle {
            devices: vec![mac()],
            ..Idle::default()
        };
        let transfer = |phase| {
            Panel::Transfer(Transfer {
                device: mac(),
                phase,
            })
        };
        Some(match name {
            "idle" => Panel::Idle(idle),
            "idle-hot" => Panel::Idle(Idle {
                drop_hot: true,
                visible_to_everyone: true,
                ..idle
            }),
            "incoming" => Panel::Incoming(Incoming {
                sender: mac().name,
                kind: DeviceKind::Laptop,
                summary: photos(language, numbers),
                size: TOTAL,
                paired: true,
                tiles: 3,
                face: Face::Sample,
                line: None,
                warning: None,
            }),
            "incoming-text" => Panel::Incoming(Incoming {
                sender: mac().name,
                kind: DeviceKind::Laptop,
                summary: plural(language, numbers, 1, Key::ItemsTextOne, Key::ItemsTextOther),
                size: 42,
                paired: true,
                tiles: 1,
                face: Face::Kind(Glyph::Text),
                line: None,
                warning: Some(Key::IncomingTextUnseen.text(language).to_owned()),
            }),
            "incoming-link" => Panel::Incoming(Incoming {
                sender: mac().name,
                kind: DeviceKind::Laptop,
                summary: plural(language, numbers, 1, Key::ItemsLinkOne, Key::ItemsLinkOther),
                size: 0,
                paired: true,
                tiles: 1,
                face: Face::Kind(Glyph::Link),
                line: Some(PeerText::left_to_right(&crate::receive::shown_link(LINK))),
                warning: None,
            }),
            "incoming-image" => Panel::Incoming(Incoming {
                sender: mac().name,
                kind: DeviceKind::Laptop,
                summary: plural(language, numbers, 1, Key::ItemsImageOne, Key::ItemsImageOther),
                size: 1_842_317,
                paired: true,
                tiles: 1,
                face: Face::Sample,
                line: None,
                warning: None,
            }),
            "received-image" => Panel::Done(Outcome::Received {
                summary: plural(language, numbers, 1, Key::ItemsImageOne, Key::ItemsImageOther),
                folder: None,
                copied: true,
                link: None,
                peer: mac().name,
            }),
            "receiving" => transfer(Phase::Receiving { summary: photos(language, numbers) }),
            "receiving-progress" => receiving_progress(language, numbers)?,
            "received-text" => Panel::Done(Outcome::Received {
                summary: plural(language, numbers, 1, Key::ItemsTextOne, Key::ItemsTextOther),
                folder: None,
                copied: true,
                link: None,
                peer: mac().name,
            }),
            "received-link" => Panel::Done(Outcome::Received {
                summary: plural(language, numbers, 1, Key::ItemsLinkOne, Key::ItemsLinkOther),
                folder: None,
                copied: false,
                link: Some(PeerText::left_to_right(&crate::receive::shown_link(LINK))),
                peer: mac().name,
            }),
            "waiting" => transfer(Phase::Waiting),
            "converting" => transfer(Phase::Converting { done: 1, total: 10 }),
            "transfer" => transfer(Phase::Moving {
                direction: Direction::Receive,
                item: "IMG_2841.jpg".to_owned(),
                done: TOTAL / 5 * 2,
                total: TOTAL,
                seconds_left: Some(9),
            }),
            "sending" => transfer(Phase::Moving {
                direction: Direction::Send,
                item: "IMG_2841.jpg".to_owned(),
                done: TOTAL / 5 * 2,
                total: TOTAL,
                seconds_left: Some(9),
            }),
            "declined" => {
                let declined = |peer: &PeerText| {
                    Key::EndedDeclined.filled(language, &[("peer", &peer.isolated())])
                };
                Panel::Done(Outcome::Stopped {
                    title: declined(&mac().name.for_title()),
                    whole: declined(&mac().name),
                    summary: photos(language, numbers),
                })
            }
            "sent" => Panel::Done(Outcome::Sent {
                summary: photos(language, numbers),
                peer: mac().name,
            }),
            "received" => Panel::Done(Outcome::Received {
                summary: photos(language, numbers),
                folder: Some(Key::DoneDownloads.text(language).to_owned()),
                copied: false,
                link: None,
                peer: mac().name,
            }),
            "failed" => {
                let size = format::size(TOTAL, language, numbers);
                Panel::Done(Outcome::Failed {
                    reason: Key::FailedInsufficientStorage.filled(language, &[("size", &size)]),
                    can_retry: true,
                })
            }
            "idle-five" => Panel::Idle(Idle {
                devices: devices(5),
                ..Idle::default()
            }),
            "idle-many" => Panel::Idle(Idle {
                devices: devices(8),
                ..Idle::default()
            }),
            "pair" => Panel::Pair(Pair {
                phase: PairPhase::Code { peer: Some(mac().name), code: CODE },
                nearby: Vec::new(),
                first_row: 0,
            }),
            "pair-code" => Panel::Pair(Pair {
                phase: PairPhase::Code { peer: None, code: CODE },
                nearby: Vec::new(),
                first_row: 0,
            }),
            "pair-nearby" => Panel::Pair(Pair {
                phase: PairPhase::Code { peer: None, code: CODE },
                nearby: devices(8).into_iter().filter(|device| device.status == DeviceStatus::Visible)
                    .take(2).collect(),
                first_row: 0,
            }),
            "pair-nearby-many" => Panel::Pair(Pair {
                phase: PairPhase::Code { peer: None, code: CODE },
                nearby: nearby(9),
                first_row: 0,
            }),
            "pair-entry" | "pair-entry-partial" | "pair-entry-failed" => Panel::Pair(Pair {
                phase: PairPhase::Entry {
                    peer: mac().name,
                    typed: if name == "pair-entry-partial" { vec![4, 8, 1] } else { Vec::new() },
                    notice: (name == "pair-entry-failed")
                        .then(|| Key::PairFailedInvalidCode.text(language).to_owned()),
                },
                nearby: Vec::new(),
                first_row: 0,
            }),
            "pair-working" => Panel::Pair(Pair {
                phase: PairPhase::Pairing { peer: mac().name, code: CODE },
                nearby: Vec::new(),
                first_row: 0,
            }),
            "pair-done" => Panel::Pair(Pair {
                phase: PairPhase::Paired { peer: mac().name },
                nearby: Vec::new(),
                first_row: 0,
            }),
            "pair-failed" => Panel::Pair(Pair {
                phase: PairPhase::Failed {
                    reason: Key::PairFailedCodeExpired.text(language).to_owned(),
                },
                nearby: Vec::new(),
                first_row: 0,
            }),
            "settings" | "settings-failed" | "settings-rename" => Panel::Settings(Settings {
                devices: paired(),
                folder: Key::DoneDownloads.text(language).to_owned(),
                notice: (name == "settings-failed")
                    .then(|| Key::SettingsChangeFailed.text(language).to_owned()),
                first_row: 0,
                open_at_login: Some(true),
                // The first device's name, typed afresh.
                renaming: (name == "settings-rename")
                    .then(|| Renaming { key: MAC_KEY, text: "İş MacBook'u".to_owned() }),
            }),
            "settings-empty" => Panel::Settings(Settings {
                devices: Vec::new(),
                folder: Key::DoneDownloads.text(language).to_owned(),
                notice: None,
                first_row: 0,
                open_at_login: Some(false),
                renaming: None,
            }),
            "empty" => Panel::Idle(Idle::default()),
            "network-public" => Panel::Idle(Idle {
                warning: Some(Warning::PublicNetwork),
                ..Idle::default()
            }),
            "network-firewall" => Panel::Idle(Idle {
                warning: Some(Warning::Firewall),
                ..idle
            }),
            "firewall" => Panel::Firewall,
            _ => return None,
        })
    }
}
