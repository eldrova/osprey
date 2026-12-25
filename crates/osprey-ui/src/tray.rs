//! The tray host's rules: where the flyout goes, when a click opens or closes it, and which
//! theme the icon and the flyout follow. `apps/windows` reads the screen, the registry and the
//! clock, and passes the values in, so every rule here runs on this Mac.

/// A screen rectangle in physical pixels, like a Win32 `RECT`: right and bottom are exclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    fn center_x(self) -> i32 {
        self.left + self.width() / 2
    }

    fn center_y(self) -> i32 {
        self.top + self.height() / 2
    }

    fn intersects(self, other: Rect) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

/// The screen edge the taskbar sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

impl Edge {
    /// The edge from an `ABE_*` value, as `ABM_GETTASKBARPOS` reports it in `uEdge`.
    pub fn from_abe(value: u32) -> Option<Edge> {
        match value {
            0 => Some(Edge::Left),
            1 => Some(Edge::Top),
            2 => Some(Edge::Right),
            3 => Some(Edge::Bottom),
            _ => None,
        }
    }
}

/// The taskbar, from `ABM_GETTASKBARPOS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taskbar {
    pub edge: Edge,
    pub rect: Rect,
}

/// What the flyout's placement reads from the system, all in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    /// The monitor the flyout opens on, from `rcMonitor`.
    pub monitor: Rect,
    /// That monitor's work area, from `rcWork`. It equals `monitor` when the taskbar hides.
    pub work: Rect,
    /// The taskbar, when the shell reported it.
    pub taskbar: Option<Taskbar>,
    /// The tray icon, from `Shell_NotifyIconGetRect`, when the shell reported it.
    pub anchor: Option<Rect>,
}

/// The flyout's width in DIPs, from `docs/ui-sketch.html`.
pub const PANEL_WIDTH: i32 = 340;
/// The gap in DIPs between the flyout and the taskbar and screen edges, from the sketch.
pub const PANEL_MARGIN: i32 = 12;

