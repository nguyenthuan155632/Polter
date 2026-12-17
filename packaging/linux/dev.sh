#!/bin/sh
# Runs a command in the Linux development container, with the repository at /src.
# Set POLTER_CACHE to keep a separate build cache, for example when two builds run at once.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cache=${POLTER_CACHE:-polter-linux-cache}
docker image inspect polter-linux-dev >/dev/null 2>&1 || docker build -t polter-linux-dev "$root/packaging/linux"
exec docker run --rm --init -v "$root:/src" -v "$cache:/cache" \
  -e CARGO_TARGET_DIR=/cache/target -e CARGO_HOME=/cache/cargo \
  polter-linux-dev "$@"
