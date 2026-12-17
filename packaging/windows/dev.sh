#!/bin/sh
# Runs a command in the Windows cross-build container, with the repository at /src.
# Set POLTER_CACHE to keep a separate build cache, for example when two builds run at once.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cache=${POLTER_CACHE:-polter-windows-cache}
docker image inspect polter-windows-dev >/dev/null 2>&1 || docker build --platform linux/amd64 -t polter-windows-dev "$root/packaging/windows"
exec docker run --rm --init --platform linux/amd64 -v "$root:/src" -v "$cache:/cache" \
  -e LANG=C.UTF-8 -e CARGO_TARGET_DIR=/cache/target -e CARGO_HOME=/cache/cargo \
  polter-windows-dev "$@"
