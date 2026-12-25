#!/bin/sh
# Build the Windows app as one release exe from this Mac, and check that it stands alone.
# Usage: scripts/package-windows.sh
#
# Output: dist/windows/osprey-windows.exe and dist/windows/osprey-windows.exe.sha256. The build stays at
# target/x86_64-pc-windows-gnu/release/osprey-windows.exe too, where scripts/measure-windows.ps1 looks.
# The name stays osprey-windows.exe, because the acceptance checks and the measure script name it.
#
# The exe is unsigned. This script only builds and checks: it copies nothing off this Mac and
# uploads nothing. See README.md for installing it and docs/windows-build.md for the toolchain.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

. "$ROOT/scripts/windows-toolchain.sh"

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  echo "package-windows: unset CARGO_TARGET_DIR, the checks below read $ROOT/target" >&2
  exit 1
fi

# The size target for the Windows binary.
SIZE_LIMIT=5000000

# Paths under the builder's home, the registry crates' panic locations, are written as ~, so the
# shared exe names no account; a check below fails if one is left.
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~" cargo zigbuild --release --target "$TARGET" -p osprey-windows

EXE="$ROOT/target/$TARGET/release/osprey-windows.exe"
[ -f "$EXE" ] || { echo "package-windows: no exe at $EXE" >&2; exit 1; }

fail() {
  echo "package-windows: $1" >&2
  exit 1
}

HEADERS=$(/usr/bin/objdump -p "$EXE") || fail "objdump could not read $EXE"

if LC_ALL=C grep -qaF "$HOME" "$EXE"; then
  fail "the exe holds a path under this Mac's home folder"
fi

# A 64-bit image for the GUI subsystem: no console window opens on start.
printf '%s\n' "$HEADERS" | grep -Eq '^Magic[[:space:]]+020b' || fail "not a PE32+ image"
file "$EXE" | grep -q 'x86-64' || fail "not an x86-64 image"
printf '%s\n' "$HEADERS" | grep -Eq '^Subsystem[[:space:]]+0*2[[:space:]]' || fail "subsystem is not Windows GUI (2)"

# One file only: every DLL it imports must ship with Windows 10 and 11. A mingw runtime
# (libgcc_s_seh-1.dll, libwinpthread-1.dll, libunwind.dll) or a Visual C++ runtime would have to be
# copied next to the exe, so it fails here. A new system DLL from a later story goes in this list.
SYSTEM_DLLS=" advapi32.dll bcrypt.dll bcryptprimitives.dll combase.dll comctl32.dll comdlg32.dll \
crypt32.dll d2d1.dll d3d11.dll dnsapi.dll dwmapi.dll dwrite.dll dxgi.dll gdi32.dll iphlpapi.dll \
kernel32.dll msvcrt.dll ncrypt.dll ntdll.dll ole32.dll oleaut32.dll propsys.dll secur32.dll \
shcore.dll shell32.dll shlwapi.dll ucrtbase.dll uiautomationcore.dll user32.dll userenv.dll \
uxtheme.dll version.dll windowscodecs.dll winmm.dll ws2_32.dll wtsapi32.dll "

DLLS=$(printf '%s\n' "$HEADERS" | sed -n 's/^[[:space:]]*DLL Name:[[:space:]]*//p' | tr '[:upper:]' '[:lower:]' | sort -u)
[ -n "$DLLS" ] || fail "found no import table"
for dll in $DLLS; do
  case "$dll" in
    api-ms-win-*.dll) continue ;;
  esac
  case "$SYSTEM_DLLS" in
    *" $dll "*) ;;
    *) fail "imports $dll, which does not ship with Windows; the exe would not run alone" ;;
  esac
done

SIZE=$(stat -f %z "$EXE")
[ "$SIZE" -lt "$SIZE_LIMIT" ] || fail "exe is $SIZE bytes, over the $SIZE_LIMIT byte target"

mkdir -p "$ROOT/dist/windows"
cp "$EXE" "$ROOT/dist/windows/osprey-windows.exe"
(cd "$ROOT/dist/windows" && shasum -a 256 osprey-windows.exe > osprey-windows.exe.sha256)

echo "package-windows: imports only Windows DLLs: $(printf '%s ' $DLLS)"
echo "package-windows: $SIZE bytes, PE32+ x86-64, Windows GUI subsystem, unsigned"
echo "package-windows: $(cat "$ROOT/dist/windows/osprey-windows.exe.sha256")"
echo "package-windows: dist/windows/osprey-windows.exe"
