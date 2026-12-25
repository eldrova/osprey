//! The panel layout against Chrome's layout of `docs/ui-sketch.html` with `?os=win`. The numbers
//! come from `getBoundingClientRect` on the sketch's elements, relative to the panel.

use osprey_ui::control::Interaction;
use osprey_ui::display::{is_format_control, Bounds, DisplayList, Font, Item, Measure, Weight};
use osprey_ui::glyph::Glyph;
use osprey_ui::panel::{Face, 
    self, Context, Device, DeviceKind, DeviceStatus, Direction, Idle, Incoming, Outcome, Palette,
    Panel, Phase, Transfer, fit_end, fit_middle, layout, metrics, sample, time_left,
};
use osprey_ui::tray::Theme;
use osprey_ui::{Language, NumberStyle};

/// Half a DIP: Chrome rounds layout to 1/64 px, and the sketch's line boxes are fractional.
const NEAR: f32 = 0.5;

/// A fixed width per character, a little wider for heavier weights.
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

fn turkish() -> NumberStyle {
    NumberStyle::new(",", ".", "3;0")
}

fn render(panel: &Panel, theme: Theme, language: Language) -> DisplayList {
    let numbers = turkish();
    let context = Context {
        language,
        numbers: &numbers,
        palette: Palette::new(theme),
        measure: &Fixed,
        interaction: &Interaction::default(),
        reduce_motion: false,
    };
    layout(panel, &context)
}

fn sketch(name: &str) -> DisplayList {
    let panel = sample::panel(name, Language::Tr, &turkish()).expect("a sample");
    render(&panel, Theme::Light, Language::Tr)
}

fn assert_near(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() <= NEAR,
        "{what}: {actual} is not near {expected}"
    );
}

fn assert_bounds(actual: Bounds, expected: (f32, f32, f32, f32), what: &str) {
    assert_near(actual.x, expected.0, &format!("{what} x"));
    assert_near(actual.y, expected.1, &format!("{what} y"));
    assert_near(actual.width, expected.2, &format!("{what} width"));
    assert_near(actual.height, expected.3, &format!("{what} height"));
}

/// The shapes `height` DIPs high and `width` wide, top to bottom.
fn shapes_sized(list: &DisplayList, width: f32, height: f32) -> Vec<Bounds> {
    list.shapes()
        .map(|shape| shape.bounds)
        .filter(|b| (b.width - width).abs() < 0.01 && (b.height - height).abs() < 0.01)
        .collect()
}

fn buttons(list: &DisplayList) -> Vec<Bounds> {
    list.shapes()
        .map(|shape| shape.bounds)
        .filter(|b| (b.height - metrics::CONTROL).abs() < 0.01)
        .collect()
}

fn icon(list: &DisplayList, glyph: Glyph) -> Bounds {
    list.icons()
        .find(|icon| icon.glyph == glyph)
        .unwrap_or_else(|| panic!("no {glyph:?}"))
        .bounds
}

fn text_middle(list: &DisplayList, text: &str) -> (f32, f32) {
    let item = list
        .text(text)
        .unwrap_or_else(|| panic!("no text {text:?}"));
    (item.x, item.y + item.line / 2.0)
}

#[test]
fn every_sample_lays_out_inside_the_panel() {
    for name in sample::NAMES {
        for language in [Language::En, Language::Tr] {
            let panel = sample::panel(name, language, &turkish()).unwrap();
            let list = render(&panel, Theme::Light, language);
            assert_eq!(list.width, metrics::WIDTH, "{name}");
            assert!(list.height > 0.0 && !list.items.is_empty(), "{name}");
            for item in &list.items {
                let bounds = match item {
                    Item::Shape(shape) => shape.bounds,
                    Item::Icon(icon) => icon.bounds,
                    Item::Tile(tile) => tile.bounds,
                    Item::Text(text) => {
                        assert!(text.x >= metrics::PADDING - 0.01, "{name}: {text:?}");
                        assert!(
                            text.x + text.width <= metrics::WIDTH - metrics::PADDING + 0.01,
                            "{name}: {text:?}"
                        );
                        Bounds::new(text.x, text.y, text.width, text.line)
                    }
                };
                assert!(bounds.x >= 0.0 && bounds.right() <= list.width + 0.01, "{name}");
                assert!(bounds.y >= 0.0 && bounds.bottom() <= list.height + 0.01, "{name}");
            }
        }
    }
    assert!(sample::panel("nothing", Language::En, &turkish()).is_none());
}

