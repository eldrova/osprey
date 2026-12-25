//! Windows tray app entry point. Win32 code lives in `platform` and its modules, compiled only on
//! Windows. The rules they follow live in `osprey-ui`, where they are tested on the Mac.

// A GUI app: no console window opens with it.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod control;
#[cfg(windows)]
mod discovery;
#[cfg(windows)]
mod dnd;
#[cfg(windows)]
mod firewall;
#[cfg(windows)]
mod flyout;
// Free of `cfg`, so its tests run on the Mac too.
#[cfg_attr(not(windows), allow(dead_code))]
mod idle;
#[cfg(windows)]
mod locale;
#[cfg(windows)]
mod login;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod notify;
#[cfg(windows)]
mod pairing;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod preview;
#[cfg(windows)]
mod receiving;
#[cfg(windows)]
mod render;
#[cfg(windows)]
mod secrets;
#[cfg(windows)]
mod sending;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod system;
#[cfg(windows)]
mod toast;
#[cfg(windows)]
mod uia;

#[cfg(windows)]
fn main() {
    platform::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("osprey-windows only runs on Windows.");
    std::process::exit(1);
}
