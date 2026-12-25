#!/bin/sh
# Type-check the workspace for x86_64-pc-windows-gnu from this Mac.
# Uses zig's bundled mingw-w64 as the C compiler, so ring (rustls and rcgen) really compiles.
# See docs/windows-build.md for the tools and how they were installed.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

. "$ROOT/scripts/windows-toolchain.sh"

# cargo-zigbuild has no clippy subcommand, so clippy runs with the same compiler setup.
cargo clippy --target "$TARGET" -- -D warnings
echo "check-windows: clippy passed for $TARGET"

# A real cross link of the Windows binary, through cargo-zigbuild.
cargo zigbuild --target "$TARGET" -p osprey-windows
echo "check-windows: link passed, ${CARGO_TARGET_DIR:-$ROOT/target}/$TARGET/debug/osprey-windows.exe"