#[test]
fn idle_matches_the_sketch() {
    let list = sketch("idle");
    assert_near(list.height, 321.86, "height");
    assert_bounds(icon(&list, Glyph::Gear), (305.0, 19.0, 16.0, 16.0), "gear");
    assert_bounds(icon(&list, Glyph::Sun), (275.0, 19.0, 16.0, 16.0), "theme");
    let (_, title) = text_middle(&list, "Cihazlar");
    assert_near(title, 16.84 + 10.15, "title middle");

    let avatars = shapes_sized(&list, 38.0, 38.0);
    assert_eq!(avatars.len(), 2);
    assert_bounds(avatars[0], (22.0, 59.47, 38.0, 38.0), "device avatar");
    assert_bounds(avatars[1], (22.0, 118.42, 38.0, 38.0), "add avatar");
    assert_bounds(icon(&list, Glyph::Laptop), (31.0, 68.47, 20.0, 20.0), "laptop");
    assert_bounds(icon(&list, Glyph::Plus), (31.0, 127.42, 20.0, 20.0), "plus");
    let add = list.shapes().find(|s| s.bounds == avatars[1]).unwrap();
    assert!(add.fill.is_none() && add.stroke.unwrap().dashed);

    let (x, _) = text_middle(&list, "MacBook Air");
    assert_near(x, 71.0, "name x");
    let (x, middle) = text_middle(&list, "Eşleşti, hazır");
    assert_near(x, 82.0, "status x");
    assert_near(middle, 81.3 + 7.5, "status middle");
    let dot = shapes_sized(&list, 6.0, 6.0);
    assert_bounds(dot[0], (71.0, 86.3, 6.0, 6.0), "dot");
    let (x, _) = text_middle(&list, "6 haneli kodla eşleştir");
    assert_near(x, 71.0, "hint x");

    let drop = list
        .shapes()
        .find(|s| s.stroke.is_some_and(|stroke| stroke.dashed) && s.bounds.width > 300.0)
        .expect("the drop zone");
    assert_bounds(drop.bounds, (14.0, 175.91, 312.0, 54.3), "drop");
    let (_, middle) = text_middle(&list, "Göndermek için dosyaları buraya bırak");
    assert_near(middle, drop.bounds.center_y(), "drop text middle");

    let buttons = buttons(&list);
    assert_eq!(buttons.len(), 2);
    assert_bounds(buttons[0], (14.0, 240.2, 152.0, 32.0), "choose file");
    assert_bounds(buttons[1], (174.0, 240.2, 152.0, 32.0), "send clipboard");
    assert_near(icon(&list, Glyph::File).y, 248.7, "file glyph y");
    assert_near(icon(&list, Glyph::Clipboard).y, 248.7, "clipboard glyph y");

    let foot = shapes_sized(&list, 340.0, 1.0);
    assert_near(foot[0].y, 286.2, "foot line");
    let track = shapes_sized(&list, 30.0, 18.0);
    assert_bounds(track[0], (296.0, 295.53, 30.0, 18.0), "switch");
    let (x, middle) = text_middle(&list, "10 dakika herkese görünür");
    assert_near(x, 14.0, "foot text x");
    assert_near(middle, 295.2 + 9.33, "foot text middle");
}

#[test]
fn buttons_centre_their_glyph_and_label_together() {
    let list = sketch("idle");
    let file = icon(&list, Glyph::File);
    let label = list.text("Dosya seç").unwrap();
    let button = buttons(&list)[0];
    let before = file.x - button.x;
    let after = button.right() - (label.x + label.width);
    assert!((before - after).abs() < 0.01, "{before} against {after}");
    assert_near(label.x - file.right(), 6.0, "glyph gap");
}

#[test]
fn hot_drop_and_switch_use_the_accent() {
    let palette = Palette::new(Theme::Light);
    let list = sketch("idle-hot");
    let drop = list
        .shapes()
        .find(|s| s.bounds.width > 300.0 && s.stroke.is_some())
        .unwrap();
    let stroke = drop.stroke.unwrap();
    assert!(!stroke.dashed);
    assert_eq!(stroke.color, palette.accent);
    assert_eq!(drop.fill, Some(palette.accent.faded(0.12)));
    let hint = list.text("Göndermek için dosyaları buraya bırak").unwrap();
    assert_eq!(hint.color, palette.ink);
    let track = list
        .shapes()
        .find(|s| s.bounds.width == 30.0 && s.bounds.height == 18.0)
        .unwrap();
    assert_eq!(track.fill, Some(palette.accent));
    let knob = shapes_sized(&list, 14.0, 14.0)[0];
    assert_near(knob.x, 296.0 + 14.0, "knob on");
    let off = shapes_sized(&sketch("idle"), 14.0, 14.0)[0];
    assert_near(off.x, 296.0 + 2.0, "knob off");
}

