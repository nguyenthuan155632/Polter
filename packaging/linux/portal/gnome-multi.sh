#!/bin/sh
# Two-monitor test on headless GNOME: run as
#   PORTAL_MONITORS="1920x1080 1280x720" gnome-session.sh gnome-multi.sh
# Both monitors are picked in the question; both streams must deliver frames of their own size.
set -u
D=$(cd "$(dirname "$0")" && pwd)
EX=${EXAMPLES:-/cache/target/debug/examples}
OUT=${OUT:-/tmp/out}
mkdir -p "$OUT"
mkfifo /tmp/m1
printf 'streams\ncapture 6 %s/m\nquit\n' "$OUT" >/tmp/m1 &
"$EX/portal_probe" </tmp/m1 >"$OUT/multi.log" 2>&1 &
probe=$!
sleep 3
python3 "$D/desk.py" click ${MULTI_CLICKS:-1200,434 sleep1 1214,462 876,694 1086,668 1242,328}
wait $probe
cat "$OUT/multi.log"
