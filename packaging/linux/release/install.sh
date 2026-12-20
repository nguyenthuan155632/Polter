#!/bin/sh
# Installs Polter for the current user, without root: the program in ~/.local/bin, a systemd
# user service that runs it with the desktop session, and a menu entry.
#
#   ./install.sh               install or update, and start the service
#   ./install.sh --no-start    install or update only
#   ./install.sh --uninstall   remove what this script installed (settings stay)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin_dir=$HOME/.local/bin
data=${XDG_DATA_HOME:-$HOME/.local/share}
config=${XDG_CONFIG_HOME:-$HOME/.config}
unit_dir=$config/systemd/user
bin=$bin_dir/polter
icon=$data/icons/hicolor/512x512/apps/polter.png
desktop=$data/applications/polter.desktop
host_desktop=$data/applications/polter-host.desktop

user_systemd() {
  command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1
}

case ${1:-} in
--uninstall)
  if user_systemd; then
    systemctl --user disable --now polter.service >/dev/null 2>&1 || true
  fi
  [ -x "$bin" ] && "$bin" stop >/dev/null 2>&1 || true
  rm -f "$bin" "$unit_dir/polter.service" "$desktop" "$host_desktop" "$icon"
  user_systemd && systemctl --user daemon-reload || true
  echo "Polter is removed. Its settings stay in $config/polter."
  exit 0
  ;;
"" | --no-start) ;;
*)
  sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
  ;;
esac

mkdir -p "$bin_dir" "$unit_dir" "$(dirname "$icon")" "$(dirname "$desktop")"
# A new file renamed over the old one: a running copy keeps the file it started from.
cp "$here/polter" "$bin.new"
chmod 755 "$bin.new"
mv -f "$bin.new" "$bin"
sed "s|@BIN@|$bin|g" "$here/share/polter.service.in" >"$unit_dir/polter.service"
sed "s|@BIN@|$bin|g" "$here/share/polter.desktop.in" >"$desktop"
# Hidden entry naming the program itself, which KDE Plasma needs to give it a virtual display.
sed "s|@BIN@|$bin|g" "$here/share/polter-host.desktop.in" >"$host_desktop"
cp "$here/share/polter.png" "$icon"
echo "Installed $bin"
case ":$PATH:" in
*":$bin_dir:"*) ;;
*) echo "Note: $bin_dir is not on your PATH; add it to run \`polter\` by name." ;;
esac

if [ "${1:-}" = --no-start ]; then
  echo "Start it with \`systemctl --user enable --now polter\`, or run \`$bin\` in a terminal."
  exit 0
fi
if ! user_systemd; then
  echo "There is no systemd user session here. Run \`$bin\` in a terminal of your desktop session."
  exit 0
fi
# The service needs the desktop's display. GNOME and KDE pass it to user services; other
# desktops may not, so pass the one of this terminal for now.
if ! systemctl --user show-environment | grep -qE '^(WAYLAND_DISPLAY|DISPLAY)='; then
  systemctl --user import-environment DISPLAY WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE 2>/dev/null || true
  echo "Note: your desktop does not pass its display to user services, so the service may not"
  echo "start at login. Start Polter from the desktop's own start-up instead; for sway, add"
  echo "  exec $bin --headless"
  echo "to its config file."
fi
systemctl --user daemon-reload
systemctl --user enable polter.service >/dev/null 2>&1
systemctl --user restart polter.service
echo "Polter runs now and starts with your desktop session."
echo "  Status and pairing: polter status    Log: journalctl --user -u polter"