/// `dips` at `dpi`, rounded half away from zero like `MulDiv`. 96 DPI is 100% scale.
pub fn scale(dips: i32, dpi: u32) -> i32 {
    let dpi = i64::from(dpi.max(1));
    let scaled = i64::from(dips) * dpi;
    let rounded = if scaled >= 0 {
        (scaled + 48) / 96
    } else {
        (scaled - 48) / 96
    };
    rounded.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// A height in DIPs, such as a display list's, in whole pixels at `dpi`, rounded up so the
/// window holds all of it.
pub fn scale_up(dips: f32, dpi: u32) -> i32 {
    let pixels = f64::from(dips) * f64::from(dpi.max(1)) / 96.0;
    // A float that lands a hair above a whole pixel still means that pixel.
    let pixels = (pixels - 1e-3).ceil().max(0.0);
    pixels.min(f64::from(i32::MAX)) as i32
}

/// Where a flyout of `width` by `height` pixels opens: next to the taskbar, `margin` pixels away
/// from it and from the screen edges, and centred on the tray icon where the screen allows. The
/// icon sits at the far end of the taskbar, so the flyout ends up in that corner, as in the
/// sketch. A flyout larger than the screen starts at its top or left edge.
pub fn flyout_rect(screen: &Screen, width: i32, height: i32, margin: i32) -> Rect {
    let edge = taskbar_edge(screen);
    let area = free_area(screen, edge);
    let anchor = screen.anchor.filter(|anchor| anchor.intersects(screen.monitor));
    let (left, top) = match edge {
        Edge::Bottom | Edge::Top => {
            let center = anchor.map_or(area.right, Rect::center_x);
            let left = fit(center - width / 2, area.left, area.right, width, margin);
            let top = if edge == Edge::Bottom {
                fit(area.bottom - margin - height, area.top, area.bottom, height, margin)
            } else {
                fit(area.top + margin, area.top, area.bottom, height, margin)
            };
            (left, top)
        }
        Edge::Left | Edge::Right => {
            let center = anchor.map_or(area.bottom, Rect::center_y);
            let top = fit(center - height / 2, area.top, area.bottom, height, margin);
            let left = if edge == Edge::Right {
                fit(area.right - margin - width, area.left, area.right, width, margin)
            } else {
                fit(area.left + margin, area.left, area.right, width, margin)
            };
            (left, top)
        }
    };
    Rect::new(left, top, left + width, top + height)
}

/// The taskbar's edge: as the shell reports it, else the side the work area gives up, else the
/// bottom, where Windows 11 puts it.
fn taskbar_edge(screen: &Screen) -> Edge {
    if let Some(taskbar) = screen.taskbar {
        return taskbar.edge;
    }
    let (monitor, work) = (screen.monitor, screen.work);
    if work.bottom < monitor.bottom {
        Edge::Bottom
    } else if work.top > monitor.top {
        Edge::Top
    } else if work.left > monitor.left {
        Edge::Left
    } else if work.right < monitor.right {
        Edge::Right
    } else {
        Edge::Bottom
    }
}

/// The work area, also cut by a taskbar on this monitor. A taskbar that hides leaves the work
/// area whole, but it shows while a person uses the tray, so the flyout must not cover it.
fn free_area(screen: &Screen, edge: Edge) -> Rect {
    let mut area = screen.work;
    let Some(taskbar) = screen.taskbar.filter(|taskbar| taskbar.rect.intersects(screen.monitor))
    else {
        return area;
    };
    let bar = taskbar.rect;
    match edge {
        Edge::Bottom => area.bottom = area.bottom.min(bar.top),
        Edge::Top => area.top = area.top.max(bar.bottom),
        Edge::Left => area.left = area.left.max(bar.right),
        Edge::Right => area.right = area.right.min(bar.left),
    }
    area
}

/// `start` moved so `length` fits between `low` and `high` with `margin` on both sides, or `low`
/// when it cannot fit.
fn fit(start: i32, low: i32, high: i32, length: i32, margin: i32) -> i32 {
    let first = low + margin;
    let last = high - margin - length;
    if last < first {
        low
    } else {
        start.clamp(first, last)
    }
}

/// What the flyout should do after an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Show,
    Hide,
    Stay,
}

/// Whether the flyout is open, and the rule that keeps a click on the tray icon from closing
/// and reopening it.
///
/// A press on the icon activates the taskbar first, so an open flyout loses focus and hides
/// before the shell reports the click. Without the guard, that click would open it again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Toggle {
    open: bool,
    hidden_by_focus_at: Option<u64>,
}

impl Toggle {
    /// How long after a hide on lost focus a tray click is taken as the click that caused it.
    pub const GUARD_MS: u64 = 500;

    pub fn is_open(self) -> bool {
        self.open
    }

    /// A click on the tray icon, or Enter or Space on it (`NIN_SELECT`, `NIN_KEYSELECT`).
    /// `now` is in milliseconds, from any clock that does not go back.
    pub fn select(&mut self, now: u64) -> Change {
        if self.open {
            self.open = false;
            self.hidden_by_focus_at = None;
            return Change::Hide;
        }
        if let Some(at) = self.hidden_by_focus_at.take()
            && now.saturating_sub(at) < Self::GUARD_MS
        {
            return Change::Stay;
        }
        self.open = true;
        Change::Show
    }

    /// The flyout lost activation, to a click anywhere else, the tray icon included.
    pub fn focus_lost(&mut self, now: u64) -> Change {
        if !self.open {
            return Change::Stay;
        }
        self.open = false;
        self.hidden_by_focus_at = Some(now);
        Change::Hide
    }

    /// An opening that is not a tray click, such as a second launch of the app.
    pub fn open(&mut self) -> Change {
        self.hidden_by_focus_at = None;
        if self.open {
            return Change::Stay;
        }
        self.open = true;
        Change::Show
    }

