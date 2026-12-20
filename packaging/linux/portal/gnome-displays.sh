#!/bin/sh
# Displays on headless GNOME; run it inside gnome-session.sh. Checks, through Mutter's own APIs:
# the monitor and mode list, a mode switch, a virtual monitor made at a phone's size, resized,
# carrying the pointer and a window moved onto it, then removed; and the same through
# polter-desktop and, when $POLTER is built, the host's `polter display add/remove` and status.
# mutter_shot takes the pictures independently of the code under test. Results go to $OUT.
set -u
D=$(cd "$(dirname "$0")" && pwd)
EX=${EXAMPLES:-/cache/target/debug/examples}
POLTER=${POLTER:-/cache/target/release/polter}
OUT=${OUT:-/tmp/out}
mkdir -p "$OUT"

echo "== Mutter virtual monitor"
"$EX/mutter_virtual" 1170 2532 1280 800 "$OUT" >"$OUT/mutter-virtual.log" 2>&1
cat "$OUT/mutter-virtual.log"

echo "== polter-desktop"
mkfifo /tmp/d1
cat >/tmp/d1 <<STEPS &
outputs
modes main
mode main 0
add 600 1000 hidpi
outputs
wait /tmp/moved
add 800 600
outputs
wait /tmp/shot2
remove
outputs
STEPS
"$EX/displays" </tmp/d1 >"$OUT/displays.log" 2>&1 &
displays=$!
for _ in $(seq 150); do grep -q "^add 600x1000" "$OUT/displays.log" && break; sleep 0.2; done
sleep 1
conn=$(grep -o "^output Meta-[1-9]" "$OUT/displays.log" | head -1 | cut -d' ' -f2)
# A window on the main monitor, sent to the virtual one with GNOME's own shortcut.
foot -e sh -c 'echo on the virtual display; sleep 120' >/dev/null 2>&1 &
sleep 3
python3 "$D/desk.py" keys super+shift+Right >/dev/null
sleep 1.5
"$EX/mutter_shot" "$OUT/virtual-window.ppm" 1 "$conn" >/dev/null
"$EX/mutter_shot" "$OUT/main-after-move.ppm" 1 Meta-0 >/dev/null
touch /tmp/moved
for _ in $(seq 150); do grep -q "^add 800x600" "$OUT/displays.log" && break; sleep 0.2; done
sleep 1
"$EX/mutter_shot" "$OUT/virtual-resized.ppm" 1 "$conn" >/dev/null
touch /tmp/shot2
wait $displays
cat "$OUT/displays.log"

echo "== capture through polter-media"
"$EX/capture_probe" --virtual 1170x2532 "dump:$OUT/probe-virtual.bgrx" >"$OUT/probe.log" 2>&1
grep -E "virtual display|first picture|dump" "$OUT/probe.log"

if [ -x "$POLTER" ]; then
  echo "== host"
  "$POLTER" >"$OUT/host.log" 2>&1 &
  host=$!
  for _ in $(seq 100); do "$POLTER" status >/dev/null 2>&1 && break; sleep 0.2; done
  "$POLTER" display add --width 1170 --height 2532 >"$OUT/host-add.log" 2>&1
  cat "$OUT/host-add.log"
  "$POLTER" status >"$OUT/host-status.log" 2>&1
  grep -i -E "display|virtual" "$OUT/host-status.log"
  "$POLTER" display remove >"$OUT/host-remove.log" 2>&1
  cat "$OUT/host-remove.log"
  "$POLTER" status >"$OUT/host-status-after.log" 2>&1
  kill $host 2>/dev/null
fi
pkill foot 2>/dev/null
python3 - "$OUT" <<'CHECK'
import sys
out = sys.argv[1]


def ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    head = data.split(b"\n", 3)
    w, h = (int(v) for v in head[1].split())
    return w, h, head[3]


def colours(path):
    w, h, px = ppm(path)
    return w, h, len({px[i:i + 3] for i in range(0, len(px), 3 * 7)})


ok = True
def check(what, cond):
    global ok
    ok = ok and cond
    print(("PASS " if cond else "FAIL ") + what)

log = open(f"{out}/mutter-virtual.log").read()
check("Mutter made a virtual monitor of 1170x2532", "1170x2532@60.000*" in log)
check("the stream delivered its picture", "frame 1170x2532" in log)
import re
check("the pointer reached the virtual monitor",
      any(a == b for a, b in re.findall(r"pointer_move to (\(\d+, \d+\)): Ok\(\(\)\), cursor at Some\((\(\d+, \d+\))\)", log)))
check("Mutter resized it to 1280x800", "resized: true" in log and "frame 1280x800" in log)
check("removing it left only the main monitor", log.rsplit("removed:", 1)[-1].count("monitor ") == 1)
d = open(f"{out}/displays.log").read()
check("polter-desktop offers virtual displays and modes", "virtual: true switchable: true" in d)
check("the main monitor lists its modes", "modes main: 0:1920x1080@60000*" in d)
check("switching to the current mode works", "mode main 0: Ok(())" in d)
check("a HiDPI virtual display is 600x1000 logical, 1200x2000 pixels",
      "logical 600x1000 pixels 1200x2000" in d)
check("resized to 800x600 at scale 1", "logical 800x600 pixels 800x600" in d)
check("removed", "remove: Ok(())" in d and d.rstrip().endswith("virtual display: None"))
w, h, n = colours(f"{out}/virtual-window.ppm")
check(f"a window was moved onto the virtual display ({w}x{h}, {n} colours)", (w, h) == (1200, 2000) and n > 4)
w, h, n = colours(f"{out}/virtual-resized.ppm")
check(f"the resized display shows {w}x{h}", (w, h) == (800, 600))
probe = open(f"{out}/probe.log").read()
check("polter-media captured the virtual display", "first picture 1170x2532" in probe)
try:
    add = open(f"{out}/host-add.log").read()
    check("the host made the display", "1170x2532" in add)
    check("the host removed it", "removed" in open(f"{out}/host-remove.log").read())
except FileNotFoundError:
    pass
sys.exit(0 if ok else 1)
CHECK
