#!/bin/bash
# Builds AppIcon.icns from the web icon with sips and iconutil only.
# Usage: make-icon.sh <output.icns>
set -eu
cd "$(dirname "$0")"
source_svg=../web/assets/polter-icon.svg
output=${1:-build/AppIcon.icns}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
iconset="$work/AppIcon.iconset"
mkdir -p "$iconset" "$(dirname "$output")"
sips -s format png -z 1024 1024 "$source_svg" --out "$work/master.png" >/dev/null
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z "$size" "$size" "$work/master.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -z "$double" "$double" "$work/master.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$output"
