//! Control states and accessibility: every control is listed with a role and a name, hover,
//! press and focus each change how it is drawn, the system accent reaches every accent fill,
//! and the keyboard reaches every control.

use osprey_ui::control::{ControlId, Interaction, Key, Node, Role};
use osprey_ui::display::{is_format_control, Bounds, Color, DisplayList, Font, Item, Measure, Shape, Weight};
use osprey_ui::look::Accent;
use osprey_ui::panel::{
    self, Context, Device, DeviceKind, DeviceStatus, Direction, Idle, Palette, Panel, Phase,
    Transfer, focus_order, layout, metrics, sample,
};
use osprey_ui::tray::Theme;
use osprey_ui::{Language, NumberStyle};

struct Fixed;

impl Measure for Fixed {
    fn width(&self, text: &str, font: Font) -> f32 {
        let per = match font.weight {
            Weight::Regular => 0.5,
            Weight::Medium => 0.53,
            Weight::Semibold => 0.56,
        };
        text.chars().filter(|c| !is_format_control(*c)).count() as f32 * font.size * per
    }
}

struct Setup {
    language: Language,
    palette: Palette,
    interaction: Interaction,
    reduce_motion: bool,
}

impl Setup {
    fn new() -> Setup {
        Setup {
            language: Language::En,
            palette: Palette::new(Theme::Light),
            interaction: Interaction::default(),
            reduce_motion: false,
        }
    }

    fn render(&self, panel: &Panel) -> DisplayList {
        let numbers = NumberStyle::default();
        let context = Context {
            language: self.language,
            numbers: &numbers,
            palette: self.palette,
            measure: &Fixed,
            interaction: &self.interaction,
            reduce_motion: self.reduce_motion,
        };
        layout(panel, &context)
    }
}

fn samples(language: Language) -> Vec<(&'static str, Panel)> {
    let numbers = NumberStyle::default();
    sample::NAMES
        .iter()
        .map(|name| (*name, sample::panel(name, language, &numbers).unwrap()))
        .collect()
}

fn ids(list: &DisplayList) -> Vec<ControlId> {
    list.controls().map(|(id, _)| id).collect()
}

fn devices(count: usize) -> Vec<Device> {
    (0..count)
        .map(|n| Device {
            key: n as u64 + 100,
            name: format!("PC {n}").as_str().into(),
            kind: DeviceKind::Desktop,
            status: DeviceStatus::Paired,
        })
        .collect()
}

/// Items that differ between two lists of the same length, by index.
fn differing(a: &DisplayList, b: &DisplayList) -> Vec<usize> {
    assert_eq!(a.items.len(), b.items.len());
    (0..a.items.len()).filter(|i| a.items[*i] != b.items[*i]).collect()
}

fn item_bounds(item: &Item) -> Bounds {
    match item {
        Item::Shape(shape) => shape.bounds,
        Item::Text(text) => Bounds::new(text.x, text.y, text.width, text.line),
        Item::Icon(icon) => icon.bounds,
        Item::Tile(tile) => tile.bounds,
    }
}

fn inside(inner: Bounds, outer: Bounds) -> bool {
    inner.x >= outer.x - 0.01
        && inner.y >= outer.y - 0.01
        && inner.right() <= outer.right() + 0.01
        && inner.bottom() <= outer.bottom() + 0.01
}

/// Shapes filled with `color`.
fn filled(list: &DisplayList, color: Color) -> Vec<&Shape> {
    list.shapes().filter(|shape| shape.fill == Some(color)).collect()
}

/// The focus ring: an unfilled 2-DIP solid outline in the palette's ring colour.
fn rings(list: &DisplayList, accent: Color) -> Vec<&Shape> {
    list.shapes()
        .filter(|shape| {
            shape.fill.is_none()
                && shape.stroke.is_some_and(|stroke| {
                    stroke.width == metrics::FOCUS_WIDTH && stroke.color == accent && !stroke.dashed
                })
        })
        .collect()
}

