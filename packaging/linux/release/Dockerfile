# Release build image: the development image (Ubuntu 22.04, glibc 2.35) plus a cross
# toolchain for the other architecture, so one aarch64 or x86_64 machine builds both, for
# glibc 2.35 and newer.
FROM polter-linux-dev
USER root
RUN if [ "$(dpkg --print-architecture)" = arm64 ]; then cross="gcc-x86-64-linux-gnu libc6-dev-amd64-cross"; \
    else cross="gcc-aarch64-linux-gnu libc6-dev-arm64-cross"; fi \
    && apt-get update && apt-get install -y --no-install-recommends $cross binutils dpkg-dev \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu \
    && chmod -R a+rwX /opt/rustup /opt/cargo
USER dev
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
