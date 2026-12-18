#!/usr/bin/env python3
"""End-to-end test of the Linux host: a desktop with the host in one container, headless
Chromium with the viewer in another, on their own Docker network. Needs only the docker CLI.

  run.py MODE [--soak MINUTES]      MODE: x11, sway or gnome

Images: polter-e2e-browser and polter-e2e-host[-gnome] (see the Dockerfiles here); the host
binary is taken from the build cache volume ($POLTER_CACHE, default polter-linux-app) at
target/release/polter. Prints a table of the checks; each one passed, failed or not tested.
"""
import json
import os
import random
import subprocess
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
CACHE = os.environ.get("POLTER_CACHE", "polter-linux-app")
NET = "polter-e2e"
HOST = "polter-e2e-host"
BROWSER = "polter-e2e-browser"
VI = "Tiếng Việt có dấu: ắ ẳ ẵ ặ ơ ư đ Ữ"
PALETTE = [(230, 30, 30), (30, 200, 40), (40, 60, 230), (240, 220, 30), (220, 40, 220), (30, 210, 220)]
results = []


def sh(*args, check=True, input=None, timeout=120):
    r = subprocess.run(args, capture_output=True, text=True, input=input, timeout=timeout)
    if check and r.returncode != 0:
        raise RuntimeError(f"{' '.join(args[:4])}...: {r.stderr.strip() or r.stdout.strip()}")
    return r.stdout


def host(cmd, check=True, timeout=60):
    return sh("docker", "exec", HOST, "sh", "-c", f". /tmp/e2e/env 2>/dev/null; {cmd}",
              check=check, timeout=timeout)


def record(name, ok, detail=""):
    state = {True: "passed", False: "failed", None: "not tested"}[ok]
    results.append((name, state, detail))
    print(f"  {name}: {state} {detail}", flush=True)


