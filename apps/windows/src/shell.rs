//! What the panel's buttons and Send To need from the shell: the file dialog for Choose File,
//! the clipboard for Send Clipboard, and the Send To shortcut. Receiving adds the folder dialog
//! for the receive folder, the clipboard for accepted text, Open Folder and Open, and the Start
//! menu shortcut that carries the app id toasts need. A clipboard picture goes both ways too:
//! read as the registered `PNG` format or a DIB, written as `CF_DIBV5` and `PNG`.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use osprey_ui::clip;
use osprey_ui::send::Picture;

use windows::Win32::Foundation::{E_OUTOFMEMORY, ERROR_CANCELLED, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0,
    PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemAlloc, CoTaskMemFree, IPersistFile, STGM_READ,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DragQueryFileW, FOLDERID_Programs, FOLDERID_SendTo, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, HDROP,
    IFileOpenDialog, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, SIGDN_FILESYSPATH,
    ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HRESULT, Interface, PCWSTR, PWSTR, w};

/// The most paths taken from the clipboard's file list.
const PATH_LIMIT: u32 = 16_384;

/// The Send To entry's file name. Explorer shows the name without `.lnk`, and it is the
/// product's name, which neither language translates.
const SEND_TO_LINK: &str = "Osprey.lnk";

/// What builds before the rename to Osprey called both shortcuts. A Send To entry under it is
/// renamed and a Start menu entry carrying this app's id is removed, so a person sees one of each,
/// under the new name, and a Send To entry they deleted stays deleted.
const OLD_LINK: &str = "Osprey.lnk";

/// Marks that the Send To entry was made once, so one a person deleted stays deleted.
const SEND_TO_MARK: &str = "send-to-made";

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// A NUL-terminated string the shell allocated, copied as a path and freed.
fn take_path(pointer: PWSTR) -> Option<PathBuf> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string from the shell, freed once after the copy.
    unsafe {
        let path = PathBuf::from(OsString::from_wide(pointer.as_wide()));
        CoTaskMemFree(Some(pointer.0.cast_const().cast()));
        Some(path)
    }
}

/// Choose File: the system's file dialog, with several files allowed. Empty when a person
/// cancels. The dialog runs its own message loop, so the caller must hold no borrow across it,
/// and check again afterwards whatever it checked before.
pub fn choose_files(owner: HWND, title: &str) -> Vec<PathBuf> {
    open_dialog(owner, title).unwrap_or_default()
}

/// The receive folder: the system's dialog for one folder. None when a person cancels. As
/// `choose_files`, the dialog runs its own message loop.
pub fn choose_folder(owner: HWND, title: &str) -> Option<PathBuf> {
    open_dialog_with(owner, title, true).ok()?.into_iter().next()
}

fn open_dialog(owner: HWND, title: &str) -> windows::core::Result<Vec<PathBuf>> {
    open_dialog_with(owner, title, false)
}

