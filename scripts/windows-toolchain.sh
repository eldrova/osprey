# Sourced by scripts/check-windows.sh and scripts/package-windows.sh, never run on its own.
# Sets up the cross-compiler for x86_64-pc-windows-gnu: zig's bundled mingw-w64 as the C compiler,
# so ring (rustls and rcgen) really compiles. Expects ROOT to be the repository root.
# See docs/windows-build.md for the tools and how they were installed.

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

TARGET=x86_64-pc-windows-gnu
TOOLS="$ROOT/target/windows-tools"
mkdir -p "$TOOLS"

command -v zig >/dev/null 2>&1 || { echo "windows-toolchain: zig not found on PATH" >&2; exit 1; }
command -v cargo-zigbuild >/dev/null 2>&1 || { echo "windows-toolchain: cargo-zigbuild not found on PATH" >&2; exit 1; }

# cc-rs passes --target=<rust triple>, which zig rejects. This wrapper drops that flag
# and passes zig's spelling of the target instead.
cat > "$TOOLS/zig-cc" <<'WRAP'
#!/bin/sh
n=$#
i=0
while [ "$i" -lt "$n" ]; do
  arg="$1"; shift; i=$((i+1))
  case "$arg" in --target=*) ;; *) set -- "$@" "$arg" ;; esac
done
exec zig cc -target x86_64-windows-gnu "$@"
WRAP
chmod +x "$TOOLS/zig-cc"

export CC_x86_64_pc_windows_gnu="$TOOLS/zig-cc"
export AR_x86_64_pc_windows_gnu="zig ar"
