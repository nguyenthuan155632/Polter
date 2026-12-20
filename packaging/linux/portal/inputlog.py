#!/usr/bin/env python3
"""A full-screen GTK 4 window that prints, as JSON lines, the input it receives: pointer motion
(window = desktop logical coordinates), buttons, scrolling, keys and the text of its text view.
It is the independent witness for the input tests."""
import json
import os
import sys
import time

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk  # noqa: E402


def out(**kw):
    kw["t"] = round(time.time(), 3)
    print(json.dumps(kw, ensure_ascii=False), flush=True)


def build(app):
    win = Gtk.ApplicationWindow(application=app, title="inputlog")
    view = Gtk.TextView()
    win.set_child(view)
    motion = Gtk.EventControllerMotion()
    motion.connect("motion", lambda c, x, y: out(ev="motion", x=round(x, 1), y=round(y, 1)))
    win.add_controller(motion)
    click = Gtk.GestureClick(button=0)
    click.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    click.connect("pressed", lambda g, n, x, y: out(ev="press", button=g.get_current_button(),
                                                   x=round(x, 1), y=round(y, 1)))
    click.connect("released", lambda g, n, x, y: out(ev="release", button=g.get_current_button()))
    win.add_controller(click)
    flags = Gtk.EventControllerScrollFlags.BOTH_AXES
    scroll = Gtk.EventControllerScroll(flags=flags)
    scroll.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)

    def on_scroll(c, dx, dy):
        unit = c.get_unit()
        out(ev="scroll", dx=dx, dy=dy, unit=int(unit) if unit is not None else -1)
        return False
    scroll.connect("scroll", on_scroll)
    win.add_controller(scroll)
    keys = Gtk.EventControllerKey()
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    keys.connect("key-pressed", lambda c, kv, kc, st: out(ev="key", keyval=kv, keycode=kc) and False)
    win.add_controller(keys)
    buf = view.get_buffer()
    buf.connect("changed", lambda b: out(ev="text", text=b.get_text(b.get_start_iter(), b.get_end_iter(), True)))
    win.fullscreen()
    win.present()
    GLib.timeout_add(500, lambda: out(ev="ready", width=win.get_width(), height=win.get_height()) and False)


# INPUTLOG_ID lets a second witness run beside the first.
app = Gtk.Application(application_id=os.environ.get("INPUTLOG_ID", "org.polter.InputLog"))
app.connect("activate", build)
sys.exit(app.run([]))