#[test]
fn incoming_matches_the_sketch() {
    let list = sketch("incoming");
    assert_near(list.height, 129.25, "height");
    let tiles: Vec<_> = list.tiles().collect();
    assert_eq!(tiles.len(), 3);
    assert_bounds(tiles[0].bounds, (24.0, 14.63, 48.0, 48.0), "back tile");
    assert_bounds(tiles[1].bounds, (19.0, 19.63, 48.0, 48.0), "middle tile");
    assert_bounds(tiles[2].bounds, (14.0, 24.63, 48.0, 48.0), "front tile");
    assert_eq!(
        tiles.iter().map(|t| t.slot).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    let (x, middle) = text_middle(&list, "MacBook Air");
    assert_near(x, 84.0, "sender x");
    assert_near(middle, 14.0 + 10.15, "sender middle");
    let (_, middle) = text_middle(&list, "3 fotoğraf göndermek istiyor");
    assert_near(middle, 34.3 + 10.15, "summary middle");
    let (_, middle) = text_middle(&list, "24,6 MB");
    assert_near(middle, 54.59 + 9.33, "size middle");
    let buttons = buttons(&list);
    assert_bounds(buttons[0], (14.0, 83.25, 152.0, 32.0), "decline");
    assert_bounds(buttons[1], (174.0, 83.25, 152.0, 32.0), "accept");
    let palette = Palette::new(Theme::Light);
    let accept = list.shapes().find(|s| s.bounds == buttons[1]).unwrap();
    assert_eq!(accept.fill, Some(palette.accent));
    assert_eq!(list.text("Kabul Et").unwrap().color, palette.on_accent);
    assert_eq!(list.text("Reddet").unwrap().color, palette.ink);
}

#[test]
fn incoming_without_previews_shows_the_sender_and_marks_a_stranger() {
    let panel = Panel::Incoming(Incoming {
        sender: "MacBook Air".into(),
        kind: DeviceKind::Laptop,
        summary: "1 file".to_owned(),
        size: 2048,
        paired: false,
        tiles: 0,
        face: Face::Sample,
        line: None,
        warning: None,
    });
    let list = render(&panel, Theme::Light, Language::En);
    assert_eq!(list.tiles().count(), 0);
    assert_bounds(icon(&list, Glyph::Laptop), (23.0, 33.63, 20.0, 20.0), "avatar glyph");
    let (x, _) = text_middle(&list, "MacBook Air");
    assert_near(x, 64.0, "sender x");
    let size = osprey_ui::format::size(2048, Language::En, &turkish());
    assert!(list.text(&format!("{size}, not paired")).is_some());
}

#[test]
fn transfer_matches_the_sketch() {
    let list = sketch("transfer");
    assert_near(list.height, 149.61, "height");
    let bars = shapes_sized(&list, 312.0, 4.0);
    assert_bounds(bars[0], (14.0, 64.95, 312.0, 4.0), "bar");
    let fill = list
        .shapes()
        .find(|s| s.bounds.height == 4.0 && s.bounds.width < 312.0)
        .unwrap();
    assert_near(fill.bounds.width, 124.8, "fill at 40%");
    assert_eq!(fill.fill, Some(Palette::new(Theme::Light).accent));
    assert_bounds(icon(&list, Glyph::Laptop), (23.0, 23.47, 20.0, 20.0), "avatar glyph");
    let (x, middle) = text_middle(&list, "IMG_2841.jpg alınıyor");
    assert_near(x, 64.0, "sub x");
    assert_near(middle, 34.3 + 9.33, "sub middle");
    let (x, middle) = text_middle(&list, "9,84 MB / 24,6 MB");
    assert_near(x, 14.0, "count x");
    assert_near(middle, 74.95 + 9.33, "count middle");
    let left = list.text("9 sn kaldı").unwrap();
    assert_near(left.x + left.width, 326.0, "time left end");
    let buttons = buttons(&list);
    assert_eq!(buttons.len(), 1);
    assert_bounds(buttons[0], (14.0, 103.61, 312.0, 32.0), "cancel");
    assert!(list.text("İptal").is_some());
}

#[test]
fn converting_matches_the_sketch() {
    let list = sketch("converting");
    assert_near(list.height, 149.61, "height");
    let fill = list
        .shapes()
        .find(|s| s.bounds.height == 4.0 && s.bounds.width < 312.0)
        .unwrap();
    assert_near(fill.bounds.width, 31.2, "fill at 10%");
    assert!(list.text("HEIC, JPEG’e dönüştürülüyor").is_some());
    assert!(list.text("Hazırlanıyor").is_some());
}

#[test]
fn one_line_states_match_the_sketch() {
    for (name, title, sub, labels) in [
        ("waiting", "MacBook Air", "Onay bekleniyor", vec!["İptal"]),
        ("sent", "3 fotoğraf gönderildi", "\u{2068}MacBook Air\u{2069} aldı", vec!["Kapat"]),
        (
            "received",
            "3 fotoğraf alındı",
            "İndirilenler klasöründe",
            vec!["Kapat", "Klasörü aç"],
        ),
        (
            "failed",
            "Aktarım tamamlanamadı",
            "Diskte yer yok, 24,6 MB gerekiyor",
            vec!["Kapat", "Tekrar dene"],
        ),
    ] {
        let list = sketch(name);
        assert_near(list.height, 108.95, name);
        let mark = shapes_sized(&list, 38.0, 38.0);
        assert_bounds(mark[0], (14.0, 14.47, 38.0, 38.0), name);
        let (x, middle) = text_middle(&list, title);
        assert_near(x, 64.0, name);
        assert_near(middle, 24.15, name);
        let (_, middle) = text_middle(&list, sub);
        assert_near(middle, 34.3 + 9.33, name);
        let buttons = buttons(&list);
        assert_eq!(buttons.len(), labels.len(), "{name}");
        for (button, label) in buttons.iter().zip(&labels) {
            assert_near(button.y, 62.95, name);
            let text = list.text(label).unwrap_or_else(|| panic!("{name}: {label}"));
            assert!(text.x > button.x && text.x + text.width < button.right());
        }
    }
    let palette = Palette::new(Theme::Light);
    let ok = sketch("sent");
    assert_bounds(icon(&ok, Glyph::Check), (23.0, 23.47, 20.0, 20.0), "check");
    let bad = sketch("failed");
    let warning = bad.icons().find(|i| i.glyph == Glyph::Warning).unwrap();
    assert_eq!(warning.color, palette.danger);
    let circle = bad.shapes().find(|s| s.bounds.width == 38.0).unwrap();
    assert_eq!(circle.fill, Some(palette.danger.faded(0.14)));
}

#[test]
fn a_failure_without_retry_has_only_close() {
    let panel = Panel::Done(Outcome::Failed {
        reason: "x".to_owned(),
        can_retry: false,
    });
    let list = render(&panel, Theme::Dark, Language::En);
    assert_eq!(buttons(&list).len(), 1);
    assert!(list.text("Close").is_some());
}

#[test]
fn pair_matches_the_sketch() {
    let list = sketch("pair");
    assert_near(list.height, 193.61, "height");
    let cells = shapes_sized(&list, 40.0, 46.0);
    let xs: Vec<f32> = cells.iter().map(|c| c.x).collect();
    for (x, expected) in xs.iter().zip([31.0, 77.0, 123.0, 177.0, 223.0, 269.0]) {
        assert_near(*x, expected, "cell x");
    }
    assert_eq!(cells.len(), 6);
    assert!(cells.iter().all(|c| (c.y - 66.95).abs() <= NEAR));
    for (cell, digit) in cells.iter().zip(["4", "8", "1", "2", "0", "6"]) {
        let text = list.text(digit).unwrap();
        assert!((text.x + text.width / 2.0 - (cell.x + 20.0)).abs() < 0.01);
        assert!((text.y + text.line / 2.0 - cell.center_y()).abs() < 0.01);
    }
    let title = list.text("\u{2068}MacBook Air\u{2069} ile eşleştir").unwrap();
    assert!((title.x + title.width / 2.0 - 170.0).abs() < 0.01, "title centred");
    let (_, middle) = text_middle(&list, "Kod 2 dakika geçerli, tek kullanımlık");
    assert_near(middle, 118.95 + 9.33, "validity middle");
    assert_bounds(buttons(&list)[0], (14.0, 147.61, 312.0, 32.0), "cancel");
    assert!(list.text("Vazgeç").is_some());
}

#[test]
fn a_code_shown_to_anyone_is_titled_add_new_device() {
    let panel = Panel::Pair(panel::Pair {
        phase: panel::PairPhase::Code { peer: None, code: [0, 0, 0, 0, 0, 0] },
        nearby: Vec::new(),
        first_row: 0,
    });
    let list = render(&panel, Theme::Light, Language::En);
    assert!(list.text("Add new device").is_some());
}

#[test]
fn themes_differ_only_in_colour() {
    let strip = |list: DisplayList| {
        let items: Vec<String> = list
            .items
            .iter()
            .map(|item| match item {
                Item::Shape(s) => format!("shape {:?} {}", s.bounds, s.radius),
                Item::Text(t) => format!("text {} {} {} {:?}", t.x, t.y, t.text, t.font),
                Item::Icon(i) => format!("icon {:?} {:?}", i.glyph, i.bounds),
                Item::Tile(t) => format!("tile {:?} {}", t.bounds, t.slot),
            })
            .collect();
        (list.height, items)
    };
    for name in sample::NAMES {
        let panel = sample::panel(name, Language::En, &turkish()).unwrap();
        let light = render(&panel, Theme::Light, Language::En);
        let dark = render(&panel, Theme::Dark, Language::En);
        assert_ne!(light, dark, "{name}");
        assert_eq!(strip(light), strip(dark), "{name}");
    }
}

#[test]
fn dark_uses_the_sketch_accent_and_ink() {
    let palette = Palette::new(Theme::Dark);
    assert_eq!(
        (palette.accent.r, palette.accent.g, palette.accent.b),
        (0x4c, 0xc2, 0xff)
    );
    assert_eq!(
        (palette.on_accent.r, palette.on_accent.g, palette.on_accent.b),
        (0x04, 0x26, 0x3b)
    );
    let list = render(
        &sample::panel("idle", Language::En, &turkish()).unwrap(),
        Theme::Dark,
        Language::En,
    );
    assert_eq!(list.text("Devices").unwrap().color, palette.ink);
    assert_eq!(list.text("Paired, ready").unwrap().color, palette.mute);
}

#[test]
fn english_reads_from_the_english_table() {
    let list = render(
        &sample::panel("idle", Language::En, &NumberStyle::default()).unwrap(),
        Theme::Light,
        Language::En,
    );
    for text in [
        "Devices",
        "Add new device",
        "Pair with a 6-digit code",
        "Drop files here to send",
        "Choose File",
        "Send Clipboard",
        "Visible to everyone for 10 minutes",
    ] {
        assert!(list.text(text).is_some(), "{text}");
    }
}

#[test]
fn a_long_name_is_cut_at_the_end_to_its_row() {
    let name = "İSTANBUL-ŞİŞLİ-OFİS-BİLGİSAYARI-ÇOK-UZUN-BİR-İSİM";
    let panel = Panel::Idle(Idle {
        devices: vec![Device {
            key: 1,
            name: name.into(),
            kind: DeviceKind::Desktop,
            status: DeviceStatus::Visible,
        }],
        ..Idle::default()
    });
    let list = render(&panel, Theme::Light, Language::Tr);
    let row = list
        .texts()
        .find(|t| t.text.starts_with("İSTANBUL"))
        .unwrap();
    assert!(row.text.ends_with('…'), "{}", row.text);
    assert!(row.x + row.width <= 318.01);
    assert!(list.text("Görünür, eşleşmemiş").is_some());
    assert_eq!(shapes_sized(&list, 6.0, 6.0).len(), 0, "no dot for a stranger");
}

#[test]
fn a_long_file_name_keeps_its_end() {
    let panel = Panel::Transfer(Transfer {
        device: Device {
            key: 1,
            name: "PC".into(),
            kind: DeviceKind::Desktop,
            status: DeviceStatus::Paired,
        },
        phase: Phase::Moving {
            direction: Direction::Send,
            item: "a-very-long-holiday-photo-name-from-the-beach-2026.jpg".to_owned(),
            done: 0,
            total: 10,
            seconds_left: None,
        },
    });
    let list = render(&panel, Theme::Light, Language::En);
    let sub = list
        .texts()
        .find(|t| t.text.starts_with("Sending "))
        .unwrap();
    assert!(sub.text.ends_with(".jpg"), "{}", sub.text);
    assert!(sub.text.contains('…'));
    assert!(sub.x + sub.width <= 326.01);
    // No time yet, and nothing done: no fill and no time text.
    assert!(list.texts().all(|t| !t.text.contains("left")));
    assert_eq!(
        list.shapes().filter(|s| s.bounds.height == 4.0).count(),
        1,
        "only the track"
    );
}

#[test]
fn many_devices_scroll_inside_five_rows() {
    let devices: Vec<Device> = (0..9)
        .map(|n| Device {
            key: n as u64,
            name: format!("PC {n}").as_str().into(),
            kind: DeviceKind::Desktop,
            status: DeviceStatus::Paired,
        })
        .collect();
    let top = render(
        &Panel::Idle(Idle {
            devices: devices.clone(),
            ..Idle::default()
        }),
        Theme::Light,
        Language::En,
    );
    // Five device avatars and Add new device's.
    assert_eq!(shapes_sized(&top, 38.0, 38.0).len(), metrics::VISIBLE_ROWS + 1);
    assert!(top.text("PC 0").is_some() && top.text("PC 5").is_none());
    assert!(top.text("Add new device").is_some());
    let end = render(
        &Panel::Idle(Idle {
            devices,
            first_row: 99,
            ..Idle::default()
        }),
        Theme::Light,
        Language::En,
    );
    assert_eq!(top.height, end.height);
    assert!(end.text("PC 8").is_some() && end.text("Add new device").is_some());
    assert!(end.text("PC 3").is_none() && end.text("PC 4").is_some());
}

/// The scroll cue: a thin fill in the right padding.
fn cue(list: &DisplayList) -> Option<Bounds> {
    list.shapes()
        .map(|shape| shape.bounds)
        .find(|b| (b.width - metrics::CUE_WIDTH).abs() < 0.01 && b.x > metrics::WIDTH - metrics::PADDING)
}

#[test]
fn a_cue_shows_that_more_rows_scroll_and_where() {
    let idle = |count, first_row| {
        let panel = Panel::Idle(Idle {
            devices: pcs(count),
            first_row,
            ..Idle::default()
        });
        render(&panel, Theme::Light, Language::En)
    };
    assert_eq!(cue(&idle(5, 0)), None, "five rows fit");
    let top = cue(&idle(10, 0)).expect("a cue");
    let end = cue(&idle(10, 99)).unwrap();
    let rows = idle(10, 0);
    let first = rows.text("PC 0").unwrap();
    let add = rows.text("Add new device").unwrap();
    assert!((top.y - (first.y - metrics::ROW_INSET)).abs() < 0.01, "it starts with the rows");
    assert!(end.bottom() < add.y, "and ends before Add new device");
    assert!((top.height - end.height).abs() < 0.01 && top.height < end.bottom() - top.y);
    assert!(top.right() <= metrics::WIDTH && top.x >= metrics::WIDTH - metrics::PADDING);
    assert!(rows.nodes.iter().all(|node| node.bounds.right() <= top.x), "it is no control");
    // Half the travel at half the rows.
    let middle = cue(&idle(9, 2)).unwrap();
    let (top, end) = (cue(&idle(9, 0)).unwrap(), cue(&idle(9, 4)).unwrap());
    assert!((middle.y - (top.y + end.y) / 2.0).abs() < 0.01);
}

#[test]
fn the_wheel_scrolls_the_rows_a_notch_a_row() {
    let mut panel = Panel::Idle(Idle {
        devices: pcs(8),
        ..Idle::default()
    });
    let first = |panel: &Panel| match panel {
        Panel::Idle(idle) => idle.first_row,
        _ => unreachable!(),
    };
    let mut wheel = panel::Wheel::default();
    assert_eq!(wheel.turn(120), -1, "away from the person shows earlier rows");
    assert!(!panel::scroll(&mut panel, -1), "already at the top");
    assert_eq!(wheel.turn(-120), 1);
    assert!(panel::scroll(&mut panel, 1));
    assert_eq!(first(&panel), 1);
    assert!(panel::scroll(&mut panel, 10));
    assert_eq!(first(&panel), 3, "eight rows, five on show");
    assert!(!panel::scroll(&mut panel, 1), "at the end");
    assert!(panel::scroll(&mut panel, -2));
    assert_eq!(first(&panel), 1);
    // A fine wheel adds up to a notch; turning back drops what was left.
    assert_eq!(wheel.turn(-40), 0);
    assert_eq!(wheel.turn(-40), 0);
    assert_eq!(wheel.turn(-40), 1);
    assert_eq!(wheel.turn(-100), 0);
    assert_eq!(wheel.turn(30), 0, "the other way starts afresh");
    assert_eq!(wheel.turn(90), -1);
    assert_eq!(wheel.turn(-360), 3);
    wheel.turn(-60);
    wheel.reset();
    assert_eq!(wheel.turn(-60), 0);
    // Nothing to scroll with five rows or fewer, or outside the idle view.
    let mut few = Panel::Idle(Idle {
        devices: pcs(5),
        ..Idle::default()
    });
    assert!(!panel::scroll(&mut few, 3));
    let mut pair = sample::panel("pair", Language::En, &NumberStyle::default()).unwrap();
    assert!(!panel::scroll(&mut pair, 1));
}

fn pcs(count: usize) -> Vec<Device> {
    (0..count)
        .map(|n| Device {
            key: n as u64,
            name: format!("PC {n}").as_str().into(),
            kind: DeviceKind::Desktop,
            status: DeviceStatus::Paired,
        })
        .collect()
}

#[test]
fn add_new_device_stays_on_show_below_the_rows() {
    // As macOS: up to five device rows, then Add new device, which never scrolls away.
    for count in [4, 5, 6, 9] {
        let list = render(
            &Panel::Idle(Idle {
                devices: pcs(count),
                ..Idle::default()
            }),
            Theme::Light,
            Language::En,
        );
        let add = list.text("Add new device").unwrap_or_else(|| panic!("{count}: no Add new device"));
        let shown = count.min(metrics::VISIBLE_ROWS);
        for n in 0..shown {
            let row = list.text(&format!("PC {n}")).unwrap();
            assert!(row.y < add.y, "{count}: Add new device comes after PC {n}");
        }
        assert!(list.text(&format!("PC {shown}")).is_none(), "{count}: past five rows scroll");
    }
}

#[test]
fn fit_end_and_fit_middle_respect_the_width() {
    let font = Font {
        size: 10.0,
        weight: Weight::Regular,
    };
    // 5 DIPs per character.
    assert_eq!(fit_end("short", font, 25.0, &Fixed), "short");
    assert_eq!(fit_end("longer text", font, 25.0, &Fixed), "long…");
    assert_eq!(fit_end("ab cd", font, 20.0, &Fixed), "ab…");
    assert_eq!(fit_end("abc", font, 1.0, &Fixed), "…");
    let make = |value: &str| format!("Sending {value}");
    assert_eq!(fit_middle(make, "abcdefgh.jpg", font, 100.0, &Fixed), "Sending abcdefgh.jpg");
    let cut = fit_middle(make, "abcdefgh.jpg", font, 75.0, &Fixed);
    assert_eq!(cut, "Sending abc…jpg");
    let tiny = fit_middle(make, "abcdefgh.jpg", font, 20.0, &Fixed);
    assert!(Fixed.width(&tiny, font) <= 20.0, "{tiny}");
}

#[test]
fn a_cut_closes_an_isolate_it_opened() {
    let font = Font {
        size: 10.0,
        weight: Weight::Regular,
    };
    let isolated = "Pair with \u{2068}a long device name\u{2069} now";
    for width in [60.0, 75.0, 100.0, 150.0] {
        let cut = fit_end(isolated, font, width, &Fixed);
        let opens = cut.matches('\u{2068}').count();
        let closes = cut.matches('\u{2069}').count();
        assert_eq!(opens, closes, "{cut:?}");
        if opens > 0 {
            assert!(cut.find('\u{2069}') < cut.find('…'), "{cut:?}: closed before the ellipsis");
        }
    }
}

#[test]
fn a_long_peer_name_leaves_the_verb_in_a_title() {
    // Turkish puts the verb after the name.
    let long = "A device name of more than thirty characters";
    let pair = Panel::Pair(panel::Pair {
        phase: panel::PairPhase::Code { peer: Some(long.into()), code: [1, 2, 3, 4, 5, 6] },
        nearby: Vec::new(),
        first_row: 0,
    });
    let list = render(&pair, Theme::Light, Language::Tr);
    let title = &list.texts().next().unwrap().text;
    assert!(title.ends_with("ile eşleştir"), "{title:?}");
    let sent = Panel::Done(Outcome::Sent {
        summary: "3 fotoğraf".to_owned(),
        peer: long.into(),
    });
    let list = render(&sent, Theme::Light, Language::Tr);
    assert!(list.texts().any(|text| text.text.ends_with(" aldı")), "the sub line keeps its verb");
}

#[test]
fn time_left_rounds_minutes_up() {
    let numbers = NumberStyle::default();
    assert_eq!(time_left(9, Language::En, &numbers), "9 sec left");
    assert_eq!(time_left(59, Language::En, &numbers), "59 sec left");
    assert_eq!(time_left(60, Language::En, &numbers), "1 min left");
    assert_eq!(time_left(61, Language::Tr, &numbers), "2 dk kaldı");
}

#[test]
fn a_command_line_picks_a_sample() {
    let numbers = turkish();
    let args = |line: &[&str]| line.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let picked = sample::from_args(args(&["osprey.exe", "--sample", "pair"]), Language::Tr, &numbers);
    assert_eq!(picked, sample::panel("pair", Language::Tr, &numbers));
    assert!(matches!(picked, Some(Panel::Pair(_))));
    assert_eq!(sample::from_args(args(&["osprey.exe"]), Language::Tr, &numbers), None);
    assert_eq!(sample::from_args(args(&["osprey.exe", "--sample"]), Language::Tr, &numbers), None);
    assert_eq!(
        sample::from_args(args(&["osprey.exe", "--sample", "bogus"]), Language::Tr, &numbers),
        None
    );
}

fn node_named<'a>(list: &'a DisplayList, name: &str) -> Option<&'a osprey_ui::control::Node> {
    list.nodes.iter().find(|node| node.name == name)
}

