#!/bin/sh
# Build the macOS app icon from assets/icon/AppIcon.icon, an Icon Composer document.
#
# Usage: scripts/make-mac-icon.sh
#
# Needs this Mac's full Xcode (actool 26 or later reads .icon). Writes
# apps/macos/Resources/Assets.car, which macOS 26 and later draw from (CFBundleIconName), and
# apps/macos/Resources/AppIcon.icns, the fallback actool makes for older systems
# (CFBundleIconFile). Both are committed, so a build needs neither Xcode nor this script; run it
# after changing the document, and look at the renders it leaves in the scratch folder first.
# A legacy icns alone is drawn on a grey plate at 128 and 256 pt by macOS 27, which is why the
# Mac icon comes from here and not from scripts/make-icons.py.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

SOURCE=assets/icon/AppIcon.icon
RESOURCES=apps/macos/Resources
ICTOOL="$(xcode-select -p)/../Applications/Icon Composer.app/Contents/Executables/ictool"
SCRATCH=$(mktemp -d)

xcrun actool "$SOURCE" --compile "$SCRATCH" --platform macosx --minimum-deployment-target 15.0 \
    --app-icon AppIcon --output-partial-info-plist "$SCRATCH/partial.plist" \
    --output-format human-readable-text --notices --warnings --errors

# The plist keys the bundle needs; Info.plist must already carry both.
for key in CFBundleIconName CFBundleIconFile; do
    want=$(/usr/libexec/PlistBuddy -c "Print :$key" "$SCRATCH/partial.plist")
    have=$(/usr/libexec/PlistBuddy -c "Print :$key" "$RESOURCES/Info.plist")
    if [ "$want" != "$have" ]; then
        echo "make-mac-icon: Info.plist $key is '$have', actool wants '$want'" >&2
        exit 1
    fi
done

cp "$SCRATCH/Assets.car" "$RESOURCES/Assets.car"
cp "$SCRATCH/AppIcon.icns" "$RESOURCES/AppIcon.icns"

# Renders to look at, as the system draws the document (not the compiled car).
if [ -x "$ICTOOL" ]; then
    for size in 16 32 64 128 256 1024; do
        "$ICTOOL" "$SOURCE" --export-image --output-file "$SCRATCH/render-$size.png" \
            --platform macOS --rendition Default --width "$size" --height "$size" --scale 1 >/dev/null
    done
fi
for path in "$RESOURCES/Assets.car" "$RESOURCES/AppIcon.icns"; do
    echo "make-mac-icon: $path, $(wc -c < "$path" | tr -d ' ') bytes"
done
echo "make-mac-icon: renders in $SCRATCH"
