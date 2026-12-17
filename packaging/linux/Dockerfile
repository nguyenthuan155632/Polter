# Build and test image for the Linux host. Ubuntu 22.04 sets the oldest supported glibc (2.35).
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl file git pkg-config python3 nodejs \
      libopus0 libopenh264-6 libpulse0 \
      libx11-6 libxext6 libxtst6 libxrandr2 libxfixes3 libwayland-client0 libxkbcommon0 \
      xvfb xauth x11-utils x11-xserver-utils xdotool xclip xterm openbox \
      sway foot wl-clipboard wtype grim \
      pulseaudio pulseaudio-utils dbus dbus-x11 ffmpeg procps iproute2 \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.99.1 -c rustfmt,clippy \
    && chmod -R a+rwX /opt/rustup /opt/cargo

RUN useradd -m -u 1000 dev && mkdir -p /run/user/1000 /cache && chown dev /run/user/1000 /cache && chmod 700 /run/user/1000
USER dev
ENV XDG_RUNTIME_DIR=/run/user/1000
WORKDIR /src
