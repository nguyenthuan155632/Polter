#!/bin/sh
# GNOME lock screen through the RemoteDesktop portal session, as a viewer meets it: run inside
# `PORTAL_GDM=1 gnome-session.sh` (gdm-stand-in.py plays GDM). Checks that locking does not end
# the portal session, that its frames keep coming and show the lock screen, that a click wakes
# the unlock prompt, and that a password typed as text and one typed as key codes reach GDM
# exactly as typed (a wrong one is refused). The stand-in cannot do GDM's last step, asking
# logind to unlock the session, so the screen stays locked at the end. Results go to $OUT.
set -u
D=$(cd "$(dirname "$0")" && pwd)
EX=${EXAMPLES:-/cache/target/debug/examples}
OUT=${OUT:-/tmp/out}
PASSWORD=${LOCK_PASSWORD:-polter-pass}
LOGS=${PORTAL_LOGS:-/tmp/portal-logs}
mkdir -p "$OUT"
saver() {
  gdbus call --session --dest org.gnome.ScreenSaver --object-path /org/gnome/ScreenSaver \
    --method "org.gnome.ScreenSaver.$1" 2>&1
}
# Linux key codes of a password of lower-case letters, digits and '-', then Enter.
codes() {
  printf '%s\n' "$1" | fold -w1 | while read -r c; do
    case $c in
    [1-9]) echo $((c + 1)) ;;
    0) echo 11 ;;
    -) echo 12 ;;
    *) i=0
       for k in q w e r t y u i o p; do [ "$k" = "$c" ] && echo $((16 + i)); i=$((i + 1)); done
       i=0
       for k in a s d f g h j k l; do [ "$k" = "$c" ] && echo $((30 + i)); i=$((i + 1)); done
       i=0
       for k in z x c v b n m; do [ "$k" = "$c" ] && echo $((44 + i)); i=$((i + 1)); done ;;
    esac
  done
  echo 28
}

mkfifo "$OUT/commands"
commands() {
  for _ in $(seq 100); do grep -q '^OK capture' "$OUT/probe.log" 2>/dev/null && break; sleep 0.2; done
  saver Lock >"$OUT/lock.log"
  sleep 3
  saver GetActive >>"$OUT/lock.log"
  echo "closed"
  echo "capture 1 $OUT/locked"
  echo "move 0 960 540"
  echo "click 272"
  echo "sleep 2"
  echo "capture 1 $OUT/woken"
  echo "type abc"
  for k in 30 31 32 33; do echo "key $k"; done
  echo "sleep 1"
  echo "capture 1 $OUT/typed"
  for _ in 1 2 3 4 5 6 7; do echo "key 14"; done
  printf '%s\n' 'type wrong\n'
  echo "sleep 3"
  for k in $(codes "$PASSWORD"); do echo "key $k"; done
  echo "sleep 3"
  echo "closed"
  echo "capture 1 $OUT/after"
  echo "quit"
}
{ echo "capture 1 $OUT/before"; commands; } >"$OUT/commands" &
"$EX/portal_probe" <"$OUT/commands" >"$OUT/probe.log" 2>&1 &
probe=$!
sleep 3
python3 "$D/desk.py" click ${APPROVE_CLICKS:-1200,434 sleep1 1214,462 1242,328}
wait $probe
saver GetActive >>"$OUT/lock.log"

failures=0
check() { # NAME OK
  if [ "$2" = 1 ]; then echo "  $1: passed"; else echo "  $1: failed"; failures=$((failures + 1)); fi
}
has() { grep -q -- "$1" "$2" 2>/dev/null && echo 1 || echo 0; }
check "the screen locked" "$(has '(true,)' "$OUT/lock.log")"
check "locking did not end the portal session" \
  "$([ "$(grep -c '^CLOSED false' "$OUT/probe.log")" = 2 ] && echo 1 || echo 0)"
shot() { ls "$OUT/$1"-*.ppm 2>/dev/null | head -1; }
shown=$(python3 - "$(shot before)" "$(shot locked)" <<'PY'
import sys
def pixels(path):
    data = open(path, "rb").read()
    # P6, width height, 255, then the pixels.
    head = data.split(b"\n", 3)
    return head[3]
try:
    a, b = pixels(sys.argv[1]), pixels(sys.argv[2])
    step = 3 * 997
    differ = sum(a[i:i + 3] != b[i:i + 3] for i in range(0, min(len(a), len(b)), step))
    print(1 if len(a) == len(b) and differ > 0.5 * len(a) / step else 0)
except Exception:
    print(0)
PY
)
check "frames kept coming and showed the lock screen" "$shown"
check "a password typed as text reached GDM as typed" "$(has "ANSWER 'wrong'" "$LOGS/gdm-stand-in.log")"
check "a password typed as key codes reached GDM as typed" "$(has "ANSWER '$PASSWORD'" "$LOGS/gdm-stand-in.log")"
check "the wrong password did not unlock" \
  "$([ "$(grep -c UNLOCKED "$LOGS/gdm-stand-in.log")" = 1 ] && echo 1 || echo 0)"
echo "  (the prompt with 7 typed characters: $(shot typed))"
[ $failures = 0 ] && echo "gnome lock test: all passed" || echo "gnome lock test: $failures failed"
[ $failures = 0 ]
