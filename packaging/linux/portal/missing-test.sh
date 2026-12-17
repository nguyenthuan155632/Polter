#!/bin/sh
# Real-bus tests of the "no portal" answers: a session bus without any portal service, and
# xdg-desktop-portal running for a desktop that has no RemoteDesktop backend.
set -u
EX=${EXAMPLES:-/cache/target/debug/examples}
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
cat >/tmp/bare.conf <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path=$XDG_RUNTIME_DIR/bare</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>
CONF
dbus-daemon --config-file=/tmp/bare.conf --fork
echo "== bus without portal"
DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bare "$EX/portal_probe" </dev/null
echo "== no session bus"
DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent "$EX/portal_probe" </dev/null
dbus-daemon --session --fork --address=unix:path=$XDG_RUNTIME_DIR/bus
echo "== portal without a RemoteDesktop backend (XDG_CURRENT_DESKTOP=sway)"
XDG_CURRENT_DESKTOP=sway DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus "$EX/portal_probe" </dev/null