    /// A closing that is not about focus, such as Escape.
    pub fn close(&mut self) -> Change {
        self.hidden_by_focus_at = None;
        if !self.open {
            return Change::Stay;
        }
        self.open = false;
        Change::Hide
    }
}

/// Keeps the flyout open through a press in another window that may start a drag to it.
///
/// The flyout closes when it loses focus, and a press in Explorer takes the focus before any
/// drag begins, so without this no file could ever be dragged onto it. A loss of focus with a
/// mouse button down waits for the button: released with no drag over the flyout, it closes
/// then. A drag over the flyout keeps it until the drag leaves or drops. After a drop the
/// flyout stays, inactive, showing the transfer, until the next press outside it. A loss of
/// focus with no button down, as from Alt+Tab or the Windows key, closes at once.
///
/// While `watching` is true the app must hear about mouse buttons pressed and released outside
/// the flyout; nothing is watched otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Linger {
    state: LingerState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LingerState {
    #[default]
    Off,
    /// Focus went with a button down. `inside`: a drag is over the flyout. `released`: the
    /// button came up.
    Pressed { inside: bool, released: bool },
    /// A drop landed; the flyout stays until a press outside it.
    Dropped,
}

impl Linger {
    /// The flyout lost focus. Returns true when it should close now.
    pub fn focus_lost(&mut self, button_down: bool) -> bool {
        if button_down {
            self.state = LingerState::Pressed {
                inside: false,
                released: false,
            };
            false
        } else {
            self.state = LingerState::Off;
            true
        }
    }

    /// The flyout took the focus back, or closed: nothing is watched.
    pub fn reset(&mut self) {
        self.state = LingerState::Off;
    }

    /// Whether mouse buttons outside the flyout must be reported.
    pub fn watching(self) -> bool {
        self.state != LingerState::Off
    }

    /// A drag came over the flyout.
    pub fn drag_enter(&mut self) {
        if let LingerState::Pressed { released, .. } = self.state {
            self.state = LingerState::Pressed {
                inside: true,
                released,
            };
        }
    }

    /// The drag left the flyout, or was given up over it. Returns true when it should close.
    pub fn drag_leave(&mut self) -> bool {
        match self.state {
            LingerState::Pressed { released: true, .. } => {
                self.state = LingerState::Off;
                true
            }
            LingerState::Pressed { released: false, .. } => {
                self.state = LingerState::Pressed {
                    inside: false,
                    released: false,
                };
                false
            }
            _ => false,
        }
    }

    /// The flyout opened without the focus, as for a failed send while a person works
    /// elsewhere, or when the system kept the focus from it: it stays until a press outside.
    pub fn shown_inactive(&mut self) {
        self.state = LingerState::Dropped;
    }

    /// Something was dropped on the flyout.
    pub fn dropped(&mut self) {
        if self.state != LingerState::Off {
            self.state = LingerState::Dropped;
        }
    }

    /// A mouse button came up anywhere. Returns true when the flyout should close.
    pub fn button_up(&mut self) -> bool {
        match self.state {
            LingerState::Pressed { inside: false, .. } => {
                self.state = LingerState::Off;
                true
            }
            LingerState::Pressed { inside: true, .. } => {
                self.state = LingerState::Pressed {
                    inside: true,
                    released: true,
                };
                false
            }
            _ => false,
        }
    }

    /// A mouse button went down outside the flyout. Returns true when it should close. The
    /// press that took the focus came before anything was watched, so this is a new one: the
    /// earlier button was released unseen, unless a drag is over the flyout.
    pub fn pressed_outside(&mut self) -> bool {
        match self.state {
            LingerState::Dropped | LingerState::Pressed { inside: false, .. } => {
                self.state = LingerState::Off;
                true
            }
            _ => false,
        }
    }
}