fn open_dialog_with(owner: HWND, title: &str, folder: bool)
    -> windows::core::Result<Vec<PathBuf>> {
    // SAFETY: a documented class, created on this STA thread.
    let dialog: IFileOpenDialog = unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }?;
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let choice = if folder {
        FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST
    } else {
        FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST
    };
    // SAFETY: COM calls on the dialog this thread made, with a NUL-terminated title.
    unsafe {
        let options = dialog.GetOptions()?;
        dialog.SetOptions(options | choice)?;
        dialog.SetTitle(PCWSTR(title.as_ptr()))?;
    }
    // SAFETY: a modal dialog over a window this thread owns.
    match unsafe { dialog.Show(Some(owner)) } {
        Ok(()) => {}
        // Nothing chosen is no failure.
        Err(err) if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    }
    // SAFETY: the results of a dialog that returned OK.
    let results = unsafe { dialog.GetResults() }?;
    // SAFETY: as above.
    let count = unsafe { results.GetCount() }?;
    let mut paths = Vec::new();
    for index in 0..count {
        // SAFETY: an index below the count.
        let item = unsafe { results.GetItemAt(index) }?;
        // SAFETY: FOS_FORCEFILESYSTEM gives every item a file system path.
        if let Some(path) = take_path(unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }?) {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// What Send Clipboard read.
pub enum Clipboard {
    /// The clipboard's file list, empty when it has none, its text, and its picture, read only
    /// when there is neither.
    Read { files: Vec<PathBuf>, text: Option<String>, image: Option<Picture> },
    /// Another program holds the clipboard open.
    Busy,
}

/// Reads the clipboard's file list and text, on a person's click only.
pub fn read_clipboard(owner: HWND) -> Clipboard {
    // SAFETY: a window this thread owns; closed below on every path.
    if unsafe { OpenClipboard(Some(owner)) }.is_err() {
        return Clipboard::Busy;
    }
    let files = clipboard_files();
    let text = if files.is_empty() { clipboard_text() } else { None };
    let image = if files.is_empty() && text.as_deref().is_none_or(str::is_empty) {
        clipboard_picture()
    } else {
        None
    };
    // SAFETY: the clipboard this thread opened.
    let _ = unsafe { CloseClipboard() };
    Clipboard::Read { files, text, image }
}

/// The format browsers, Office and screenshot tools register for PNG bytes.
fn png_format() -> u32 {
    // SAFETY: a NUL-terminated name. Registering an existing name returns its number.
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// The clipboard's picture: its own PNG when it has one within the core's byte limit, as it
/// keeps alpha and needs no encoding, else a DIB's pixels. The clipboard is open on this thread.
fn clipboard_picture() -> Option<Picture> {
    let png = clipboard_block(png_format())
        .filter(|png| osprey_core::png::check(png).is_ok());
    if let Some(png) = png {
        return Some(Picture::Png(Arc::from(png)));
    }
    // A DIBV5 keeps the alpha a plain DIB may not have.
    [u32::from(CF_DIBV5.0), u32::from(CF_DIB.0)]
        .into_iter()
        .find_map(|format| clipboard_block(format).and_then(|block| clip::from_dib(&block)))
        .map(|pixels| Picture::Pixels(Arc::new(pixels)))
}

/// A copy of the clipboard's global block in `format`, up to the core's image limit and a
/// DIB of the largest picture it takes. The clipboard is open on this thread.
fn clipboard_block(format: u32) -> Option<Vec<u8>> {
    const LIMIT: usize = 4 * clip::MAX_PIXELS as usize + 4096;
    // SAFETY: the clipboard is open on this thread.
    unsafe { IsClipboardFormatAvailable(format) }.ok()?;
    // SAFETY: as above. The clipboard owns the handle.
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    let global = HGLOBAL(handle.0);
    // SAFETY: a global block, read within its size and unlocked once.
    unsafe {
        let size = GlobalSize(global);
        if size == 0 || size > LIMIT {
            return None;
        }
        let pointer = GlobalLock(global).cast::<u8>();
        if pointer.is_null() {
            return None;
        }
        let block = std::slice::from_raw_parts(pointer, size).to_vec();
        let _ = GlobalUnlock(global);
        Some(block)
    }
}

fn clipboard_files() -> Vec<PathBuf> {
    // SAFETY: the clipboard is open on this thread.
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_err() {
        return Vec::new();
    }
    // SAFETY: as above. The clipboard owns the handle.
    let Ok(handle) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else {
        return Vec::new();
    };
    let hdrop = HDROP(handle.0);
    // SAFETY: CF_HDROP data is a DROPFILES block, which DragQueryFileW reads.
    unsafe {
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        if count > PATH_LIMIT {
            return Vec::new();
        }
        let mut paths = Vec::new();
        for index in 0..count {
            let length = DragQueryFileW(hdrop, index, None);
            if length == 0 {
                continue;
            }
            let mut buffer = vec![0u16; length as usize + 1];
            let copied = DragQueryFileW(hdrop, index, Some(&mut buffer)) as usize;
            buffer.truncate(copied);
            paths.push(PathBuf::from(OsString::from_wide(&buffer)));
        }
        paths
    }
}

fn clipboard_text() -> Option<String> {
    // SAFETY: the clipboard is open on this thread.
    unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)) }.ok()?;
    // SAFETY: as above. The clipboard owns the handle.
    let handle = unsafe { GetClipboardData(u32::from(CF_UNICODETEXT.0)) }.ok()?;
    let global = HGLOBAL(handle.0);
    // SAFETY: CF_UNICODETEXT is a global block of UTF-16 units, read within its size and
    // unlocked once.
    unsafe {
        let units = GlobalSize(global) / 2;
        let pointer = GlobalLock(global).cast::<u16>();
        if pointer.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(pointer, units);
        let end = all.iter().position(|unit| *unit == 0).unwrap_or(units);
        let text = String::from_utf16_lossy(&all[..end]);
        let _ = GlobalUnlock(global);
        Some(text)
    }
}

