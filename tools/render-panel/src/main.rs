//! Dev-only: rasterizes a panel state's display list from `osprey-ui` to PNG with tiny-skia, so the
//! Windows layout can be read on this Mac. It checks layout and states, not Direct2D output.
//! Nothing in the workspace depends on this crate, so it never reaches the Windows binary.
//!
//! Usage: render-panel <state> <light|dark> [--lang tr|en] [--scale N] [--font PATH] [--out PATH]
//!        [--hover ID] [--pressed ID] [--focus ID] [--motion reduce] [--accent RRGGBB]
//!
//! IDs are `ControlId` names such as `accept`, `settings`, `visibility` or `device-1`. A press
//! is the pointer's, so it shows no focus ring; `--focus` shows the keyboard's ring.

mod font;
mod raster;

use std::path::PathBuf;
use std::process::ExitCode;

use osprey_ui::control::{ControlId, Interaction};
use osprey_ui::display::Color;
use osprey_ui::look::Accent;
use osprey_ui::panel::{Context, Palette, layout, sample};
use osprey_ui::tray::Theme;
use osprey_ui::{Language, NumberStyle};

/// Segoe UI is not on this Mac. Helvetica Neue has real medium and bold faces in TrueType
/// outlines, so weights look close to the sketch's.
const DEFAULT_FONT: &str = "/System/Library/Fonts/HelveticaNeue.ttc";

struct Options {
    state: String,
    theme: Theme,
    language: Language,
    scale: f32,
    font: PathBuf,
    out: Option<PathBuf>,
    hover: Option<ControlId>,
    pressed: Option<ControlId>,
    focus: Option<ControlId>,
    reduce_motion: bool,
    accent: Option<Color>,
}

fn usage() -> String {
    format!(
        "usage: render-panel <state> <light|dark> [--lang tr|en] [--scale N] [--font PATH] \
         [--out PATH] [--hover ID] [--pressed ID] [--focus ID] [--motion reduce] \
         [--accent RRGGBB]\nstates: {}",
        sample::NAMES.join(", ")
    )
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let state = args.next().ok_or_else(usage)?;
    let theme = match args.next().as_deref() {
        Some("light") => Theme::Light,
        Some("dark") => Theme::Dark,
        _ => return Err(usage()),
    };
    let mut options = Options {
        state,
        theme,
        language: Language::Tr,
        scale: 2.0,
        font: PathBuf::from(DEFAULT_FONT),
        out: None,
        hover: None,
        pressed: None,
        focus: None,
        reduce_motion: false,
        accent: None,
    };
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(usage)?;
        match flag.as_str() {
            "--lang" => {
                options.language = match value.as_str() {
                    "tr" => Language::Tr,
                    "en" => Language::En,
                    _ => return Err(usage()),
                }
            }
            "--scale" => {
                options.scale = value
                    .parse()
                    .ok()
                    .filter(|s: &f32| (0.5..=4.0).contains(s))
                    .ok_or_else(usage)?
            }
            "--font" => options.font = PathBuf::from(value),
            "--out" => options.out = Some(PathBuf::from(value)),
            "--hover" => options.hover = Some(ControlId::parse(&value).ok_or_else(usage)?),
            "--pressed" => options.pressed = Some(ControlId::parse(&value).ok_or_else(usage)?),
            "--focus" => options.focus = Some(ControlId::parse(&value).ok_or_else(usage)?),
            "--motion" if value == "reduce" => options.reduce_motion = true,
            "--accent" => options.accent = Some(hex(&value).ok_or_else(usage)?),
            _ => return Err(usage()),
        }
    }
    Ok(options)
}

/// `RRGGBB` as an opaque colour.
fn hex(value: &str) -> Option<Color> {
    if value.len() != 6 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&value[at..at + 2], 16).ok();
    Some(Color::rgb(channel(0)?, channel(2)?, channel(4)?))
}

fn interaction(options: &Options) -> Interaction {
    let mut state = Interaction::default();
    if let Some(id) = options.pressed {
        state.pointer_down(Some(id));
    }
    if let Some(id) = options.focus {
        state.focus_on(id);
    }
    if let Some(id) = options.hover {
        state.pointer_move(Some(id));
    }
    state
}

