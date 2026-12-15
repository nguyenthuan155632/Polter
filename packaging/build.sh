#!/bin/bash
# Builds the release binary and assembles an ad-hoc signed Polter.app in packaging/build/.
set -eu
cd "$(dirname "$0")"
packaging=$PWD
crate="$packaging/../crates/app"

(cd "$crate" && cargo build --release)
binary="$crate/target/release/polter"
app="$packaging/build/Polter.app"

rm -rf "$app"
mkdir -p "$app/Contents/"{MacOS,Resources,Library/LaunchDaemons}
cp Info.plist "$app/Contents/Info.plist"
./make-icon.sh "$app/Contents/Resources/AppIcon.icns"
cp dev.polter.host.daemon.plist "$app/Contents/Library/LaunchDaemons/"
cp "$binary" "$app/Contents/MacOS/polter"

# A local identity keeps the signature, and so the granted permissions, stable across builds.
identity="-"
if security find-identity -p codesigning | grep -q "Polter Local Signing"; then
  identity="Polter Local Signing"
fi
codesign --force --deep --sign "$identity" --timestamp=none "$app"
codesign --verify --deep --strict "$app"
# Finder tracks the bundle's modification time when refreshing its icon.
touch "$app"
printf '%s\n' "$app"