/// A reason a person must read in full wraps instead of being cut, as on macOS, and the panel
/// grows with it. One that fits keeps the one-line layout the sketch has.
#[test]
fn a_long_failure_reason_wraps_and_the_panel_grows() {
    let short = render(&Panel::Done(Outcome::Failed { reason: "x".to_owned(), can_retry: false }),
        Theme::Light, Language::En);
    let reason = "The other device refused this transfer as invalid, and said nothing more";
    let panel = Panel::Done(Outcome::Failed { reason: reason.to_owned(), can_retry: false });
    let list = render(&panel, Theme::Light, Language::En);
    let lines: Vec<_> = list.texts().filter(|text| text.font.size < metrics::TEXT).collect();
    assert!(lines.len() >= 2, "{lines:?}");
    assert!(lines.iter().all(|line| !line.text.ends_with('\u{2026}')), "{lines:?}");
    assert_near(list.height - short.height, (lines.len() - 1) as f32 * metrics::SMALL_LINE,
        "growth");
    let joined: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(joined.join(" "), reason);
    assert!(node_named(&list, reason).is_some(), "the whole reason is read");
}

#[test]
fn a_received_link_shows_in_a_well_with_open_as_the_primary_button() {
    let list = sketch("received-link");
    let palette = Palette::new(Theme::Light);
    let open = list.text("Aç").expect("Open");
    assert_eq!(open.color, palette.on_accent);
    assert_eq!(buttons(&list).len(), 2);
    let well = list
        .shapes()
        .find(|shape| shape.fill == Some(palette.control) && shape.bounds.width == 312.0
            && shape.bounds.height > metrics::CONTROL)
        .expect("a well");
    let lines: Vec<_> = list
        .texts()
        .filter(|text| text.y > well.bounds.y && text.y < well.bounds.bottom())
        .collect();
    assert!(!lines.is_empty());
    for line in &lines {
        assert!(line.text.starts_with('\u{2066}') && line.text.ends_with('\u{2069}'),
            "a link line reads left to right: {:?}", line.text);
    }
    assert_eq!(panel::focus_order(&sample::panel("received-link", Language::Tr, &turkish()).unwrap()),
        vec![osprey_ui::control::ControlId::Close, osprey_ui::control::ControlId::OpenLink]);
}

