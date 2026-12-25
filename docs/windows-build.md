# Building the Windows app

The Windows app can be cross-built from a Mac, or built natively on a Windows PC. Both use zig as the C compiler for `ring`.

## Result

`scripts/check-windows.sh` type-checks and links the workspace for `x86_64-pc-windows-gnu` from an Apple Silicon Mac. It runs:

1. `cargo clippy --target x86_64-pc-windows-gnu -- -D warnings` for every workspace member (`osprey-core` and `osprey-windows`). This compiles `ring` for the target with zig's C compiler.
2. `cargo zigbuild --target x86_64-pc-windows-gnu -p osprey-windows`, which links `target/x86_64-pc-windows-gnu/debug/osprey-windows.exe` (PE32+, x86-64).

Passing this means the code compiles and links for Windows. It does not mean the program runs on Windows. Behaviour on a Windows PC is still unverified.

## Tools

| Tool | Version known to work | Where it comes from |
|---|---|---|
| Host | macOS on Apple Silicon (aarch64) | |
| rustup, stable toolchain, clippy | rustc and cargo 1.99.1, clippy 0.1.99 | rustup.rs, into `~/.cargo` and `~/.rustup`. |
| Rust target `x86_64-pc-windows-gnu` | listed by `rustup target list --installed` | `rustup target add x86_64-pc-windows-gnu` |
| zig | 0.17.0 (aarch64-macos build) | The ziglang.org archive, unpacked for example to `~/.local/share/zig-aarch64-macos-0.17.0` and linked as `~/.local/bin/zig`. |
| cargo-zigbuild | 0.24.0 | `cargo install cargo-zigbuild` (crates.io), into `~/.cargo/bin`. |
| Crates compiled for the target | ring 0.17.14, rustls 0.23.46, rcgen 0.14.10 | Cargo.lock, from crates.io |

zig bundles mingw-w64 headers and libraries, so no Microsoft SDK or Visual Studio is needed.

## How the script works

