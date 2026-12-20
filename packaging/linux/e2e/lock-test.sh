#!/bin/sh
# Remote unlock on X11 and wlroots: locks the screen with each installed locker and unlocks it
# the way a viewer does, through a real input session (XTEST on X11, the virtual keyboard and
# pointer on sway). For each locker and each way of typing (key codes as a hardware keyboard
# sends them, a text message as a phone keyboard sends it):
#   - the capture shows the lock screen, not the desktop under it;
#   - the host reads the screen as covered while locked and not after, also while the exited
#     Wayland locker waits to be reaped (its parent here never reaps it);
#   - a click wakes the locker's prompt;
#   - a wrong password leaves the screen locked;
#   - the right password unlocks it.
# Lockers that are not installed are skipped. Runs in the image of Dockerfile.lock, with the
# examples of crates/input, crates/media and crates/platform built in $EXAMPLES:
#
#   docker run --rm -v "$PWD:/src" -v CACHE:/cache polter-lock-test packaging/linux/e2e/lock-test.sh x11|sway
set -u
mode=${1:-}
EX=${EXAMPLES:-/cache/target/debug/examples}
PASSWORD=${LOCK_PASSWORD:-polter-pass}
OUT=${OUT:-/tmp/lock-test}
mkdir -p "$OUT"
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
# The desktop's colour, which the lock screen must hide.
DESK=1e7a3c

case $mode in
x11)
  export DISPLAY=:1
  Xvfb :1 -screen 0 1280x720x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
  for _ in $(seq 50); do xset q >/dev/null 2>&1 && break; sleep 0.1; done
  openbox >"$OUT/wm.log" 2>&1 &
  xsetroot -solid "#$DESK"
  lockers="i3lock xscreensaver xsecurelock"
  ;;
sway)
  export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
  printf 'output * resolution 1280x720 bg #%s solid_color\ndefault_border none\n' "$DESK" >"$OUT/sway.conf"
  sway -c "$OUT/sway.conf" >"$OUT/sway.log" 2>&1 &
  for _ in $(seq 50); do ls "$XDG_RUNTIME_DIR"/sway-ipc.* >/dev/null 2>&1 && break; sleep 0.2; done
  WAYLAND_DISPLAY=$(basename "$(ls "$XDG_RUNTIME_DIR"/wayland-* | grep -v lock | head -1)")
  export WAYLAND_DISPLAY SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.* | head -1)
  lockers="swaylock"
  ;;
*) echo "usage: lock-test.sh x11|sway" >&2; exit 2 ;;
esac
sleep 1

failures=0
holders=
record() { # NAME OK DETAIL
  if [ "$2" = 1 ]; then echo "  $1: passed $3"; else echo "  $1: failed $3"; failures=$((failures + 1)); fi
}

live() { "$EX/live" "$@" >>"$OUT/live.log" 2>&1; }

# The key codes of a password of lower-case letters, digits and '-'.
codes() {
  printf '%s\n' "$1" | fold -w1 | while read -r c; do
    case $c in
    [a-z]) printf 'Key%s ' "$(printf '%s' "$c" | tr a-z A-Z)" ;;
    [0-9]) printf 'Digit%s ' "$c" ;;
    -) printf 'Minus ' ;;
    esac
  done
  printf 'Enter'
}

# Types a password the given way: `keys` or `text`.
type_password() {
  if [ "$1" = keys ]; then
    # shellcheck disable=SC2046
    live press $(codes "$2")
  else
    live say "$2
"
  fi
}

start_locker() {
  case $1 in
  i3lock) i3lock -n -c 203040 >"$OUT/i3lock.log" 2>&1 & ;;
  xsecurelock) xsecurelock >"$OUT/xsecurelock.log" 2>&1 & ;;
  # The parent execs into a sleep that never reaps the locker once it exits.
  swaylock)
    sh -c 'swaylock -c 203040 >"$1" 2>&1 & exec sleep 600' - "$OUT/swaylock.log" &
    holders="$holders $!"
    ;;
  xscreensaver)
    pgrep -x xscreensaver >/dev/null || {
      (cd "$OUT" && xscreensaver -no-splash >"$OUT/xscreensaver.log" 2>&1 &)
      for _ in $(seq 50); do xscreensaver-command -time >/dev/null 2>&1 && break; sleep 0.1; done
    }
    xscreensaver-command -lock >/dev/null 2>&1
    ;;
  esac
}

