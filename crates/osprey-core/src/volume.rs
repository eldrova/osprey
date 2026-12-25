//! The few OS calls the receiver needs that std does not offer.
//!
//! They are declared by hand so the core adds neither `libc` nor the `windows` crate.

use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};

/// True for a symlink or, on Windows, a junction or other name-surrogate reparse point.
///
/// std reports those as symlinks. Other reparse points stay false on purpose: a OneDrive
/// placeholder folder is one, and it is an ordinary folder for this purpose.
pub(crate) fn is_link(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(target_os = "macos")]
mod os {
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::raw::{c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// `struct statvfs` from `<sys/statvfs.h>`. `unsigned long` is 64 bits on every macOS
    /// target, and `fsblkcnt_t` and `fsfilcnt_t` are 32 bits on Darwin.
    #[repr(C)]
    #[allow(dead_code, reason = "the layout needs every field, and only two are read")]
    struct StatVfs {
        f_bsize: u64,
        f_frsize: u64,
        f_blocks: u32,
        f_bfree: u32,
        f_bavail: u32,
        f_files: u32,
        f_ffree: u32,
        f_favail: u32,
        f_fsid: u64,
        f_flag: u64,
        f_namemax: u64,
    }

    unsafe extern "C" {
        fn getuid() -> u32;
        fn statvfs(path: *const c_char, buf: *mut StatVfs) -> c_int;
        fn setxattr(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: usize,
            position: u32,
            options: c_int,
        ) -> c_int;
    }

    /// `XATTR_NOFOLLOW` from `<sys/xattr.h>`.
    const XATTR_NOFOLLOW: c_int = 1;
    /// Downloaded, and not yet approved by a person. These are the flags the system's own
    /// `NSURLQuarantinePropertiesKey` writes. Bit 0x40 means approved, and must stay clear.
    const QUARANTINE_FLAGS: u16 = 0x0081;

    /// The agent field is the product's name, which Gatekeeper shows as the one that downloaded
    /// the file.
    pub(super) fn quarantine_value(unix_seconds: u64) -> String {
        format!("{QUARANTINE_FLAGS:04x};{unix_seconds:08x};Osprey;")
    }

    pub(super) fn mark_received(path: &Path) -> io::Result<()> {
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let value = quarantine_value(seconds);
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `path` and the name are NUL-terminated, `value` is readable for its length,
        // and all three outlive the call, which keeps none of them.
        let result = unsafe {
            setxattr(
                path.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                XATTR_NOFOLLOW,
            )
        };
        if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    pub(super) fn free_bytes(path: &Path) -> io::Result<u64> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mut stats = MaybeUninit::<StatVfs>::uninit();
        // SAFETY: `path` is a NUL-terminated string that outlives the call, and `stats`
        // has the layout of `struct statvfs`, which the call fills in when it returns 0.
        let stats = unsafe {
            if statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            stats.assume_init()
        };
        Ok(u64::from(stats.f_bavail).saturating_mul(stats.f_frsize))
    }

    /// The leading dot in the temp folder's name already hides it.
    pub(super) fn hide_folder(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn owned_by_me(_path: &Path, metadata: &std::fs::Metadata) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `getuid` takes nothing and always succeeds.
        Ok(metadata.uid() == unsafe { getuid() })
    }

    /// A shared folder such as `/Users/Shared` is sticky, so another account cannot rename
    /// what this one creates there.
    pub(super) fn create_private_folder(path: &Path) -> io::Result<()> {
        std::fs::create_dir(path)
    }

    /// macOS has no path length limit of this kind.
    pub(super) fn receive_root(root: std::path::PathBuf) -> std::path::PathBuf {
        root
    }

    pub(super) fn open_folder_for_times(path: &Path) -> io::Result<File> {
        File::open(path)
    }
}

#[cfg(windows)]
mod os {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::raw::c_void;
    use std::path::{Path, PathBuf};
    use std::ptr;

    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    const TOKEN_QUERY: u32 = 0x0008;
    /// `TOKEN_INFORMATION_CLASS::TokenUser`.
    const TOKEN_USER: i32 = 1;
    const SDDL_REVISION_1: u32 = 1;