/// Puts Osprey in the Send To menu once: a shortcut to this program with `--send`. One a person
/// deleted is not made again, and one already there is left alone. One under the old name takes
/// the new one.
pub fn ensure_send_to(data_dir: &Path) {
    let Some(folder) = send_to_folder() else {
        return;
    };
    let link = folder.join(SEND_TO_LINK);
    let old = folder.join(OLD_LINK);
    if old.exists() && !link.exists() {
        let _ = std::fs::rename(&old, &link);
    }
    let mark = data_dir.join(SEND_TO_MARK);
    if mark.exists() {
        return;
    }
    if link.exists() || make_link(&link).is_ok() {
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::write(&mark, b"");
    }
}

fn send_to_folder() -> Option<PathBuf> {
    // SAFETY: a documented folder id, default flags and the current user.
    let path = unsafe { SHGetKnownFolderPath(&FOLDERID_SendTo, KF_FLAG_DEFAULT, None) }.ok()?;
    take_path(path)
}

fn make_link(link: &Path) -> windows::core::Result<()> {
    let exe = std::env::current_exe().map_err(|_| windows::core::Error::empty())?;
    let exe_wide = wide(exe.as_os_str());
    let arguments: Vec<u16> = "--send".encode_utf16().chain(std::iter::once(0)).collect();
    let link_wide = wide(link.as_os_str());
    // SAFETY: a documented class, created on this STA thread, with NUL-terminated strings.
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shortcut.SetPath(PCWSTR(exe_wide.as_ptr()))?;
        shortcut.SetArguments(PCWSTR(arguments.as_ptr()))?;
        let file: IPersistFile = shortcut.cast()?;
        file.Save(PCWSTR(link_wide.as_ptr()), true)
    }
}

/// Puts accepted text on the clipboard, owned by the flyout. False when another program holds
/// the clipboard or memory runs out, so the result does not claim it was copied.
pub fn write_clipboard(owner: HWND, text: &str) -> bool {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a window this thread owns; closed below on every path.
    if unsafe { OpenClipboard(Some(owner)) }.is_err() {
        return false;
    }
    let written = put_text(&units);
    // SAFETY: the clipboard this thread opened.
    let _ = unsafe { CloseClipboard() };
    written
}

fn put_text(units: &[u16]) -> bool {
    // SAFETY: the clipboard is open on this thread.
    if unsafe { EmptyClipboard() }.is_err() {
        return false;
    }
    // SAFETY: plain UTF-16 units viewed as their bytes.
    let bytes = unsafe { std::slice::from_raw_parts(units.as_ptr().cast::<u8>(), size_of_val(units)) };
    put_block(u32::from(CF_UNICODETEXT.0), bytes)
}

/// Puts a received picture on the clipboard, as `CF_DIBV5` for every program and `PNG` for
/// those that keep alpha best from it, after one `EmptyClipboard`. True when the DIB got there.
/// Any thread may call this; the flyout owns what it writes.
pub fn write_picture(owner: HWND, dibv5: &[u8], png: &[u8]) -> bool {
    // SAFETY: a window of this process; closed below on every path.
    if unsafe { OpenClipboard(Some(owner)) }.is_err() {
        return false;
    }
    // SAFETY: the clipboard is open on this thread.
    let written = unsafe { EmptyClipboard() }.is_ok() && put_block(u32::from(CF_DIBV5.0), dibv5);
    if written {
        put_block(png_format(), png);
    }
    // SAFETY: the clipboard this thread opened.
    let _ = unsafe { CloseClipboard() };
    written
}