#[test]
fn every_control_in_every_sample_has_a_role_and_a_name() {
    for language in [Language::En, Language::Tr] {
        for (name, panel) in samples(language) {
            let list = Setup {
                language,
                ..Setup::new()
            }
            .render(&panel);
            assert!(list.controls().count() > 0, "{name}: no controls");
            for (id, node) in list.controls() {
                assert!(matches!(node.role, Role::Button | Role::CheckBox | Role::Edit),
                    "{name} {id:?}");
                assert!(!node.name.trim().is_empty(), "{name} {id:?}: no name");
                assert!(!node.name.contains('…'), "{name} {id:?}: a cut name");
                assert_eq!(node.toggled.is_some(), node.role == Role::CheckBox, "{name} {id:?}");
                assert!(node.bounds.width > 0.0 && node.bounds.height > 0.0, "{name} {id:?}");
                assert!(inside(node.bounds, Bounds::new(0.0, 0.0, list.width, list.height)),
                    "{name} {id:?}: off the panel");
            }
            for node in list.nodes.iter().filter(|node| node.control.is_none()) {
                assert!(matches!(node.role, Role::Text | Role::ProgressBar), "{name}");
                assert!(!node.name.trim().is_empty(), "{name}: an empty text node");
            }
            // Rows scrolled out of view are in the focus order but not on show.
            let order = focus_order(&panel);
            let shown = ids(&list);
            let mut rest = order.iter();
            assert!(shown.iter().all(|id| rest.any(|known| known == id)),
                "{name}: focus order is reading order");
            if !name.ends_with("-many") {
                assert_eq!(shown, order, "{name}: everything is on show");
            }
        }
    }
}

#[test]
fn controls_read_as_their_labels() {
    let setup = Setup::new();
    let names = |name: &str| -> Vec<(ControlId, Role, String)> {
        let panel = sample::panel(name, Language::En, &NumberStyle::default()).unwrap();
        setup
            .render(&panel)
            .controls()
            .map(|(id, node)| (id, node.role, node.name.clone()))
            .collect()
    };
    let button = |id, name: &str| (id, Role::Button, name.to_owned());
    assert_eq!(names("idle"), vec![
        // Named by what a press does, from the light theme the setup draws in.
        button(ControlId::Theme, "Switch to dark mode"),
        button(ControlId::Settings, "Settings"),
        // The name is isolated inside the label, as on macOS.
        button(ControlId::Device(sample::MAC_KEY), "\u{2068}MacBook Air\u{2069}, Paired, ready"),
        button(ControlId::AddDevice, "Add new device, Pair with a 6-digit code"),
        button(ControlId::ChooseFile, "Choose File"),
        button(ControlId::SendClipboard, "Send Clipboard"),
        (ControlId::Visibility, Role::CheckBox, "Visible to everyone for 10 minutes".to_owned()),
    ]);
    assert_eq!(names("incoming"), vec![
        button(ControlId::Decline, "Decline"),
        button(ControlId::Accept, "Accept"),
    ]);
    assert_eq!(names("received"), vec![
        button(ControlId::Close, "Close"),
        button(ControlId::OpenFolder, "Open Folder"),
    ]);
    assert_eq!(names("failed"), vec![
        button(ControlId::Close, "Close"),
        button(ControlId::Retry, "Try Again"),
    ]);
    assert_eq!(names("pair"), vec![button(ControlId::Cancel, "Cancel")]);
    assert_eq!(names("declined"), vec![button(ControlId::Close, "Close")]);
    assert_eq!(names("sending"), vec![button(ControlId::Cancel, "Cancel")]);
    let idle = sample::panel("idle-hot", Language::En, &NumberStyle::default()).unwrap();
    let list = setup.render(&idle);
    assert_eq!(list.control(ControlId::Visibility).unwrap().toggled, Some(true));
    let idle = sample::panel("idle", Language::En, &NumberStyle::default()).unwrap();
    assert_eq!(setup.render(&idle).control(ControlId::Visibility).unwrap().toggled, Some(false));
}

