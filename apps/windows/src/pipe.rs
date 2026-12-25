//! Send To's hand-over: a per-user named pipe from a `--send` launch to the running instance.
//!
//! The name and the message are `osprey_ui::sendto`, tested on the Mac. The running instance
//! listens on a thread of its own, which blocks in `ConnectNamedPipe` and `ReadFile` and does
//! nothing else, so nothing runs while idle. It keeps one pipe instance for its whole life and
//! reuses it for each client, so the name is never free for another process to take. The pipe takes local clients only, and its access
//! list lets in only this user, so another account cannot pass paths in. A launch checks that
//! the pipe's server is the process that owns the flyout before it writes, so a pipe made by
//! someone else under the same name gets nothing, and it connects at identification level, so
//! such a server could not act as this user either.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use osprey_ui::sendto;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_DATA,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_WRITE, GetLastError, HANDLE, HLOCAL, HWND,
    INVALID_HANDLE_VALUE, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenSessionId, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_READ_ATTRIBUTES, FILE_SHARE_NONE, FlushFileBuffers, OPEN_EXISTING,
    PIPE_ACCESS_INBOUND, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{PCWSTR, PWSTR};

use crate::sending;

/// How long a launch waits for a busy pipe, each try.
const WAIT_MS: u32 = 1000;
/// How long a launch tries in all, for an instance still starting or between two clients.
const PATIENCE: Duration = Duration::from_secs(3);
/// The pause between tries while the pipe does not exist: `WaitNamedPipeW` returns at once then.
const PAUSE: Duration = Duration::from_millis(100);

/// This user's SID as text and this session's id, from the process token.
fn user_and_session() -> Option<(String, u32)> {
    let mut token = HANDLE::default();
    // SAFETY: this process's own pseudo handle and a valid out pointer.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    let found = token_user(token).zip(token_session(token));
    // SAFETY: the token opened above, closed once.
    let _ = unsafe { CloseHandle(token) };
    found
}

fn token_user(token: HANDLE) -> Option<String> {
    let mut size = 0u32;
    // SAFETY: a size query with no buffer; it fails with the size needed.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut size) };
    if size == 0 || size > 1024 {
        return None;
    }
    // u64 cells keep the buffer aligned for TOKEN_USER.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: a buffer of at least `size` bytes.
    unsafe {
        GetTokenInformation(token, TokenUser, Some(buffer.as_mut_ptr().cast::<c_void>()), size, &mut size)
    }
    .ok()?;
    // SAFETY: the buffer now holds a TOKEN_USER whose SID points inside it.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text = PWSTR::null();
    // SAFETY: a valid SID; the string it allocates is freed below.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.ok()?;
    // SAFETY: a NUL-terminated string from the call, freed once.
    unsafe {
        let sid = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        sid
    }
}

fn token_session(token: HANDLE) -> Option<u32> {
    let mut session = 0u32;
    let mut size = 0u32;
    // SAFETY: a u32 buffer for a DWORD class.
    unsafe {
        GetTokenInformation(
            token,
            TokenSessionId,
            Some((&mut session as *mut u32).cast::<c_void>()),
            size_of::<u32>() as u32,
            &mut size,
        )
    }
    .ok()?;
    Some(session)
}

/// The pipe's name and, for the server, the access list that admits only this user.
fn name_and_sid() -> Option<(Vec<u16>, String)> {
    let (sid, session) = user_and_session()?;
    let name = sendto::pipe_name(&sid, session)?;
    Some((name.encode_utf16().chain(std::iter::once(0)).collect(), sid))
}

/// Starts listening for Send To on a thread of its own. Fails quietly: Send To then opens the
/// panel with nothing in it.
pub fn listen() {
    let Some((name, sid)) = name_and_sid() else {
        return;
    };
    let _ = std::thread::Builder::new().name("osprey-pipe".into()).spawn(move || serve(&name, &sid));
}

