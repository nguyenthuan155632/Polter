#!/usr/bin/env python3
"""A small Chrome DevTools Protocol client for the headless browser of the end-to-end tests.

  cdp.py start      start headless Chromium in the background and wait for DevTools
  cdp.py serve      read commands as JSON arrays, one per line, on one connection (so focus
                    emulation lasts); print one JSON result line per command

Commands:
  ["open", URL]                       load URL in the first tab
  ["eval", JS]                        evaluate JS (promises awaited); the result is its value
  ["mouse", TYPE, X, Y, BUTTON, N]    mousePressed|mouseReleased|mouseMoved at CSS pixels
  ["wheel", X, Y, DX, DY]
  ["key", TYPE, CODE, KEY, MODS, CMD] keyDown|keyUp; MODS: 1 Alt 2 Ctrl 4 Meta 8 Shift
  ["insert", TEXT]                    text as an input method commits it
  ["drop", X, Y, FILE]                drags FILE in from outside and drops it at X Y
  ["focus"]                           treat the page as focused (headless pages never are)
  ["platform", NAME]                  report NAME as navigator.platform (MacIntel: a Mac)
  ["grant", ORIGIN]                   allow clipboard access for ORIGIN
  ["shot", FILE]                      PNG of the page
"""
import base64
import json
import os
import subprocess
import sys
import time
import urllib.request

import websocket

PORT = 9222


def target():
    for _ in range(150):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/json") as r:
                pages = [t for t in json.load(r) if t.get("type") == "page"]
            if pages:
                return pages[0]["webSocketDebuggerUrl"]
        except OSError:
            pass
        time.sleep(0.2)
    raise SystemExit("no DevTools page")


class Client:
    def __init__(self, url):
        self.ws = websocket.create_connection(url, timeout=120, suppress_origin=True)
        self.n = 0

    def call(self, method, **params):
        self.n += 1
        self.ws.send(json.dumps({"id": self.n, "method": method, "params": params}))
        while True:
            msg = json.loads(self.ws.recv())
            if msg.get("id") == self.n:
                if "error" in msg:
                    raise RuntimeError(f"{method}: {msg['error']}")
                return msg.get("result", {})


def browser_call(method, **params):
    with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/json/version") as r:
        url = json.load(r)["webSocketDebuggerUrl"]
    return Client(url).call(method, **params)


def start():
    origin = os.environ.get("E2E_ORIGIN", "")
    args = ["chromium", "--headless=new", "--no-sandbox", "--no-first-run",
            f"--remote-debugging-port={PORT}", "--user-data-dir=/tmp/profile",
            "--autoplay-policy=no-user-gesture-required", "--window-size=1280,800",
            "--use-fake-ui-for-media-stream", "--disable-gpu"]
    if origin:
        # The viewer's clipboard needs a secure context; the test origin is plain HTTP.
        args.append(f"--unsafely-treat-insecure-origin-as-secure={origin}")
    log = open("/tmp/chromium.log", "w")
    subprocess.Popen(args + ["about:blank"], stdout=log, stderr=log, start_new_session=True)
    target()


def run(c, argv):
    cmd = argv[0]
    if cmd == "open":
        c.call("Page.enable")
        c.call("Page.navigate", url=argv[1])
    elif cmd == "eval":
        r = c.call("Runtime.evaluate", expression=argv[1], awaitPromise=True, returnByValue=True,
                   userGesture=True)
        if "exceptionDetails" in r:
            d = r["exceptionDetails"]
            return {"error": d.get("exception", {}).get("description") or d.get("text")}
        return r.get("result", {}).get("value")
    elif cmd == "mouse":
        kind, x, y = argv[1], float(argv[2]), float(argv[3])
        button = argv[4] if len(argv) > 4 else "none"
        count = int(argv[5]) if len(argv) > 5 else (0 if kind == "mouseMoved" else 1)
        c.call("Input.dispatchMouseEvent", type=kind, x=x, y=y, button=button, clickCount=count)
    elif cmd == "wheel":
        c.call("Input.dispatchMouseEvent", type="mouseWheel", x=float(argv[1]), y=float(argv[2]),
               deltaX=float(argv[3]), deltaY=float(argv[4]))
    elif cmd == "key":
        kind, code, key, mods = argv[1], argv[2], argv[3], int(argv[4])
        params = dict(type=kind, code=code, key=key, modifiers=mods)
        if kind == "keyDown" and len(key) == 1 and not mods & 6:
            params["text"] = key
        if len(argv) > 5 and argv[5]:
            params["commands"] = [argv[5]]
        c.call("Input.dispatchKeyEvent", **params)
    elif cmd == "insert":
        c.call("Input.insertText", text=argv[1])
    elif cmd == "drop":
        x, y, path = float(argv[1]), float(argv[2]), argv[3]
        data = {"items": [], "files": [path], "dragOperationsMask": 1}
        for kind in ("dragEnter", "dragOver", "drop"):
            c.call("Input.dispatchDragEvent", type=kind, x=x, y=y, data=data)
            time.sleep(0.2)
    elif cmd == "platform":
        # Report another system (navigator.platform), for example MacIntel for a Mac keyboard.
        ua = c.call("Runtime.evaluate", expression="navigator.userAgent", returnByValue=True)
        c.call("Emulation.setUserAgentOverride", userAgent=ua["result"]["value"], platform=argv[1])
    elif cmd == "focus":
        c.call("Emulation.setFocusEmulationEnabled", enabled=True)
    elif cmd == "grant":
        browser_call("Browser.grantPermissions", origin=argv[1],
                     permissions=["clipboardReadWrite", "clipboardSanitizedWrite"])
    elif cmd == "shot":
        r = c.call("Page.captureScreenshot", format="png")
        with open(argv[1], "wb") as f:
            f.write(base64.b64decode(r["data"]))
    else:
        raise RuntimeError(f"unknown command {cmd}")
    return None


def serve():
    c = Client(target())
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            out = {"ok": run(c, json.loads(line))}
        except (RuntimeError, ValueError, OSError, websocket.WebSocketException) as e:
            out = {"error": str(e)}
            if isinstance(e, websocket.WebSocketException) or "closed" in str(e):
                c = Client(target())
        print(json.dumps(out, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    if sys.argv[1:] == ["start"]:
        start()
        print("started")
    elif sys.argv[1:] == ["serve"]:
        serve()
    else:
        raise SystemExit(__doc__)
