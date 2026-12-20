#!/bin/sh
# Display modes and virtual displays on KDE Plasma; run it inside kde-session.sh. kwin_wayland's
# virtual output has one mode, so a second one is added with kscreen-doctor first; then
# polter-desktop lists both, switches to the new one, and back.
# Virtual displays are KWin virtual outputs, which KWin makes only while it composites with
# OpenGL: in a plain container it falls back to QPainter (no render node), so adding one must
# be refused; in kde-vm.sh (vgem gives a render node) it must work: made at a phone's size,
# given scale 2, resized, carrying a window, listed by the host and removed with it. KWin gives
# its virtual display protocols only to programs a .desktop file names in Exec, so the hidden
# entry of the package (polter-host.desktop.in) is installed for each program run here.
# Results go to $OUT.
set -u
D=$(cd "$(dirname "$0")" && pwd)
EX=${EXAMPLES:-/cache/target/debug/examples}
POLTER=${POLTER:-/cache/target/release/polter}
OUT=${OUT:-/tmp/out}
mkdir -p "$OUT"
export LC_ALL=C.UTF-8
apps=${XDG_DATA_HOME:-$HOME/.local/share}/applications
menus=${XDG_CONFIG_HOME:-$HOME/.config}/menus
mkdir -p "$apps" "$menus"
# A Plasma install has a menu; without one KDE's program list (KSycoca) stays empty.
[ -e "$menus/applications.menu" ] || cat >"$menus/applications.menu" <<'MENU'
<!DOCTYPE Menu PUBLIC "-//freedesktop//DTD Menu 1.0//EN" "http://www.freedesktop.org/standards/menu-spec/menu-1.0.dtd">
<Menu><Name>Applications</Name><DefaultAppDirs/><DefaultDirectoryDirs/><Include><All/></Include></Menu>
MENU
for bin in "$EX/displays" "$EX/kwin_virtual" "$EX/capture_probe" "$POLTER"; do
  sed "s|@BIN@|$bin|g" "$D/../release/polter-host.desktop.in" >"$apps/polter-host-$(basename "$bin").desktop"
done
kbuildsycoca6 >/dev/null 2>&1
sleep 2
kscreen-doctor --version 2>/dev/null
gl=$(gdbus call --session -d org.kde.KWin -o /Compositor -m org.freedesktop.DBus.Properties.Get \
  org.kde.kwin.Compositing compositingType 2>/dev/null | grep -c "'gl")
echo "OpenGL compositing: $gl"
kscreen-doctor output.Virtual-0.addCustomMode.1280.800.60000.full >/dev/null 2>&1
printf 'outputs\nmodes main\nmode main 1\noutputs\nmode main 0\noutputs\nadd 800 600\noutputs\nremove\n' |
  "$EX/displays" >"$OUT/kde-displays.log" 2>&1
cat "$OUT/kde-displays.log"

if [ "$gl" = 1 ]; then
  echo "== KWin virtual output"
  timeout 120 "$EX/kwin_virtual" 1170 2532 1 "$OUT" >"$OUT/kwin-virtual.log" 2>&1
  cat "$OUT/kwin-virtual.log"
  echo "== polter-desktop: phone size at scale 2, a window moved onto it, resized, removed"
  rm -f /tmp/moved
  printf 'add 390 844 hidpi\noutputs\nwait /tmp/moved\nadd 800 600\noutputs\nremove\noutputs\n' |
    timeout 180 "$EX/displays" >"$OUT/kde-virtual.log" 2>&1 &
  displays=$!
  for _ in $(seq 150); do grep -q "^add 390x844" "$OUT/kde-virtual.log" && break; sleep 0.2; done
  kscreen-doctor -o 2>/dev/null | grep -a -A4 Polter | grep -a -E "Output|Geometry|Scale" >"$OUT/kde-kscreen.log"
  foot -e sleep 60 >/dev/null 2>&1 &
  foot=$!
  sleep 3
  # A KWin script sends the window to the virtual output; a second one reports where it is.
  cat >/tmp/move.js <<'JS'
const target = workspace.screens.find(o => o.name.indexOf("Polter") >= 0);
console.info("POLTERJS target", target ? target.name : "none");
for (const w of workspace.windowList()) {
    if (w.normalWindow && target) workspace.sendClientToScreen(w, target);
}
JS
  cat >/tmp/where.js <<'JS'
