#!/bin/sh
# Build dist/Osprey.app from a release build, with an ad-hoc signature.
#
# The bundle shows as Osprey, while its id (com.eldrova.mac2windows) and executable (Mac2Windows)
# keep the old name, because Keychain access, privacy grants, the login item and the Finder
# service hang on them.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

scripts/build-macos.sh release

APP=dist/Osprey.app
BINARY=$(swift build --package-path apps/macos -c release --show-bin-path)/Mac2Windows

rm -rf "$APP"
# The bundle before the rename to Osprey. Only one bundle with this id may exist on the Mac, or
# LaunchServices may start the wrong copy.
rm -rf dist/Mac2Windows.app
mkdir -p "$APP/Contents/MacOS"
cp "$BINARY" "$APP/Contents/MacOS/Mac2Windows"
# The linker's debug map names every object file by its absolute path, so a shared bundle drops it.
strip -S "$APP/Contents/MacOS/Mac2Windows"
cp apps/macos/Resources/Info.plist "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"

# The strings sit under Contents/Resources, because strict codesign refuses a file at the root.
mkdir -p "$APP/Contents/Resources"
cp -R apps/macos/Resources/en.lproj apps/macos/Resources/tr.lproj "$APP/Contents/Resources/"
# The app icon, made by scripts/make-mac-icon.sh from assets/icon/AppIcon.icon: Assets.car, named
# by CFBundleIconName, for macOS 26 and later, and AppIcon.icns, named by CFBundleIconFile, before.
cp apps/macos/Resources/Assets.car "$APP/Contents/Resources/Assets.car"
cp apps/macos/Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
plutil -lint "$APP"/Contents/Resources/*.lproj/*.strings

# A shared bundle names no account: scripts/build-macos.sh writes home paths as ~.
if LC_ALL=C grep -rlaF "$HOME" "$APP"; then
  echo "bundle-macos: the files above hold a path under this Mac's home folder" >&2
  exit 1
fi

codesign --force --sign - --timestamp=none "$APP"
codesign --verify --strict --verbose=2 "$APP"
echo "bundle-macos: $APP"