#[test]
fn text_around_the_controls_reads_whole() {
    let setup = Setup::new();
    let texts = |panel: &Panel| -> Vec<(Role, String)> {
        setup
            .render(panel)
            .nodes
            .iter()
            .filter(|node| node.control.is_none())
            .map(|node| (node.role, node.name.clone()))
            .collect()
    };
    let numbers = NumberStyle::default();
    let text = |name: &str| (Role::Text, name.to_owned());
    let idle = sample::panel("idle", Language::En, &numbers).unwrap();
    assert_eq!(texts(&idle), vec![text("Devices"), text("Drop files here to send")]);
    let incoming = sample::panel("incoming", Language::En, &numbers).unwrap();
    assert_eq!(texts(&incoming), vec![
        text("MacBook Air"),
        text("Wants to send 3 photos"),
        text("24.6 MB"),
    ]);
    let pair = sample::panel("pair", Language::En, &numbers).unwrap();
    assert_eq!(texts(&pair), vec![
        // The peer's name sits in an isolate inside the sentence.
        text("Pair with \u{2068}MacBook Air\u{2069}"),
        text("Enter this code on the other device"),
        text("Pairing code 4 8 1 2 0 6"),
        text("The code works for 2 minutes, once"),
    ]);
    let declined = sample::panel("declined", Language::En, &numbers).unwrap();
    assert_eq!(texts(&declined), vec![
        // The peer's name sits in an isolate inside the sentence.
        text("Declined by \u{2068}MacBook Air\u{2069}"),
        text("3 photos"),
    ]);
    let sending = sample::panel("sending", Language::En, &numbers).unwrap();
    assert_eq!(texts(&sending)[1], text("Sending IMG_2841.jpg"));
    let transfer = sample::panel("transfer", Language::En, &numbers).unwrap();
    assert_eq!(texts(&transfer), vec![
        text("MacBook Air"),
        text("Receiving IMG_2841.jpg"),
        (Role::ProgressBar, "9.84 MB / 24.6 MB, 9 sec left".to_owned()),
    ]);
    // A file name cut on screen reads whole.
    let long = "a-very-long-file-name-that-will-not-fit-in-the-line-at-all.jpg";
    let moving = Panel::Transfer(Transfer {
        device: Device {
            key: 1,
            name: "PC".into(),
            kind: DeviceKind::Desktop,
            status: DeviceStatus::Paired,
        },
        phase: Phase::Moving {
            direction: Direction::Send,
            item: long.to_owned(),
            done: 0,
            total: 10,
            seconds_left: None,
        },
    });
    let list = setup.render(&moving);
    assert!(list.texts().any(|t| t.text.contains('…')), "the screen cuts it");
    assert!(list.nodes.iter().any(|node| node.name == format!("Sending {long}")));
    assert!(list.nodes.iter().any(|node| node.role == Role::ProgressBar && node.name == "0 bytes / 10 bytes"),
        "{:?}", list.nodes);
}

#[test]
fn a_receives_progress_reads_as_a_sends_does() {
    let reads = |language: Language, numbers: &NumberStyle| -> Vec<(Role, String)> {
        let setup = Setup::new();
        let panel = sample::panel("receiving-progress", language, numbers).unwrap();
        let list = layout(&panel, &Context {
            language,
            numbers,
            palette: setup.palette,
            measure: &Fixed,
            interaction: &setup.interaction,
            reduce_motion: false,
        });
        assert_eq!(ids(&list), vec![ControlId::Cancel]);
        list.nodes
            .iter()
            .filter(|node| node.control.is_none())
            .map(|node| (node.role, node.name.clone()))
            .collect()
    };
    // The peer's file name sits in a left-to-right isolate inside the sentence.
    assert_eq!(reads(Language::En, &NumberStyle::default()), vec![
        (Role::Text, "MacBook Air".to_owned()),
        (Role::Text, "Receiving \u{2066}IMG_2841.jpg\u{2069}".to_owned()),
        (Role::ProgressBar, "18.4 MB / 24.6 MB, 2 min left".to_owned()),
    ]);
    // Turkish text with Turkish numbers, which are another setting.
    let turkish = NumberStyle::new(",", ".", "3;0");
    assert_eq!(reads(Language::Tr, &turkish), vec![
        (Role::Text, "MacBook Air".to_owned()),
        (Role::Text, "\u{2066}IMG_2841.jpg\u{2069} alınıyor".to_owned()),
        (Role::ProgressBar, "18,4 MB / 24,6 MB, 2 dk kaldı".to_owned()),
    ]);
    // A peer's long name is cut once on screen, keeping its extension, and reads whole.
    let long = format!("\u{2066}{}.exe\u{2069}", "a".repeat(80));
    let moving = Panel::Transfer(Transfer {
        device: Device {
            key: 0,
            name: "MacBook Air".into(),
            kind: DeviceKind::Laptop,
            status: DeviceStatus::Paired,
        },
        phase: Phase::Moving {
            direction: Direction::Receive,
            item: long.clone(),
            done: 0,
            total: 10,
            seconds_left: None,
        },
    });
    let list = Setup::new().render(&moving);
    let shown: Vec<&str> =
        list.texts().map(|t| t.text.as_str()).filter(|t| t.contains("Receiving")).collect();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].matches('…').count(), 1, "{}", shown[0]);
    assert!(shown[0].contains(".exe\u{2069}"), "{}", shown[0]);
    assert!(list.nodes.iter().any(|node| node.name == format!("Receiving {long}")));
}

#[test]
fn a_hit_at_a_controls_centre_finds_it() {
    let setup = Setup::new();
    for (name, panel) in samples(Language::En) {
        let list = setup.render(&panel);
        for (id, node) in list.controls() {
            let at = list.control_at(node.bounds.center_x(), node.bounds.center_y());
            assert_eq!(at, Some(id), "{name}");
        }
        assert_eq!(list.control_at(1.0, 1.0), None, "{name}: the corner is no control");
        assert_eq!(list.control_at(-5.0, 40.0), None);
    }
}