for (const w of workspace.windowList()) {
    if (w.normalWindow) console.info("POLTERJS window on", w.output.name, "at", w.frameGeometry.x, w.frameGeometry.y);
}
JS
  for js in move where; do
    id=$(gdbus call --session -d org.kde.KWin -o /Scripting -m org.kde.kwin.Scripting.loadScript /tmp/$js.js polter-$js | tr -dc 0-9)
    gdbus call --session -d org.kde.KWin -o "/Scripting/Script$id" -m org.kde.kwin.Script.run >/dev/null
    sleep 1.5
  done
  touch /tmp/moved
  wait $displays
  kill $foot 2>/dev/null
  cat "$OUT/kde-virtual.log" "$OUT/kde-kscreen.log"
  grep -a POLTERJS "${PORTAL_LOGS:-/tmp/portal-logs}/kwin.log" | tee "$OUT/kde-window.log"
  echo "== polter-media capture of the virtual display"
  timeout 120 "$EX/capture_probe" --virtual 640x480 "dump:$OUT/probe-virtual.bgrx" >"$OUT/probe.log" 2>&1
  grep -E "virtual display|first picture|dump" "$OUT/probe.log"
fi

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
  if [ "$gl" = 1 ]; then
    timeout 60 "$POLTER" display add --width 390 --height 844 --hidpi >>"$OUT/kde-host.log" 2>&1
    python3 - >>"$OUT/kde-host.log" 2>&1 <<'API'
import json, urllib.request
s = json.load(urllib.request.urlopen("http://127.0.0.1:17581/api/status", timeout=20))
for d in s["displays"]:
    if d.get("isVirtual"):
        print("listed virtual", d["id"], d["name"], d["width"], d["height"], d["pixelWidth"], d["pixelHeight"])
API
    kill -9 $host
    sleep 2
    echo "outputs after the host died: $(kscreen-doctor -o 2>/dev/null | grep -a -c Polter)" >>"$OUT/kde-host.log"
    "$POLTER" >"$OUT/host2.log" 2>&1 &
    host=$!
    for _ in $(seq 100); do "$POLTER" status >/dev/null 2>&1 && break; sleep 0.2; done
    for _ in $(seq 50); do kscreen-doctor -o 2>/dev/null | grep -a -q Polter && break; sleep 0.2; done
    echo "outputs after a restart: $(kscreen-doctor -o 2>/dev/null | grep -a -c Polter)" >>"$OUT/kde-host.log"
    timeout 60 "$POLTER" display remove >>"$OUT/kde-host.log" 2>&1
    echo "outputs after remove: $(kscreen-doctor -o 2>/dev/null | grep -a -c Polter)" >>"$OUT/kde-host.log"
  fi
  kill $host 2>/dev/null
  cat "$OUT/kde-host.log"
fi
python3 - "$OUT" "$gl" <<'CHECK'
import os, sys
out, gl = sys.argv[1], sys.argv[2] == "1"
d = open(f"{out}/kde-displays.log").read()
ok = True
def check(what, cond):
    global ok
    ok = ok and cond
    print(("PASS " if cond else "FAIL ") + what)
def read(name):
    p = f"{out}/{name}"
    return open(p).read() if os.path.exists(p) else ""
check("modes can be switched", "switchable: true" in d)
check("both modes listed", "0:1920x1080@60000* 1:1280x800@60000 can_switch true" in d)
check("switched to 1280x800", "mode main 1: Ok(())" in d and "logical 1280x800 pixels 1280x800" in d)
check("switched back", "mode main 0: Ok(())" in d and d.count("logical 1920x1080 pixels 1920x1080") >= 2)
if not gl:
    check("no virtual display without OpenGL compositing", "virtual: false" in d)
    check("adding a virtual display is refused", "add 800x600 hidpi false: Err(" in d)
else:
    check("virtual displays offered", "virtual: true" in d)
    check("added at 800x600", "add 800x600 hidpi false: Ok(" in d and "Virtual-Polter-display" in d
          and "logical 800x600 pixels 800x600" in d)
    k = read("kwin-virtual.log")
    check("KWin output made", "virtual output Virtual-Polter-test size (1170, 2532)" in k)
    check("pointer reached it", "cursor at Some((100, 120))" in k)
    check("its picture came", "frame 1170x2532" in k)
    v = read("kde-virtual.log")
    check("phone size at scale 2", "logical 390x844 pixels 780x1688" in v)
    check("made again at 800x600", "logical 800x600 pixels 800x600" in v)
    check("removed", v.rstrip().endswith("virtual display: None"))
    check("a window moved onto it", "POLTERJS window on Virtual-Polter-display" in read("kde-window.log"))
    check("polter-media captured it", "first picture 640x480" in read("probe.log"))
h = read("kde-host.log")
if h:
    check("the host matched the viewer's 1280x800", "match 200" in h and "matched 1280 800" in h)
    check("the host restored 1920x1080", "restore 200" in h and "restored 1920 1080" in h)
    if gl:
        check("the host lists its virtual display", "listed virtual virtual Polter Display 390 844 780 1688" in h)
        check("KWin removed it when the host died", "outputs after the host died: 0" in h)
        check("a restarted host made it again", "outputs after a restart: 1" in h)
        check("display remove removed it", "outputs after remove: 0" in h)
sys.exit(0 if ok else 1)
CHECK
