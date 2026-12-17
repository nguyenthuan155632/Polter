#!/bin/sh
# Starts a headless KDE Plasma compositor (kwin_wayland with its virtual backend), the session
# bus and PipeWire, and runs the given command inside it.
set -eu
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export XDG_CURRENT_DESKTOP=KDE XDG_SESSION_TYPE=wayland XDG_SESSION_DESKTOP=KDE KDE_FULL_SESSION=true
export WAYLAND_DISPLAY=wayland-0 QT_QPA_PLATFORM=wayland LIBGL_ALWAYS_SOFTWARE=1
logs=${PORTAL_LOGS:-/tmp/portal-logs}
mkdir -p "$logs"
dbus-daemon --config-file=/usr/share/dbus-1/session.conf --fork --address="unix:path=$XDG_RUNTIME_DIR/system_bus"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/system_bus"
dbus-daemon --session --fork --address="unix:path=$XDG_RUNTIME_DIR/bus"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
pipewire >"$logs/pipewire.log" 2>&1 &
sleep 0.5
wireplumber >"$logs/wireplumber.log" 2>&1 &
# kwin_wayland carries file capabilities that a container cannot grant; a plain copy runs.
cp /usr/bin/kwin_wayland /tmp/kwin_wayland
KWIN_WAYLAND_NO_PERMISSION_CHECKS=${KWIN_WAYLAND_NO_PERMISSION_CHECKS:-1} /tmp/kwin_wayland --virtual --no-lockscreen --width 1920 --height 1080 --socket "$WAYLAND_DISPLAY" >"$logs/kwin.log" 2>&1 &
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && break; sleep 0.1; done
sleep 2
exec "$@"