#[test]
fn received_files_and_a_link_give_open_folder_and_open() {
    let panel = Panel::Done(Outcome::Received {
        summary: "2 items".to_owned(),
        folder: Some("Downloads".to_owned()),
        copied: true,
        link: Some(osprey_ui::peer::PeerText::left_to_right("https://example.com")),
        peer: "MacBook Air".into(),
    });
    let list = render(&panel, Theme::Dark, Language::En);
    let palette = Palette::new(Theme::Dark);
    assert_eq!(buttons(&list).len(), 3);
    assert_eq!(list.text("Open Folder").unwrap().color, palette.ink, "Open is the primary one");
    assert_eq!(list.text("Open").unwrap().color, palette.on_accent);
    assert!(node_named(&list, "In Downloads. Text copied to the clipboard").is_some());
    use osprey_ui::control::ControlId;
    assert_eq!(panel::focus_order(&panel),
        vec![ControlId::Close, ControlId::OpenFolder, ControlId::OpenLink]);
}

/// The story's note: a short text shows its kind and size, and the warning that accepting
/// puts it on the clipboard unseen.
#[test]
fn an_ask_of_short_text_shows_kind_size_and_the_warning() {
    let list = sketch("incoming-text");
    assert!(list.text("1 metin göndermek istiyor").is_some());
    assert!(list.text("42 bayt").is_some());
    let warning = osprey_ui::Key::IncomingTextUnseen.text(Language::Tr);
    assert!(node_named(&list, warning).is_some());
    assert_eq!(list.tiles().count(), 1);
    assert_eq!(list.tiles().next().unwrap().fill, osprey_ui::display::TileFill::Plain);
    let tile = list.tiles().next().unwrap().bounds;
    let glyph = icon(&list, Glyph::Text);
    assert_near(glyph.center_x(), tile.center_x(), "glyph in the tile");
    // One tile sits in the middle of the stack's square.
    assert_near(tile.x, metrics::PADDING + 5.0, "one tile in the middle");
}

