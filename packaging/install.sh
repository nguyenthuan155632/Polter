#!/bin/bash
# Builds Polter.app, copies it to /Applications and links the `polter` CLI.
set -eu
cd "$(dirname "$0")"
./build.sh
app="/Applications/Polter.app"
if [[ ! -w /Applications ]] || [[ -e "$app" && ! -w "$app" ]]; then
    echo "/Applications cannot be written to by this account." >&2
    exit 1
fi
if [[ -e "$app" ]] && [[ "$(defaults read "$app/Contents/Info" CFBundleIdentifier)" != dev.polter.host ]]; then
    echo "Another app occupies $app." >&2
    exit 1
fi
rsync -a --delete build/Polter.app/ "$app/"
codesign --verify --deep --strict "$app"

cli_target="$app/Contents/MacOS/polter"
if [[ -d /opt/homebrew/bin && -w /opt/homebrew/bin ]]; then
    ln -sf "$cli_target" /opt/homebrew/bin/polter
    printf 'Installed %s (CLI: /opt/homebrew/bin/polter)\n' "$app"
else
    mkdir -p "$HOME/.local/bin"
    ln -sf "$cli_target" "$HOME/.local/bin/polter"
    printf 'Installed %s (CLI: %s/.local/bin/polter)\n' "$app" "$HOME"
fi
