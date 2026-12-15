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
- **Sound.** System audio in stereo Opus.
- **Built for touch.** An on-screen mouse pad, a modifier key strip, shortcut keys and IME
  typing make a desktop usable from a phone.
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

## Requirements

- macOS 13 or later
- [Rust](https://rustup.rs) (stable) and the Xcode command line tools, to build
- [Tailscale](https://tailscale.com/download) for access from outside your local network
  (optional if you only use the LAN / VPN mode)

## Install

```sh
git clone https://github.com/nguyenthuan155632/Polter.git
cd Polter
packaging/install.sh
```

The script builds `Polter.app`, copies it to `~/Applications` and links the `polter` command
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

```text
 Browser (any device)                         Mac
┌──────────────────────┐   HTTPS (signalling)  ┌──────────────────────────────┐
│  web viewer          │ ────────────────────▶ │  HTTP server                 │
│  <video> + input     │                       │  session manager             │
│                      │ ◀═══════════════════▶ │  WebRTC engine               │
└──────────────────────┘   WebRTC (DTLS-SRTP)  │  ScreenCaptureKit            │
        video, audio  ◀──  data channel  ──▶   │  VideoToolbox · AudioToolbox │
        input, clipboard                       │  input injection             │
                                               └──────────────────────────────┘
```

The viewer fetches a page from the host, exchanges an SDP offer and answer over HTTPS, and
then talks to the Mac over a WebRTC connection: encrypted video and audio one way, input and
clipboard on a data channel the other way. When both devices are on Tailscale the media travels
inside the Tailscale network, directly between the devices when a direct path exists.

The WebRTC stack is implemented in this repository rather than pulled in as a large dependency,
which is what keeps the binary small.

## Project layout

| Path | Contents |
| :--- | :--- |
| `crates/app` | The `polter` binary: command line, HTTP API, host lifecycle |
| `crates/ui` | The macOS window (AppKit) |
| `crates/session`, `crates/rtc` | Session management and the WebRTC engine |
| `crates/stun`, `sdp`, `dtls`, `srtp`, `rtp`, `sctp`, `bwe` | Protocol building blocks: ICE/STUN, SDP, DTLS 1.2, SRTP, RTP/RTCP, SCTP data channels, bandwidth estimation |
| `crates/media`, `crates/audio` | Screen capture, video encoding, Opus audio |
| `crates/input`, `crates/platform` | Pointer and keyboard injection, displays, system integration |
| `crates/http`, `net`, `transfer`, `json`, `qr` | HTTP server, networking, file transfer, JSON, QR codes |
| `web/` | The browser viewer: plain JavaScript modules, no build step |
| `packaging/` | App bundle, icon and install scripts |

## Development

Each crate is a standalone Cargo project. From a crate's folder:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The viewer's tests run on Node's built-in test runner:

```sh
cd web
node --test tests/*.test.mjs
```

The viewer is embedded in the binary at build time, so rebuild the app after changing files in
`web/`.

### Keeping permissions across rebuilds

macOS ties the Screen Recording and Accessibility grants to the app's code signature. An ad-hoc
signature changes with every build, so the grants are lost each time. If a code signing identity
named `Polter Local Signing` exists in your keychain, `packaging/build.sh` signs with it and the
grants persist.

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