#[test]
fn a_paired_ask_of_links_has_no_size_line() {
    let list = sketch("incoming-link");
    assert!(list.text("1 bağlantı göndermek istiyor").is_some());
    assert!(!list.texts().any(|text| text.text.contains("bayt")));
    assert!(list.nodes.iter().any(|node| node.name.starts_with('\u{2066}')), "the link is read");
}

#[test]
fn receiving_has_no_bar_and_a_cancel() {
    let list = sketch("receiving");
    assert!(shapes_sized(&list, 312.0, metrics::BAR).is_empty());
    assert!(list.text("3 fotoğraf alınıyor").is_some());
    assert_eq!(buttons(&list).len(), 1);
}

#[test]
fn a_preview_fills_every_tile() {
    let panel = Panel::Incoming(Incoming {
        sender: "MacBook Air".into(),
        kind: DeviceKind::Laptop,
        summary: "2 photos".to_owned(),
        size: 2048,
        paired: true,
        tiles: 2,
        face: Face::Preview,
        line: None,
        warning: None,
    });
    let list = render(&panel, Theme::Light, Language::En);
    let tiles: Vec<_> = list.tiles().collect();
    assert_eq!(tiles.len(), 2);
    assert!(tiles.iter().all(|tile| tile.fill == osprey_ui::display::TileFill::Preview));
    // The front tile is the sketch's third, back to front along the diagonal.
    assert_eq!(tiles[1].slot, 2);
    assert!(tiles[0].bounds.x > tiles[1].bounds.x && tiles[0].bounds.y < tiles[1].bounds.y);
}