    type Handle = *mut c_void;

    /// `SECURITY_ATTRIBUTES` from `<minwinbase.h>`.
    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut c_void,
        inherit_handle: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
        fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
        fn CreateDirectoryW(path: *const u16, attributes: *const SecurityAttributes) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
        fn GetTokenInformation(
            token: Handle,
            class: i32,
            information: *mut c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, text: *mut *mut u16) -> i32;
        fn GetNamedSecurityInfoW(
            name: *const u16,
            object_type: i32,
            information: u32,
            owner: *mut *mut c_void,
            group: *mut *mut c_void,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            descriptor: *mut *mut c_void,
        ) -> u32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    /// Memory the system allocated with `LocalAlloc`, freed on drop.
    struct Local(*mut c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the pointer came from a call that allocates with `LocalAlloc`, and
                // nothing uses it after this.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    /// The current user's SID, as `S-1-5-21-...`.
    pub(super) fn current_user_sid() -> io::Result<String> {
        let mut token: Handle = ptr::null_mut();
        // SAFETY: the pseudo handle needs no closing, and `token` is writable.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = user_sid_of(token);
        // SAFETY: `token` is a handle this function opened, closed once.
        unsafe { CloseHandle(token) };
        result
    }

    fn user_sid_of(token: Handle) -> io::Result<String> {
        let mut needed = 0u32;
        // SAFETY: a null buffer of length 0 only asks for the size, written to `needed`.
        unsafe { GetTokenInformation(token, TOKEN_USER, ptr::null_mut(), 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        // `u64`s, so the buffer is aligned for the pointer `TOKEN_USER` starts with.
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        let length = (buffer.len() * 8) as u32;
        // SAFETY: `buffer` is writable for `length` bytes.
        let ok = unsafe {
            GetTokenInformation(token, TOKEN_USER, buffer.as_mut_ptr().cast(), length, &mut needed)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // `TOKEN_USER` is a `SID_AND_ATTRIBUTES`, whose first field is the SID's pointer,
        // into `buffer`, which outlives its use here.
        sid_text(buffer[0] as usize as *mut c_void)
    }

    /// `sid` as `S-1-5-21-...`. It must point at a valid SID.
    fn sid_text(sid: *mut c_void) -> io::Result<String> {
        let mut text: *mut u16 = ptr::null_mut();
        // SAFETY: `sid` points at a valid SID, and `text` is writable.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = Local(text.cast());
        // SAFETY: the call returned a NUL-terminated string, alive until `text` drops.
        let units = unsafe {
            let start = text.0 as *const u16;
            let mut length = 0;
            while *start.add(length) != 0 {
                length += 1;
            }
            std::slice::from_raw_parts(start, length)
        };
        Ok(String::from_utf16_lossy(units))
    }

    /// The temp folder's access list: this user, SYSTEM and the administrators, as a user's
    /// own profile folders have, and nothing inherited from the receive folder. A shared one
    /// such as `C:\Users\Public\Downloads` lets every interactive user change what is in it,
    /// and without this another account could rename a fresh temp folder and put a junction
    /// in its place. `P` blocks inheritance, and `OICI` passes the list to what is made inside.
    pub(super) fn private_folder_sddl(user_sid: &str) -> String {
        format!("D:P(A;OICI;FA;;;{user_sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
    }

    /// Creates the folder with its access list in the same call, so it is never open to
    /// another account, not even for a moment.
    pub(super) fn create_private_folder(path: &Path) -> io::Result<()> {
        let sddl = private_folder_sddl(&current_user_sid()?);
        let sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut descriptor: *mut c_void = ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated and outlives the call, `descriptor` is writable,
        // and the size may be null.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let descriptor = Local(descriptor);
        let attributes = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor: descriptor.0,
            inherit_handle: 0,
        };
        let path = wide(path);
        // SAFETY: `path` is NUL-terminated, and `attributes` and the descriptor it points at
        // outlive the call.
        let ok = unsafe { CreateDirectoryW(path.as_ptr(), &attributes) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// `SE_FILE_OBJECT` and `OWNER_SECURITY_INFORMATION` from `<accctrl.h>` and `<winnt.h>`.
    const SE_FILE_OBJECT: i32 = 1;
    const OWNER_SECURITY_INFORMATION: u32 = 1;

    /// True when the current user owns `path`, which the caller found to be no link.
    pub(super) fn owned_by_me(path: &Path, _metadata: &std::fs::Metadata) -> io::Result<bool> {
        let name = wide(path);
        let mut owner: *mut c_void = ptr::null_mut();
        let mut descriptor: *mut c_void = ptr::null_mut();
        // SAFETY: `name` is NUL-terminated and outlives the call; `owner` and `descriptor` are
        // writable, and the parts not asked for may be null.
        let error = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        // `owner` points into the descriptor, which this keeps until the SID is read.
        let descriptor = Local(descriptor);
        // A descriptor may have no owner, and then the pointer is null.
        if owner.is_null() {
            return Ok(false);
        }
        let owner = sid_text(owner);
        drop(descriptor);
        Ok(owner? == current_user_sid()?)
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub(super) fn free_bytes(path: &Path) -> io::Result<u64> {
        // A share's folder needs a trailing backslash here, and a local one takes it too.
        let mut path = wide(path);
        path.pop();
        if path.last() != Some(&u16::from(b'\\')) {
            path.push(u16::from(b'\\'));
        }
        path.push(0);
        let mut free = 0u64;
        // SAFETY: `path` is NUL-terminated and outlives the call, `free` is writable, and
        // the API allows null for the two totals.
        let ok = unsafe {
            GetDiskFreeSpaceExW(path.as_ptr(), &mut free, ptr::null_mut(), ptr::null_mut())
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(free) }
    }

    pub(super) fn hide_folder(path: &Path) -> io::Result<()> {
        let path = wide(path);
        // SAFETY: `path` is NUL-terminated and outlives the call.
        let ok = unsafe { SetFileAttributesW(path.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// FR-21: a `Zone.Identifier` stream with `ZoneId=3`, as a browser writes for a download,
    /// so SmartScreen and Office's Protected View check the file before it runs or opens. A
    /// folder gets none: Windows reads the mark on files only, and each file inside is marked.
    /// A volume with no named streams, such as exFAT or FAT32, refuses the stream, and the
    /// transfer fails, as on macOS.
    pub(super) fn mark_received(path: &Path) -> io::Result<()> {
        mark_received_open(path).map(drop)
    }

    /// The stream comes back open, its mark already written. Closing it is the slow part:
    /// the system checks the file then, about 0.6 ms on the PC, where the open and the write
    /// take under 0.1 ms.
    pub(super) fn mark_received_open(path: &Path) -> io::Result<Option<File>> {
        let metadata = std::fs::symlink_metadata(path)?;
        if metadata.is_dir() {
            return Ok(None);
        }
        let mut stream = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            // On a link, the stream would go to the link itself, never to what it points at.
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(super::zone_stream(path.as_os_str()))?;
        std::io::Write::write_all(&mut stream, super::ZONE_IDENTIFIER.as_bytes())?;
        Ok(Some(stream))
    }

    /// The receive folder in its long form, `\\?\C:\...`, so a deep tree from a Mac does not
    /// fail at 260 characters. Every path under it is built with `push`, which keeps the
    /// backslashes the long form needs. A folder whose name is not Unicode stays as it is.
    pub(super) fn receive_root(root: PathBuf) -> PathBuf {
        match root.to_str().and_then(super::extended_length) {
            Some(long) => PathBuf::from(long),
            None => root,
        }
    }

    /// A folder handle needs backup semantics, and setting a time needs write-attributes.
    pub(super) fn open_folder_for_times(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod os {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    pub(super) fn free_bytes(_path: &Path) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn hide_folder(_path: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn create_private_folder(path: &Path) -> io::Result<()> {
        std::fs::create_dir(path)
    }

    pub(super) fn mark_received(_path: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn owned_by_me(_path: &Path, _metadata: &std::fs::Metadata) -> io::Result<bool> {
        Ok(false)
    }

    pub(super) fn receive_root(root: std::path::PathBuf) -> std::path::PathBuf {
        root
    }

    pub(super) fn open_folder_for_times(path: &Path) -> io::Result<File> {
        File::open(path)
    }
}

/// What a `Zone.Identifier` stream holds for a file from another machine: zone 3, the
/// internet zone, as browsers write for a download. Zone 3 makes SmartScreen check a program
/// and Office open a document in Protected View.
#[cfg_attr(not(windows), allow(dead_code, reason = "Windows only, tested everywhere"))]
pub(crate) const ZONE_IDENTIFIER: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// The name of `path`'s `Zone.Identifier` stream, an NTFS alternate data stream.
#[cfg_attr(not(windows), allow(dead_code, reason = "Windows only, tested everywhere"))]
pub(crate) fn zone_stream(path: &OsStr) -> OsString {
    let mut stream = path.to_os_string();
    stream.push(":Zone.Identifier");
    stream
}

/// `path` in Windows' long form, `\\?\C:\...` or `\\?\UNC\server\share\...`, which lifts the
/// 260-character limit. The long form turns off Windows' own clean-up of a path, so this does
/// it first: `/` becomes `\`, and empty, `.` and `..` components go, as Windows itself would
/// take them. None for a path that is already in a device or long form, or not absolute.
#[cfg_attr(not(windows), allow(dead_code, reason = "Windows only, tested everywhere"))]
pub(crate) fn extended_length(path: &str) -> Option<String> {
    let path = path.replace('/', "\\");
    if path.starts_with(r"\\?\") || path.starts_with(r"\\.\") || path.starts_with(r"\??\") {
        return None;
    }
    let (mut long, rest) = if let Some(unc) = path.strip_prefix(r"\\") {
        let mut parts = unc.splitn(3, '\\');
        let (server, share) = (parts.next()?, parts.next()?);
        if server.is_empty() || share.is_empty() {
            return None;
        }
        (format!(r"\\?\UNC\{server}\{share}"), parts.next().unwrap_or(""))
    } else {
        let mut chars = path.chars();
        let drive = chars.next().filter(char::is_ascii_alphabetic)?;
        if chars.next() != Some(':') || chars.next() != Some('\\') {
            return None;
        }
        (format!(r"\\?\{drive}:"), &path[3..])
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    if parts.is_empty() && !long.contains("UNC") {
        long.push('\\');
    }
    for part in parts {
        long.push('\\');
        long.push_str(part);
    }
    Some(long)
}

/// `path` without the long-form prefix, for a person or another program: `\\?\C:\x` becomes
/// `C:\x` and `\\?\UNC\server\share` becomes `\\server\share`.
pub(crate) fn shown_path(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = path.strip_prefix(r"\\?\") {
        local.to_owned()
    } else {
        path.to_owned()
    }
}

/// The receive folder as the receiver uses it: in its long form on Windows.
pub(crate) fn receive_root(root: PathBuf) -> PathBuf {
    os::receive_root(root)
}

/// Bytes the current user can write on the volume that holds `path`.
pub(crate) fn free_bytes(path: &Path) -> io::Result<u64> {
    os::free_bytes(path)
}

/// Creates the receiver's temp folder so that no other account can rename it, replace it or
/// write into it. On Windows it gets an access list of its own, with nothing inherited.
pub(crate) fn create_private_folder(path: &Path) -> io::Result<()> {
    os::create_private_folder(path)
}

/// Hides a folder the temp name alone does not hide.
pub(crate) fn hide_folder(path: &Path) -> io::Result<()> {
    os::hide_folder(path)
}

/// Marks a received file or folder as coming from another machine (FR-21), so the system checks
/// it before anything runs. A link is not followed. A folder needs this as well, because a
/// received `.app` is one, and Gatekeeper judges a bundle by its own mark.
pub(crate) fn mark_received(path: &Path) -> io::Result<()> {
    os::mark_received(path)
}

/// `mark_received`, but the mark may come back as an open handle, on Windows the file's
/// `Zone.Identifier` stream. The mark is written and readable already. Closing the handle is
/// what takes time, so the caller may close it on another thread, and must close it before
/// the file leaves the temp folder.
pub(crate) fn mark_received_open(path: &Path) -> io::Result<Option<File>> {
    #[cfg(windows)]
    return os::mark_received_open(path);
    #[cfg(not(windows))]
    return os::mark_received(path).map(|()| None);
}

/// True where listing a receive folder raises no dialog, so a receive may sweep it. Not on
/// macOS: there, listing `~/Downloads`, `~/Desktop` or `~/Documents` asks the person for
/// access, and on 2026-11-07 the app's exact-path writes into `~/Downloads` raised nothing
/// while a look into the folder did. A dialog inside `Plan::begin` would also hold the session
/// past the sender's limits.
pub(crate) const LISTING_IS_SILENT: bool = cfg!(windows);

/// True when the account this runs as owns `path`. `metadata` is the path's own, read without
/// following a link.
pub(crate) fn owned_by_me(path: &Path, metadata: &Metadata) -> io::Result<bool> {
    os::owned_by_me(path, metadata)
}

/// Opens a folder so its modification time can be set.
pub(crate) fn open_folder_for_times(path: &Path) -> io::Result<File> {
    os::open_folder_for_times(path)
}

/// Disk helpers the receiver's and sender's tests share, so the same tests run on every OS.
#[cfg(test)]
pub(crate) mod test_support {
    use std::fs::Metadata;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    /// A link to a folder: a symlink, or on Windows a junction, which needs neither Developer
    /// Mode nor elevation, and which std and `is_link` see as a link too. `target` need not
    /// exist.
    pub(crate) fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let output = std::process::Command::new("cmd")
                .raw_arg(format!("/c mklink /J \"{}\" \"{}\"", link.display(), target.display()))
                .output()
                .unwrap();
            assert!(output.status.success(), "mklink: {output:?}");
        }
    }

    /// Denies everyone the access `rights` (an `icacls` list such as `RD`) on `path` until
    /// dropped, as clearing a permission bit does on Unix. No elevation is needed, since the
    /// owner may always change the list back.
    #[cfg(windows)]
    pub(crate) struct Denied(PathBuf);

    #[cfg(windows)]
    impl Denied {
        pub(crate) fn new(path: &Path, rights: &str) -> Denied {
            icacls(path, &["/deny", &format!("*S-1-1-0:({rights})")]);
            Denied(path.to_path_buf())
        }
    }

    #[cfg(windows)]
    impl Drop for Denied {
        fn drop(&mut self) {
            // No assert: this also runs while a failed test unwinds.
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/remove:d", "*S-1-1-0"])
                .output();
        }
    }

    #[cfg(windows)]
    fn icacls(path: &Path, args: &[&str]) {
        let output = std::process::Command::new("icacls").arg(path).args(args).output().unwrap();
        assert!(output.status.success(), "icacls: {output:?}");
    }

    /// The access list of `path` as SDDL, such as `D:P(A;OICI;FA;;;SY)`.
    #[cfg(windows)]
    pub(crate) fn dacl_sddl(path: &Path) -> String {
        use std::os::raw::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;

        const SE_FILE_OBJECT: i32 = 1;
        const DACL_SECURITY_INFORMATION: u32 = 4;

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn GetNamedSecurityInfoW(
                name: *const u16,
                kind: i32,
                information: u32,
                owner: *mut *mut c_void,
                group: *mut *mut c_void,
                dacl: *mut *mut c_void,
                sacl: *mut *mut c_void,
                descriptor: *mut *mut c_void,
            ) -> u32;
            fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor: *mut c_void,
                revision: u32,
                information: u32,
                text: *mut *mut u16,
                length: *mut u32,
            ) -> i32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LocalFree(memory: *mut c_void) -> *mut c_void;
        }

        let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let (mut dacl, mut descriptor) = (ptr::null_mut(), ptr::null_mut());
        let mut text = ptr::null_mut();
        let mut length = 0u32;
        // SAFETY: `name` is NUL-terminated, every out pointer is writable or null, and the
        // two allocations are freed once, after the string is copied out.
        unsafe {
            let status = GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            );
            assert_eq!(status, 0, "GetNamedSecurityInfoW");
            let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                &mut length,
            );
            assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
            let mut units = std::slice::from_raw_parts(text as *const u16, length as usize);
            while units.last() == Some(&0) {
                units = &units[..units.len() - 1];
            }
            let sddl = String::from_utf16_lossy(units);
            LocalFree(text.cast());
            LocalFree(descriptor);
            sddl
        }
    }

    /// The current user's SID, from `whoami`, which does not share the core's code.
    #[cfg(windows)]
    pub(crate) fn whoami_sid() -> String {
        let mut whoami = std::process::Command::new("whoami");
        let output = whoami.args(["/user", "/fo", "csv", "/nh"]).output().unwrap();
        assert!(output.status.success(), "whoami: {output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        let sid = text.trim().rsplit(',').next().unwrap().trim_matches('"').to_owned();
        assert!(sid.starts_with("S-1-"), "{text}");
        sid
    }

    /// Grants everyone `rights` (an `icacls` list such as `(OI)(CI)(M)`) on `path`, as
    /// `C:\Users\Public\Downloads` grants its interactive users.
    #[cfg(windows)]
    pub(crate) fn grant_everyone(path: &Path, rights: &str) {
        icacls(path, &["/grant", &format!("*S-1-1-0:{rights}")]);
    }

    /// Where a link made by `link_folder` (or a symlink) points, in the form it was made with.
    pub(crate) fn link_target(link: &Path) -> PathBuf {
        let target = std::fs::read_link(link).unwrap();
        PathBuf::from(super::shown_path(&target.to_string_lossy()))
    }

    /// Whole seconds since 1970, rounded down as `stat` does.
    pub(crate) fn mtime_seconds(metadata: &Metadata) -> i64 {
        let time = metadata.modified().unwrap();
        match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(after) => after.as_secs() as i64,
            Err(before) => {
                let before = before.duration();
                -(before.as_secs() as i64) - i64::from(before.subsec_nanos() > 0)
            }
        }
    }

    /// Where the receiver puts `relative` (`/`-separated) under `root`: under the root's long
    /// form on Windows, where a `/` would be a literal character, so each part is pushed.
    pub(crate) fn landed(root: &Path, relative: &str) -> PathBuf {
        let mut path = super::receive_root(root.to_path_buf());
        path.extend(relative.split('/'));
        path
    }
}

/// The Windows path rules are string logic, so they are checked here on any OS.
#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn a_local_folder_gets_the_long_form() {
        let cases = [
            (r"C:\Users\ayse\Downloads", r"\\?\C:\Users\ayse\Downloads"),
            (r"d:\a\b\", r"\\?\d:\a\b"),
            ("C:/Users/ayse/Downloads", r"\\?\C:\Users\ayse\Downloads"),
            (r"C:\a\.\b\\c\..\d", r"\\?\C:\a\b\d"),
            (r"C:\..\a", r"\\?\C:\a"),
            (r"C:\", r"\\?\C:\"),
        ];
        for (path, long) in cases {
            assert_eq!(extended_length(path).as_deref(), Some(long), "{path}");
        }
    }

    #[test]
    fn a_share_gets_the_unc_long_form() {
        assert_eq!(extended_length(r"\\nas\home\in").as_deref(), Some(r"\\?\UNC\nas\home\in"));
        assert_eq!(extended_length(r"\\nas\home").as_deref(), Some(r"\\?\UNC\nas\home"));
        assert_eq!(extended_length(r"\\nas\home\a\..\..").as_deref(), Some(r"\\?\UNC\nas\home"));
        assert_eq!(extended_length(r"\\nas"), None);
        assert_eq!(extended_length(r"\\\share"), None);
    }

    /// The long form skips Windows' own clean-up, so a path that is already a device path, or
    /// only relative to something, is left alone.
    #[test]
    fn other_paths_are_left_alone() {
        for path in [r"\\?\C:\a", r"\\.\pipe\x", r"\??\C:\a", "relative", r"C:relative", "C:", "",
            "/Users/ayse/Downloads", r"\rooted"]
        {
            assert_eq!(extended_length(path), None, "{path}");
        }
    }

    #[test]
    fn a_shown_path_has_no_prefix() {
        assert_eq!(shown_path(r"\\?\C:\Users\a\b.txt"), r"C:\Users\a\b.txt");
        assert_eq!(shown_path(r"\\?\UNC\nas\home\b.txt"), r"\\nas\home\b.txt");
        assert_eq!(shown_path("/Users/a/b.txt"), "/Users/a/b.txt");
        for path in [r"C:\Users\x\Downloads", r"\\nas\home\in"] {
            assert_eq!(shown_path(&extended_length(path).unwrap()), path);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_private_folder_list_names_this_user_and_blocks_inheritance() {
        let sid = os::current_user_sid().unwrap();
        assert_eq!(sid, test_support::whoami_sid());
        assert_eq!(
            os::private_folder_sddl(&sid),
            format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
        );
    }

    #[test]
    fn the_zone_mark_is_the_internet_zone_in_its_own_stream() {
        assert_eq!(ZONE_IDENTIFIER, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(
            zone_stream(OsStr::new(r"\\?\C:\in\a.exe")),
            OsString::from(r"\\?\C:\in\a.exe:Zone.Identifier")
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;

    use super::*;

    /// A wrong struct layout would give a believable number, so this compares it with `df`.
    #[test]
    fn free_bytes_agrees_with_df() {
        const TOLERANCE: u64 = 4 * 1024 * 1024 * 1024;
        let path = std::env::temp_dir();

        let measured = free_bytes(&path).unwrap();
        let output = Command::new("df").arg("-k").arg(&path).output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        let row = text.lines().nth(1).unwrap();
        let available_kib: u64 = row.split_whitespace().nth(3).unwrap().parse().unwrap();

        let reported = available_kib * 1024;
        assert!(measured.abs_diff(reported) < TOLERANCE, "{measured} against df {reported}");
    }

    #[test]
    fn a_missing_path_is_an_error() {
        let err = free_bytes(Path::new("/no/such/folder/osprey")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_path_with_nul_is_an_error() {
        assert!(free_bytes(Path::new("bad\0path")).is_err());
        assert!(mark_received(Path::new("bad\0path")).is_err());
    }

    #[test]
    fn a_quarantine_value_has_the_fields_of_the_system_and_no_approval() {
        let value = os::quarantine_value(0x6ae9_30b6);
        assert_eq!(value, "0081;6ae930b6;Osprey;");
        let flags = u16::from_str_radix(value.split(';').next().unwrap(), 16).unwrap();
        assert_eq!(flags & 0x40, 0, "0x40 says a person approved the file");
    }

    #[test]
    fn marking_a_missing_path_is_an_error() {
        let err = mark_received(Path::new("/no/such/folder/osprey")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    /// `XATTR_NOFOLLOW`: a mark must land on the link, not on what it points at.
    #[test]
    fn a_mark_does_not_follow_a_link() {
        let base = std::env::temp_dir().join(format!("osprey-volume-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let (target, link) = (base.join("target"), base.join("link"));
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        mark_received(&link).unwrap();
        let on_target = Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(&target)
            .output()
            .unwrap();
        std::fs::remove_dir_all(&base).unwrap();
        assert!(!on_target.status.success(), "the target was marked");
    }
}
