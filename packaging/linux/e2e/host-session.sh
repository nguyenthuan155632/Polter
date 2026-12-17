#!/bin/sh
# Host side of the end-to-end tests: starts a desktop (x11, sway or gnome), a test tone, the
# Polter host with the Direct Network on, and the witness app. The session's environment is
# written to $E2E_DIR/env for later `docker exec` commands. Runs until the container stops.
set -eu
mode=$1
here=$(cd "$(dirname "$0")" && pwd)
export E2E_DIR=${E2E_DIR:-/tmp/e2e}
POLTER=${POLTER:-/cache/target/release/polter}
mkdir -p "$E2E_DIR"
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export LANG=C.UTF-8 LC_ALL=C.UTF-8

case $mode in
x11)
  export DISPLAY=:1
  Xvfb :1 -screen 0 1280x720x24 -nolisten tcp >"$E2E_DIR/xvfb.log" 2>&1 &
  sleep 1
  openbox >"$E2E_DIR/wm.log" 2>&1 &
  export GDK_BACKEND=x11
  ;;
sway)
  export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
  printf 'output * resolution 1280x720 bg #000000 solid_color\ndefault_border none\n' >"$E2E_DIR/sway.conf"
  sway -c "$E2E_DIR/sway.conf" >"$E2E_DIR/sway.log" 2>&1 &
  for _ in $(seq 50); do ls "$XDG_RUNTIME_DIR"/wayland-* >/dev/null 2>&1 && break; sleep 0.2; done
  WAYLAND_DISPLAY=$(basename "$(ls "$XDG_RUNTIME_DIR"/wayland-* | grep -v lock | head -1)")
  export WAYLAND_DISPLAY SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.* | head -1)
  export GDK_BACKEND=wayland
  ;;
gnome)
  if [ -z "${WAYLAND_DISPLAY:-}" ]; then
    PORTAL_MONITORS=1920x1080 PORTAL_LOGS="$E2E_DIR" exec "$here/../portal/gnome-session.sh" "$0" "$@"
  fi
  export GDK_BACKEND=wayland
  ;;
*) echo "usage: host-session.sh x11|sway|gnome" >&2; exit 2 ;;
esac

# Sound: a 440 Hz tone on the default output, which the host captures.
if [ "$mode" = gnome ]; then
  pipewire-pulse >"$E2E_DIR/pipewire-pulse.log" 2>&1 &
  sleep 1
  pactl load-module module-null-sink sink_name=e2e >/dev/null
  pactl set-default-sink e2e
  # pipewire-pulse has no module-sine.
  ffmpeg -loglevel error -re -f lavfi -i sine=frequency=440 -f pulse default >"$E2E_DIR/tone.log" 2>&1 &
else
  pulseaudio --start --exit-idle-time=-1 --log-target=file:"$E2E_DIR/pulse.log"
  sleep 0.5
  pactl load-module module-sine frequency=440 >/dev/null
fi

env | grep -E '^(DISPLAY|WAYLAND_DISPLAY|SWAYSOCK|XDG_|DBUS_|GDK_BACKEND|WLR_|E2E_DIR|LANG|LC_ALL|PULSE)' |
  sed "s/^\([^=]*\)=\(.*\)$/export \1='\2'/" >"$E2E_DIR/env"

"$POLTER" direct on >"$E2E_DIR/direct.log" 2>&1
"$POLTER" >"$E2E_DIR/host.log" 2>&1 &
echo $! >"$E2E_DIR/host.pid"
# On GNOME the screen sharing question comes first: a full-screen window would hide it.
[ "$mode" = gnome ] || python3 "$here/testapp.py" >"$E2E_DIR/testapp.log" 2>&1 &
echo started >"$E2E_DIR/started"
wait