/// Raw input's mouse button flags (`RAWMOUSE.usButtonFlags`): whether any button went down and
/// whether any came up, of the five buttons. Wheel movement sets neither.
pub fn raw_buttons(flags: u16) -> (bool, bool) {
    /// `RI_MOUSE_BUTTON_1_DOWN` to `RI_MOUSE_BUTTON_5_DOWN`; each `UP` is the next bit.
    const DOWN: u16 = 0x0001 | 0x0004 | 0x0010 | 0x0040 | 0x0100;
    const UP: u16 = DOWN << 1;
    (flags & DOWN != 0, flags & UP != 0)
}

/// An item of the tray icon's menu, which a right-click, Shift+F10 or the menu key on the icon
/// opens (`WM_CONTEXTMENU`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuItem {
    /// Ends the app the way a sign-out does: the engine stops, which cancels every transfer and
    /// tells the peer, and the icon goes.
    Quit,
}

impl MenuItem {
    /// The menu's items, top to bottom.
    pub const ALL: [MenuItem; 1] = [MenuItem::Quit];

    /// The command id the menu returns. 0 means the menu was dismissed, so ids start at 1.
    pub fn id(self) -> u32 {
        match self {
            MenuItem::Quit => 1,
        }
    }

    /// The item a returned command id names, None for a dismissed menu.
    pub fn from_id(id: u32) -> Option<MenuItem> {
        Self::ALL.into_iter().find(|item| item.id() == id)
    }

    pub fn key(self) -> crate::Key {
        match self {
            MenuItem::Quit => crate::Key::StatusQuit,
        }
    }
}

/// Where the tray icon's menu opens, in screen pixels: `NOTIFYICON_VERSION_4` puts the anchor in
/// `WM_CONTEXTMENU`'s wParam, x in the low word and y in the high word, each signed, since a
/// monitor left of or above the main one has negative coordinates.
pub fn menu_anchor(wparam: usize) -> (i32, i32) {
    let x = (wparam & 0xFFFF) as u16 as i16;
    let y = ((wparam >> 16) & 0xFFFF) as u16 as i16;
    (i32::from(x), i32::from(y))
}

/// A light or dark surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
}

impl Theme {
    /// The theme from a `Personalize` registry value: `SystemUsesLightTheme` for the taskbar,
    /// `AppsUseLightTheme` for app windows. 0 is dark. A missing value is light, the Windows 11
    /// default.
    pub fn from_light_flag(value: Option<u32>) -> Theme {
        match value {
            Some(0) => Theme::Dark,
            _ => Theme::Light,
        }
    }

    pub fn opposite(self) -> Theme {
        match self {
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::Light,
        }
    }

    /// The app's own choice over the system's, as the `theme` file in the data folder holds it.
    /// Anything else, or no file, follows the system.
    pub fn from_setting(text: &str) -> Option<Theme> {
        match text.trim() {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            _ => None,
        }
    }

