#!/bin/sh
# Runs inside the release image (see build.sh).
set -eu
cd /src
version=${POLTER_VERSION:-$(sed -n '/CFBundleShortVersionString/{n;s/.*<string>\(.*\)<\/string>.*/\1/p;}' packaging/Info.plist)}
export POLTER_VERSION=$version
out=/src/packaging/build/linux
rm -rf "$out" && mkdir -p "$out"
work=$(mktemp -d)
release=packaging/linux/release
for arch in x86_64 aarch64; do
  target=$arch-unknown-linux-gnu
  (cd crates/app && cargo build --release --locked --target "$target")
  bin=/cache/target/$target/release/polter
  # Fails the build if a symbol needs a glibc newer than 2.35 (Ubuntu 22.04, Debian 12: 2.36).
  newest=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)
  if [ "$(printf 'GLIBC_2.35\n%s\n' "$newest" | sort -V | tail -1)" != GLIBC_2.35 ]; then
    echo "$arch needs $newest, newer than 2.35" >&2
    exit 1
  fi
  "$arch-linux-gnu-strip" -o "$work/polter-$arch" "$bin"

  # tar.gz: the program, install.sh and the files it installs.
  name=polter-$version-linux-$arch
  mkdir -p "$work/$name/share"
  cp "$work/polter-$arch" "$work/$name/polter"
  cp $release/install.sh "$work/$name/"
  cp $release/polter.service.in $release/polter.desktop.in $release/polter-host.desktop.in "$work/$name/share/"
  cp web/assets/polter-icon-512.png "$work/$name/share/polter.png"
  cp LICENSE "$work/$name/"
  tar -C "$work" --owner=0 --group=0 -czf "$out/$name.tar.gz" "$name"

  # .deb: the same files in system places; the user service is installed but not enabled.
  deb_arch=$([ "$arch" = x86_64 ] && echo amd64 || echo arm64)
  pkg=$work/deb-$arch
  mkdir -p "$pkg/DEBIAN" "$pkg/usr/bin" "$pkg/usr/lib/systemd/user" "$pkg/usr/share/applications" \
    "$pkg/usr/share/icons/hicolor/512x512/apps" "$pkg/usr/share/doc/polter"
  install -m 755 "$work/polter-$arch" "$pkg/usr/bin/polter"
  sed 's|@BIN@|/usr/bin/polter|g' $release/polter.service.in >"$pkg/usr/lib/systemd/user/polter.service"
  sed 's|@BIN@|/usr/bin/polter|g' $release/polter.desktop.in >"$pkg/usr/share/applications/polter.desktop"
  sed 's|@BIN@|/usr/bin/polter|g' $release/polter-host.desktop.in >"$pkg/usr/share/applications/polter-host.desktop"
  cp web/assets/polter-icon-512.png "$pkg/usr/share/icons/hicolor/512x512/apps/polter.png"
  cp LICENSE "$pkg/usr/share/doc/polter/copyright"
  size=$(du -sk "$pkg/usr" | cut -f1)
  cat >"$pkg/DEBIAN/control" <<CONTROL
Package: polter
Version: $version
Architecture: $deb_arch
Maintainer: Polter <https://github.com/nguyenthuan155632/Polter>
Installed-Size: $size
Depends: libc6 (>= 2.35)
Recommends: libopenh264-8 | libopenh264-7 | libopenh264-6, libopus0, libpulse0, libpipewire-0.3-0
Suggests: tailscale
Section: net
Priority: optional
Homepage: https://github.com/nguyenthuan155632/Polter
Description: Remote desktop host for your own devices
 Shares this computer's screen, sound, keyboard, mouse, clipboard and files with a
 web browser on your other devices, over Tailscale or the local network.
 Start it with: systemctl --user enable --now polter
CONTROL
  dpkg-deb --root-owner-group --build "$pkg" "$out/polter_${version}_$deb_arch.deb" >/dev/null
done
rm -rf "$work"