fn run(options: Options) -> Result<PathBuf, String> {
    // The sketch's numbers are Turkish; English text gets English numbers.
    let numbers = match options.language {
        Language::Tr => NumberStyle::new(",", ".", "3;0"),
        Language::En => NumberStyle::default(),
    };
    let panel = sample::panel(&options.state, options.language, &numbers)
        .ok_or_else(|| format!("unknown state {:?}\n{}", options.state, usage()))?;
    let fonts = raster::Fonts::load(&options.font)
        .map_err(|e| format!("{}: {e}", options.font.display()))?;
    // One colour stands for the shade the theme fills with.
    let accent = options.accent.map(|color| Accent {
        dark1: color,
        light2: color,
    });
    let palette = Palette::with_accent(options.theme, accent);
    let interaction = interaction(&options);
    let context = Context {
        language: options.language,
        numbers: &numbers,
        palette,
        measure: &fonts,
        interaction: &interaction,
        reduce_motion: options.reduce_motion,
    };
    let list = layout(&panel, &context);
    let pixmap = raster::draw(&list, options.theme, &palette, &fonts, options.scale)?;
    let out = match options.out {
        Some(out) => out,
        None => {
            let theme = match options.theme {
                Theme::Light => "light",
                Theme::Dark => "dark",
            };
            let language = match options.language {
                Language::Tr => "",
                Language::En => "-en",
            };
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/render-panel");
            root.join(format!("{}-{theme}{language}.png", options.state))
        }
    };
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    pixmap
        .save_png(&out)
        .map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(out.canonicalize().unwrap_or(out))
}

fn main() -> ExitCode {
    let options = match parse(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    match run(options) {
        Ok(path) => {
            println!("{}", path.display());
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("render-panel: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> impl Iterator<Item = String> {
        list.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_iter()
    }

    #[test]
    fn parses_state_theme_and_flags() {
        let options = parse(args(&["idle", "dark", "--lang", "en", "--scale", "1"])).unwrap();
        assert_eq!(options.state, "idle");
        assert_eq!(options.theme, Theme::Dark);
        assert_eq!(options.language, Language::En);
        assert_eq!(options.scale, 1.0);
        assert_eq!(options.focus, None);
        let options = parse(args(&["idle", "light", "--focus", "device-1", "--pressed",
            "accept", "--hover", "settings", "--motion", "reduce", "--accent", "107C10"]))
        .unwrap();
        assert_eq!(options.focus, Some(ControlId::Device(1)));
        assert_eq!(options.pressed, Some(ControlId::Accept));
        assert_eq!(options.hover, Some(ControlId::Settings));
        assert!(options.reduce_motion);
        assert_eq!(options.accent, Some(Color::rgb(0x10, 0x7c, 0x10)));
        let state = interaction(&options);
        assert!(state.shows_focus(ControlId::Device(1)));
        assert!(state.is_hovered(ControlId::Settings));
    }

    /// tiny-skia and png must never reach the Windows binary. `cargo tree -p osprey-windows` is the
    /// full check; this catches the direct way in.
    #[test]
    fn nothing_shipped_depends_on_this_tool() {
        for manifest in [
            include_str!("../../../apps/windows/Cargo.toml"),
            include_str!("../../../crates/osprey-ui/Cargo.toml"),
            include_str!("../../../crates/osprey-core/Cargo.toml"),
        ] {
            assert!(!manifest.contains("render-panel"));
            assert!(!manifest.contains("tiny-skia"));
        }
    }

    #[test]
    fn refuses_a_bad_theme_or_flag() {
        assert!(parse(args(&["idle"])).is_err());
        assert!(parse(args(&["idle", "blue"])).is_err());
        assert!(parse(args(&["idle", "light", "--lang"])).is_err());
        assert!(parse(args(&["idle", "light", "--scale", "9"])).is_err());
        assert!(parse(args(&["idle", "light", "--what", "x"])).is_err());
        assert!(parse(args(&["idle", "light", "--focus", "nothing"])).is_err());
        assert!(parse(args(&["idle", "light", "--motion", "fast"])).is_err());
        assert!(parse(args(&["idle", "light", "--accent", "12345"])).is_err());
        assert!(parse(args(&["idle", "light", "--accent", "12345g"])).is_err());
    }
}
