#!/bin/sh
# Build the Rust core, then the Swift app that links libosprey_ffi.a from the same profile.
# Usage: scripts/build-macos.sh [debug|release]. The default is debug.
set -eu

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

CONFIG=${1:-debug}

# A stale table would build, and show old text or a key.
python3 scripts/gen-strings.py --check

# A release build is shared, so paths under the builder's home (the registry crates' panic
# locations, Swift's file paths) are written as ~ and name no account. A debug build keeps real
# paths, since it reads apps/macos/Resources through #filePath.
case "$CONFIG" in
  debug)
    cargo build -p osprey-ffi --lib
    swift build --package-path apps/macos -c debug
    ;;
  release)
    RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~" cargo build -p osprey-ffi --lib --release
    swift build --package-path apps/macos -c release -Xswiftc -file-prefix-map -Xswiftc "$HOME=~"
    ;;
  *) echo "build-macos: unknown configuration $CONFIG" >&2; exit 64 ;;
esac
# apps/macos/Package.swift holds the link settings, so `swift test` gets them too.
echo "build-macos: $CONFIG build passed"
