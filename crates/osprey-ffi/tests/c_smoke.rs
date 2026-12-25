//! Compiles `smoke.c` against `include/osprey.h` and the static library, then runs it. This is the
//! same route the Swift app takes, so it also proves the header and the library agree at link
//! time. macOS only: the link flags are this platform's, and this Mac cannot run Windows code.
#![cfg(target_os = "macos")]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// `smoke.c` stops itself earlier, through `alarm`.
const RUN_LIMIT: Duration = Duration::from_secs(90);

/// From `cargo rustc -p osprey-ffi --lib --crate-type staticlib -- --print native-static-libs`,
/// without `-lSystem`, which `cc` adds by itself.
const LINK_FLAGS: [&str; 3] = ["-lc", "-lm", "-liconv"];

/// `cargo test` builds the crate as an rlib alone, so it leaves `libosprey_ffi.a` missing or stale.
/// This asks for the real thing, in the folder two levels above the test binary.
fn static_library(workspace: &Path) -> PathBuf {
    let built = Command::new(env!("CARGO"))
        .args(["build", "-p", "osprey-ffi", "--lib"])
        .current_dir(workspace)
        .output()
        .expect("cargo runs");
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let exe = env::current_exe().expect("test path");
    let profile = exe.parent().and_then(Path::parent).expect("target folder");
    let library = profile.join("libosprey_ffi.a");
    assert!(library.is_file(), "{} is missing", library.display());
    library
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_c_program_sends_a_file_over_loopback() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = crate_dir.join("../..");
    let workspace = workspace.as_path();
    let scratch = Scratch(env::temp_dir().join(format!("osprey-ffi-smoke-{}", std::process::id())));
    let _ = fs::remove_dir_all(&scratch.0);
    let work = scratch.0.join("work");
    fs::create_dir_all(&work).expect("scratch");
    let program = scratch.0.join("smoke");

    let compiled = Command::new("cc")
        .args(["-std=c11", "-D_POSIX_C_SOURCE=200809L", "-D_DARWIN_C_SOURCE", "-Wall", "-Wextra"])
        .args(["-Wpedantic", "-Werror", "-I"])
        .arg(crate_dir.join("include"))
        .arg(crate_dir.join("tests/smoke.c"))
        .arg(static_library(workspace))
        .args(LINK_FLAGS)
        .arg("-o")
        .arg(&program)
        .output()
        .expect("cc runs");
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));

    let output = scratch.0.join("output");
    let stdout = fs::File::create(&output).expect("output");
    let stderr = stdout.try_clone().expect("output");
    let mut child = Command::new(&program)
        .arg(&work)
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("smoke starts");

    let deadline = Instant::now() + RUN_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let text = fs::read_to_string(&output).expect("output");
    assert!(status.is_some_and(|status| status.success()), "{status:?}\n{text}");
    assert!(text.contains("smoke: file sent and compared"), "{text}");
    assert!(text.ends_with("smoke: ok\n"), "{text}");
}
