# A small X11 desktop to try the Linux host from another device: the development image plus a
# few apps worth looking at from a phone.
FROM polter-linux-dev
USER root
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      tigervnc-standalone-server pcmanfm mousepad tint2 fonts-dejavu-core fonts-noto-core dbus-x11 adwaita-icon-theme-full xfonts-base \
    && rm -rf /var/lib/apt/lists/*
USER dev