fn serve(name: &[u16], sid: &str) {
    // Full access for this user only, and no inherited entries.
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})").encode_utf16().chain(std::iter::once(0)).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: a NUL-terminated SDDL string; the descriptor lives as long as this thread.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }
    .is_err()
    {
        return;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    // One instance, made once and kept for the process's life, so no other process can take the
    // name between two clients. It is made only if no other process made the name first.
    // SAFETY: a NUL-terminated name and security attributes that outlive the call.
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            sendto::LIMIT as u32,
            0,
            Some(&attributes),
        )
    };
    if pipe.is_invalid() || pipe == INVALID_HANDLE_VALUE {
        // Once, with no retry and no timer: Send To then opens the panel with nothing in it.
        // SAFETY: no arguments.
        report("CreateNamedPipeW", unsafe { GetLastError() }.0);
    } else {
        loop {
            // SAFETY: the pipe made above. A client that came first gives ERROR_PIPE_CONNECTED,
            // one that came and went before this call ERROR_NO_DATA.
            let connected = match unsafe { ConnectNamedPipe(pipe, None) } {
                Ok(()) => Ok(true),
                Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(true),
                Err(err) if err.code() == ERROR_NO_DATA.to_hresult() => Ok(false),
                Err(err) => Err(err),
            };
            match connected {
                Ok(true) => {
                    if let Some(paths) = read_message(pipe).and_then(|bytes| sendto::decode(&bytes)) {
                        sending::post_paths(
                            paths.iter().map(|units| PathBuf::from(OsString::from_wide(units))).collect(),
                        );
                    }
                }
                Ok(false) => {}
                Err(err) => {
                    // Anything else would fail again at once, so the listener stops rather than
                    // spin.
                    report("ConnectNamedPipe", err.code().0 as u32);
                    break;
                }
            }
            // The same instance waits for the next client.
            // SAFETY: the pipe made above.
            if let Err(err) = unsafe { DisconnectNamedPipe(pipe) } {
                report("DisconnectNamedPipe", err.code().0 as u32);
                break;
            }
        }
        // SAFETY: the pipe made above, closed once.
        let _ = unsafe { CloseHandle(pipe) };
    }
    // SAFETY: the descriptor the conversion allocated.
    let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
}

/// Says once, for a debugger or DebugView, why Send To stopped listening. Nothing is shown to a
/// person: Send To then opens the panel with nothing in it.
fn report(call: &str, code: u32) {
    let text: Vec<u16> = format!("Osprey: Send To stopped listening: {call} failed with {code:#x}\n")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: a NUL-terminated string that outlives the call.
    unsafe { OutputDebugStringW(PCWSTR(text.as_ptr())) };
}

/// Everything the client writes before it closes, or None past `sendto::LIMIT`.
fn read_message(pipe: HANDLE) -> Option<Vec<u8>> {
    let mut message = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let mut read = 0u32;
        // SAFETY: a connected pipe and a buffer of `chunk.len()` bytes.
        let result = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut read), None) };
        message.extend_from_slice(&chunk[..read as usize]);
        if message.len() > sendto::LIMIT {
            return None;
        }
        match result {
            Ok(()) if read == 0 => return Some(message),
            Ok(()) => {}
            Err(err) if err.code() == ERROR_BROKEN_PIPE.to_hresult() => return Some(message),
            Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => {}
            Err(_) => return None,
        }
    }
}

/// Hands `paths` to the instance whose flyout is `flyout`. False when it could not, as when
/// that instance is not listening yet.
pub fn hand_over(flyout: HWND, paths: &[OsString]) -> bool {
    let units: Vec<Vec<u16>> = paths.iter().map(|path| path.encode_wide().collect()).collect();
    let (Some(message), Some((name, _))) = (sendto::encode(&units), name_and_sid()) else {
        return false;
    };
    let mut owner = 0u32;
    // SAFETY: a window handle and a valid out pointer.
    unsafe { GetWindowThreadProcessId(flyout, Some(&mut owner)) };
    if owner == 0 {
        return false;
    }
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        // SAFETY: a NUL-terminated name. Identification level: the server learns who wrote,
        // and can do nothing as this user. Reading attributes lets the server's pid be asked.
        let pipe = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_WRITE.0 | FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        };
        match pipe {
            Ok(pipe) => {
                let done = write_to(pipe, owner, &message);
                // SAFETY: the handle opened above, closed once.
                let _ = unsafe { CloseHandle(pipe) };
                return done;
            }
            Err(err) if err.code() == ERROR_PIPE_BUSY.to_hresult() => {
                // Busy with another launch: wait for it, bounded.
                // SAFETY: a NUL-terminated name.
                let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), WAIT_MS) };
            }
            // Not listening yet, or between two clients. This process only hands over and
            // exits, so a short pause here costs nothing.
            Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => std::thread::sleep(PAUSE),
            Err(_) => return false,
        }
    }
    false
}

fn write_to(pipe: HANDLE, owner: u32, message: &[u8]) -> bool {
    let mut server = 0u32;
    // SAFETY: a pipe handle this process opened.
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut server) }.is_err() || server != owner {
        return false;
    }
    // A launch a person started may take the foreground, and hands that right on, so the
    // flyout can take the focus.
    // SAFETY: a process id.
    let _ = unsafe { AllowSetForegroundWindow(server) };
    let mut written = 0u32;
    // SAFETY: a connected pipe and the message's bytes.
    let wrote = unsafe { WriteFile(pipe, Some(message), Some(&mut written), None) }.is_ok()
        && written as usize == message.len();
    // SAFETY: as above; waits until the server read it all.
    wrote && unsafe { FlushFileBuffers(pipe) }.is_ok()
}
