#!/usr/bin/env python3
"""A stand-in for GDM on the private system bus, for lock screen tests of headless GNOME.

gnome-shell offers its lock screen only when GDM answers (LoginManager.canLock), and its unlock
prompt asks GDM to check the password through a reauthentication channel. This stand-in opens
that channel, asks for a password, and accepts the one in LOCK_PASSWORD; every answer it gets is
written to stdout, so a test sees exactly what reached the prompt.

  gdm-stand-in.py            (DBUS_SYSTEM_BUS_ADDRESS names the private system bus)

gnome-shell also needs /run/systemd/seats to exist (see the Dockerfile). The last step of a real
unlock, GDM asking logind to unlock the session and logind telling gnome-shell, has no stand-in:
the shell's prompt shows the password as being checked and the lock screen stays.
"""
import os
import tempfile
import warnings

from gi.repository import Gio, GLib

warnings.simplefilter("ignore", DeprecationWarning)

PASSWORD = os.environ.get("LOCK_PASSWORD", "polter-pass")

MANAGER_XML = """<node><interface name="org.gnome.DisplayManager.Manager">
<method name="RegisterDisplay"><arg name="details" type="a{ss}" direction="in"/></method>
<method name="RegisterSession"><arg name="details" type="a{sv}" direction="in"/></method>
<method name="OpenSession"><arg name="address" type="s" direction="out"/></method>
<method name="OpenReauthenticationChannel"><arg name="username" type="s" direction="in"/>
<arg name="address" type="s" direction="out"/></method>
<property name="Version" type="s" access="read"/>
</interface></node>"""

VERIFIER_XML = """<node><interface name="org.gnome.DisplayManager.UserVerifier">
<method name="EnableExtensions"><arg name="extensions" type="as" direction="in"/></method>
<method name="BeginVerification"><arg name="service_name" type="s" direction="in"/></method>
<method name="BeginVerificationForUser"><arg name="service_name" type="s" direction="in"/>
<arg name="username" type="s" direction="in"/></method>
<method name="AnswerQuery"><arg name="service_name" type="s" direction="in"/>
<arg name="answer" type="s" direction="in"/></method>
<method name="Cancel"/>
<signal name="ConversationStarted"><arg name="service_name" type="s"/></signal>
<signal name="ConversationStopped"><arg name="service_name" type="s"/></signal>
<signal name="ReauthenticationStarted"><arg name="pid_of_caller" type="i"/></signal>
<signal name="Info"><arg name="service_name" type="s"/><arg name="info" type="s"/></signal>
<signal name="Problem"><arg name="service_name" type="s"/><arg name="problem" type="s"/></signal>
<signal name="InfoQuery"><arg name="service_name" type="s"/><arg name="query" type="s"/></signal>
<signal name="SecretInfoQuery"><arg name="service_name" type="s"/><arg name="query" type="s"/></signal>
<signal name="Reset"/>
<signal name="ServiceUnavailable"><arg name="service_name" type="s"/><arg name="message" type="s"/></signal>
<signal name="VerificationFailed"><arg name="service_name" type="s"/></signal>
<signal name="VerificationComplete"><arg name="service_name" type="s"/></signal>
</interface></node>"""

SESSION_PATH = "/org/gnome/DisplayManager/Session"
VERIFIER = Gio.DBusNodeInfo.new_for_xml(VERIFIER_XML).interfaces[0]
servers = []
connections = []


def say(*words):
    print(*words, flush=True)


def emit(conn, signal, *args):
    sig = "(" + "".join("s" if isinstance(a, str) else "i" for a in args) + ")"
    conn.emit_signal(None, SESSION_PATH, VERIFIER.name, signal,
                     GLib.Variant(sig, args) if args else None)


def ask(conn, service):
    emit(conn, "ConversationStarted", service)
    emit(conn, "SecretInfoQuery", service, "Password:")


def verifier_call(conn, sender, path, iface, method, params, invocation):
    args = params.unpack()
    if method in ("BeginVerification", "BeginVerificationForUser"):
        service = args[0]
        invocation.return_value(None)
        say("BEGIN", service)
        if service == "gdm-password":
            GLib.idle_add(lambda: ask(conn, service) and False)
        else:
            GLib.idle_add(lambda: emit(conn, "ServiceUnavailable", service, "") and False)
        return
    if method == "AnswerQuery":
        service, answer = args
        invocation.return_value(None)
        say("ANSWER", repr(answer))
        if answer == PASSWORD:
            emit(conn, "VerificationComplete", service)
            say("UNLOCKED")
        else:
            emit(conn, "Problem", service, "Sorry, that didn't work. Please try again.")
            emit(conn, "VerificationFailed", service)
            emit(conn, "ConversationStopped", service)
        return
    say("CALL", method)
    invocation.return_value(None)


def new_connection(server, conn):
    connections.append(conn)
    conn.connect("closed", lambda c, remote, error: say("CLOSED", remote, error and error.message))
    conn.register_object(SESSION_PATH, VERIFIER, verifier_call, None, None)
    return True


def open_channel():
    guid = Gio.dbus_generate_guid()
    folder = tempfile.mkdtemp(prefix="gdm-stand-in-")
    server = Gio.DBusServer.new_sync(f"unix:dir={folder}", Gio.DBusServerFlags.AUTHENTICATION_ALLOW_ANONYMOUS,
                                     guid, None, None)
    server.connect("new-connection", new_connection)
    server.start()
    servers.append(server)
    return server.get_client_address()


def manager_call(conn, sender, path, iface, method, params, invocation):
    if method in ("OpenReauthenticationChannel", "OpenSession"):
        address = open_channel()
        say("CHANNEL", method, address)
        invocation.return_value(GLib.Variant("(s)", (address,)))
        return
    invocation.return_value(None)


def manager_get(conn, sender, path, iface, name):
    return GLib.Variant("s", "50.0")


bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
manager = Gio.DBusNodeInfo.new_for_xml(MANAGER_XML).interfaces[0]
bus.register_object("/org/gnome/DisplayManager/Manager", manager, manager_call, manager_get, None)
Gio.bus_own_name_on_connection(bus, "org.gnome.DisplayManager", Gio.BusNameOwnerFlags.NONE,
                               lambda *a: say("READY"), None)
GLib.MainLoop().run()