fn control_bounds(list: &DisplayList, id: osprey_ui::control::ControlId) -> Option<Bounds> {
    list.nodes.iter().find(|node| node.control == Some(id)).map(|node| node.bounds)
}

/// No device: macOS's empty notice, title and hint centred above Add new device, read as one.
#[test]
fn no_device_shows_the_empty_notice_above_add_new_device() {
    use osprey_ui::control::ControlId;
    let list = render(&Panel::Idle(Idle::default()), Theme::Light, Language::En);
    let notice = node_named(&list, &format!("{}, {}", osprey_ui::Key::EmptyTitle.text(Language::En),
        osprey_ui::Key::EmptyHint.text(Language::En))).expect("the notice is read whole");
    let add = control_bounds(&list, ControlId::AddDevice).expect("Add new device");
    assert_near(notice.bounds.y, metrics::PADDING + metrics::HEAD + metrics::GAP, "notice top");
    assert_near(add.y, notice.bounds.bottom() + metrics::ROW_GAP, "add row");
    let (x, _) = text_middle(&list, osprey_ui::Key::EmptyTitle.text(Language::En));
    let title = list.text(osprey_ui::Key::EmptyTitle.text(Language::En)).expect("title");
    assert_near(x + title.width / 2.0, metrics::WIDTH / 2.0, "title centred");
    // With a device the list is as before: the first row right under the head.
    let one = sketch("idle");
    assert!(one.text(osprey_ui::Key::EmptyTitle.text(Language::Tr)).is_none());
}

