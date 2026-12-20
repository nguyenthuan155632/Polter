#!/bin/sh
# Inside the container: an X11 desktop with sound and a few apps, then the Polter host with the
# Direct Network on. Runs until the container stops.
set -eu
POLTER=${POLTER:-/cache/target/release/polter}
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export LANG=C.UTF-8 LC_ALL=C.UTF-8 DISPLAY=:1 GDK_BACKEND=x11
log=/tmp/try
mkdir -p "$log" "$HOME/Downloads" "$HOME/Desktop"

# Xvnc rather than Xvfb: its screen can grow, which the host needs to add a virtual display
# beside it. Nothing connects to it over VNC: it listens on the container's loopback only.
Xvnc :1 -geometry "${SCREEN:-1600x900}" -depth 24 -SecurityTypes None -localhost -nolisten tcp \
  >"$log/x.log" 2>&1 &
sleep 1
eval "$(dbus-launch --sh-syntax)"
openbox >"$log/wm.log" 2>&1 &
tint2 >"$log/panel.log" 2>&1 &
xsetroot -solid '#27364a' || true

pulseaudio --start --exit-idle-time=-1 --log-target=file:"$log/pulse.log"
sleep 0.5

xterm -fa 'DejaVu Sans Mono' -fs 12 -geometry 100x28+40+60 >"$log/xterm.log" 2>&1 &
pcmanfm "$HOME" >"$log/files.log" 2>&1 &
mousepad >"$log/editor.log" 2>&1 &

"$POLTER" direct on --port "${HTTP_PORT:-7444}" >"$log/direct.log" 2>&1 || cat "$log/direct.log"
exec "$POLTER"
