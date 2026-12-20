#!/bin/sh
# Display modes on KDE Plasma; run it inside kde-session.sh. kwin_wayland's virtual output has one
# mode, so a second one is added with kscreen-doctor first; then polter-desktop lists both,
# switches to the new one, and back. KDE offers no virtual display to other programs: the
# portal's virtual source needs a question at the computer each time, comes at a size the
# portal picks, and cannot stream in a container (see kde-test.sh). Results go to $OUT.
set -u
EX=${EXAMPLES:-/cache/target/debug/examples}
OUT=${OUT:-/tmp/out}
mkdir -p "$OUT"
export LC_ALL=C.UTF-8
kscreen-doctor --version 2>/dev/null
kscreen-doctor output.Virtual-0.addCustomMode.1280.800.60000.full >/dev/null 2>&1
printf 'outputs\nmodes main\nmode main 1\noutputs\nmode main 0\noutputs\nadd 800 600\n' |
  "$EX/displays" >"$OUT/kde-displays.log" 2>&1
cat "$OUT/kde-displays.log"
POLTER=${POLTER:-/cache/target/release/polter}
if [ -x "$POLTER" ]; then
  # "Match this screen" and the restore through the host's API, as the viewer asks for them.
  "$POLTER" >"$OUT/host.log" 2>&1 &
  host=$!
  for _ in $(seq 100); do "$POLTER" status >/dev/null 2>&1 && break; sleep 0.2; done
  python3 - >"$OUT/kde-host.log" 2>&1 <<'API'
import json, urllib.request
def api(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:17581" + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None,
                                 headers={"Content-Type": "application/json", "Origin": "http://127.0.0.1:17581"})
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()
def main():
    return api("GET", "/api/status")[1]["displays"][0]
d = main()
print("before", d["id"], d["width"], d["height"], "modes", len(d.get("modes") or []))
print("match", api("POST", f"/api/displays/{d['id']}/mode", {"width": 1280, "height": 800, "hiDPI": False})[0])
d = main()
print("matched", d["width"], d["height"])
print("restore", api("POST", f"/api/displays/{d['id']}/mode", {"restore": True})[0])
d = main()
print("restored", d["width"], d["height"])
API
  kill $host 2>/dev/null
  cat "$OUT/kde-host.log"
fi
python3 - "$OUT" <<'CHECK'
import sys
d = open(f"{sys.argv[1]}/kde-displays.log").read()
ok = True
def check(what, cond):
    global ok
    ok = ok and cond
    print(("PASS " if cond else "FAIL ") + what)
check("modes can be switched, no virtual display", "virtual: false switchable: true" in d)
check("both modes listed", "0:1920x1080@60000* 1:1280x800@60000 can_switch true" in d)
check("switched to 1280x800", "mode main 1: Ok(())" in d and "logical 1280x800 pixels 1280x800" in d)
check("switched back", "mode main 0: Ok(())" in d and d.count("logical 1920x1080 pixels 1920x1080") == 2)
check("adding a virtual display is refused", "add 800x600 hidpi false: Err(" in d)
try:
    h = open(f"{sys.argv[1]}/kde-host.log").read()
    check("the host matched the viewer's 1280x800", "match 200" in h and "matched 1280 800" in h)
    check("the host restored 1920x1080", "restore 200" in h and "restored 1920 1080" in h)
except FileNotFoundError:
    pass
sys.exit(0 if ok else 1)
CHECK
