#!/bin/sh
# Runs a check inside kde-session.sh in a small virtual machine, for what a container cannot
# show: KWin composites with OpenGL only on a DRM device, and Docker gives none (no /dev/dri),
# so its screencast and virtual outputs refuse to work there. The machine boots the
# polter-portal-desktop image as its disk with an Ubuntu kernel, loads vgem (a render node),
# and lets KWin draw with Mesa's software OpenGL. No KVM is needed (QEMU emulates the CPU).
# KWin's permission checks stay on, as on a real desktop.
#
# Usage, from the repository root after building the examples and the release host with
# POLTER_CACHE=$CACHE packaging/linux/dev.sh:
#   CACHE=polter-linux-cache packaging/linux/portal/kde-vm.sh packaging/linux/portal/kde-displays.sh
# Results go to $OUT (default ./target/kde-vm). The images kde-vm-guest and kde-vm-runner and the
# volume kde-vm-disk are made on the first run; remove them when done.
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
cache=${CACHE:-polter-linux-cache}
out=${OUT:-$root/target/kde-vm}
script=${1:?usage: kde-vm.sh SCRIPT}
mkdir -p "$out"
case $(uname -m) in
arm64 | aarch64) arch=aarch64 ;;
*) arch=x86_64 ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if ! docker image inspect kde-vm-guest >/dev/null 2>&1; then
  docker image inspect polter-portal-desktop >/dev/null 2>&1 ||
    docker build -t polter-portal-desktop "$root/packaging/linux/portal"
  cat >"$work/Dockerfile" <<'EOF'
FROM polter-portal-desktop
USER root
RUN apt-get update && apt-get install -y --no-install-recommends linux-image-generic kmod \
      libkscreen-bin wayland-utils && rm -rf /var/lib/apt/lists/*
EOF
  docker build -t kde-vm-guest "$work"
fi
if ! docker image inspect kde-vm-runner >/dev/null 2>&1; then
  qemu=qemu-system-arm
  [ $arch = x86_64 ] && qemu=qemu-system-x86
  printf 'FROM ubuntu:26.04\nRUN apt-get update && apt-get install -y --no-install-recommends %s e2fsprogs zstd python3 && rm -rf /var/lib/apt/lists/*\n' \
    $qemu >"$work/Dockerfile"
  docker build -t kde-vm-runner "$work"
fi
if ! docker run --rm -v kde-vm-disk:/vm kde-vm-runner test -s /vm/disk.img; then
  # The image's files become an ext4 disk; the kernel is taken out of it (arm64: the raw Image
  # inside the EFI application, which QEMU boots directly).
  id=$(docker create kde-vm-guest)
  docker export "$id" | docker run --rm -i -v kde-vm-disk:/vm kde-vm-runner sh -c '
    set -e
    mkdir /fs && tar -xf - -C /fs
    mkdir -p /fs/src /fs/cache /fs/out
    cp /fs/boot/vmlinuz-* /vm/vmlinuz
    python3 - <<PY
import gzip, subprocess
d = open("/vm/vmlinuz", "rb").read()
if d[56:60] == b"ARMd" or d[0x202:0x206] == b"HdrS":
    open("/vm/kernel", "wb").write(d)
else:
    z = d.find(b"\x28\xb5\x2f\xfd")
    g = d.find(b"\x1f\x8b\x08")
    if z >= 0 and (g < 0 or z < g):
        image = subprocess.run(["zstd", "-d", "-q", "-c"], input=d[z:], capture_output=True).stdout
    else:
        image = gzip.GzipFile(fileobj=__import__("io").BytesIO(d[g:])).read()
    assert image[56:60] == b"ARMd", "no kernel image found"
    open("/vm/kernel", "wb").write(image)
PY
    truncate -s 8G /vm/disk.img
    mkfs.ext4 -q -d /fs /vm/disk.img'
  docker rm "$id" >/dev/null
fi

cat >"$out/init.sh" <<EOF
#!/bin/sh
# PID 1 of the machine.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
mount -t sysfs sys /sys
mkdir -p /dev/pts /dev/shm
mount -t devpts devpts /dev/pts
mount -t tmpfs tmpfs /dev/shm
mount -t tmpfs tmpfs /run
mount -t tmpfs tmpfs /tmp
chmod 1777 /tmp /dev/shm
for t in src cache; do mount -t 9p -o trans=virtio,version=9p2000.L,msize=524288 \$t /\$t; done
modprobe vgem
chmod 666 /dev/dri/*
python3 -c '
import socket, fcntl, struct
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
flags = struct.unpack("16sH14s", fcntl.ioctl(s, 0x8913, struct.pack("16sH14s", b"lo", 0, b"")))[1]
fcntl.ioctl(s, 0x8914, struct.pack("16sH14s", b"lo", flags | 1, b""))'
mkdir -p /run/user/1000 && chown 1000:1000 /run/user/1000 && chmod 700 /run/user/1000
cd /src
setpriv --reuid=1000 --regid=1000 --clear-groups env HOME=/tmp XDG_RUNTIME_DIR=/run/user/1000 \\
  PATH=\$PATH OUT=/tmp/out KWIN_WAYLAND_NO_PERMISSION_CHECKS=0 QT_LOGGING_RULES=js.info=true \\
  sh -c 'sh packaging/linux/portal/kde-session.sh sh $script; echo "exit \$?"' 2>&1 | tee /tmp/run.log >/dev/console
# The shared folder takes files from root only.
cp -r /tmp/run.log /tmp/out/. /tmp/portal-logs/kwin.log /out/ 2>/dev/null
sync
echo o >/proc/sysrq-trigger
EOF
chmod 777 "$out"
mount="mount -t proc proc /proc; mount -t devtmpfs dev /dev; modprobe 9pnet_virtio; modprobe 9p; mount -t 9p -o trans=virtio,version=9p2000.L out /out; exec sh /out/init.sh"
if [ $arch = aarch64 ]; then
  machine="qemu-system-aarch64 -M virt -cpu max,pauth-impdef=on" console=ttyAMA0
else
  machine="qemu-system-x86_64 -M q35 -cpu max" console=ttyS0
fi
docker run --rm -v kde-vm-disk:/vm -v "$out:/out" -v "$root:/src:ro" -v "$cache:/cache:ro" kde-vm-runner \
  $machine -accel tcg,thread=multi -smp "$(getconf _NPROCESSORS_ONLN)" -m 6G -nographic -no-reboot -nic none \
  -kernel /vm/kernel -drive file=/vm/disk.img,format=raw,if=virtio \
  -virtfs local,path=/out,mount_tag=out,security_model=none \
  -virtfs local,path=/src,mount_tag=src,security_model=none,readonly=on \
  -virtfs local,path=/cache,mount_tag=cache,security_model=none,readonly=on \
  -append "root=/dev/vda rw console=$console quiet init=/bin/sh -- -c \"$mount\"" >"$out/console.log" 2>&1
cat "$out/run.log"
tail -1 "$out/run.log" | grep -q "^exit 0$"