class Browser:
    def __init__(self):
        self.p = subprocess.Popen(["docker", "exec", "-i", BROWSER, "python3", "/e2e/cdp.py", "serve"],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

    def __call__(self, *cmd):
        self.p.stdin.write(json.dumps(cmd, ensure_ascii=False) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        if not line:
            raise RuntimeError("browser driver ended")
        out = json.loads(line)
        if "error" in out:
            raise RuntimeError(out["error"])
        return out["ok"]

    def js(self, expr):
        v = self("eval", expr)
        if isinstance(v, dict) and set(v) == {"error"}:
            raise RuntimeError(v["error"])
        return v


HELPERS = r"""
window.__e2e = {
  v() { return document.getElementById('remote-video'); },
  rect() {
    const v = this.v(); if (!v || !v.videoWidth) return null;
    const r = v.getBoundingClientRect(), s = Math.min(r.width / v.videoWidth, r.height / v.videoHeight);
    const w = v.videoWidth * s, h = v.videoHeight * s;
    return { x: r.left + (r.width - w) / 2, y: r.top + (r.height - h) / 2, w, h, vw: v.videoWidth, vh: v.videoHeight };
  },
  at(fx, fy) { const r = this.rect(); return [r.x + fx * r.w, r.y + fy * r.h]; },
  canvas() { const v = this.v(), c = document.createElement('canvas'); c.width = v.videoWidth; c.height = v.videoHeight;
    c.getContext('2d').drawImage(v, 0, 0); return c; },
  pixel(fx, fy) { const c = this.canvas(); const d = c.getContext('2d').getImageData(Math.floor(fx * c.width), Math.floor(fy * c.height), 1, 1).data;
    return [d[0], d[1], d[2]]; },
  png() { return this.canvas().toDataURL('image/png'); },
  frames() { const v = this.v(); return v && v.getVideoPlaybackQuality ? v.getVideoPlaybackQuality().totalVideoFrames : 0; },
  async tone() {
    const s = this.v()?.srcObject; const tracks = s ? s.getAudioTracks() : [];
    if (!tracks.length) return { tracks: 0 };
    const ctx = new AudioContext(); await ctx.resume();
    const an = ctx.createAnalyser(); an.fftSize = 8192;
    ctx.createMediaStreamSource(new MediaStream(tracks)).connect(an);
    await new Promise((r) => setTimeout(r, 2000));
    const f = new Float32Array(an.frequencyBinCount); an.getFloatFrequencyData(f);
    let bi = 1; for (let i = 2; i < f.length; i++) if (f[i] > f[bi]) bi = i;
    const td = new Float32Array(an.fftSize); an.getFloatTimeDomainData(td);
    let e = 0; for (const x of td) e += x * x;
    const out = { tracks: tracks.length, hz: bi * ctx.sampleRate / an.fftSize, peakDb: f[bi], rms: Math.sqrt(e / td.length) };
    ctx.close(); return out;
  },
  overlay() { const o = document.getElementById('connect-overlay'); return o && !o.hidden ? document.getElementById('connect-title').textContent : ''; },
};
true
"""


def nearest(rgb):
    d = [sum((a - b) ** 2 for a, b in zip(rgb, p)) ** 0.5 for p in PALETTE]
    i = min(range(len(d)), key=d.__getitem__)
    return i if d[i] < 70 else None


def events_since(t0):
    out = host("cat /tmp/e2e/events.jsonl", check=False)
    evs = []
    for line in out.splitlines():
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if e.get("t", 0) >= t0:
            evs.append(e)
    return evs


def host_time():
    return float(host("date +%s.%N"))


def wait(pred, timeout, step=0.3):
    end = time.time() + timeout
    while time.time() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()


def setup(mode):
    for c in (HOST, BROWSER):
        sh("docker", "rm", "-f", c, check=False)
    if NET not in sh("docker", "network", "ls", "--format", "{{.Name}}").split():
        sh("docker", "network", "create", NET)
    image = "polter-e2e-host-gnome" if mode == "gnome" else "polter-e2e-host"
    sh("docker", "run", "-d", "--name", HOST, "--network", NET, "--shm-size=512m",
       "-v", f"{ROOT}:/src:ro", "-v", f"{CACHE}:/cache:ro", image,
       "/src/packaging/linux/e2e/host-session.sh", mode)
    if not wait(lambda: host("test -f /tmp/e2e/started && grep -q Viewer: /tmp/e2e/host.log && echo y",
                             check=False).strip(), 60):
        print(host("cat /tmp/e2e/host.log /tmp/e2e/direct.log", check=False))
        raise RuntimeError("host did not start")
    ip = sh("docker", "inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", HOST).strip()
    token = host("python3 -c \"import json,glob,re;"
                 "d=json.load(open(glob.glob('/home/*/.config/*/settings.json')[0]));"
                 "s=json.dumps(d);print(re.findall(r'\\\"token\\\": \\\"([0-9a-f]{32})\\\"',s)[0])\"").strip()
    origin = f"http://{ip}:7444"
    sh("docker", "run", "-d", "--name", BROWSER, "--network", NET, "--shm-size=512m",
       "-e", f"E2E_ORIGIN={origin}", "-v", f"{ROOT}/packaging/linux/e2e:/e2e:ro",
       "polter-e2e-browser", "sleep", "infinity")
    sh("docker", "exec", "-e", f"E2E_ORIGIN={origin}", BROWSER, "python3", "/e2e/cdp.py", "start")
    return origin, token


def approve_gnome():
    # Answer the screen sharing question at the computer: switch on remote control, press Share.
    host("python3 /src/packaging/linux/portal/desk.py click 1200,434 sleep1 1214,462 1242,328", check=False)


def main():
    mode = sys.argv[1]
    soak = float(sys.argv[sys.argv.index("--soak") + 1]) if "--soak" in sys.argv else 0
    origin, token = setup(mode)
    print(f"host up ({mode}); viewer {origin}")
    print(host("cat /tmp/e2e/host.log"))
    if mode == "gnome":
        # The host asks for approval at start-up when no approval was saved yet.
        if wait(lambda: "approve the request" in host("cat /tmp/e2e/host.log", check=False), 60):
            time.sleep(3)
            approve_gnome()
            ok = wait(lambda: "approved" in host("cat /tmp/e2e/host.log", check=False), 20)
            record("approval at start-up", bool(ok), "dialog answered through mutter's own API")
        else:
            record("approval at start-up", False, "no question asked")
        host("nohup python3 /src/packaging/linux/e2e/testapp.py >/tmp/e2e/testapp.log 2>&1 &")
        wait(lambda: '"ready"' in host("cat /tmp/e2e/events.jsonl 2>/dev/null", check=False), 20)
    b = Browser()
    b("grant", origin)
    b("focus")
    b("open", f"{origin}/?token={token}")
    time.sleep(2)
    b.js(HELPERS)
    started = time.time()
    shown = wait(lambda: (b.js("(document.getElementById('remote-video')||{}).videoWidth||0") or 0) > 0, 60, 0.5)
    b.js(HELPERS)
    record("connect and first picture", bool(shown), f"{time.time() - started:.1f} s" if shown else b.js("__e2e.overlay()"))
    if not shown:
        b("shot", "/tmp/fail.png")
        return finish(mode)
    rect = b.js("__e2e.rect()")
    ready = [e for e in events_since(0) if e["ev"] == "ready"]
    # Pointer positions are checked in the witness window's coordinates (the full screen).
    W, H = (ready[-1]["width"], ready[-1]["height"]) if ready else (rect["vw"], rect["vh"])
    print("video", rect, "screen", (W, H))

    # Moving video: the witness cycles colours every 400 ms in its top part.
    seen = []
    for _ in range(30):
        seen.append(nearest(b.js("__e2e.pixel(0.5, 0.2)")))
        time.sleep(0.15)
    distinct = {s for s in seen if s is not None}
    record("moving video", len(distinct) >= 3, f"{len(distinct)} of 6 colours in 4.5 s")

    # Still picture against the screen.
    host("touch /tmp/e2e/freeze")
    time.sleep(1.5)
    grab = {"x11": "ffmpeg -loglevel error -y -f x11grab -video_size 1280x720 -i :1 -frames:v 1 /tmp/e2e/screen.png",
            "sway": "grim /tmp/e2e/screen.png",
            # gnome-shell allows its screenshot call only to its own tools; mutter's screen
            # cast API (the portal crate's mutter_shot) is independent of the portal.
            "gnome": "/cache/target/debug/examples/mutter_shot /tmp/e2e/screen.ppm >/dev/null && "
                     "ffmpeg -loglevel error -y -i /tmp/e2e/screen.ppm /tmp/e2e/screen.png"}[mode]
    host(grab, check=False)
    png = b.js("__e2e.png()")
    psnr = compare(png)
    record("picture matches the screen", psnr is not None and psnr >= 25,
           f"PSNR {psnr:.1f} dB, video {rect['vw']}x{rect['vh']}" if psnr is not None else "no screenshot")
    host("rm -f /tmp/e2e/freeze")

    # Sound.
    tone = b.js("__e2e.tone()")
    ok = tone.get("tracks") and abs(tone.get("hz", 0) - 440) < 25 and tone.get("rms", 0) > 0.005
    record("audio received", bool(ok), json.dumps({k: round(v, 3) if isinstance(v, float) else v for k, v in tone.items()}))

    # Pointer.
    t0 = host_time()
    for fx, fy in ((0.2, 0.2), (0.3, 0.25), (0.25, 0.3)):
        x, y = b.js(f"__e2e.at({fx}, {fy})")
        b("mouse", "mouseMoved", x, y)
        time.sleep(0.15)
    time.sleep(0.8)
    moves = [e for e in events_since(t0) if e["ev"] == "motion"]
    last = moves[-1] if moves else None
    want = (0.25 * W, 0.3 * H)
    ok = last and abs(last["x"] - want[0]) <= 4 and abs(last["y"] - want[1]) <= 4
    record("pointer moves", bool(ok), f"at {last and (last['x'], last['y'])}, wanted {want}")
    t0 = host_time()
    x, y = b.js("__e2e.at(0.25, 0.3)")
    for button in ("left", "right", "middle"):
        b("mouse", "mousePressed", x, y, button, 1)
        b("mouse", "mouseReleased", x, y, button, 1)
        time.sleep(0.3)
    b("mouse", "mousePressed", x, y, "left", 1)
    b("mouse", "mouseReleased", x, y, "left", 1)
    b("mouse", "mousePressed", x, y, "left", 2)
    b("mouse", "mouseReleased", x, y, "left", 2)
    time.sleep(0.8)
    presses = [(e["button"], e.get("n")) for e in events_since(t0) if e["ev"] == "press"]
    releases = [e["button"] for e in events_since(t0) if e["ev"] == "release"]
    ok = presses[:3] == [(1, 1), (3, 1), (2, 1)] and (1, 2) in presses and len(releases) >= 5
    record("clicks (left, right, middle, double)", ok, f"presses {presses}")
    t0 = host_time()
    b("wheel", x, y, 0, 120)
    time.sleep(0.3)
    b("wheel", x, y, 0, -120)
    time.sleep(0.3)
    b("wheel", x, y, 120, 0)
    time.sleep(0.8)
    scrolls = [(round(e["dx"], 2), round(e["dy"], 2)) for e in events_since(t0) if e["ev"] == "scroll"]
    down = any(dy > 0 for _, dy in scrolls)
    up = any(dy < 0 for _, dy in scrolls)
    right = any(dx > 0 for dx, _ in scrolls)
    record("scroll (down, up, right)", down and up and right, f"{scrolls[:8]}")

    # Keys and modifiers into the text field (it has focus; the colour area takes none).
    def key(code, k, mods=0):
        b("key", "keyDown", code, k, mods)
        b("key", "keyUp", code, k, mods)

    def field():
        return host("cat /tmp/e2e/field.txt 2>/dev/null", check=False)

    t0 = host_time()
    key("KeyA", "a")
    key("KeyB", "b")
    b("key", "keyDown", "ShiftLeft", "Shift", 8)
    key("KeyC", "C", 8)
    b("key", "keyUp", "ShiftLeft", "Shift", 0)
    time.sleep(0.5)
    typed = field()
    b("key", "keyDown", "ControlLeft", "Control", 2)
    key("KeyA", "a", 2)
    b("key", "keyUp", "ControlLeft", "Control", 0)
    key("KeyX", "x")
    time.sleep(0.6)
    after = field()
    ctrl = [e for e in events_since(t0) if e["ev"] == "key" and e.get("name") in ("a", "A") and e["state"] & 4]
    record("keys and modifiers (Shift, Ctrl+A)", typed.endswith("abC") and after == "x" and bool(ctrl),
           f"typed {typed!r}, after Ctrl+A and x {after!r}")

    # A Mac keyboard: Cmd+A must select all (Ctrl+A on this host), a lone Cmd tap stays Super.
    b("platform", "MacIntel")
    if b.js("navigator.platform") == "MacIntel":
        key("KeyZ", "z")
        b("key", "keyDown", "MetaLeft", "Meta", 4)
        key("KeyA", "a", 4)
        b("key", "keyUp", "MetaLeft", "Meta", 0)
        key("KeyY", "y")
        time.sleep(0.6)
        record("Cmd+A from a Mac keyboard selects all", field() == "y", f"field {field()!r}")
    else:
        record("Cmd+A from a Mac keyboard selects all", None, "platform override not applied")
    b("platform", "Linux x86_64")

    # Vietnamese into the text field, as an input method on the viewer commits it.
    b("key", "keyDown", "ControlLeft", "Control", 2)
    key("KeyA", "a", 2)
    b("key", "keyUp", "ControlLeft", "Control", 0)
    key("Backspace", "Backspace")
    time.sleep(0.4)
    b.js("document.getElementById('text-sink').focus(); true")
    b("insert", VI)
    got = wait(lambda: field() == VI and field(), 10)
    record("Vietnamese text into a text field", got == VI, f"{field()!r}")
    b.js("document.getElementById('text-sink').blur(); document.getElementById('remote-stage').focus(); true")

    # Clipboard, host to viewer.
    mark = f"host clipboard {random.randint(1000, 9999)} Việt"
    host(f"printf %s '{mark}' > /tmp/e2e/clip-set.txt")
    got = wait(lambda: b.js("navigator.clipboard.readText().catch(e => 'ERR ' + e.message)") == mark and mark, 10)
    record("clipboard host to viewer", got == mark,
           repr(b.js("navigator.clipboard.readText().catch(e => 'ERR ' + e.message)")))

    # Clipboard, viewer to host: copy in the browser, then paste on the host (Ctrl+V).
    mark = f"viewer clipboard {random.randint(1000, 9999)} Đà Nẵng"
    b.js(f"navigator.clipboard.writeText({json.dumps(mark)}).then(() => true)")
    x, y = b.js("__e2e.at(0.5, 0.2)")
    b("mouse", "mousePressed", x, y, "left", 1)
    b("mouse", "mouseReleased", x, y, "left", 1)
    b("key", "keyDown", "ControlLeft", "Control", 2)
    b("key", "keyDown", "KeyV", "v", 2, "paste")
    b("key", "keyUp", "KeyV", "v", 2)
    b("key", "keyUp", "ControlLeft", "Control", 0)
    got = wait(lambda: host("cat /tmp/e2e/clip-now.txt 2>/dev/null", check=False) == mark and mark, 10)
    record("clipboard viewer to host", got == mark,
           f"host clipboard {host('cat /tmp/e2e/clip-now.txt 2>/dev/null', check=False)!r}, field {field()!r}")

    # File upload by dropping a file on the picture.
    name = f"upload-{random.randint(10000, 99999)}.bin"
    sh("docker", "exec", BROWSER, "sh", "-c", f"head -c 3000000 /dev/urandom > /tmp/{name}")
    want = sh("docker", "exec", BROWSER, "sha256sum", f"/tmp/{name}").split()[0]
    x, y = b.js("__e2e.at(0.5, 0.5)")
    b("drop", x, y, f"/tmp/{name}")
    found = wait(lambda: host(f"sha256sum ~/Downloads/{name} 2>/dev/null", check=False).split()[:1] == [want], 30, 1)
    record("file upload (drop on the picture)", bool(found), f"3 MB to ~/Downloads, sha256 {'matches' if found else 'missing'}")

    # Vietnamese into a terminal.
    term = {"x11": "xterm -fullscreen -e sh -c 'cat > /tmp/e2e/term.txt'",
            "sway": "foot --fullscreen sh -c 'cat > /tmp/e2e/term.txt'",
            "gnome": "foot --fullscreen sh -c 'cat > /tmp/e2e/term.txt'"}[mode]
    host(f"rm -f /tmp/e2e/term.txt; nohup {term} >/tmp/e2e/term.log 2>&1 &")
    time.sleep(3)
    x, y = b.js("__e2e.at(0.5, 0.5)")
    b("mouse", "mousePressed", x, y, "left", 1)
    b("mouse", "mouseReleased", x, y, "left", 1)
    time.sleep(0.5)
    b.js("document.getElementById('text-sink').focus(); true")
    b("insert", VI)
    time.sleep(1.5)
    b.js("document.getElementById('text-sink').blur(); document.getElementById('remote-stage').focus(); true")
    key("Enter", "Enter")
    got = wait(lambda: host("cat /tmp/e2e/term.txt 2>/dev/null", check=False) == VI + "\n" and True, 10)
    record("Vietnamese text into a terminal", bool(got),
           repr(host("cat /tmp/e2e/term.txt 2>/dev/null", check=False)))
    host("pkill -f 'cat > /tmp/e2e/term.txt'; pkill xterm; pkill foot", check=False)
    time.sleep(1)

    if mode == "x11":
        share_one_window(b, origin, token)

    # Reconnect after the network drops.
    before = b.js("__e2e.frames()")
    sh("docker", "network", "disconnect", NET, BROWSER)
    time.sleep(10)
    sh("docker", "network", "connect", NET, BROWSER)
    t = time.time()

    def flowing():
        try:
            b.js(HELPERS)
            # The witness changes colour every 400 ms; the host sends frames on change.
            f1 = b.js("__e2e.frames()")
            time.sleep(3)
            return b.js("__e2e.frames()") > f1 + 3
        except RuntimeError:
            return False
    ok = wait(flowing, 60, 1)
    record("reconnect after the network dropped for 10 s", bool(ok),
           f"video flowing again after {time.time() - t:.0f} s (frames before {before})" if ok else b.js("__e2e.overlay()"))

    if soak:
        run_soak(b, soak)
    return finish(mode)


def api(path, out="print(body.decode())"):
    """GET of the host's own API on its loopback port, as a program on the host would ask."""
    script = (f"import urllib.request;body=urllib.request.urlopen('http://127.0.0.1:17581{path}').read();{out}")
    return host(f'python3 -c "{script}"', check=False)


def share_one_window(b, origin, token):
    """Window sharing (X11 only): an xterm of the first palette colour is shared alone through
    the viewer's window address, takes clicks and keys while the witness had the focus, and the
    whole display comes back once it is closed."""
    title = "polter-e2e-window"
    host(f"rm -f /tmp/e2e/window.txt; nohup xterm -T {title} -bg '#e61e1e' -fg '#e61e1e' "
         "-geometry 60x16+200+150 -e sh -c 'cat > /tmp/e2e/window.txt' >/tmp/e2e/window.log 2>&1 &")

    def listed():
        try:
            rows = json.loads(api("/api/windows") or "{}").get("windows", [])
        except ValueError:
            return None
        return next((r for r in rows if r.get("title") == title), None)

    row = wait(listed, 20)
    record("window listed", bool(row), f"{row['app']} {row['width']}x{row['height']} on {row['displayId']}"
           if row else api("/api/windows")[:200])
    if not row:
        return
    magic = api(f"/api/windows/{row['id']}/thumbnail?width=200", "print(body[:3].hex())").strip()
    record("window still", magic == "ffd8ff", f"starts with {magic}")

    # The witness takes the focus back: the first click has to bring the xterm forward.
    host("xdotool search --name '^polter-e2e$' windowactivate", check=False)
    b("open", f"{origin}/display/{row['displayId']}/window/{row['id']}?token={token}")
    time.sleep(2)
    b.js(HELPERS)
    want = (row["width"] & ~1, row["height"] & ~1)

    def at_size(size):
        r = b.js("__e2e.rect()")
        return r if r and (r["vw"], r["vh"]) == size else None

    shown = wait(lambda: at_size(want), 30, 0.5)
    last = b.js("__e2e.rect()")
    record("one window shared at its size", bool(shown),
           f"video {last and (last['vw'], last['vh'])}, window {want}")
    if not shown:
        b("shot", "/tmp/window-fail.png")
        return
    colour = nearest(b.js("__e2e.pixel(0.5, 0.5)"))
    record("the picture is the window", colour == 0, f"centre colour {colour}")

    x, y = b.js("__e2e.at(0.5, 0.5)")
    b("mouse", "mousePressed", x, y, "left", 1)
    b("mouse", "mouseReleased", x, y, "left", 1)
    time.sleep(0.5)
    for code, k in (("KeyO", "o"), ("KeyK", "k"), ("Enter", "Enter")):
        b("key", "keyDown", code, k, 0)
        b("key", "keyUp", code, k, 0)
    typed = wait(lambda: host("cat /tmp/e2e/window.txt 2>/dev/null", check=False) == "ok\n" and True, 10)
    active = host("xdotool getactivewindow getwindowname", check=False).strip()
    record("click and keys go to the shared window", bool(typed),
           f"typed {host('cat /tmp/e2e/window.txt 2>/dev/null', check=False)!r}, active {active!r}")

    host("pkill -f 'cat > /tmp/e2e/window.txt'", check=False)
    back = wait(lambda: (b.js("__e2e.rect()") or {}).get("vw", 0) > want[0] and b.js("__e2e.rect()"), 30, 0.5)
    record("whole display again once the window closed", bool(back),
           f"video {back and (back['vw'], back['vh'])}")


def compare(png_data_url):
    import base64
    data = base64.b64decode(png_data_url.split(",", 1)[1])
    p = subprocess.run(["docker", "exec", "-i", BROWSER, "sh", "-c", "cat > /tmp/video.png"], input=data)
    if p.returncode:
        return None
    shot = subprocess.run(["docker", "exec", HOST, "cat", "/tmp/e2e/screen.png"], capture_output=True).stdout
    if not shot:
        return None
    subprocess.run(["docker", "exec", "-i", BROWSER, "sh", "-c", "cat > /tmp/screen.png"], input=shot)
    script = (
        "from PIL import Image\nimport math\n"
        "v=Image.open('/tmp/video.png').convert('RGB');s=Image.open('/tmp/screen.png').convert('RGB').resize(v.size)\n"
        "a=v.tobytes();b=s.tobytes();n=len(a)\n"
        "mse=sum((a[i]-b[i])**2 for i in range(0,n,7))/len(range(0,n,7))\n"
        "print(99.0 if mse==0 else 10*math.log10(255*255/mse))\n")
    out = sh("docker", "exec", BROWSER, "python3", "-c", script)
    return float(out.strip())


def run_soak(b, minutes):
    pid = host("cat /tmp/e2e/host.pid").strip()
    hz = int(host("getconf CLK_TCK").strip())
    samples = []
    end = time.time() + minutes * 60
    prev = None
    while time.time() < end:
        stat = host(f"cat /proc/{pid}/stat").split(")")[-1].split()
        ticks = int(stat[11]) + int(stat[12])
        rss = int(host(f"grep VmRSS /proc/{pid}/status").split()[1])
        now = time.time()
        frames = b.js("__e2e.frames()")
        if prev:
            cpu = (ticks - prev[1]) / hz / (now - prev[0]) * 100
            samples.append((now, rss, cpu, frames))
            print(f"  soak {len(samples):3d}: RSS {rss / 1024:.1f} MiB, CPU {cpu:.1f} %, frames {frames}", flush=True)
        prev = (now, ticks)
        time.sleep(60)
    if not samples:
        return
    rss = [s[1] for s in samples]
    cpu = [s[2] for s in samples]
    grew = (rss[-1] - rss[0]) / 1024
    flowing = samples[-1][3] > samples[0][3]
    record(f"{minutes:.0f}-minute session", flowing,
           f"RSS {rss[0] / 1024:.1f} -> {rss[-1] / 1024:.1f} MiB (max {max(rss) / 1024:.1f}, +{grew:.1f}), "
           f"CPU mean {sum(cpu) / len(cpu):.1f} % max {max(cpu):.1f} % of one core")


def finish(mode):
    print(host("tail -30 /tmp/e2e/host.log", check=False))
    print(f"\n{mode} results")
    for name, state, detail in results:
        print(f"| {name} | {state} | {detail} |")
    if os.environ.get("E2E_KEEP") != "1":
        for c in (HOST, BROWSER):
            sh("docker", "rm", "-f", c, check=False)
    return 0


if __name__ == "__main__":
    sys.exit(main())
