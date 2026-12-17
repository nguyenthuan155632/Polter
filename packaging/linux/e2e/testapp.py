#!/usr/bin/env python3
"""The independent witness of the end-to-end tests: a full-screen GTK 4 window whose top half
cycles through solid colours (moving video) and whose bottom half holds a text field. It writes
what it receives to files in $E2E_DIR (default /tmp/e2e):

  events.jsonl  pointer motion (desktop coordinates), buttons, scrolling, keys with modifiers
  field.txt     the text field's content after every change
  clip-now.txt  the clipboard text after every clipboard change

and takes the clipboard with the content of clip-set.txt when that file appears. While the file
`freeze` exists the colour stays on the first one, for still-picture comparisons."""
import json
import os
import time

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402

DIR = os.environ.get("E2E_DIR", "/tmp/e2e")
os.makedirs(DIR, exist_ok=True)
PALETTE = [(230, 30, 30), (30, 200, 40), (40, 60, 230), (240, 220, 30), (220, 40, 220), (30, 210, 220)]
events = open(os.path.join(DIR, "events.jsonl"), "a", buffering=1)


def log(**kw):
    kw["t"] = round(time.time(), 3)
    events.write(json.dumps(kw, ensure_ascii=False) + "\n")


def write(name, text):
    tmp = os.path.join(DIR, name + ".tmp")
    with open(tmp, "w") as f:
        f.write(text)
    os.replace(tmp, os.path.join(DIR, name))


def build(app):
    win = Gtk.ApplicationWindow(application=app, title="polter-e2e")
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    area = Gtk.DrawingArea(vexpand=True, hexpand=True)
    state = {"i": 0}

    def draw(_a, cr, _w, _h):
        r, g, b = PALETTE[state["i"]]
        cr.set_source_rgb(r / 255, g / 255, b / 255)
        cr.paint()

    area.set_draw_func(draw)

    def tick():
        frozen = os.path.exists(os.path.join(DIR, "freeze"))
        nxt = 0 if frozen else (state["i"] + 1) % len(PALETTE)
        if nxt != state["i"]:
            state["i"] = nxt
            area.queue_draw()
        return True

    GLib.timeout_add(400, tick)
    box.append(area)
    entry = Gtk.Entry(hexpand=True)
    entry.set_size_request(-1, 60)
    entry.connect("changed", lambda e: write("field.txt", e.get_text()))
    box.append(entry)
    label = Gtk.Label(label="Polter end-to-end test: 0123456789 ABCDEF abcdef")
    label.set_size_request(-1, 300)
    box.append(label)
    win.set_child(box)

    motion = Gtk.EventControllerMotion()
    motion.connect("motion", lambda c, x, y: log(ev="motion", x=round(x, 1), y=round(y, 1)))
    win.add_controller(motion)
    click = Gtk.GestureClick(button=0)
    click.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    click.connect("pressed", lambda g, n, x, y: log(ev="press", button=g.get_current_button(),
                                                   n=n, x=round(x, 1), y=round(y, 1)))
    click.connect("released", lambda g, n, x, y: log(ev="release", button=g.get_current_button()))
    win.add_controller(click)
    scroll = Gtk.EventControllerScroll(flags=Gtk.EventControllerScrollFlags.BOTH_AXES)
    scroll.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    scroll.connect("scroll", lambda c, dx, dy: log(ev="scroll", dx=dx, dy=dy) and False)
    win.add_controller(scroll)
    keys = Gtk.EventControllerKey()
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    keys.connect("key-pressed", lambda c, kv, kc, st: log(
        ev="key", keyval=kv, name=Gdk.keyval_name(kv), state=int(st)) and False)
    win.add_controller(keys)

    clipboard = Gdk.Display.get_default().get_clipboard()

    def got_text(cb, res):
        try:
            text = cb.read_text_finish(res)
        except GLib.Error:
            text = None
        if text is not None:
            write("clip-now.txt", text)

    clipboard.connect("changed", lambda cb: cb.read_text_async(None, got_text))

    def poll_clip():
        path = os.path.join(DIR, "clip-set.txt")
        if os.path.exists(path):
            with open(path) as f:
                text = f.read()
            os.remove(path)
            clipboard.set(text)
            log(ev="clip-set", text=text)
        return True

    GLib.timeout_add(200, poll_clip)
    win.fullscreen()
    win.present()
    entry.grab_focus()
    GLib.timeout_add(800, lambda: log(ev="ready", width=win.get_width(), height=win.get_height()) and False)


app = Gtk.Application(application_id="org.polter.E2E")
app.connect("activate", build)
app.run([])
