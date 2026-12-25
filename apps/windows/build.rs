//! Puts the app icon and version information into the Windows exe, as resources.
//!
//! The icon is what Explorer, the taskbar, the Start menu entry, toasts and the firewall prompt
//! show, and `FileDescription` is the name Task Manager, Startup apps and the UAC prompt show, so
//! both say Osprey while the file keeps its name, `osprey-windows.exe`. `zig rc`, already the
//! toolchain's C compiler on both machines (docs/windows-build.md), compiles the script to a COFF
//! object, so no crate is added. Other targets build nothing here, because `cargo test
//! --workspace` builds this crate on the Mac too.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// The product name, as `osprey_ui::PRODUCT` spells it.
const PRODUCT: &str = "Osprey";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/osprey.ico");
    println!("cargo:rerun-if-env-changed=OSPREY_ZIG");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets it"));
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("cargo sets it");
    let version = env::var("CARGO_PKG_VERSION").expect("cargo sets it");
    let numbers: Vec<u16> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    let [major, minor, patch] = [0, 1, 2].map(|index| numbers.get(index).copied().unwrap_or(0));
    // The resource compiler reads backslashes in a string as escapes, so the path uses slashes.
    let icon = manifest.join("assets").join("osprey.ico").display().to_string().replace('\\', "/");

    let script = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3F
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "{PRODUCT}"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "osprey-windows"
            VALUE "OriginalFilename", "osprey-windows.exe"
            VALUE "ProductName", "{PRODUCT}"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );
    let rc = out.join("osprey.rc");
    let object = out.join("osprey-resources.o");
    fs::write(&rc, script).expect("write the resource script");

    // On the PC `zig` is not on PATH and OSPREY_ZIG names it; on the Mac it is on PATH.
    let zig = env::var_os("OSPREY_ZIG").unwrap_or_else(|| "zig".into());
    let status = Command::new(&zig)
        .args(["rc", "/:output-format", "coff", "/:target", &arch, "/fo"])
        .arg(&object)
        .arg("--")
        .arg(&rc)
        .status()
        .unwrap_or_else(|error| {
            panic!("could not run `{} rc` for the exe's icon: {error}; set OSPREY_ZIG", zig.display())
        });
    assert!(status.success(), "`zig rc` failed on {}", rc.display());
    println!("cargo:rustc-link-arg-bins={}", object.display());
}
