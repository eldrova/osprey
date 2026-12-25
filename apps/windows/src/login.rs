//! Open at login: the current user's Run key, and Task Manager's `StartupApproved` value that can
//! turn the entry off. The rules are `osprey_ui::startup`'s; this only reads and writes the values.
//! Nothing here asks for elevation, since both keys belong to the current user.

use std::ffi::c_void;

use osprey_ui::startup;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
/// Longer values are not this app's: its own is a quoted path.
const VALUE_LIMIT: usize = 4096;

fn name() -> Vec<u16> {
    startup::VALUE.encode_utf16().chain([0]).collect()
}

fn program() -> Option<String> {
    std::env::current_exe().ok().and_then(|path| path.into_os_string().into_string().ok())
}

/// The value under `key` with the app's name, as raw bytes of the given kind. None when missing.
fn read(key: PCWSTR, kind: windows::Win32::System::Registry::REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let name = name();
    let mut buffer = vec![0u8; VALUE_LIMIT];
    let mut size = buffer.len() as u32;
    // SAFETY: a buffer of `size` bytes and NUL-terminated names.
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, PCWSTR(name.as_ptr()), kind, None,
            Some(buffer.as_mut_ptr().cast::<c_void>()), Some(&mut size))
    }
    .ok()
    .ok()?;
    buffer.truncate(size as usize);
    Some(buffer)
}

fn text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0).collect();
    String::from_utf16_lossy(&units)
}

/// Whether the app opens at login now, None when this program's path cannot be read.
pub fn opens_at_login() -> Option<bool> {
    let program = program()?;
    let run = read(RUN, RRF_RT_REG_SZ).map(|bytes| text(&bytes));
    let approval = read(APPROVED, RRF_RT_REG_BINARY);
    Some(startup::opens_at_login(run.as_deref(), approval.as_deref(), &program))
}

/// Turns opening at login on or off. On writes this program's path and takes away a Task
/// Manager value that turned it off; off removes both values. False when a write failed.
pub fn set(on: bool) -> bool {
    let name = name();
    if on {
        let Some(program) = program() else {
            return false;
        };
        let command: Vec<u16> = startup::command(&program).encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated names and a REG_SZ of `command`'s bytes, its NUL included.
        let written = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, PCWSTR(name.as_ptr()), REG_SZ.0,
                Some(command.as_ptr().cast::<c_void>()), (command.len() * 2) as u32)
        }
        .is_ok();
        // SAFETY: as above; a missing value is no failure.
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, PCWSTR(name.as_ptr())) };
        written
    } else {
        // SAFETY: NUL-terminated names. A value already gone counts as off.
        let removed = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, PCWSTR(name.as_ptr()))
        };
        // SAFETY: as above.
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, PCWSTR(name.as_ptr())) };
        removed.is_ok() || removed == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND
    }
}
