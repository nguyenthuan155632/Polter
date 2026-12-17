#!/bin/sh
# Real-desktop test of polter-portal on headless GNOME; run it inside gnome-session.sh.
# inputlog.py is the independent witness of input; mutter_shot takes screenshots through
# mutter's own API. Results go to $OUT.
set -u
D=$(cd "$(dirname "$0")" && pwd)
EX=${EXAMPLES:-/cache/target/debug/examples}
OUT=${OUT:-/tmp/out}
mkdir -p "$OUT"
# Unanswered question: the probe gives up after 3 s and withdraws the question.
echo quit | PROBE_TIMEOUT=3 "$EX/portal_probe" >"$OUT/probe-unanswered.log" 2>&1
sleep 1
"$EX/mutter_shot" "$OUT/after-timeout.ppm" >/dev/null

# Refused at the computer: Cancel.
echo quit >/tmp/q0
"$EX/portal_probe" </tmp/q0 >"$OUT/probe-denied.log" 2>&1 &
probe=$!
sleep 3
python3 "$D/desk.py" click ${CANCEL_CLICKS:-1200,434 sleep1 680,328}
wait $probe

# First connection: nobody has approved yet, so the desktop asks. The answer is given by clicking
# the dialog through mutter's own remote desktop API: leave the overview, switch on remote
# interaction, press Share. The witness window opens after that, so the dialog is alone.
mkfifo /tmp/c1
commands() {
  for _ in $(seq 100); do grep -q ready "$OUT/inputlog.log" 2>/dev/null && break; sleep 0.2; done
  sleep 3
  cat <<CMDS
capture 2 $OUT/a
move 0 300 400
sleep 0.3
click 272
sleep 0.3
wheel V 2
scroll 0 30
scrollstop
sleep 0.3
key 30
type Hello, World!\n
type Việt Nam: ạ ả ã ư ơ đ ă â ê ô Ữ ộ ự €\n
sleep 0.5
clipset Clip từ portal 123
combo ffe3 76
sleep 1
combo ffe3 61
combo ffe3 63
sleep 1
cliptypes
clipget
move 0 640 360
click 273
sleep 0.5
keysym ff1b
combo ffe3 ff57
quit
CMDS
}
commands >/tmp/c1 &
"$EX/portal_probe" /tmp/token </tmp/c1 >"$OUT/probe1.log" 2>&1 &
probe=$!
sleep 3
"$EX/mutter_shot" "$OUT/question.ppm" >/dev/null
python3 "$D/desk.py" click ${APPROVE_CLICKS:-1200,434 sleep1 1214,462 1242,328}
python3 "$D/inputlog.py" >"$OUT/inputlog.log" 2>"$OUT/inputlog.err" &
wait $probe

# Second connection with the saved token: no question.
mkfifo /tmp/c2
printf 'type second\\n\nsleep 1\ntype third\\n\ncapture 1\nsleep 2\nclosed\nquit\n' >/tmp/c2 &
PROBE_TIMEOUT=10 "$EX/portal_probe" /tmp/token </tmp/c2 >"$OUT/probe2.log" 2>&1

# Third connection, ended at the computer: the screen sharing indicator in the top bar stops it.
pkill -f inputlog.py
mkfifo /tmp/c3
printf 'capture 4 %s/c\nclosed\ntype x\nquit\n' "$OUT" >/tmp/c3 &
"$EX/portal_probe" /tmp/token </tmp/c3 >"$OUT/probe3.log" 2>&1 &
probe=$!
sleep 2
"$EX/mutter_shot" "$OUT/indicator.ppm" >/dev/null
python3 "$D/desk.py" click ${STOP_CLICKS:-1840,16}
wait $probe
"$EX/mutter_shot" "$OUT/end.ppm" >/dev/null
python3 "$D/check.py" "$OUT"
