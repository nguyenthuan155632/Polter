<p align="center">
  <img src="web/assets/polter-icon.svg" width="96" height="96" alt="Polter icon" />
</p>

<h1 align="center">Polter</h1>

<p align="center">
  <strong>Your Mac, from anywhere.</strong><br />
  A small remote desktop host for macOS with a viewer that runs in any modern browser.
</p>

<p align="center">
  <img src="docs/screenshots/viewer-desktop.png" alt="A Polter session in a desktop browser" width="860" />
</p>

Polter turns a Mac into a remote desktop you can reach from a phone, a tablet or another
computer. There is nothing to install on the device you connect from: open a link or scan a QR
code and the desktop appears in the browser, with sound, keyboard, mouse and touch input.

The host is a single native binary of about 2 MB written in Rust. Video is encoded by the Mac's
hardware encoder and travels over WebRTC, directly between the two devices whenever the network
allows it.

## Highlights

- **Nothing to install on the viewer.** Runs in a modern browser with WebRTC on phones, tablets
  and computers, and can be added to the home screen as a full-screen web app.
- **Hardware video.** HEVC or H.264 through VideoToolbox at up to 60 fps, with a bitrate that
  follows the network.
- **Share one window.** Show a single app instead of the whole screen. On a phone the window is
  fitted to the screen, so text stays readable. See [Sharing one window](#sharing-one-window).
- **Sound.** System audio in stereo Opus.
- **Built for touch.** An on-screen mouse pad, a modifier key strip, shortcut keys and IME
  typing make a desktop usable from a phone. Flick two fingers sideways to change tab.
- **Photos from the phone.** Take or pick a photo and its path on the Mac is typed where the
  cursor is, ready for a terminal command.
- **Private by default.** Reachable only over your [Tailscale](https://tailscale.com) network
  with HTTPS, or over your LAN or VPN behind an access token. There is no account to create and
  no cloud service operated by this project.
- **File transfer and clipboard.** Drop files into the browser to send them to the Mac; copy and
  paste text in both directions.
- **Virtual display.** Add a display at the resolution of the device you are holding, with
  optional HiDPI, and remove it when you are done.
- **Wake-on-LAN and remote unlock.** Wake a sleeping Mac from another device and unlock it
  without typing the password on a small screen.
- **Scriptable.** Everything the window does is also a `polter` command.

## Screenshots

| Host window | Connecting |
| :---: | :---: |
| <img src="docs/screenshots/host-window.png" alt="The Polter window on macOS" width="380" /> | <img src="docs/screenshots/viewer-start.png" alt="The viewer connecting to a Mac" width="460" /> |

| Phone | Phone, landscape |
| :---: | :---: |
| <img src="docs/screenshots/viewer-phone.png" alt="A session on a phone" width="220" /> | <img src="docs/screenshots/viewer-phone-landscape.png" alt="A session on a phone in landscape" width="520" /> |

## Sharing one window

A whole Mac screen is hard to read on a phone. Open **Display** in the viewer and pick an app
under **Windows** to see and control only that window.

| Whole display | Pick a window | Only that window |
| :---: | :---: | :---: |
| <img src="docs/screenshots/window-before.png" alt="A whole Mac display on a phone, with tiny text" width="240" /> | <img src="docs/screenshots/window-list.png" alt="The Display panel listing displays and windows" width="240" /> | <img src="docs/screenshots/window-shared.png" alt="A terminal window filling the phone screen with readable text" width="240" /> |

<p align="center"><sub>The viewer with sample content.</sub></p>

- **Fits the phone.** The window takes the shape of the phone's screen, again after you turn the
  phone, and gets its old size back a few seconds after you stop sharing it.
- **Stays above the keyboard.** When the on-screen keyboard opens, the picture slides up so the
  bottom of the window, such as a terminal's prompt, stays in view. The window on the Mac keeps
  its size, so nothing jumps. Drag with three fingers to see the part that slid away.
- **Sharp or Large text.** Sharp sends a picture close to the phone's own pixels, with smaller
  text that you can enlarge in the app (Cmd + in a terminal). Large text makes it bigger but
  softer. The choice is in the same panel.
- **Follows tabs.** In apps with native macOS tabs, such as Ghostty, the picture moves to the tab
  you switch to.
- **Input goes to that window.** It is brought to the front before a click or key is sent.
- **Remembers the window.** The next time you open the viewer on the same device, it goes
  straight back to the window you shared last.

### On a phone

| Switch windows | Type and send photos |
| :---: | :---: |
| <img src="docs/screenshots/window-switcher.png" alt="A list of the Mac's windows, each with a small picture, above the mouse pad" width="240" /> | <img src="docs/screenshots/window-typing.png" alt="A terminal window above the key strip, which has a camera button" width="240" /> |

<p align="center"><sub>The viewer with sample content.</sub></p>

- **Window switcher.** The button to the left of the mouse pad lists the Mac's windows, each
  with a small picture of what it shows. Tap one to share it, or **Whole display** to go back.
  The pictures need macOS 14 or later; older systems show the list without them.
- **Flick to change tab.** A quick sideways flick with two fingers sends Ctrl+Tab or
  Ctrl+Shift+Tab, which moves to the next or previous tab in most apps.
- **Send a photo.** The camera button on the key strip takes a photo or picks one from the
  phone. It is saved in the Mac's Downloads folder and its path is typed at the cursor, without
  pressing Return, so you can hand a picture to a command-line tool.

To go back, pick a display in the same panel. If the window is closed, Polter shows the whole
display again.

Good to know:
- Window sharing needs a Mac as the host, or Linux in an X11 session or on Sway 1.12 or later.
- The switcher lists windows that are open on the current desktop, not minimised ones.
- Fitting needs the Accessibility permission on a Mac, and does not work on a window in full
  screen.
- It limits what you see, not what you can do: shortcuts such as Cmd+Tab still reach the Mac.

## Requirements

- macOS 13 or later, or Linux (see [Linux](#linux))
- [Rust](https://rustup.rs) (stable) and the Xcode command line tools, to build
- [Tailscale](https://tailscale.com/download) for access from outside your local network
  (optional if you only use the LAN / VPN mode)

## Install

```sh
git clone https://github.com/nguyenthuan155632/Polter.git
cd Polter
packaging/install.sh
```

The script builds `Polter.app`, copies it to `/Applications` and links the `polter` command
into `/opt/homebrew/bin` or `~/.local/bin`.

To build without installing, run `packaging/build.sh`; the app is written to
`packaging/build/Polter.app`.

## Getting started

1. Open **Polter**. On first launch, grant the two permissions it asks for:
   **Screen Recording** (to capture the display) and **Accessibility** (to control the pointer
   and keyboard).
2. The window shows a link and a QR code for this Mac. Scan the code with your phone, or copy
   the link to another device signed in to the same Tailscale network.
3. The desktop opens in the browser. Use the dock at the top to switch display, change codec
   and frame rate, toggle sound, and show the mouse pad or key strip.

### Use it as an app on your phone

Open the link once in the browser, then:

- **Android (Chrome):** menu → **Add to Home screen** → **Install**
- **iPhone and iPad (Safari):** Share → **Add to Home Screen**

Launched from the home screen, Polter runs full screen without the browser's address bar and
rotates with the device.

### Without Tailscale

Switch the window to **LAN / VPN**, or run `polter direct on`. Polter then listens on your local
network and protects access with a token that is part of the link. Rotate the token at any time
with `polter direct rotate-token`.

## Linux

The Linux host has no window: it runs in a terminal or as a systemd user service, and prints
the link and a QR code to open on your other devices. On the computer itself,
`http://127.0.0.1:17581/hub` shows the same links with their QR codes, the Direct Network
switch, who is connected and the other computers on your network; **Polter** in the app menu
starts the host and opens that page. Where the desktop has a tray (KDE, Xfce, bars such as
waybar; GNOME with the AppIndicator extension), Polter also shows an icon there with the same
choices in a menu, marked with a red dot while someone is viewing. `POLTER_TRAY=0` leaves it out.

**Desktops:** X11 with any window manager; Wayland with sway and other wlroots compositors;
GNOME and KDE Plasma on Wayland through the desktop's screen sharing portal. On GNOME and KDE
the computer asks once whether to allow sharing and remote control; someone at the computer
must approve it (again after a refusal, or after sharing was stopped there).

**Distributions:** any with glibc 2.35 or newer, x86_64 or aarch64: Ubuntu 22.04 and later,
Debian 12, current Fedora and Arch.

**Libraries**, loaded when present (the host says which one is missing):

| | Video | Sound | GNOME, KDE |
| --- | --- | --- | --- |
| Debian, Ubuntu | `libopenh264-7` (22.04: `libopenh264-6`) | `libopus0 libpulse0` | `libpipewire-0.3-0` |
| Fedora | `openh264` (fedora-cisco-openh264 repository) | `opus pulseaudio-libs` | `pipewire-libs` |
| Arch | `openh264` | `opus libpulse` | `libpipewire` |

**Install** from a release archive, for the current user (no root):

```sh
tar xzf polter-*-linux-x86_64.tar.gz
polter-*/install.sh            # --no-start to skip the service, --uninstall to remove
```

It installs `~/.local/bin/polter` and a user service that starts with the desktop session. The
`.deb` installs the same for all users; turn the service on with
`systemctl --user enable --now polter`. On sway and other desktops that do not pass their
display to user services, start `polter --headless` from the desktop's own start-up instead.
To build the archives and packages yourself (needs Docker): `packaging/linux/release/build.sh`.

`polter` runs the host in the foreground; `polter start`, `stop` and `status` work as on macOS,
and `polter autostart on|off` turns starting with the desktop session on or off (the hub page
has the same switch). `polter open <computer>` opens another computer's viewer in the browser,
`polter status --brief` prints a troubleshooting brief to paste into a chat, and `polter url`
and `polter status` add a QR code in a terminal (`polter url --qr` anywhere).

**Behind a router or in a container:** in LAN / VPN mode the host tells the viewer its own
address and a free UDP port. Where other devices reach it through a forwarded or published
port, set `POLTER_RTC_ADVERTISE` to the address they use and `POLTER_RTC_PORTS` to the
forwarded UDP range, for example `POLTER_RTC_ADVERTISE=192.168.1.20 POLTER_RTC_PORTS=47000-47015`.
`packaging/linux/try/run.sh` uses both to run the host on a small desktop in a container that a
phone on the same network can reach.

**Graphics cards:** NVIDIA (NVENC) and Intel or AMD (VA-API) encoders are used when their drivers
are installed, with H.265 where the card has it, and its 4:4:4 form where the card encodes
that; otherwise openh264 encodes H.264 in software. With two cards, each session opens on the
one that can encode what the viewer was granted. With VA-API the captured picture stays in
graphics memory from the compositor to the encoder where the desktop offers that (stats show
`captureMemory`; `POLTER_CAPTURE_DMABUF=0` turns it off). The hardware encoders and this path
are not yet tested on real hardware.

**Limits on Linux:**
- Virtual displays need X11 with an output to spare (a `VIRTUAL` output or an unused
  connector; a VNC server's screen also works), Sway 1.8 or later with its headless backend,
  Hyprland, Wayfire 0.9 or later with its `ipc` and `ipc-rules` plugins, GNOME on Wayland, or
  KDE Plasma 6 compositing with OpenGL and Polter installed from its package (KWin gives
  virtual outputs only to programs its menu entries name). The X11, Hyprland and KDE ways are
  not yet tested on real graphics drivers.
- Changing the resolution works on X11, on sway and other wlroots compositors, on GNOME, and
  on KDE where `kscreen-doctor` is installed.
- Sharing one window, and the window switcher, need an X11 session, Sway 1.12 or later, or
  Hyprland. Other wlroots compositors with the same capture protocols (river, labwc) share a
  window without fitting it to the phone, and only typing reaches it: they do not say where
  the window is. niri and Wayfire have no way to capture one window.
- On GNOME and KDE on Wayland the window is chosen at the computer: **Share a window…** in the
  viewer opens the desktop's own dialog there, every time. GNOME gives control of the window;
  KDE shows it only. Such a window cannot be raised or fitted to the phone.
- Dropped files go into the app, folder or desktop under the pointer on X11 and on Sway; on
  other Wayland desktops they go to Downloads.
- The privacy screen needs X11 or a wlroots compositor; it is not offered on GNOME or KDE on
  Wayland. On X11 a small guard process lights the displays up again if the host dies while
  they are dark.
- The pointer is drawn by the viewer itself on X11, GNOME, KDE and Sway 1.12 or later; older
  wlroots compositors draw it into the video.
- The tab strip of a shared terminal shows for GNOME Terminal, Xfce Terminal, MATE Terminal,
  Tilix, Konsole and WezTerm, and for kitty with remote control turned on
  (`allow_remote_control` and `listen_on` in its settings), on X11 and on Sway.
- A locked session is recognised on X11, GNOME and KDE and on Hyprland; on sway and other
  wlroots compositors by a running locker (swaylock, gtklock, waylock) only.
- The lock screen is unlocked by typing the password from the viewer, as at the computer.
  Click once first to wake the prompt.
- On GNOME, text with characters the keyboard layout lacks (Vietnamese, for example) is
  pasted: Ctrl+Shift+V, then Ctrl+V if the app ignores it. The clipboard is put back afterwards.
  KDE types it directly. Caps Lock follows the viewer's everywhere but GNOME on Wayland, which
  does not tell other programs its state.
- In terminals, copy and paste are Ctrl+Shift+C and Ctrl+Shift+V (Cmd+Shift+C and Cmd+Shift+V on
  a Mac keyboard): Ctrl+C there stops the running program.
- From a Mac keyboard, Cmd shortcuts arrive as Ctrl shortcuts; Cmd on its own or with other keys
  stays the Super key.

## Windows (experimental)

The repository holds the Windows host as source only. It has never been built as a whole and
is not supported yet: there is no release for Windows. The parts and the order in which to build
and check them on a Windows PC are in [packaging/windows/README.md](packaging/windows/README.md).

## Command line

```text
polter                             Open the Polter window
polter start [--headless]          Start the host in the background and wait until it is ready
polter stop                        Stop the running host
polter status                      Show host status, URL, displays and online peers
polter url                         Print this Mac's HTTPS remote desktop URL
polter display add --width W --height H [--hidpi]
                                   Create a virtual display
polter display remove              Remove the virtual display
polter direct on [--port N]        Enable the LAN / VPN listener
polter direct off                  Disable the LAN / VPN listener
polter direct rotate-token         Generate a new LAN / VPN access token
polter wake <peer|mac>             Send a Wake-on-LAN packet to an offline peer or MAC address
```

`polter start --headless` runs the host without a window, which suits a Mac you only ever reach
remotely.

## How it works

<p align="center">
  <img src="docs/how-it-works.svg" alt="A browser on any device connects to the Polter host on a Mac: HTTPS to start a session, WebRTC media for screen and sound, and a WebRTC data channel for input, clipboard and files" width="860" />
</p>

The viewer fetches a page from the host, exchanges an SDP offer and answer over HTTPS, and
then talks to the Mac over a WebRTC connection: encrypted video and audio one way, input and
clipboard on a data channel the other way. When both devices are on Tailscale the media travels
inside the Tailscale network, directly between the devices when a direct path exists.

The WebRTC stack is implemented in this repository rather than pulled in as a large dependency,
which is what keeps the binary small.

## Troubleshooting

- **The picture is black or never appears.** Check that Screen Recording is granted in
  System Settings → Privacy & Security, then restart Polter.
- **Clicks and keys do nothing.** Grant Accessibility in the same place.
- **The link does not open from another device.** Make sure both devices are signed in to the
  same Tailscale network and that HTTPS certificates are enabled for it, or use LAN / VPN mode.
- **The picture stutters on an older phone.** Switch the stream from H.265 to H.264 in the dock,
  or lower the frame rate.

## License

Polter is distributed under the [GNU Affero General Public License v3.0](LICENSE).