#[test]
fn hover_changes_only_the_hovered_control() {
    for theme in [Theme::Light, Theme::Dark] {
        for (name, panel) in samples(Language::En) {
            let rest = Setup {
                palette: Palette::new(theme),
                ..Setup::new()
            };
            let at_rest = rest.render(&panel);
            for (id, node) in at_rest.controls() {
                let mut hover = Setup {
                    palette: Palette::new(theme),
                    ..Setup::new()
                };
                hover.interaction.pointer_move(Some(id));
                let hovered = hover.render(&panel);
                assert_eq!(hovered.nodes, at_rest.nodes, "{name} {id:?}: nodes stay");
                // A row or the icon button gains a fill; the rest change colour in place.
                let changed: Vec<usize> = if hovered.items.len() == at_rest.items.len() {
                    differing(&at_rest, &hovered)
                } else {
                    assert_eq!(hovered.items.len(), at_rest.items.len() + 1, "{name} {id:?}");
                    let palette = Palette::new(theme);
                    assert_eq!(filled(&hovered, palette.hover).len(), 1, "{name} {id:?}");
                    vec![]
                };
                for index in &changed {
                    assert!(inside(item_bounds(&hovered.items[*index]), node.bounds),
                        "{name} {id:?}: hover reached outside the control");
                }
                assert!(hovered != at_rest, "{name} {id:?} {theme:?}: hover shows nothing");
            }
        }
    }
}

#[test]
fn a_press_shrinks_with_motion_and_still_shows_without_it() {
    for (name, panel) in samples(Language::En) {
        let rest = Setup::new().render(&panel);
        for (id, node) in rest.controls() {
            let mut hover = Setup::new();
            hover.interaction.pointer_move(Some(id));
            let hovered = hover.render(&panel);
            let mut press = Setup::new();
            press.interaction.pointer_down(Some(id));
            let pressed = press.render(&panel);
            press.reduce_motion = true;
            let still = press.render(&panel);
            assert!(still != rest, "{name} {id:?}: no press without motion");
            assert!(still != hovered, "{name} {id:?}: a press looks like hover");
            assert_eq!(still.nodes, rest.nodes, "{name} {id:?}");
            let node_bounds = node.bounds;
            // Nothing a still press draws leaves the control or moves.
            for item in &still.items {
                if !rest.items.contains(item) {
                    let bounds = item_bounds(item);
                    assert!(inside(bounds, node_bounds), "{name} {id:?}: {item:?}");
                }
            }
            if node.role != Role::Button {
                assert_eq!(pressed, still,
                    "{name}: a switch stretches its knob and a place to type stays, neither moves");
                continue;
            }
            assert!(pressed != still, "{name} {id:?}: no shrink with motion");
            // The shrink keeps the control's middle.
            let shrunk: Vec<Bounds> = pressed
                .items
                .iter()
                .filter(|item| !still.items.contains(item))
                .map(item_bounds)
                .collect();
            assert!(!shrunk.is_empty());
            for bounds in shrunk {
                assert!(inside(bounds, node_bounds), "{name} {id:?}: shrink grew {bounds:?}");
            }
        }
    }
}

#[test]
fn a_pressed_button_shrinks_to_97_percent_about_its_middle() {
    let panel = sample::panel("incoming", Language::En, &NumberStyle::default()).unwrap();
    let mut press = Setup::new();
    press.interaction.pointer_down(Some(ControlId::Accept));
    let list = press.render(&panel);
    let node = list.control(ControlId::Accept).unwrap();
    let fill = list
        .shapes()
        .find(|shape| shape.fill == Some(Palette::new(Theme::Light).accent.faded(0.8)))
        .unwrap();
    let b = node.bounds;
    assert!((fill.bounds.width - b.width * 0.97).abs() < 0.01);
    assert!((fill.bounds.height - b.height * 0.97).abs() < 0.01);
    assert!((fill.bounds.center_x() - b.center_x()).abs() < 0.01);
    assert!((fill.bounds.center_y() - b.center_y()).abs() < 0.01);
    assert!((fill.radius - metrics::CONTROL_RADIUS * 0.97).abs() < 0.01);
}