locked() {
  case $1 in
  xscreensaver) xscreensaver-command -time 2>/dev/null | grep -q locked ;;
  # Running, not exited and waiting to be reaped.
  *) ps -C "$1" -o stat= | grep -qv '^Z' ;;
  esac
}

stop_locker() {
  case $1 in
  xscreensaver) xscreensaver-command -exit >/dev/null 2>&1 ;;
  *) pkill -x "$1" ;;
  esac
  sleep 0.5
}

# Waits up to $2 seconds for the screen to be unlocked (0) or gives up (1).
wait_unlocked() {
  for _ in $(seq $(($2 * 4))); do locked "$1" || return 0; sleep 0.25; done
  return 1
}

# What the host says about the screen: `covered true` or `covered false`.
cover() { "$EX/screen_covered" 0.5 2>/dev/null | tail -1; }

# Whether the capture shows something other than the desktop in the middle and a corner.
lock_shown() {
  "$EX/capture_probe" sleep:300 dump:"$OUT/$1.raw" >"$OUT/$1.capture.log" 2>&1 || return 1
  size=$(sed -n 's/^dump .* \([0-9]*\)x\([0-9]*\)$/\1 \2/p' "$OUT/$1.capture.log")
  python3 - "$OUT/$1.raw" $size "$DESK" <<'PY'
import sys
data, width, height = open(sys.argv[1], "rb").read(), int(sys.argv[2]), int(sys.argv[3])
desk = bytes.fromhex(sys.argv[4])
def rgb(x, y):
    o = (y * width + x) * 4
    return bytes([data[o + 2], data[o + 1], data[o]])
spots = [rgb(width // 2, height // 2), rgb(5, 5)]
sys.exit(1 if desk in spots else 0)
PY
}

for locker in $lockers; do
  if ! command -v "$locker" >/dev/null; then
    echo "  $locker: not installed, skipped"
    continue
  fi
  for way in keys text; do
    name="$locker/$way"
    start_locker "$locker"
    for _ in $(seq 20); do locked "$locker" && break; sleep 0.25; done
    sleep 1.5
    if ! locked "$locker"; then
      record "$name" 0 "(the locker did not lock)"
      continue
    fi
    lock_shown "$locker-$way"
    shown=$?
    seen=$(cover)
    # A click wakes the prompt; some lockers lose keys typed before it shows.
    live click 0.5 0.5
    sleep 1
    type_password "$way" wrong
    sleep 3
    if ! locked "$locker"; then
      record "$name" 0 "(a wrong password unlocked)"
      continue
    fi
    live click 0.5 0.5
    sleep 1
    type_password "$way" "$PASSWORD"
    if wait_unlocked "$locker" 10; then
      sleep 0.5
      if [ $shown != 0 ]; then
        record "$name" 0 "(unlocked, but the capture showed the desktop under the lock screen)"
      elif [ "$seen" != "covered true" ] || [ "$(cover)" != "covered false" ]; then
        record "$name" 0 "(unlocked, but the host did not see the lock come and go)"
      else
        record "$name" 1 "(lock screen captured and seen, wrong password refused, unlocked)"
      fi
    else
      record "$name" 0 "(still locked after the right password)"
      stop_locker "$locker"
    fi
  done
  [ "$locker" = xscreensaver ] && stop_locker xscreensaver
done
# shellcheck disable=SC2086
[ -n "$holders" ] && kill $holders 2>/dev/null
[ $failures = 0 ] && echo "lock test ($mode): all passed" || echo "lock test ($mode): $failures failed"
[ $failures = 0 ]
