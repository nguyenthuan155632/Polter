# Desktop test image for crates/portal: real GNOME (gnome-shell headless) and KDE (kwin_wayland virtual)
# sessions with xdg-desktop-portal and PipeWire. Test binaries are built in the main dev image and run here.
FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates dbus-daemon dbus-bin libglib2.0-bin procps psmisc python3 python3-gi gir1.2-glib-2.0 \
      gnome-shell gsettings-desktop-schemas dconf-cli dconf-gsettings-backend libgl1-mesa-dri mesa-libgallium \
      xdg-desktop-portal xdg-desktop-portal-gnome pipewire pipewire-bin wireplumber libpipewire-0.3-dev \
      zenity foot ffmpeg gir1.2-gtk-4.0 \
    && rm -rf /var/lib/apt/lists/*

# KDE Plasma: kwin_wayland (virtual backend), its portal backend and kscreen-doctor.
RUN apt-get update && apt-get install -y --no-install-recommends \
      kwin-wayland kwin-common xdg-desktop-portal-kde qt6-wayland libkscreen-bin \
    && rm -rf /var/lib/apt/lists/*

# gnome-shell offers its lock screen only on a systemd machine (gnome-lock-test.sh).
RUN mkdir -p /run/systemd/seats
RUN useradd -m -u 1001 tester 2>/dev/null || true; id -u 1000 >/dev/null 2>&1 || useradd -m -u 1000 dev; \
    mkdir -p /run/user/1000 && chown 1000 /run/user/1000 && chmod 700 /run/user/1000
USER 1000
ENV XDG_RUNTIME_DIR=/run/user/1000
WORKDIR /src