/// Copies `bytes` into a global block and hands it to the open clipboard as `format`.
fn put_block(format: u32, bytes: &[u8]) -> bool {
    // SAFETY: the clipboard is open on this thread. The block is filled within its size, and
    // after SetClipboardData succeeds the clipboard owns it; before that it is freed here.
    unsafe {
        let Ok(global) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
            return false;
        };
        let pointer = GlobalLock(global).cast::<u8>();
        if pointer.is_null() {
            let _ = GlobalFree(Some(global));
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
        let _ = GlobalUnlock(global);
        if SetClipboardData(format, Some(HANDLE(global.0))).is_err() {
            let _ = GlobalFree(Some(global));
            return false;
        }
        true
    }
}

/// Opens a folder in Explorer, or a link in the default browser. Only a person's press calls
/// this, and a link has passed `osprey_ui::receive::ReceivedLink`, so it is http or https.
pub fn open(target: &std::ffi::OsStr) -> bool {
    let target = wide(target);
    // SAFETY: a NUL-terminated string and documented constants. A result above 32 is success.
    let result = unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(target.as_ptr()), None, None, SW_SHOWNORMAL)
    };
    result.0 as usize > 32
}

/// The Start menu entry, `Osprey.lnk` in the user's Programs folder: a shortcut to this program
/// that carries `APP_ID`, which Windows needs before an app that is not packaged may show a
/// toast, and whose name toasts show as the app's. It is also how a person starts Osprey again,
/// which opens the running instance's panel. Made again on each start when it is missing or
/// points elsewhere, because toasts stop without it. The name is the product's, which neither
/// language translates. An entry under the old name that carries this app's id is removed.
pub fn ensure_start_menu(app_id: &str) {
    // SAFETY: a documented folder id, default flags and the current user.
    let Some(folder) = (unsafe { SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None) })
        .ok()
        .and_then(take_path)
    else {
        return;
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = folder.join(OLD_LINK);
    if link_target(&old).is_some_and(|(_, id)| id == app_id) {
        let _ = std::fs::remove_file(&old);
    }
    let link = folder.join(START_MENU_LINK);
    if link_target(&link).is_some_and(|(target, id)| target == exe && id == app_id) {
        return;
    }
    let _ = make_start_link(&link, &exe, app_id);
}

/// The Start menu entry's file name.
const START_MENU_LINK: &str = "Osprey.lnk";

/// Where a shortcut points and the app id it carries.
fn link_target(link: &Path) -> Option<(PathBuf, String)> {
    if !link.exists() {
        return None;
    }
    let link_wide = wide(link.as_os_str());
    // SAFETY: a documented class, created on this STA thread; the buffer is as long as the
    // call is told, and the PROPVARIANT is cleared after it is read.
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = shortcut.cast().ok()?;
        file.Load(PCWSTR(link_wide.as_ptr()), STGM_READ).ok()?;
        let mut buffer = [0u16; 1024];
        shortcut.GetPath(&mut buffer, std::ptr::null_mut(), 0).ok()?;
        let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
        let target = PathBuf::from(OsString::from_wide(&buffer[..end]));
        let store: IPropertyStore = shortcut.cast().ok()?;
        let mut value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let inner = &value.Anonymous.Anonymous;
        let id = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
            inner.Anonymous.pwszVal.to_string().unwrap_or_default()
        } else {
            String::new()
        };
        let _ = windows::Win32::System::Com::StructuredStorage::PropVariantClear(&mut value);
        Some((target, id))
    }
}

fn make_start_link(link: &Path, exe: &Path, app_id: &str) -> windows::core::Result<()> {
    let exe_wide = wide(exe.as_os_str());
    let link_wide = wide(link.as_os_str());
    // The store copies the value. The value frees its own copy of the id when it drops.
    let value = string_value(app_id)?;
    // SAFETY: a documented class, created on this STA thread, with NUL-terminated strings.
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shortcut.SetPath(PCWSTR(exe_wide.as_ptr()))?;
        let store: IPropertyStore = shortcut.cast()?;
        store.SetValue(&PKEY_AppUserModel_ID, &value)?;
        store.Commit()?;
        let file: IPersistFile = shortcut.cast()?;
        file.Save(PCWSTR(link_wide.as_ptr()), true)
    }
}

