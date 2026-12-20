#!/bin/sh
# Starts a headless GNOME session (session bus, PipeWire, gnome-shell with a virtual monitor) and
# runs the given command inside it. Used by the portal crate's desktop tests.
set -eu
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_TYPE=wayland XDG_SESSION_DESKTOP=gnome
export WAYLAND_DISPLAY=wayland-0 GSETTINGS_BACKEND=${GSETTINGS_BACKEND:-memory}
export LIBGL_ALWAYS_SOFTWARE=1 NO_AT_BRIDGE=1 GTK_A11Y=none
logs=${PORTAL_LOGS:-/tmp/portal-logs}
mkdir -p "$logs"
# A private stand-in for the system bus: gnome-shell gives up without one.
dbus-daemon --config-file=/usr/share/dbus-1/session.conf --fork --address="unix:path=$XDG_RUNTIME_DIR/system_bus"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/system_bus"
# PORTAL_GDM=1: a stand-in GDM, so that gnome-shell offers its lock screen (gnome-lock-test.sh).
if [ -n "${PORTAL_GDM:-}" ]; then
  python3 "$(dirname "$0")/gdm-stand-in.py" >"$logs/gdm-stand-in.log" 2>&1 &
  for _ in $(seq 50); do grep -q READY "$logs/gdm-stand-in.log" 2>/dev/null && break; sleep 0.1; done
fi
dbus-daemon --session --fork --address="unix:path=$XDG_RUNTIME_DIR/bus"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
pipewire >"$logs/pipewire.log" 2>&1 &
sleep 0.5
wireplumber >"$logs/wireplumber.log" 2>&1 &
monitors=""
for m in ${PORTAL_MONITORS:-1920x1080}; do monitors="$monitors --virtual-monitor $m"; done
# shellcheck disable=SC2086
gnome-shell --headless $monitors --no-x11 >"$logs/gnome-shell.log" 2>&1 &
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && break; sleep 0.1; done
sleep 2
exec "$@"
