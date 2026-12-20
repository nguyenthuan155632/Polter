#!/bin/sh
# Input through EIS (ConnectToEIS) on headless GNOME; run it inside gnome-session.sh with two
# monitors:
#   PORTAL_MONITORS="1920x1080 1280x720" gnome-session.sh gnome-eis-test.sh
# Checks Caps Lock following the viewer, Vietnamese text, keys, scrolling, clicks at the right
# point on the first monitor, a pointer move on the second (seen in its cursor metadata), and a
# click on a virtual display made by the probe. inputlog.py windows are the witnesses.
set -u
D=$(cd "$(dirname "$0")" && pwd)
EX=${EXAMPLES:-/cache/target/debug/examples}
OUT=${OUT:-/tmp/out}
mkdir -p "$OUT"
VIET="Việt Nam: ạ ả ã ư ơ đ ă â ê ô Ữ ộ ự €"
mkfifo /tmp/e1
commands() {
  for _ in $(seq 100); do grep -q ready "$OUT/eis-witness.log" 2>/dev/null && break; sleep 0.2; done
  sleep 2
  cat <<CMDS
streams
move 0 300 400
sleep 0.3
click 272
sleep 0.3
caps
setcaps 1
sleep 0.2
key 30
type abc 1!\n
setcaps 1
setcaps 0
key 30
type $VIET\n
sleep 0.5
wheel V 2
scroll 0 30
scrollstop
sleep 0.3
move 0 1000 700
sleep 0.3
click 273
sleep 0.3
keysym ff1b
CMDS
  # The second monitor's stream: its cursor metadata must show the pointer where it was sent.
  second=$(grep -o "STREAM Stream { id: [0-9]*" "$OUT/eis-probe.log" | sed -n 2p | grep -o "[0-9]*$")
  echo "move ${second:-0} 100 200"
  echo "capture 1"
  # A virtual display made here: its own witness opens on it once the pointer is there.
  echo "vmon 1280 800"
  echo "sleep 2"
  echo "vmove 200 300"
  # The commands above are only queued: the witness starts once the probe moved the pointer.
  for _ in $(seq 300); do grep -q "OK vmove" "$OUT/eis-probe.log" 2>/dev/null && break; sleep 0.2; done
  touch /tmp/vmon-ready
  for _ in $(seq 100); do grep -q ready "$OUT/eis-witness2.log" 2>/dev/null && break; sleep 0.2; done
  sleep 1
  echo "vmove 200 300"
  echo "sleep 0.3"
  echo "click 272"
  echo "sleep 0.5"
  echo "quit"
}
commands >/tmp/e1 &
"$EX/portal_probe" /tmp/token </tmp/e1 >"$OUT/eis-probe.log" 2>&1 &
probe=$!
sleep 3
python3 "$D/desk.py" click ${MULTI_CLICKS:-1200,434 sleep1 1214,462 876,694 1086,668 1242,328}
python3 "$D/inputlog.py" >"$OUT/eis-witness.log" 2>/dev/null &
w1=$!
for _ in $(seq 300); do [ -e /tmp/vmon-ready ] && break; sleep 0.2; done
sleep 1
INPUTLOG_ID=org.polter.InputLog2 python3 "$D/inputlog.py" >"$OUT/eis-witness2.log" 2>/dev/null &
w2=$!
wait $probe
kill $w1 $w2 2>/dev/null
python3 - "$OUT" "$VIET" <<'PY'
import json, re, sys
out, viet = sys.argv[1], sys.argv[2]
failed = 0
def check(name, ok, detail=""):
    global failed
    failed += 0 if ok else 1
    print(("PASS " if ok else "FAIL ") + name + (f"  [{detail}]" if detail and not ok else ""))
def events(name):
    try:
        return [json.loads(l) for l in open(f"{out}/{name}", encoding="utf-8") if l.startswith("{")]
    except OSError:
        return []
p = open(f"{out}/eis-probe.log", encoding="utf-8").read()
w1, w2 = events("eis-witness.log"), events("eis-witness2.log")
texts = [e["text"] for e in w1 if e["ev"] == "text"]
check("input goes through EIS", "eis=true" in p, p[:300])
check("Caps Lock starts off", "CAPS Some(false)" in p)
check("Caps Lock follows the viewer on and off", p.count("SETCAPS Some(true)") == 2 and "SETCAPS Some(false)" in p,
      [l for l in p.splitlines() if "CAPS" in l])
want = "Aabc 1!\na" + viet + "\n"
check("keys under Caps Lock, typed text and Vietnamese arrive exactly", want in texts, repr(texts[-1] if texts else None))
check("left click at 300,400", any(e["ev"] == "press" and e["button"] == 1 and (e["x"], e["y"]) == (300.0, 400.0) for e in w1))
check("right click at 1000,700", any(e["ev"] == "press" and e["button"] == 3 and (e["x"], e["y"]) == (1000.0, 700.0) for e in w1))
check("wheel clicks", sum(1 for e in w1 if e["ev"] == "scroll" and e["unit"] == 0 and e["dy"] > 0) >= 2)
check("smooth scroll as with fingers", any(e["ev"] == "scroll" and e["unit"] == 1 and e["dy"] == 30.0 for e in w1))
check("the second monitor's cursor is where it was sent", re.search(r"cursor visible=true at 100,200", p) is not None,
      re.findall(r"cursor visible=\w+ at [\d,-]+", p))
ready2 = [e for e in w2 if e["ev"] == "ready"]
check("the second witness is on the virtual display", ready2 and (ready2[0]["width"], ready2[0]["height"]) == (1280, 800), ready2)
check("left click on the virtual display at 200,300",
      any(e["ev"] == "press" and e["button"] == 1 and (e["x"], e["y"]) == (200.0, 300.0) for e in w2),
      [e for e in w2 if e["ev"] == "press"])
check("no input command failed", "ERR " not in p, [l for l in p.splitlines() if l.startswith("ERR")])
print("ALL PASSED" if failed == 0 else f"{failed} FAILED")
sys.exit(1 if failed else 0)
PY