#[test]
fn the_focus_ring_shows_after_keyboard_use_only() {
    for theme in [Theme::Light, Theme::Dark] {
        let palette = Palette::new(theme);
        for (name, mut panel) in samples(Language::En) {
            let order = focus_order(&panel);
            let mut setup = Setup {
                palette,
                ..Setup::new()
            };
            assert!(rings(&setup.render(&panel), palette.ring).is_empty(), "{name}");
            for id in &order {
                setup.interaction.key_down(Key::Tab, false, &order);
                assert_eq!(setup.interaction.focus, Some(*id));
                // As the app does when the focus moves.
                panel::reveal(&mut panel, *id);
                let list = setup.render(&panel);
                let found = rings(&list, palette.ring);
                assert_eq!(found.len(), 1, "{name} {id:?}");
                let node = list.control(*id).unwrap();
                let grown = node.bounds.outset(metrics::FOCUS_OFFSET + metrics::FOCUS_WIDTH);
                assert_eq!(found[0].bounds, grown, "{name} {id:?}");
                assert!(inside(grown, Bounds::new(0.0, 0.0, list.width, list.height)),
                    "{name} {id:?}: the ring leaves the panel");
            }
            // A click moves the focus but hides the ring.
            setup.interaction.pointer_down(order.first().copied());
            assert!(rings(&setup.render(&panel), palette.ring).is_empty(), "{name}");
        }
    }
}

#[test]
fn the_system_accent_reaches_every_accent_fill() {
    let green = Color::rgb(0x10, 0x7c, 0x10);
    let accent = Accent {
        dark1: green,
        light2: Color::rgb(0x9a, 0xe9, 0x9a),
    };
    let palette = Palette::with_accent(Theme::Light, Some(accent));
    assert_eq!(palette.accent, green);
    let numbers = NumberStyle::default();
    let setup = Setup {
        palette,
        ..Setup::new()
    };
    let sketch = Palette::new(Theme::Light).accent;
    for name in ["idle-hot", "incoming", "transfer", "received", "failed"] {
        let list = setup.render(&sample::panel(name, Language::En, &numbers).unwrap());
        let mut accents = list.shapes().filter(|shape| {
            shape.fill.is_some_and(|fill| Color { a: 255, ..fill } == green)
                || shape.stroke.is_some_and(|stroke| stroke.color == green)
        });
        assert!(accents.next().is_some(), "{name}: no system accent");
        assert!(list.shapes().all(|shape| {
            shape.fill.is_none_or(|fill| Color { a: 255, ..fill } != sketch)
                && shape.stroke.is_none_or(|stroke| stroke.color != sketch)
        }), "{name}: the sketch's accent is left");
    }
    // The focus ring too.
    let panel = sample::panel("idle", Language::En, &numbers).unwrap();
    let mut setup = setup;
    setup.interaction.focus_on(ControlId::ChooseFile);
    assert_eq!(rings(&setup.render(&panel), green).len(), 1);
}

#[test]
fn the_keyboard_reaches_rows_scrolled_out_of_view() {
    let mut panel = Panel::Idle(Idle {
        devices: devices(9),
        ..Idle::default()
    });
    let order = focus_order(&panel);
    assert_eq!(order.len(), 2 + 9 + 4);
    let mut setup = Setup::new();
    for _ in 0..order.len() {
        setup.interaction.key_down(Key::Tab, false, &order);
        let id = setup.interaction.focus.unwrap();
        panel::reveal(&mut panel, id);
        let list = setup.render(&panel);
        assert!(list.control(id).is_some(), "{id:?} is not on show after the focus reached it");
        assert_eq!(rings(&list, setup.palette.ring).len(), 1, "{id:?}");
        let shown: Vec<ControlId> = ids(&list);
        let start = order.iter().position(|known| *known == shown[2]).unwrap();
        assert_eq!(shown[2..shown.len() - 4], order[start..start + shown.len() - 6],
            "device rows on show are a run of the focus order");
        assert_eq!(shown[shown.len() - 4], ControlId::AddDevice, "Add new device stays");
    }
    // Wrapping to Settings leaves the list where it is; Device 0 brings it back to the top.
    assert!(!panel::reveal(&mut panel, ControlId::Settings));
    assert!(panel::reveal(&mut panel, ControlId::Device(100)));
    let Panel::Idle(idle) = &panel else { unreachable!() };
    assert_eq!(idle.first_row, 0);
    assert!(!panel::reveal(&mut panel, ControlId::Device(104)), "already on show");
    assert!(panel::reveal(&mut panel, ControlId::Device(108)));
    let Panel::Idle(idle) = &panel else { unreachable!() };
    assert_eq!(idle.first_row, 9 - metrics::VISIBLE_ROWS);
    assert!(!panel::reveal(&mut panel, ControlId::AddDevice), "Add new device never scrolls");
    assert!(!panel::reveal(&mut panel, ControlId::Device(99)), "no such row");
}