/// A `VT_LPWSTR` value that owns a copy of `text` in COM memory. `windows` gives `PROPVARIANT` a
/// `Drop` that calls `PropVariantClear`, which frees the string with `CoTaskMemFree`, so the
/// string must never be Rust's: a value pointing at a `Vec` frees it once there and once more
/// when the `Vec` drops, and the process ends with STATUS_HEAP_CORRUPTION.
fn string_value(text: &str) -> windows::core::Result<PROPVARIANT> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a fresh block as large as the units, filled within it, and from then on owned by
    // the value, whose `Drop` frees it with `CoTaskMemFree`.
    unsafe {
        let copy = CoTaskMemAlloc(std::mem::size_of_val(units.as_slice())).cast::<u16>();
        if copy.is_null() {
            return Err(windows::core::Error::from_hresult(E_OUTOFMEMORY));
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), copy, units.len());
        Ok(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { pwszVal: PWSTR(copy) },
                }),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::System::Memory::{GetProcessHeaps, HEAP_FLAGS, HeapValidate};

    /// Walks every heap of the process. The error names the first one Windows finds damaged.
    fn heaps_whole() -> Result<(), usize> {
        let mut heaps = [HANDLE::default(); 64];
        // SAFETY: a buffer of the length passed.
        let count = unsafe { GetProcessHeaps(&mut heaps) } as usize;
        for (index, heap) in heaps.iter().take(count.min(heaps.len())).enumerate() {
            // SAFETY: a heap handle the process listed, validated whole.
            if !unsafe { HeapValidate(*heap, HEAP_FLAGS(0), None) }.as_bool() {
                return Err(index);
            }
        }
        Ok(())
    }

    /// The value owns its string, so dropping it, which clears it, frees only COM memory.
    #[test]
    fn string_value_frees_only_its_own_copy() {
        for _ in 0..1000 {
            let value = string_value("com.eldrova.osprey").expect("value");
            // SAFETY: a VT_LPWSTR value holds a NUL-terminated string.
            let text = unsafe {
                let inner = &value.Anonymous.Anonymous;
                assert_eq!(inner.vt, VT_LPWSTR);
                inner.Anonymous.pwszVal.to_string().expect("UTF-16")
            };
            assert_eq!(text, "com.eldrova.osprey");
        }
        assert_eq!(heaps_whole(), Ok(()));
    }

    /// Writes the Start menu shortcut into a temp folder again and again, and checks the heaps
    /// after each write and read. `OSPREY_ROUNDS` sets the count. A double free ends the process
    /// with STATUS_HEAP_CORRUPTION, so read the exit code, not only the test's output.
    #[test]
    #[ignore = "writes shortcuts through the shell into a temp folder; run on Windows"]
    fn start_link_keeps_the_heap_whole() {
        // SAFETY: once on this test's thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok().expect("COM");
        let folder = std::env::temp_dir().join(format!("osprey-start-link-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("folder");
        let exe = std::env::current_exe().expect("exe");
        let app_id = "com.eldrova.osprey.test";
        let rounds: usize = std::env::var("OSPREY_ROUNDS").ok().and_then(|n| n.parse().ok())
            .unwrap_or(50);
        assert_eq!(heaps_whole(), Ok(()), "before the first round");
        for round in 0..rounds {
            let link = folder.join(START_MENU_LINK);
            make_start_link(&link, &exe, app_id).expect("written");
            assert_eq!(heaps_whole(), Ok(()), "after writing, round {round}");
            assert_eq!(link_target(&link), Some((exe.clone(), app_id.to_owned())));
            assert_eq!(heaps_whole(), Ok(()), "after reading, round {round}");
            std::fs::remove_file(&link).expect("removed");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }
}
