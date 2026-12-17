#!/usr/bin/env python3
"""Checks the results of gnome-test.sh (or kde-test.sh) against what the witness saw."""
import json
import re
import subprocess
import sys

out = sys.argv[1]
desktop = sys.argv[2] if len(sys.argv) > 2 else "gnome"
VIET = "Việt Nam: ạ ả ã ư ơ đ ă â ê ô Ữ ộ ự €"
failed = 0


def check(name, ok, detail=""):
    global failed
    failed += 0 if ok else 1
    print(("PASS " if ok else "FAIL ") + name + (f"  [{detail}]" if detail and not ok else ""))


def read(name):
    try:
        with open(f"{out}/{name}", encoding="utf-8") as f:
            return f.read()
    except OSError:
        return ""


p1, p2, p3 = read("probe1.log"), read("probe2.log"), read("probe3.log")
events = [json.loads(line) for line in read("inputlog.log").splitlines() if line.startswith("{")]
texts = [e["text"] for e in events if e["ev"] == "text"]

check("unanswered question ends with NotApproved", "OPEN-ERROR NotApproved" in read("probe-unanswered.log"))
check("refusal at the computer ends with Denied", "OPEN-ERROR Denied" in read("probe-denied.log"), read("probe-denied.log"))
check("first open asks at the computer", "WAITING" in p1 and "OPENED" in p1, p1[:200])
check("first open gives a restore token", "persistent=true" in p1 and "token=true" in p1)
check("capture delivers BGRX frames", re.search(r"first frame after \d+ ms \d+x\d+ stride \d+", p1) is not None)
check("cursor arrives as metadata with a shape", re.search(r"cursor visible=true at \d+,\d+ shape=Some", p1) is not None)
check("pointer moves to 300,400", any(e["ev"] == "motion" and (e["x"], e["y"]) == (300.0, 400.0) for e in events))
check("left click at 300,400", any(e["ev"] == "press" and e["button"] == 1 and (e["x"], e["y"]) == (300.0, 400.0) for e in events))
check("right click", any(e["ev"] == "press" and e["button"] == 3 for e in events))
check("wheel clicks", sum(1 for e in events if e["ev"] == "scroll" and e["unit"] == 0 and e["dy"] > 0) >= 2)
check("smooth scroll", any(e["ev"] == "scroll" and e["unit"] == 1 and e["dy"] == 30.0 for e in events))
want = "aHello, World!\n" + VIET + "\nClip từ portal 123"
check("typed and pasted text arrives exactly", want in texts, repr(texts[-1] if texts else None))
check("clipboard read returns the application's copy", f"CLIP Some({json.dumps(want, ensure_ascii=False)})" in p1,
      [l for l in p1.splitlines() if l.startswith("CLIP")])
check("second open is silent with the token", "OPENED" in p2 and "WAITING" not in p2, p2[:200])
check("typing right after a silent open loses nothing", any(t.endswith("second\nthird\n") for t in texts))
check("closing at the computer is reported", "EVENT Closed" in p3 and "CLOSED true" in p3)
check("capture ends when the session closes", "Ended(SessionClosed)" in p3)
check("input after close fails cleanly", "ERR type SessionClosed" in p3)
psnr = subprocess.run(["ffmpeg", "-hide_banner", "-i", f"{out}/c-{re.search(r'STREAM Stream { id: (\d+)', p3).group(1) if 'STREAM' in p3 else 0}.ppm",
                       "-i", f"{out}/indicator.ppm", "-lavfi", "psnr", "-f", "null", "-"],
                      capture_output=True, text=True).stderr
m = re.search(r"average:([\d.inf]+)", psnr)
value = float(m.group(1)) if m else 0.0
check("captured frame matches mutter's own screenshot (PSNR >= 30 dB)", value >= 30.0, f"psnr {value}")
print(f"{'ALL PASSED' if failed == 0 else f'{failed} FAILED'}")
sys.exit(1 if failed else 0)