#[test]
fn a_relayout_keeps_hover_and_focus_on_the_same_control() {
    let panel = sample::panel("idle", Language::En, &NumberStyle::default()).unwrap();
    let mut setup = Setup::new();
    setup.interaction.focus_on(ControlId::Device(sample::MAC_KEY));
    let first = setup.render(&panel);
    let second = setup.render(&panel);
    assert_eq!(first, second, "layout is a pure function of its inputs");
    let node: &Node = second.control(ControlId::Device(sample::MAC_KEY)).unwrap();
    assert_eq!(rings(&second, setup.palette.ring)[0].bounds,
        node.bounds.outset(metrics::FOCUS_OFFSET + metrics::FOCUS_WIDTH));
}

#[test]
fn rest_layout_has_no_state_drawing() {
    // With no interaction, the only accent strokes are the hot drop zone's, never a ring.
    for theme in [Theme::Light, Theme::Dark] {
        let palette = Palette::new(theme);
        for (name, panel) in samples(Language::En) {
            let list = Setup {
                palette,
                ..Setup::new()
            }
            .render(&panel);
            assert!(rings(&list, palette.ring).is_empty(), "{name}");
            assert!(filled(&list, palette.hover).is_empty(), "{name}");
            assert!(filled(&list, palette.pressed).is_empty(), "{name}");
        }
    }
}

fn named(names: &[&str]) -> Panel {
    Panel::Idle(Idle {
        devices: names
            .iter()
            .map(|name| Device {
                key: name.bytes().fold(0, |key, byte| key * 256 + u64::from(byte)),
                name: (*name).into(),
                kind: DeviceKind::Desktop,
                status: DeviceStatus::Paired,
            })
            .collect(),
        ..Idle::default()
    })
}

/// The control of the row whose name starts with `name`.
fn row(list: &DisplayList, name: &str) -> ControlId {
    list.controls().find(|(_, node)| node.name.contains(name)).unwrap().0
}

#[test]
fn hover_press_and_focus_follow_a_device_when_the_list_resorts() {
    let mut setup = Setup::new();
    let before = named(&["Alpha", "Beta"]);
    let beta = row(&setup.render(&before), "Beta");
    setup.interaction.pointer_down(Some(beta));
    setup.interaction.focus_on(beta);
    // A device that sorts first arrives: Beta moves down a row.
    let after = named(&["Aaron", "Alpha", "Beta"]);
    setup.interaction.retain(&focus_order(&after));
    let list = setup.render(&after);
    let ring = rings(&list, setup.palette.ring);
    assert_eq!(ring.len(), 1);
    let focused = list.control(setup.interaction.focus.unwrap()).unwrap();
    assert!(focused.name.contains("Beta"), "the focus moved to {:?}", focused.name);
    // The press ends over the row where Beta is now: it sets off Beta, and over Alpha nothing.
    let alpha = row(&list, "Alpha");
    assert_eq!(setup.interaction.clone().pointer_up(Some(alpha)).activated, None);
    let now = row(&list, "Beta");
    assert_eq!(setup.interaction.pointer_up(Some(now)).activated, Some(now));
    // Beta goes: its press and focus go with it.
    let mut gone = Setup::new();
    gone.interaction.focus_on(beta);
    gone.interaction.pointer_down(Some(beta));
    let without = named(&["Alpha"]);
    gone.interaction.retain(&focus_order(&without));
    assert_eq!(gone.interaction.focus, None);
    let alpha = row(&gone.render(&without), "Alpha");
    assert_eq!(gone.interaction.pointer_up(Some(alpha)).activated, None);
}

#[test]
fn the_ring_and_the_hot_border_stand_out_whatever_the_accent() {
    use osprey_ui::look::contrast;
    // Accents that vanish on the panel: yellow on light apps, navy on dark ones.
    let cases = [
        (Theme::Light, Accent { dark1: Color::rgb(0xf7, 0xd0, 0x3c), light2: Color::rgb(0xff, 0xf1, 0x9e) }),
        (Theme::Dark, Accent { dark1: Color::rgb(0x00, 0x1a, 0x68), light2: Color::rgb(0x10, 0x20, 0x50) }),
    ];
    let numbers = NumberStyle::default();
    for (theme, accent) in cases {
        let [r, g, b] = theme.panel();
        let panel_colour = Color::rgb(r, g, b);
        let palette = Palette::with_accent(theme, Some(accent));
        let mut setup = Setup {
            palette,
            ..Setup::new()
        };
        setup.interaction.focus_on(ControlId::ChooseFile);
        let hot = sample::panel("idle-hot", Language::En, &numbers).unwrap();
        let list = setup.render(&hot);
        let outlines: Vec<Color> = list
            .shapes()
            .filter_map(|shape| shape.stroke)
            .filter(|stroke| !stroke.dashed)
            .map(|stroke| stroke.color)
            .collect();
        assert_eq!(outlines.len(), 2, "{theme:?}: the ring and the hot border");
        for colour in outlines {
            assert!(contrast(colour, panel_colour) >= 3.0, "{theme:?}: {colour:?}");
        }
    }
}

