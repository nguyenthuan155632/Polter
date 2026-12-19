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
docker image inspect polter-linux-dev >/dev/null 2>&1 || docker build -t polter-linux-dev "$here/.."
docker image inspect polter-linux-try >/dev/null 2>&1 || docker build -t polter-linux-try "$here"
docker rm -f polter-try >/dev/null 2>&1 || true
docker run -d --name polter-try --init \
  -v "$cache:/cache" -v "$here/session.sh:/session.sh:ro" \
  -p 7444:7444/tcp -p 47000-47015:47000-47015/udp \
  -e POLTER_RTC_ADVERTISE="$lan" -e POLTER_RTC_PORTS=47000-47015 \
  -e SCREEN="${SCREEN:-1600x900}" \
  polter-linux-try sh /session.sh >/dev/null
echo "Started. Open the link with $lan in place of the container's address:"
sleep 5
docker exec polter-try /cache/target/release/polter status | grep -o 'http://[^ ]*' | sed "s#//[0-9.]*:7444#//$lan:7444#"
