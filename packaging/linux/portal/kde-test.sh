#!/bin/sh
# KDE Plasma check, run inside kde-session.sh. kwin_wayland's virtual backend has no GPU render
# node in a container, so it composites with QPainter and its screencast plugin refuses to
# stream ("Unsupported compositing type"); screen sharing cannot start. What this checks:
# the negotiation with xdg-desktop-portal-kde, the unanswered question being withdrawn, the
# pre-granted "kde-authorized" permission skipping the question, and the clear error when the
# desktop cannot start screen sharing.
set -u
EX=${EXAMPLES:-/cache/target/debug/examples}
echo "== unanswered question"
echo quit | PROBE_TIMEOUT=3 "$EX/portal_probe"
echo "== pre-granted permission"
gdbus call --session -d org.freedesktop.impl.portal.PermissionStore \
  -o /org/freedesktop/impl/portal/PermissionStore \
  -m org.freedesktop.impl.portal.PermissionStore.SetPermission kde-authorized true remote-desktop "" '["yes"]' >/dev/null
echo quit | PROBE_TIMEOUT=5 "$EX/portal_probe"
