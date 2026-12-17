#!/bin/sh
# Builds the Linux release in Docker: x86_64 and aarch64 binaries for glibc 2.35 and newer,
# each as a tar.gz with install.sh and as a .deb, in packaging/build/linux/.
# POLTER_VERSION overrides the version (default: the one in packaging/Info.plist).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
cache=${POLTER_CACHE:-polter-linux-release}
docker image inspect polter-linux-dev >/dev/null 2>&1 || docker build -t polter-linux-dev "$root/packaging/linux"
docker build -q -t polter-linux-release "$here" >/dev/null
docker run --rm --init -v "$root:/src" -v "$cache:/cache" \
  -e CARGO_TARGET_DIR=/cache/target -e CARGO_HOME=/cache/cargo -e POLTER_VERSION="${POLTER_VERSION:-}" \
  polter-linux-release sh /src/packaging/linux/release/package.sh
ls -l "$root/packaging/build/linux"
