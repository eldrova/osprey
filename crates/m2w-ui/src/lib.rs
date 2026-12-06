//! The portable part of the Windows panel. Nothing here touches the OS, so it runs and tests on
//! this Mac. `apps/windows` reads the system's language and number settings and passes them in.

pub mod clip;
pub mod control;
pub mod display;
pub mod draw;
pub mod format;
pub mod glyph;
pub mod icon;
pub mod language;
pub mod look;
pub mod network;
pub mod pair;
pub mod panel;
pub mod peer;
pub mod preview;
pub mod receive;
pub mod send;
pub mod sendto;
pub mod startup;
pub mod strings;
mod table;
pub mod tray;

/// The product's name, which neither language translates. Hidden names (the data folder, the
/// firewall rule, the Run key value, the pipe and the exe file) keep the old name, Mac2Windows,
/// because a pairing, a firewall rule and a login start hang on them.
pub const PRODUCT: &str = "Osprey";

pub use format::NumberStyle;
pub use language::Language;
pub use strings::fill;
pub use table::Key;