- `cc-rs` (used by `ring`'s build script) runs the C compiler as `CC <args> --target=x86_64-pc-windows-gnu`. zig rejects that spelling, so `scripts/check-windows.sh` writes a small wrapper to `target/windows-tools/zig-cc`. The wrapper drops `--target=` and runs `zig cc -target x86_64-windows-gnu`.
- `CC_x86_64_pc_windows_gnu` points at that wrapper. `AR_x86_64_pc_windows_gnu` is `zig ar`.
- The script puts `~/.cargo/bin` and `~/.local/bin` on `PATH` itself, so it runs from any shell.

## Checks run on 2026-11-01

- A fresh run of the script, after `cargo clean --target x86_64-pc-windows-gnu -p ring`: `Compiling ring v0.17.14`, then clippy passes for `osprey-core` and `osprey-windows`, then the `.exe` links. Exit 0.
- The `ring` objects in `target/x86_64-pc-windows-gnu/debug/build/ring-*/out/` are `Intel amd64 COFF object file`, so they are Windows objects.
- Without the wrapper, plain `zig` fails on `ring`'s `curve25519.c`, so the check does fail when the C build fails.
- `cargo clippy --workspace -- -D warnings` on this Mac: exit 0.

## Packaging

`scripts/package-windows.sh` builds the release exe with the same compiler setup (`scripts/windows-toolchain.sh`, which `scripts/check-windows.sh` sources too) and checks that it stands alone:

- `/usr/bin/objdump -p` shows a PE32+ image for the Windows GUI subsystem (2), and `file` says x86-64.
- Every DLL in its import table is on a list of DLLs that ship with Windows 10 and 11, or an `api-ms-win-*` API set. A mingw runtime such as `libgcc_s_seh-1.dll` or `libwinpthread-1.dll` would fail the script, since it would have to travel next to the exe. Rust's windows-gnu target links its runtime statically, and zig's mingw uses the system's UCRT through the API sets, so nothing else is needed.
- The size is under the 5,000,000-byte target.

It copies the exe to `dist/windows/osprey-windows.exe` with a `.sha256` file, and leaves it at `target/x86_64-pc-windows-gnu/release/osprey-windows.exe` for `scripts/measure-windows.ps1`. The HEIF probe is compiled in with `include_bytes!`, so there are no side files. The exe is unsigned and has no embedded manifest or icon resource. On 2026-11-03 it was 2,082,304 bytes and imported 30 DLLs, all from Windows. It has never run on a PC.

`scripts/release-check.sh` runs `scripts/check-windows.sh` as one of its gates, with clippy, `cargo test`, the macOS build, `swift test` and gitleaks.

## Building natively on the Windows PC

Date: 2026-11-03. The host toolchain is `stable-x86_64-pc-windows-gnu` (rustc 1.99.1), with zig 0.17.0 unpacked at `~/.local/share/zig-x86_64-windows-0.17.0`. Two small wrappers sit in `~/.local/bin`, with their sources in `~/.local/share/osprey-zig-cc/`:

- `zig-cc.exe` (`main.rs`) runs `$OSPREY_ZIG cc -target x86_64-windows-gnu -fno-sanitize=undefined` with cc-rs's arguments, minus `--target=`.
- `dlltool.exe` (`dlltool.rs`) runs `$OSPREY_ZIG dlltool` with rustc's arguments. rustc looks up `dlltool.exe` on `PATH` to write `raw-dylib` import libraries, and this wrapper stays, because LLD reads its libraries correctly.

Link `osprey-windows` with the toolchain's own LLD, and build for the explicit target. In bash:

```sh
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$HOME/.local/share/zig-x86_64-windows-0.17.0:$PATH"
export OSPREY_ZIG="$HOME/.local/share/zig-x86_64-windows-0.17.0/zig.exe"
export CC_x86_64_pc_windows_gnu="$HOME/.local/bin/zig-cc.exe"
export AR_x86_64_pc_windows_gnu="zig ar"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=rust-lld
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-Clinker-flavor=ld.lld"
cargo build --target x86_64-pc-windows-gnu -p osprey-windows
cargo test --target x86_64-pc-windows-gnu -p osprey-windows
target/x86_64-pc-windows-gnu/debug/osprey-windows.exe --sample idle
```

`rust-lld.exe` ships with the toolchain, in `lib/rustlib/x86_64-pc-windows-gnu/bin/`, so nothing is installed. Host and target are the same triple here, so cargo also uses the linker setting for build scripts and proc macros, though not the rustflags. rustc infers the same flavor from the name `rust-lld`. Those host artifacts linked with LLD and ran, `serde_derive` among them. Only the `--target` form was tried. Clippy does not link the app, so `cargo clippy --workspace --all-targets -- -D warnings` needs neither setting.

Why the default link crashes: rustc's default linker here is the toolchain's GNU ld 2.44, and the exe it makes dies with `STATUS_ACCESS_VIOLATION` before `main`. The unit-test binary dies the same way, even with `--list`. The cause is in how the import table is laid out.

- `windows-link` imports through `raw-dylib`, so rustc writes one import library per crate and DLL with `dlltool`, and `zig dlltool` writes LLVM's short import format. `windows`, `windows-core` and `windows-numerics` each import from `kernel32.dll`, `combase.dll` and `d2d1.dll`.
- GNU ld keeps one import descriptor per DLL. It sorts the IAT entries from the other import libraries for that DLL elsewhere, outside every descriptor. The loader never fills those 9 slots (`GetProcAddress`, `FreeLibrary`, `LoadLibraryExA`, `CreateEventW`, `SetEvent`, `CoCreateFreeThreadedMarshaler`, and three `D2D1*` functions), so they keep their hint/name RVA.
- mingw's stack-protector constructor (`__do_global_ctors`, then `init`, then `init_rand_s`) calls `GetProcAddress` through one of those slots, and so jumps to `0xfff690`.
- A minimal crate that calls only `GetTickCount64` through `windows` ran. That is likely because only one crate imported each DLL there, but its import table was not read.
- The toolchain's binutils `dlltool.exe` would write long-format libraries, but it needs an assembler (`as`) that the toolchain does not ship, so it fails with `CreateProcess`.

LLD builds the import table per DLL itself. The `rust-lld` exe is a GUI-subsystem image (2) with 30 descriptors and no uncovered IAT slot, and `--sample idle` stays up. With both settings, `cargo test --workspace --target x86_64-pc-windows-gnu` links and starts every test binary. The release exe that `cargo zigbuild` links on the Mac also goes through LLD, through zig. A copy built on 2026-11-03 has PE linker version 14.0, 30 descriptors, `GetProcAddress` in `KERNEL32.dll`, and no uncovered slot, so the release link does not have this problem. To check an exe, walk the import descriptors and look for 8-byte IAT slots that lie between descriptors and still hold a name RVA. On the Mac, `/usr/bin/objdump -p` lists the descriptors. This PC has no objdump, and the 2026-11-03 check used a short Python PE reader kept outside the repo.

The native exe links Rust's self-contained mingw CRT, which uses `msvcrt.dll`. The release exe links zig's mingw CRT, which uses the UCRT API sets. Measure size and imports on the release exe, not on a native debug build.

Smart App Control (when on) also blocks rustc from loading a freshly built proc-macro DLL. It shows up as `can't find crate for <proc macro>`, with event 3077 in the `Microsoft-Windows-CodeIntegrity/Operational` log. `cargo clean -p <that crate>` and one rebuild cleared it on 2026-11-03.

## Gotchas

- `cargo zigbuild` has no `clippy` subcommand, so clippy runs as plain `cargo clippy --target ...` with the environment variables above.
- The C compiler must be set through `CC_x86_64_pc_windows_gnu`. Without it, `ring` fails in the build script.

## Limits

The cross-build checks that the code compiles and links for Windows. Runtime behaviour, the binary on a real PC and Direct2D output can only be checked on Windows.