    pub fn setting(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    /// What the panel shows: the app's choice, else the system's theme.
    pub fn shown(system: Theme, choice: Option<Theme>) -> Theme {
        choice.unwrap_or(system)
    }

    /// The choice after a press on the head's theme button, which turns what shows to the other
    /// theme. A choice equal to the system's is no choice, so the panel follows the system again
    /// from then on, and nothing is saved.
    pub fn flipped(system: Theme, choice: Option<Theme>) -> Option<Theme> {
        let next = Theme::shown(system, choice).opposite();
        (next != system).then_some(next)
    }

    /// The text colour on this surface, the sketch's `--ink`, as red, green and blue. The tray
    /// glyph uses it on the taskbar.
    pub fn ink(self) -> [u8; 3] {
        match self {
            Theme::Light => [0x1c, 0x1c, 0x1e],
            Theme::Dark => [0xf3, 0xf3, 0xf4],
        }
    }

    /// The sketch's Windows `--panel` without its transparency, for a flyout that gets no
    /// system backdrop.
    pub fn panel(self) -> [u8; 3] {
        match self {
            Theme::Light => [0xf3, 0xf3, 0xf3],
            Theme::Dark => [0x26, 0x26, 0x26],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_theme_press_turns_what_shows_and_returns_to_the_system() {
        use Theme::{Dark, Light};
        assert_eq!(Theme::flipped(Dark, None), Some(Light));
        assert_eq!(Theme::flipped(Dark, Some(Light)), None);
        assert_eq!(Theme::flipped(Light, None), Some(Dark));
        assert_eq!(Theme::flipped(Light, Some(Dark)), None);
        assert_eq!(Theme::shown(Dark, Some(Light)), Light);
        assert_eq!(Theme::shown(Light, None), Light);
        for theme in [Light, Dark] {
            assert_eq!(Theme::from_setting(theme.setting()), Some(theme));
        }
        assert_eq!(Theme::from_setting("dark
"), Some(Dark));
        assert_eq!(Theme::from_setting(""), None);
        assert_eq!(Theme::from_setting("system"), None);
    }

    #[test]
    fn menu_ids_are_never_the_dismissed_value_and_read_back() {
        for item in MenuItem::ALL {
            assert_ne!(item.id(), 0);
            assert_eq!(MenuItem::from_id(item.id()), Some(item));
        }
        assert_eq!(MenuItem::from_id(0), None);
        assert_eq!(MenuItem::from_id(99), None);
    }

    #[test]
    fn quit_reads_in_both_languages() {
        assert_eq!(MenuItem::Quit.key().text(crate::Language::En), "Quit Osprey");
        assert_eq!(MenuItem::Quit.key().text(crate::Language::Tr), "Osprey'den Çık");
    }

    #[test]
    fn menu_anchor_keeps_negative_coordinates() {
        assert_eq!(menu_anchor(0x0438_06F4), (1780, 1080));
        // A monitor to the left of and above the main one: x -10, y -20.
        assert_eq!(menu_anchor(0xFFEC_FFF6), (-10, -20));
        // Bits above the two words, as a 64-bit wParam may carry, are not part of it.
        assert_eq!(menu_anchor(0x1_0438_06F4), (1780, 1080));
    }

    const MONITOR: Rect = Rect::new(0, 0, 1920, 1080);
    const BOTTOM_BAR: Rect = Rect::new(0, 1032, 1920, 1080);
    const TRAY_ICON: Rect = Rect::new(1780, 1040, 1812, 1072);

    fn bottom_screen() -> Screen {
        Screen {
            monitor: MONITOR,
            work: Rect::new(0, 0, 1920, 1032),
            taskbar: Some(Taskbar {
                edge: Edge::Bottom,
                rect: BOTTOM_BAR,
            }),
            anchor: Some(TRAY_ICON),
        }
    }

    #[test]
    fn scale_rounds_like_muldiv() {
        assert_eq!(scale(340, 96), 340);
        assert_eq!(scale(340, 120), 425);
        assert_eq!(scale(340, 144), 510);
        assert_eq!(scale(340, 192), 680);
        assert_eq!(scale(12, 120), 15);
        // 1.75 at 168 DPI: 312 * 1.75 = 546, and 13 * 1.75 = 22.75 rounds to 23.
        assert_eq!(scale(312, 168), 546);
        assert_eq!(scale(13, 168), 23);
        assert_eq!(scale(1, 144), 2);
        assert_eq!(scale(-1, 144), -2);
        assert_eq!(scale(10, 0), 0);
    }

    #[test]
    fn the_flyout_opens_above_the_tray_at_the_right_corner() {
        let rect = flyout_rect(&bottom_screen(), 340, 312, 12);
        assert_eq!(rect, Rect::new(1920 - 12 - 340, 1032 - 12 - 312, 1920 - 12, 1032 - 12));
    }

    #[test]
    fn the_flyout_follows_the_scale() {
        let dpi = 144;
        let rect = flyout_rect(
            &Screen {
                monitor: Rect::new(0, 0, 2880, 1620),
                work: Rect::new(0, 0, 2880, 1548),
                taskbar: Some(Taskbar {
                    edge: Edge::Bottom,
                    rect: Rect::new(0, 1548, 2880, 1620),
                }),
                anchor: Some(Rect::new(2670, 1560, 2718, 1608)),
            },
            scale(PANEL_WIDTH, dpi),
            scale_up(312.0, dpi),
            scale(PANEL_MARGIN, dpi),
        );
        assert_eq!(rect, Rect::new(2880 - 18 - 510, 1548 - 18 - 468, 2880 - 18, 1548 - 18));
    }

    #[test]
    fn a_panel_height_rounds_up_to_whole_pixels() {
        assert_eq!(scale_up(312.0, 96), 312);
        assert_eq!(scale_up(312.0, 120), 390);
        assert_eq!(scale_up(312.0, 144), 468);
        assert_eq!(scale_up(312.0, 192), 624);
        assert_eq!(scale_up(311.95, 96), 312);
        assert_eq!(scale_up(311.95, 120), 390);
        assert_eq!(scale_up(286.25, 144), 430);
        assert_eq!(scale_up(0.0, 96), 0);
        assert_eq!(scale_up(-5.0, 96), 0);
    }

    #[test]
    fn the_flyout_centres_on_an_icon_away_from_the_corner() {
        let mut screen = bottom_screen();
        screen.anchor = Some(Rect::new(944, 1040, 976, 1072));
        let rect = flyout_rect(&screen, 340, 312, 12);
        assert_eq!(rect.left, 960 - 170);
        assert_eq!(rect.bottom, 1020);
    }

    #[test]
    fn an_icon_on_the_left_keeps_the_flyout_on_screen() {
        let mut screen = bottom_screen();
        screen.anchor = Some(Rect::new(0, 1040, 32, 1072));
        assert_eq!(flyout_rect(&screen, 340, 312, 12).left, 12);
    }

    #[test]
    fn a_hiding_taskbar_still_keeps_the_flyout_above_it() {
        let mut screen = bottom_screen();
        screen.work = MONITOR;
        let rect = flyout_rect(&screen, 340, 312, 12);
        assert_eq!(rect.bottom, 1032 - 12);
    }

    #[test]
    fn without_the_shell_the_work_area_gives_the_edge() {
        let mut screen = bottom_screen();
        screen.taskbar = None;
        screen.anchor = None;
        assert_eq!(
            flyout_rect(&screen, 340, 312, 12),
            Rect::new(1568, 708, 1908, 1020)
        );

        screen.work = Rect::new(0, 48, 1920, 1080);
        assert_eq!(flyout_rect(&screen, 340, 312, 12).top, 60);

        // Nothing to go by: the bottom right, as on a default Windows 11 taskbar.
        screen.work = MONITOR;
        assert_eq!(
            flyout_rect(&screen, 340, 312, 12),
            Rect::new(1568, 756, 1908, 1068)
        );
    }

    #[test]
    fn a_top_taskbar_puts_the_flyout_below_it() {
        let screen = Screen {
            monitor: MONITOR,
            work: Rect::new(0, 48, 1920, 1080),
            taskbar: Some(Taskbar {
                edge: Edge::Top,
                rect: Rect::new(0, 0, 1920, 48),
            }),
            anchor: Some(Rect::new(1780, 8, 1812, 40)),
        };
        assert_eq!(
            flyout_rect(&screen, 340, 312, 12),
            Rect::new(1568, 60, 1908, 372)
        );
    }

    #[test]
    fn side_taskbars_put_the_flyout_beside_the_icon() {
        let left = Screen {
            monitor: MONITOR,
            work: Rect::new(64, 0, 1920, 1080),
            taskbar: Some(Taskbar {
                edge: Edge::Left,
                rect: Rect::new(0, 0, 64, 1080),
            }),
            anchor: Some(Rect::new(16, 1000, 48, 1032)),
        };
        assert_eq!(flyout_rect(&left, 340, 312, 12), Rect::new(76, 756, 416, 1068));

        let right = Screen {
            work: Rect::new(0, 0, 1856, 1080),
            taskbar: Some(Taskbar {
                edge: Edge::Right,
                rect: Rect::new(1856, 0, 1920, 1080),
            }),
            anchor: Some(Rect::new(1872, 500, 1904, 532)),
            ..left
        };
        assert_eq!(
            flyout_rect(&right, 340, 312, 12),
            Rect::new(1504, 360, 1844, 672)
        );
    }

    #[test]
    fn a_second_monitor_uses_its_own_coordinates() {
        // A monitor left of the primary one, at negative coordinates, with the taskbar elsewhere.
        let screen = Screen {
            monitor: Rect::new(-2560, 0, 0, 1440),
            work: Rect::new(-2560, 0, 0, 1392),
            taskbar: Some(Taskbar {
                edge: Edge::Bottom,
                rect: BOTTOM_BAR,
            }),
            anchor: Some(TRAY_ICON),
        };
        let rect = flyout_rect(&screen, 340, 312, 12);
        assert_eq!(rect, Rect::new(-12 - 340, 1392 - 12 - 312, -12, 1392 - 12));
    }

    #[test]
    fn a_flyout_larger_than_the_screen_starts_at_its_edge() {
        let screen = Screen {
            monitor: Rect::new(0, 0, 300, 200),
            work: Rect::new(0, 0, 300, 160),
            taskbar: None,
            anchor: None,
        };
        assert_eq!(flyout_rect(&screen, 340, 312, 12), Rect::new(0, 0, 340, 312));
    }

    #[test]
    fn abe_values_map_to_edges() {
        assert_eq!(Edge::from_abe(0), Some(Edge::Left));
        assert_eq!(Edge::from_abe(1), Some(Edge::Top));
        assert_eq!(Edge::from_abe(2), Some(Edge::Right));
        assert_eq!(Edge::from_abe(3), Some(Edge::Bottom));
        assert_eq!(Edge::from_abe(4), None);
    }

    #[test]
    fn a_tray_click_toggles_the_flyout() {
        let mut toggle = Toggle::default();
        assert_eq!(toggle.select(1_000), Change::Show);
        assert!(toggle.is_open());
        assert_eq!(toggle.select(2_000), Change::Hide);
        assert!(!toggle.is_open());
        assert_eq!(toggle.select(3_000), Change::Show);
    }

    #[test]
    fn a_click_on_the_icon_of_an_open_flyout_closes_it_for_good() {
        let mut toggle = Toggle::default();
        toggle.select(1_000);
        // The press activates the taskbar, then the shell reports the click.
        assert_eq!(toggle.focus_lost(5_000), Change::Hide);
        assert_eq!(toggle.select(5_120), Change::Stay);
        assert!(!toggle.is_open());
        // The next click opens it again.
        assert_eq!(toggle.select(5_200), Change::Show);
    }

    #[test]
    fn a_click_long_after_losing_focus_opens_the_flyout() {
        let mut toggle = Toggle::default();
        toggle.select(1_000);
        assert_eq!(toggle.focus_lost(5_000), Change::Hide);
        assert_eq!(
            toggle.select(5_000 + Toggle::GUARD_MS),
            Change::Show
        );
        assert!(toggle.is_open());
    }

    #[test]
    fn a_click_on_an_open_flyout_that_kept_focus_closes_it() {
        // Some clicks never take focus from the flyout, such as a keyboard select.
        let mut toggle = Toggle::default();
        toggle.select(1_000);
        assert_eq!(toggle.select(1_050), Change::Hide);
        assert_eq!(toggle.select(1_100), Change::Show);
    }

    #[test]
    fn losing_focus_while_closed_changes_nothing() {
        let mut toggle = Toggle::default();
        assert_eq!(toggle.focus_lost(1_000), Change::Stay);
        // No guard was set, so a click right after opens.
        assert_eq!(toggle.select(1_010), Change::Show);
    }

    #[test]
    fn open_and_close_clear_the_guard() {
        let mut toggle = Toggle::default();
        toggle.select(0);
        toggle.focus_lost(1_000);
        assert_eq!(toggle.open(), Change::Show);
        assert_eq!(toggle.open(), Change::Stay);
        assert_eq!(toggle.close(), Change::Hide);
        assert_eq!(toggle.close(), Change::Stay);
        assert_eq!(toggle.select(1_010), Change::Show);
    }

    #[test]
    fn a_clock_that_goes_back_does_not_open_the_flyout_by_mistake() {
        let mut toggle = Toggle::default();
        toggle.select(0);
        toggle.focus_lost(1_000);
        assert_eq!(toggle.select(900), Change::Stay);
    }

    #[test]
    fn registry_flags_give_the_theme() {
        assert_eq!(Theme::from_light_flag(Some(0)), Theme::Dark);
        assert_eq!(Theme::from_light_flag(Some(1)), Theme::Light);
        assert_eq!(Theme::from_light_flag(None), Theme::Light);
        assert_ne!(Theme::Light.ink(), Theme::Dark.ink());
        assert_eq!(Theme::Light.panel(), [243, 243, 243]);
        assert_eq!(Theme::Dark.panel(), [38, 38, 38]);
    }

    #[test]
    fn a_focus_loss_with_no_button_closes_at_once() {
        let mut linger = Linger::default();
        assert!(linger.focus_lost(false));
        assert!(!linger.watching());
    }

    #[test]
    fn a_press_elsewhere_closes_at_its_release() {
        let mut linger = Linger::default();
        assert!(!linger.focus_lost(true));
        assert!(linger.watching());
        assert!(linger.button_up());
        assert!(!linger.watching());
    }

    #[test]
    fn a_new_press_closes_when_the_release_went_unseen() {
        let mut linger = Linger::default();
        linger.focus_lost(true);
        assert!(linger.pressed_outside());
        assert!(!linger.watching());

        let mut linger = Linger::default();
        linger.focus_lost(true);
        linger.drag_enter();
        assert!(!linger.pressed_outside(), "a drag is over the flyout");
    }

    #[test]
    fn a_drag_onto_the_flyout_keeps_it_through_the_drop() {
        let mut linger = Linger::default();
        linger.focus_lost(true);
        linger.drag_enter();
        // The release reaches the app before the drop does.
        assert!(!linger.button_up());
        linger.dropped();
        assert!(linger.watching());
        assert!(!linger.button_up());
        assert!(linger.pressed_outside());
        assert!(!linger.watching());
    }

    #[test]
    fn a_drag_that_leaves_closes_once_released() {
        let mut linger = Linger::default();
        linger.focus_lost(true);
        linger.drag_enter();
        assert!(!linger.drag_leave(), "still dragging elsewhere");
        assert!(linger.button_up());

        let mut linger = Linger::default();
        linger.focus_lost(true);
        linger.drag_enter();
        assert!(!linger.button_up());
        assert!(linger.drag_leave(), "released, then the drag ended without a drop");
    }

    #[test]
    fn taking_the_focus_back_stops_watching() {
        let mut linger = Linger::default();
        linger.focus_lost(true);
        linger.drag_enter();
        linger.dropped();
        linger.reset();
        assert!(!linger.watching());
        assert!(!linger.pressed_outside());
        assert!(!linger.button_up());
        assert!(!linger.drag_leave());
        linger.dropped();
        assert!(!linger.watching(), "a drop with nothing lingering changes nothing");
    }

    #[test]
    fn a_flyout_shown_without_focus_stays_until_a_press_outside() {
        let mut linger = Linger::default();
        linger.shown_inactive();
        assert!(linger.watching());
        assert!(!linger.button_up());
        assert!(linger.pressed_outside());
    }

    #[test]
    fn raw_button_flags_say_down_and_up() {
        assert_eq!(raw_buttons(0x0001), (true, false));
        assert_eq!(raw_buttons(0x0002), (false, true));
        assert_eq!(raw_buttons(0x0004 | 0x0200), (true, true));
        assert_eq!(raw_buttons(0x0400), (false, false), "the wheel");
        assert_eq!(raw_buttons(0), (false, false));
    }
}
