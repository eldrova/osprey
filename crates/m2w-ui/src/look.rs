//! The system settings the Windows panel follows: light or dark for apps and for the taskbar,
//! the accent colour, and the animation and transparency effects switches. `apps/windows` reads
//! them; the rules for what each one changes live here, with their tests.

use crate::display::Color;
use crate::panel::Palette;
use crate::tray::Theme;

/// The two shades of the system accent that Windows 11 controls fill with: AccentDark1 on light
/// apps and AccentLight2 on dark ones, from `UISettings.GetColorValue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accent {
    pub dark1: Color,
    pub light2: Color,
}

/// One reading of the system's look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The apps' theme, which the panel follows.
    pub apps: Theme,
    /// The taskbar's theme, which the tray icon sits on.
    pub taskbar: Theme,
    /// None when the system gave none: the sketch's accent stands in.
    pub accent: Option<Accent>,
    /// Settings, Accessibility, Visual effects, Animation effects.
    pub animations: bool,
    /// Settings, Accessibility, Visual effects, Transparency effects.
    pub transparency: bool,
}

impl Default for Look {
    fn default() -> Look {
        Look {
            apps: Theme::Light,
            taskbar: Theme::Light,
            accent: None,
            animations: true,
            transparency: true,
        }
    }
}

/// What a change of look asks the app to redo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Redo {
    /// Draw the tray icon again.
    pub icon: bool,
    /// Restyle the flyout's frame and backdrop.
    pub frame: bool,
    /// Lay the panel out again and repaint it.
    pub layout: bool,
}

impl Redo {
    pub fn any(self) -> bool {
        self.icon || self.frame || self.layout
    }
}

impl Look {
    /// What going from `self` to `new` changes.
    pub fn changes(&self, new: &Look) -> Redo {
        let theme = self.apps != new.apps;
        Redo {
            icon: self.taskbar != new.taskbar,
            // The frame's dark mode follows the theme, and the backdrop follows transparency.
            frame: theme || self.transparency != new.transparency,
            // The palette follows the theme and the accent, and a pressed control's shrink
            // follows animations.
            layout: theme || self.accent != new.accent || self.animations != new.animations,
        }
    }

    /// Whether the flyout shows the system's translucent backdrop. With transparency effects
    /// off it is the opaque panel colour, as the sketch's `prefers-reduced-transparency` does.
    pub fn backdrop(&self) -> bool {
        self.transparency
    }

    /// Whether movement is left out: a pressed control does not shrink.
    pub fn reduce_motion(&self) -> bool {
        !self.animations
    }

    pub fn palette(&self) -> Palette {
        Palette::with_accent(self.apps, self.accent)
    }
}

impl Palette {
    /// The sketch's colours for `theme`, with the system accent in place of the sketch's.
    pub fn with_accent(theme: Theme, accent: Option<Accent>) -> Palette {
        let sketch = Palette::new(theme);
        let Some(accent) = accent else {
            return sketch;
        };
        let fill = match theme {
            Theme::Light => accent.dark1,
            Theme::Dark => accent.light2,
        };
        let fill = Color { a: 255, ..fill };
        let on_accent = if fill == sketch.accent {
            sketch.on_accent
        } else {
            on(fill)
        };
        Palette {
            accent: fill,
            on_accent,
            ring: ring(theme, fill, sketch.ink),
            ..sketch
        }
    }
}

/// The least contrast a focus ring or a border needs against what is behind it, WCAG 1.4.11.
pub const OUTLINE_CONTRAST: f32 = 3.0;

/// The colour of outlines that must be seen: the accent where it stands out from the panel,
/// else the ink. With the backdrop on, the panel colour stands in for what shows through it.
fn ring(theme: Theme, accent: Color, ink: Color) -> Color {
    let [r, g, b] = theme.panel();
    if contrast(accent, Color::rgb(r, g, b)) >= OUTLINE_CONTRAST { accent } else { ink }
}

const WHITE: Color = Color::rgb(0xff, 0xff, 0xff);
const BLACK: Color = Color::rgb(0, 0, 0);

/// Text on an accent fill: white or black, whichever stands out more.
fn on(fill: Color) -> Color {
    if contrast(WHITE, fill) >= contrast(BLACK, fill) { WHITE } else { BLACK }
}

/// The WCAG contrast ratio of two opaque colours, 1 to 21.
pub fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    let (light, dark) = if a > b { (a, b) } else { (b, a) };
    (light + 0.05) / (dark + 0.05)
}

