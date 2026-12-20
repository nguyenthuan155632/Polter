#!/bin/sh
# Runs the Linux host on a small X11 desktop in a container that a phone on the same network
# can reach: the page on port 7444, the picture and sound on UDP ports 47000-47015. Build the
# host first: packaging/linux/dev.sh sh -c 'cd crates/app && cargo build --release'.
# The link to open is printed by: docker exec polter-try /cache/target/release/polter status
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
cache=${POLTER_CACHE:-polter-linux-cache}
# The address other devices reach this computer on; the container only knows its own.
lan=${LAN_IP:-$(ipconfig getifaddr en0 2>/dev/null || hostname -I | cut -d' ' -f1)}
# Over Tailscale too, when this computer is on a tailnet.
ts=$(tailscale ip -4 2>/dev/null | head -1 || true)
advertise=${lan}${ts:+,$ts}
docker image inspect polter-linux-dev >/dev/null 2>&1 || docker build -t polter-linux-dev "$here/.."
docker image inspect polter-linux-try >/dev/null 2>&1 || docker build -t polter-linux-try "$here"
docker rm -f polter-try >/dev/null 2>&1 || true
docker run -d --name polter-try --init \
  -v "$cache:/cache" -v "$here/session.sh:/session.sh:ro" \
  -p 7444:7444/tcp -p 47000-47015:47000-47015/udp \
  -e POLTER_RTC_ADVERTISE="$advertise" -e POLTER_RTC_PORTS=47000-47015 \
  -e SCREEN="${SCREEN:-1600x900}" \
  polter-linux-try sh /session.sh >/dev/null
sleep 5
link=$(docker exec polter-try /cache/target/release/polter status | grep -o 'http://[^ ]*' | head -1)
echo "Started. Open on another device:"
for address in $lan $ts; do
  echo "  $link" | sed "s#//[0-9.]*:7444#//$address:7444#"
done