/// The code entry's digits reach UI Automation as its value, read-only, and only it and the
/// rename box have one.
#[test]
fn the_code_entry_holds_the_digits_typed_so_far_as_its_value() {
    let setup = Setup::new();
    let numbers = NumberStyle::default();
    let entry = |name: &str| {
        let list = setup.render(&sample::panel(name, Language::En, &numbers).unwrap());
        let node: Node = list.nodes.iter().find(|node| node.control == Some(ControlId::CodeEntry))
            .cloned().expect("the code entry");
        assert_eq!(node.role, Role::Edit);
        node.value
    };
    assert_eq!(entry("pair-entry-partial").as_deref(), Some("481"));
    assert_eq!(entry("pair-entry").as_deref(), Some(""), "empty, not missing");
    for (name, panel) in samples(Language::En) {
        let list = setup.render(&panel);
        for node in &list.nodes {
            let entry = matches!(node.control,
                Some(ControlId::CodeEntry | ControlId::NameEntry(_)));
            assert_eq!(node.value.is_some(), entry, "{name}: {node:?}");
        }
    }
}

/// The rename box holds what was typed as its value, comes first in its row's focus order, and
/// its row's Rename reads as Save while it is open.
#[test]
fn the_rename_box_holds_the_name_typed_so_far() {
    let setup = Setup::new();
    let numbers = NumberStyle::default();
    for language in [Language::En, Language::Tr] {
        let panel = sample::panel("settings-rename", language, &numbers).unwrap();
        let list = setup.render(&panel);
        let entry = list.nodes.iter()
            .find(|node| node.control == Some(ControlId::NameEntry(sample::MAC_KEY)))
            .expect("the rename box");
        assert_eq!(entry.role, Role::Edit);
        assert_eq!(entry.value.as_deref(), Some("İş MacBook'u"));
        let save = list.nodes.iter()
            .find(|node| node.control == Some(ControlId::Rename(sample::MAC_KEY)))
            .expect("Save");
        // The setup lays out in English, whatever language made the sample.
        assert_eq!(save.name, osprey_ui::Key::SettingsSaveName.text(Language::En));
        let order = panel::focus_order(&panel);
        let at = |id| order.iter().position(|known| *known == id).expect("in the order");
        assert!(at(ControlId::NameEntry(sample::MAC_KEY)) < at(ControlId::AutoAccept(sample::MAC_KEY)));
        // Only one row is renamed; the others keep Rename.
        let plain = sample::panel("settings", language, &numbers).unwrap();
        assert!(!panel::focus_order(&plain).iter().any(|id| matches!(id, ControlId::NameEntry(_))));
    }
}

/// The code view's nearby devices scroll as the idle rows do: every one is in the focus order,
/// the focus reveals it, the wheel scrolls, and a cue shows, so five strangers whose names sort
/// first cannot push the real device out of reach.
#[test]
fn the_code_views_nearby_rows_scroll_like_the_idle_rows() {
    let numbers = NumberStyle::default();
    let mut panel = sample::panel("pair-nearby-many", Language::En, &numbers).unwrap();
    let Panel::Pair(pair) = &panel else { unreachable!() };
    let keys: Vec<u64> = pair.nearby.iter().map(|device| device.key).collect();
    assert_eq!(keys.len(), 9);
    let order = focus_order(&panel);
    let mut expected: Vec<ControlId> = keys.iter().map(|key| ControlId::Device(*key)).collect();
    expected.push(ControlId::Cancel);
    assert_eq!(order, expected, "every nearby device, then Cancel");
    let mut setup = Setup::new();
    let top = setup.render(&panel);
    assert_eq!(ids(&top).len(), metrics::VISIBLE_ROWS + 1, "five rows and Cancel on show");
    let cue = |list: &DisplayList| {
        list.shapes().map(|shape| shape.bounds).find(|b| {
            (b.width - metrics::CUE_WIDTH).abs() < 0.01 && b.x > metrics::WIDTH - metrics::PADDING
        })
    };
    let top_cue = cue(&top).expect("a cue beside the rows");
    // The keyboard reaches the last device, and the list follows it.
    for _ in 0..9 {
        setup.interaction.key_down(Key::Tab, false, &order);
        let id = setup.interaction.focus.unwrap();
        panel::reveal(&mut panel, id);
        let list = setup.render(&panel);
        assert!(list.control(id).is_some(), "{id:?} is not on show after the focus reached it");
        assert_eq!(list.height, top.height, "the panel keeps its height");
    }
    let Panel::Pair(pair) = &panel else { unreachable!() };
    assert_eq!(pair.first_row, 9 - metrics::VISIBLE_ROWS);
    let end = setup.render(&panel);
    assert!(cue(&end).unwrap().y > top_cue.y, "the cue moved down");
    // The wheel scrolls back, and stops at the top.
    assert!(panel::scroll(&mut panel, -10));
    assert!(!panel::scroll(&mut panel, -1));
    let Panel::Pair(pair) = &panel else { unreachable!() };
    assert_eq!(pair.first_row, 0);
    // No scrolling with five nearby or fewer, and none outside the code view.
    let mut few = sample::panel("pair-nearby", Language::En, &numbers).unwrap();
    assert!(!panel::scroll(&mut few, 1));
    assert!(cue(&setup.render(&few)).is_none());
    let mut entry = sample::panel("pair-entry", Language::En, &numbers).unwrap();
    assert!(!panel::scroll(&mut entry, 1));
    assert!(!panel::reveal(&mut entry, ControlId::Device(keys[8])));
}