/// WCAG relative luminance.
fn luminance(color: Color) -> f32 {
    let channel = |value: u8| {
        let value = f32::from(value) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sketch_accent() -> Accent {
        Accent {
            dark1: Palette::new(Theme::Light).accent,
            light2: Palette::new(Theme::Dark).accent,
        }
    }

    #[test]
    fn without_a_system_accent_the_palette_is_the_sketch() {
        for theme in [Theme::Light, Theme::Dark] {
            assert_eq!(Palette::with_accent(theme, None), Palette::new(theme));
        }
    }

    #[test]
    fn the_sketch_accent_keeps_the_sketch_text_colour() {
        for theme in [Theme::Light, Theme::Dark] {
            assert_eq!(Palette::with_accent(theme, Some(sketch_accent())), Palette::new(theme));
        }
        assert_eq!(Palette::new(Theme::Light).on_accent, WHITE);
        assert_eq!(Palette::new(Theme::Dark).on_accent, Color::rgb(0x04, 0x26, 0x3b));
    }

    #[test]
    fn light_apps_fill_with_dark1_and_dark_apps_with_light2() {
        let green = Accent {
            dark1: Color::rgb(0x10, 0x7c, 0x10),
            light2: Color::rgb(0x9a, 0xe9, 0x9a),
        };
        let light = Palette::with_accent(Theme::Light, Some(green));
        assert_eq!(light.accent, green.dark1);
        assert_eq!(light.on_accent, WHITE);
        let dark = Palette::with_accent(Theme::Dark, Some(green));
        assert_eq!(dark.accent, green.light2);
        assert_eq!(dark.on_accent, BLACK);
        // Everything else stays the sketch's.
        assert_eq!(Palette { accent: Palette::new(Theme::Dark).accent,
            on_accent: Palette::new(Theme::Dark).on_accent, ring: Palette::new(Theme::Dark).ring,
            ..dark }, Palette::new(Theme::Dark));
    }

    #[test]
    fn text_on_the_accent_takes_the_stronger_contrast() {
        let yellow = Accent {
            dark1: Color::rgb(0xf7, 0xd0, 0x3c),
            light2: Color::rgb(0xff, 0xf1, 0x9e),
        };
        let light = Palette::with_accent(Theme::Light, Some(yellow));
        assert_eq!(light.on_accent, BLACK, "a light accent on light apps takes black text");
        for theme in [Theme::Light, Theme::Dark] {
            let palette = Palette::with_accent(theme, Some(yellow));
            assert!(contrast(palette.on_accent, palette.accent) >= 4.5);
        }
    }

    #[test]
    fn a_translucent_system_colour_fills_opaque() {
        let accent = Accent {
            dark1: Color::rgba(0x10, 0x7c, 0x10, 0.5),
            light2: Color::rgb(0x9a, 0xe9, 0x9a),
        };
        assert_eq!(Palette::with_accent(Theme::Light, Some(accent)).accent.a, 255);
    }

    #[test]
    fn a_pale_accent_rings_in_the_ink() {
        let panel = |theme: Theme| {
            let [r, g, b] = theme.panel();
            Color::rgb(r, g, b)
        };
        let yellow = Accent {
            dark1: Color::rgb(0xf7, 0xd0, 0x3c),
            light2: Color::rgb(0xff, 0xf1, 0x9e),
        };
        let light = Palette::with_accent(Theme::Light, Some(yellow));
        assert!(contrast(yellow.dark1, panel(Theme::Light)) < OUTLINE_CONTRAST);
        assert_eq!(light.ring, light.ink);
        assert_eq!(light.accent, yellow.dark1, "the fills keep the accent");
        // On dark apps the same yellow stands out, so it rings in the accent.
        let dark = Palette::with_accent(Theme::Dark, Some(yellow));
        assert_eq!(dark.ring, yellow.light2);
        // A dark accent on dark apps falls back too.
        let navy = Accent {
            dark1: Color::rgb(0x00, 0x1a, 0x68),
            light2: Color::rgb(0x10, 0x20, 0x50),
        };
        let dark = Palette::with_accent(Theme::Dark, Some(navy));
        assert_eq!(dark.ring, dark.ink);
        // The sketch's accents and a usual one pass.
        for theme in [Theme::Light, Theme::Dark] {
            let sketch = Palette::new(theme);
            assert_eq!(sketch.ring, sketch.accent);
            assert!(contrast(sketch.ring, panel(theme)) >= OUTLINE_CONTRAST);
            let palette = Palette::with_accent(theme, Some(sketch_accent()));
            assert_eq!(palette.ring, palette.accent);
            let ring = Palette::with_accent(theme, Some(yellow)).ring;
            assert!(contrast(ring, panel(theme)) >= OUTLINE_CONTRAST, "{theme:?}");
        }
    }

    #[test]
    fn contrast_is_wcag() {
        assert!((contrast(WHITE, BLACK) - 21.0).abs() < 0.01);
        assert!((contrast(BLACK, BLACK) - 1.0).abs() < 0.001);
        // #767676 on white is the classic 4.54.
        assert!((contrast(Color::rgb(0x76, 0x76, 0x76), WHITE) - 4.54).abs() < 0.01);
    }

    #[test]
    fn each_change_redoes_only_what_it_affects() {
        let base = Look::default();
        let with = |change: fn(&mut Look)| {
            let mut new = base;
            change(&mut new);
            base.changes(&new)
        };
        assert_eq!(base.changes(&base), Redo::default());
        assert!(!base.changes(&base).any());
        assert_eq!(with(|look| look.taskbar = Theme::Dark), Redo {
            icon: true,
            ..Redo::default()
        });
        assert_eq!(with(|look| look.apps = Theme::Dark), Redo {
            icon: false,
            frame: true,
            layout: true,
        });
        assert_eq!(with(|look| look.accent = Some(sketch_accent())), Redo {
            layout: true,
            ..Redo::default()
        });
        assert_eq!(with(|look| look.animations = false), Redo {
            layout: true,
            ..Redo::default()
        });
        assert_eq!(with(|look| look.transparency = false), Redo {
            frame: true,
            ..Redo::default()
        });
    }

    #[test]
    fn effects_switches_map_to_backdrop_and_motion() {
        let mut look = Look::default();
        assert!(look.backdrop() && !look.reduce_motion());
        look.transparency = false;
        look.animations = false;
        assert!(!look.backdrop() && look.reduce_motion());
        look.apps = Theme::Dark;
        assert_eq!(look.palette(), Palette::new(Theme::Dark));
    }
}
