#!/bin/sh
# Inside a throwaway container of some distribution, as root: installs the tools the check
# needs, then as a normal user installs the release with install.sh and checks the program:
# without a desktop it says why it cannot run, under Xvfb it starts, serves the viewer, lists
# the display and stops on SIGTERM. Usage: distro-check.sh TARBALL
set -u
tarball=$1
if command -v apt-get >/dev/null; then
  apt-get update -qq >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq xvfb curl procps >/dev/null 2>&1
elif command -v dnf >/dev/null; then
  dnf install -y -q xorg-x11-server-Xvfb curl procps-ng >/dev/null 2>&1
elif command -v pacman >/dev/null; then
  # The download sandbox fails under CPU emulation; this container is thrown away anyway.
  pacman -Sy --noconfirm --quiet --disable-sandbox xorg-server-xvfb curl procps-ng >/dev/null 2>&1
fi
id tester >/dev/null 2>&1 || useradd -m tester
cp "$tarball" /home/tester/
chown tester /home/tester/*
su tester -s /bin/sh -c '
set -u
cd ~ && tar xzf ./*.tar.gz && dir=$(ls -d polter-*/ | head -1)
"./$dir/install.sh" 2>&1 | sed "s/^/install: /"
p=~/.local/bin/polter
printf "glibc: "; ldd --version 2>&1 | head -1
echo "--- without a desktop:"; env -u DISPLAY -u WAYLAND_DISPLAY "$p" >/tmp/nodesk.log 2>&1; echo "exit $?"; tail -1 /tmp/nodesk.log
Xvfb :7 -screen 0 1600x900x24 -nolisten tcp >/dev/null 2>&1 &
for _ in $(seq 100); do [ -S /tmp/.X11-unix/X7 ] && break; sleep 0.2; done
echo "--- under Xvfb:"
DISPLAY=:7 "$p" >/tmp/host.log 2>&1 &
host=$!
for _ in $(seq 60); do curl -s -o /dev/null http://127.0.0.1:17581/ && break; sleep 0.5; done
code=$(curl -s -o /tmp/index.html -w "%{http_code}" http://127.0.0.1:17581/)
echo "viewer: HTTP $code, $(wc -c </tmp/index.html) bytes, title: $(grep -o "<title>[^<]*" /tmp/index.html | cut -c8-)"
"$p" status 2>&1 | grep -E "^(Host|Desktop|Displays|  -)" | head -6
kill -TERM $host; wait $host; echo "host exit on SIGTERM: $?"
sed "s/^/host: /" /tmp/host.log | grep -v "^host: \[OpenH264\]"
"./$dir/install.sh" --uninstall
'