/// A focused row that a wheel scroll or a re-sort took off screen cannot be set off unseen:
/// Enter or Space brings it back into view first and sets nothing off, and the next key does.
#[test]
fn a_key_on_a_row_off_screen_reveals_it_and_sets_nothing_off() {
    let shown_first = |panel: &Panel| match panel {
        Panel::Idle(idle) => idle.first_row,
        _ => unreachable!(),
    };
    let mut panel = Panel::Idle(Idle {
        devices: devices(9),
        ..Idle::default()
    });
    let mut interaction = Interaction::default();
    interaction.focus_on(ControlId::Device(100));
    assert!(panel::on_show(&panel, ControlId::Device(100)));
    // The wheel takes the focused row off screen.
    assert!(panel::scroll(&mut panel, 3));
    assert!(!panel::on_show(&panel, ControlId::Device(100)));
    let enter = panel::key_down(&mut panel, &mut interaction, Key::Enter, false);
    assert_eq!(enter.activated, None, "Enter set off a row nobody could see");
    assert!(enter.changed, "the list moved back to the row");
    assert_eq!(shown_first(&panel), 0);
    let again = panel::key_down(&mut panel, &mut interaction, Key::Enter, false);
    assert_eq!(again.activated, Some(ControlId::Device(100)), "now on show, Enter sets it off");
    // Space held while the wheel scrolls: the release sets nothing off.
    let down = panel::key_down(&mut panel, &mut interaction, Key::Space, false);
    assert_eq!(down.activated, None);
    assert!(panel::scroll(&mut panel, 4));
    let up = panel::key_up(&mut panel, &mut interaction, Key::Space);
    assert_eq!(up.activated, None, "Space up set off a row nobody could see");
    assert_eq!(shown_first(&panel), 0, "and brought it back");
    // Space pressed on a row off screen does not press it.
    assert!(panel::scroll(&mut panel, 4));
    let down = panel::key_down(&mut panel, &mut interaction, Key::Space, false);
    assert!(!interaction.is_pressed(ControlId::Device(100)));
    assert!(down.changed);
    assert_eq!(panel::key_up(&mut panel, &mut interaction, Key::Space).activated, None);
    // Controls outside a scrolling list, and rows on show, work as before.
    let mut settings = sample::panel("idle", Language::En, &NumberStyle::default()).unwrap();
    let mut interaction = Interaction::default();
    interaction.focus_on(ControlId::Settings);
    assert_eq!(panel::key_down(&mut settings, &mut interaction, Key::Enter, false).activated,
        Some(ControlId::Settings));
    // A re-sort that moves the focused device off screen counts the same.
    let mut panel = Panel::Idle(Idle {
        devices: devices(9),
        ..Idle::default()
    });
    let mut interaction = Interaction::default();
    interaction.focus_on(ControlId::Device(104));
    if let Panel::Idle(idle) = &mut panel {
        idle.devices.rotate_right(3);
    }
    assert!(!panel::on_show(&panel, ControlId::Device(104)));
    assert_eq!(panel::key_down(&mut panel, &mut interaction, Key::Enter, false).activated, None);
    assert!(panel::on_show(&panel, ControlId::Device(104)));
}