/// A warning sits between the head and the devices and offers the one thing that helps: the
/// network settings for a Public network, the rule for the firewall. It is the first control
/// after the gear in focus order.
#[test]
fn a_warning_names_its_cause_and_links_to_its_fix() {
    use osprey_ui::control::ControlId;
    use osprey_ui::network::Warning;
    for (warning, id, title, reason) in [
        (Warning::PublicNetwork, ControlId::NetworkSettings, osprey_ui::Key::NetworkPublicTitle,
            osprey_ui::Key::NetworkPublic),
        (Warning::Firewall, ControlId::AllowFirewall, osprey_ui::Key::NetworkFirewallTitle,
            osprey_ui::Key::NetworkFirewall),
    ] {
        let idle = Idle {
            devices: vec![Device {
                key: 1,
                name: "MacBook Air".into(),
                kind: DeviceKind::Laptop,
                status: DeviceStatus::Paired,
            }],
            warning: Some(warning),
            ..Idle::default()
        };
        let panel = Panel::Idle(idle.clone());
        let list = render(&panel, Theme::Light, Language::En);
        let plain = render(&Panel::Idle(Idle { warning: None, ..idle }), Theme::Light,
            Language::En);
        assert!(list.text(title.text(Language::En)).is_some(), "{warning:?} title");
        assert!(node_named(&list, reason.text(Language::En)).is_some(), "{warning:?} reason");
        let link = control_bounds(&list, id).expect("the link");
        let row = control_bounds(&list, ControlId::Device(1)).expect("the row");
        assert!(link.bottom() < row.y, "{warning:?}: the warning comes first");
        assert!(list.height > plain.height, "{warning:?}: the panel grows");
        assert_eq!(panel::focus_order(&panel)[..3], [ControlId::Theme, ControlId::Settings, id]);
        assert!(list.icons().any(|icon| icon.glyph == Glyph::Warning));
    }
}

#[test]
fn the_firewall_explanation_offers_not_now_and_allow() {
    use osprey_ui::control::ControlId;
    let list = render(&Panel::Firewall, Theme::Light, Language::En);
    assert!(list.text(osprey_ui::Key::FirewallTitle.text(Language::En)).is_some());
    assert!(node_named(&list, osprey_ui::Key::FirewallExplain.text(Language::En)).is_some());
    let later = control_bounds(&list, ControlId::Later).expect("Not now");
    let allow = control_bounds(&list, ControlId::AllowFirewall).expect("Allow");
    assert!(later.x < allow.x);
    assert_near(list.height, allow.bottom() + metrics::PADDING, "height");
    assert_eq!(panel::focus_order(&Panel::Firewall), [ControlId::Later, ControlId::AllowFirewall]);
}

/// Open at login is a switch at the settings view's foot, as on macOS, and only where the app
/// can offer it.
#[test]
fn settings_end_with_open_at_login() {
    use osprey_ui::control::{ControlId, Role};
    let Some(Panel::Settings(settings)) = sample::panel("settings", Language::En, &turkish())
    else {
        panic!("a settings sample");
    };
    for on in [false, true] {
        let panel = Panel::Settings(panel::Settings { open_at_login: Some(on), ..settings.clone() });
        let list = render(&panel, Theme::Light, Language::En);
        let node = list.nodes.iter().find(|node| node.control == Some(ControlId::OpenAtLogin))
            .expect("the switch");
        assert_eq!(node.role, Role::CheckBox);
        assert_eq!(node.toggled, Some(on));
        assert_eq!(node.name, osprey_ui::Key::SettingsOpenAtLogin.text(Language::En));
        assert_eq!(panel::focus_order(&panel).last(), Some(&ControlId::OpenAtLogin));
        let change = control_bounds(&list, ControlId::ChangeFolder).expect("Change");
        assert!(node.bounds.y > change.bottom());
    }
    let without = Panel::Settings(panel::Settings { open_at_login: None, ..settings });
    let list = render(&without, Theme::Light, Language::En);
    assert!(control_bounds(&list, ControlId::OpenAtLogin).is_none());
    assert!(!panel::focus_order(&without).contains(&ControlId::OpenAtLogin));
}

/// The head's theme button names the theme a press turns to.
#[test]
fn the_theme_button_names_the_other_theme() {
    use osprey_ui::control::{ControlId, Role};
    let panel = sample::panel("idle", Language::En, &turkish()).unwrap();
    for (theme, name) in [(Theme::Light, "Switch to dark mode"), (Theme::Dark, "Switch to light mode")] {
        let list = render(&panel, theme, Language::En);
        let node = list.nodes.iter().find(|node| node.control == Some(ControlId::Theme))
            .expect("the theme button");
        assert_eq!(node.role, Role::Button);
        assert_eq!(node.name, name);
        let gear = control_bounds(&list, ControlId::Settings).expect("Settings");
        assert!(node.bounds.right() < gear.x, "left of the gear");
    }
}

/// Remove all sits under the paired devices, only when there are some.
#[test]
fn remove_all_shows_only_with_paired_devices() {
    use osprey_ui::control::ControlId;
    for (name, shown) in [("settings", true), ("settings-empty", false)] {
        let panel = sample::panel(name, Language::En, &turkish()).unwrap();
        let list = render(&panel, Theme::Light, Language::En);
        let remove_all = control_bounds(&list, ControlId::RemoveAll);
        assert_eq!(remove_all.is_some(), shown, "{name}");
        assert_eq!(panel::focus_order(&panel).contains(&ControlId::RemoveAll), shown, "{name}");
        if let Some(bounds) = remove_all {
            let change = control_bounds(&list, ControlId::ChangeFolder).expect("Change");
            assert!(bounds.bottom() < change.y, "{name}: above the folder");
            let last_row = list.nodes.iter().filter_map(|node| match node.control {
                Some(ControlId::Remove(_)) => Some(node.bounds.bottom()),
                _ => None,
            }).fold(0.0, f32::max);
            assert!(bounds.y > last_row, "{name}: under the rows");
        }
    }
}
