# Cross-builds the Windows host with MinGW-w64 and runs its tests under Wine. Build it with
# --platform linux/amd64: Wine here needs an x86_64 system.
FROM debian:trixie-slim

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl file git cmake pkg-config python3 nodejs \
      mingw-w64 wine wine64 xvfb xauth xdotool ffmpeg procps \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.99.1 \
      -c rustfmt,clippy -t x86_64-pc-windows-gnu \
    && chmod -R a+rwX /opt/rustup /opt/cargo

RUN useradd -m -u 1000 dev && mkdir -p /cache && chown dev /cache
USER dev
ENV LANG=C.UTF-8 CARGO_BUILD_TARGET=x86_64-pc-windows-gnu \
    CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine \
    WINEDEBUG=-all WINEPREFIX=/home/dev/.wine
WORKDIR /src
