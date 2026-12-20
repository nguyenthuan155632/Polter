#!/usr/bin/env python3
"""Test helpers for the headless GNOME session, through gnome-shell's and mutter's own D-Bus APIs
(independent of the portal under test).

  desk.py screenshot FILE.png       full screen picture with the cursor
  desk.py keys NAME|0xHEX|sleepS ...  key presses through org.gnome.Mutter.RemoteDesktop;
                                    a+b+c holds a and b while c is pressed (super+shift+Right)
  desk.py click X,Y ...             left clicks at desktop coordinates, same API
"""
import sys
import time

from gi.repository import Gio, GLib

KEYS = {"Return": 0xFF0D, "Tab": 0xFF09, "space": 0x20, "Left": 0xFF51, "Up": 0xFF52,
        "Right": 0xFF53, "Down": 0xFF54, "Escape": 0xFF1B, "ShiftTab": 0xFE20,
        "super": 0xFFEB, "shift": 0xFFE1, "ctrl": 0xFFE3, "alt": 0xFFE9}

bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)


def call(dest, path, iface, method, args=None):
    return bus.call_sync(dest, path, iface, method, args, None, Gio.DBusCallFlags.NONE, 10000, None)


def screenshot(path):
    # gnome-shell lets the owner of this name take screenshots.
    owned = []
    Gio.bus_own_name_on_connection(bus, "org.gnome.Screenshot", Gio.BusNameOwnerFlags.NONE,
                                   lambda *a: owned.append(1), None)
    ctx = GLib.MainContext.default()
    for _ in range(200):
        if owned:
            break
        ctx.iteration(False)
        time.sleep(0.01)
    r = call("org.gnome.Shell.Screenshot", "/org/gnome/Shell/Screenshot",
             "org.gnome.Shell.Screenshot", "Screenshot", GLib.Variant("(bbs)", (True, False, path)))
    print(r.unpack())


def keys(names):
    rd = "org.gnome.Mutter.RemoteDesktop"
    session = call(rd, "/org/gnome/Mutter/RemoteDesktop", rd, "CreateSession").unpack()[0]
    call(rd, session, rd + ".Session", "Start")
    for n in names:
        if n.startswith("sleep"):
            time.sleep(float(n[5:]))
            continue
        combo = [int(p, 16) if p.startswith("0x") else KEYS[p] for p in n.split("+")]
        for k in combo:
            call(rd, session, rd + ".Session", "NotifyKeyboardKeysym", GLib.Variant("(ub)", (k, True)))
            time.sleep(0.05)
        for k in reversed(combo):
            call(rd, session, rd + ".Session", "NotifyKeyboardKeysym", GLib.Variant("(ub)", (k, False)))
            time.sleep(0.05)
    call(rd, session, rd + ".Session", "Stop")


def click(points):
    rd = "org.gnome.Mutter.RemoteDesktop"
    sc = "org.gnome.Mutter.ScreenCast"
    session = call(rd, "/org/gnome/Mutter/RemoteDesktop", rd, "CreateSession").unpack()[0]
    sid = call(rd, session, "org.freedesktop.DBus.Properties", "Get",
               GLib.Variant("(ss)", (rd + ".Session", "SessionId"))).unpack()[0]
    cast = call(sc, "/org/gnome/Mutter/ScreenCast", sc, "CreateSession",
                GLib.Variant("(a{sv})", ({"remote-desktop-session-id": GLib.Variant("s", sid)},))).unpack()[0]
    stream = call(sc, cast, sc + ".Session", "RecordMonitor",
                  GLib.Variant("(sa{sv})", ("", {}))).unpack()[0]
    call(rd, session, rd + ".Session", "Start")
    time.sleep(0.5)
    for p in points:
        if p.startswith("sleep"):
            time.sleep(float(p[5:]))
            continue
        x, y = (float(v) for v in p.split(","))
        call(rd, session, rd + ".Session", "NotifyPointerMotionAbsolute", GLib.Variant("(sdd)", (stream, x, y)))
        time.sleep(0.1)
        for down in (True, False):
            call(rd, session, rd + ".Session", "NotifyPointerButton", GLib.Variant("(ib)", (0x110, down)))
            time.sleep(0.05)
        time.sleep(0.3)
    call(rd, session, rd + ".Session", "Stop")


if __name__ == "__main__":
    if sys.argv[1] == "screenshot":
        screenshot(sys.argv[2])
    elif sys.argv[1] == "keys":
        keys(sys.argv[2:])
    elif sys.argv[1] == "click":
        click(sys.argv[2:])
