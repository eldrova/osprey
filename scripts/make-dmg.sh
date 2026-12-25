#!/bin/sh
# Make the drag-to-install DMG from a built app, on the Mac.
# Usage: scripts/make-dmg.sh [path/to/Osprey.app]   (default: dist/Osprey.app)
#
# Output: dist/Osprey-<version>.dmg. A window with Osprey on the left, Applications on the right,
# an arrow and a line on how to get past Gatekeeper, since the app is unsigned. The background
# comes from assets/dmg/background.html, rendered by headless Chrome at 1x and 2x into one TIFF;
# the layout is scripts/dmg-settings.py, written by dmgbuild (no Finder, no AppleScript), in a
# throwaway virtual environment. The app is copied with its signature and with no extended
# attributes. The script only builds: it uploads nothing.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP=${1:-$ROOT/dist/Osprey.app}
CHROME=${OSPREY_CHROME:-"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"}
DMGBUILD_VERSION=1.6.5

fail() {
  echo "make-dmg: $1" >&2
  exit 1
}

[ -d "$APP" ] || fail "no app at $APP; run scripts/bundle-macos.sh first"
[ -x "$CHROME" ] || fail "no Chrome at $CHROME; set OSPREY_CHROME"
codesign --verify --deep --strict "$APP" || fail "$APP does not verify"
VERSION=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$APP/Contents/Info.plist")
OUT="$ROOT/dist/Osprey-$VERSION.dmg"

WORK=$(mktemp -d /tmp/osprey-dmg.XXXXXX)
trap 'rm -rf "$WORK"' EXIT

for scale in 1 2; do
  "$CHROME" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=$scale \
    --window-size=660,420 --screenshot="$WORK/background-$scale.png" \
    "file://$ROOT/assets/dmg/background.html" >/dev/null 2>&1
done
[ "$(sips -g pixelWidth "$WORK/background-2.png" | awk '/pixelWidth/ {print $2}')" = 1320 ] \
  || fail "the 2x background did not come out 1320 px wide"
tiffutil -cathidpicheck "$WORK/background-1.png" "$WORK/background-2.png" \
  -out "$WORK/background.tiff" >/dev/null

python3 -m venv "$WORK/venv"
"$WORK/venv/bin/pip" install --quiet --disable-pip-version-check "dmgbuild==$DMGBUILD_VERSION"

mkdir "$WORK/stage"
ditto "$APP" "$WORK/stage/Osprey.app"
xattr -cr "$WORK/stage/Osprey.app"

mkdir -p "$ROOT/dist"
rm -f "$OUT"
# dmgbuild mounts the new volume to write the window settings. With another "Osprey" mounted it
# lands on /Volumes/Osprey 1, and the background's alias then names that path.
[ ! -e /Volumes/Osprey ] || fail "eject the mounted /Volumes/Osprey first"
"$WORK/venv/bin/dmgbuild" -s "$ROOT/scripts/dmg-settings.py" \
  -D app="$WORK/stage/Osprey.app" -D background="$WORK/background.tiff" -D volume=Osprey \
  Osprey "$WORK/built.dmg" >/dev/null

# macOS puts this Mac's access-control tags (com.apple.macl) on what dmgbuild wrote, so clear the
# extended attributes inside a writable copy and compress it again.
hdiutil convert -quiet "$WORK/built.dmg" -format UDRW -o "$WORK/rw.dmg"
RW=$(mktemp -d /tmp/osprey-dmg-rw.XXXXXX)
hdiutil attach -quiet -nobrowse -mountpoint "$RW" "$WORK/rw.dmg"
xattr -crs "$RW"
rm -rf "$RW/.fseventsd" "$RW/.Trashes"
hdiutil detach -quiet "$RW"
rmdir "$RW"
hdiutil convert -quiet "$WORK/rw.dmg" -format UDZO -imagekey zlib-level=9 -o "$OUT"

# Check what went in: the app still verifies, and the home folder's path is nowhere in the image.
MOUNT=$(mktemp -d /tmp/osprey-dmg-check.XXXXXX)
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$MOUNT" "$OUT"
status=0
codesign --verify --deep --strict "$MOUNT/Osprey.app" || status=1
if LC_ALL=C grep -rqaF "$HOME" "$MOUNT" 2>/dev/null; then
  echo "make-dmg: the image holds a path under this Mac's home folder" >&2
  status=1
fi
if LC_ALL=C grep -qaF "Osprey 1" "$MOUNT/.DS_Store"; then
  echo "make-dmg: the window settings name another volume" >&2
  status=1
fi
hdiutil detach -quiet "$MOUNT"
rmdir "$MOUNT"
[ $status = 0 ] || { rm -f "$OUT"; exit 1; }

echo "make-dmg: $(shasum -a 256 "$OUT")"
