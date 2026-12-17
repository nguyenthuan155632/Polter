# Windows host: building and checking (experimental)

The Windows host exists as source only. `crates/win-media` and `crates/win-system` were built
and partly tested on their own, but the host as a whole (`crates/app` and the crates it uses)
has never been compiled for Windows. Expect compile errors first, then behaviour to check on
real hardware. `README.txt` here is the user readme that goes into the zip.

## How the pieces fit

- `crates/win-system`: input injection, clipboard, sockets, clock, random, settings file,
  uploads, single instance, start at logon, stop handlers, Tailscale lookup.
- `crates/win-media`: displays and modes, capture (Desktop Duplication, Windows.Graphics.Capture,
  GDI), Media Foundation encoders, WASAPI sound with a static libopus, cursor shapes.
- The other crates use them behind `cfg(target_os = "windows")`, next to the Linux code they
  share: `desktop` (outputs, modes), `platform`, `media`, `audio`, `input`, `transfer`, `net`,
  `http`, `rtc`, `dtls`, `srtp`, `session` and `app` (the Linux headless host loop, with
  `crates/app/src/windows.rs` for start, stop, single instance, network and sleep).
- Display ids everywhere come from `win_system::display::display_id_for_path`.

## What you need

- Windows 10 1903 or later, or Windows 11, x86_64.
- Rust 1.99.1 through rustup with the `x86_64-pc-windows-msvc` toolchain, plus `rustfmt` and
  `clippy`; the Visual Studio Build Tools with the C++ workload (the linker, and the C compiler
  for libopus).
- The libopus release tarball, checked against Xiph's SHA-256 and the value pinned in
  `crates/win-media/build.rs`. Fetch it once:

  ```powershell
  powershell -ExecutionPolicy Bypass -File crates\win-media\scripts\fetch-opus.ps1
  ```

  or point `POLTER_OPUS_SRC` at a checked `opus-1.6.1.tar.gz`.
- Tailscale for Windows for the tailnet checks; a second device with a browser for the viewer.

Each crate is its own workspace, so every command runs inside the crate folder.

## Order of checks (likeliest failures first)

1. **The two Windows crates on their own.** In `crates\win-system`, then `crates\win-media`:

   ```powershell
   cargo build; cargo clippy --all-targets -- -D warnings; cargo test -- --test-threads=1
   ```

   Likely: import or visibility slips in win-media's files changed after its last Windows
   build (`display/system.rs`, `cursor/system.rs`, `capture/screen.rs`, `audio/capture.rs`,
   the clock, `wide.rs`, `encode/mod.rs`, `lib.rs`), the libopus build, and the new
   `join_com_apartment` in `encode/mft.rs` and the stop event and console helpers in
   win-system's `run.rs`. Check that win-media's display ids equal win-system's `monitors()`
   ids. The capture test is the first real run of Desktop Duplication and the shared textures:
   watch for `DuplicateOutput` refused on hybrid GPUs (it should fall back to
   Windows.Graphics.Capture), keyed-mutex `AcquireSync`, and shared texture creation.

2. **The crates without Windows-only modules of their own**, bottom up: `dtls`, `srtp`,
   `http`, `net`. Same three commands. Likely: the Windows socket paths in `http/src/server.rs`
   (`bind_listener`) and `net` (adapter list, Wake-on-LAN broadcast names, the hidden
   `tailscale.exe` run, settings through win-system).

3. **`rtc`.** `src/windows.rs` holds the socket layer under `platform.rs` (raw socket type,
   poll with wake-up, truncated datagrams). Likely: integer and handle types against
   windows-sys, and `WSAEMSGSIZE` handling.

4. **`desktop`, `platform`, `audio`.** Likely: the conversion of win-media displays to outputs
   (physical position, logical width and height, physical pixel size) and the mode list.

5. **`media`.** The Linux capture loop, encoder supervisor and backend list are shared; the
   Windows parts are `src/windows/` (pixel buffer around win-media frames, cursor, clock,
   source, Media Foundation backend). Likely: the pixel buffer and its GPU path, and the
   backend reopening the encoder when the frame's adapter changes. Then:
   - software encoder: `cargo test -- --ignored software_mft_encodes_h264` in win-media;
   - hardware encoder on NVIDIA, Intel and AMD, H.264 and HEVC. Likely: the asynchronous event
     flow (need input, stream change), media type order or a refused level, NV12 render
     targets in the video processor, CBR and forced key frames not taking. Check the output
     with ffprobe: parameter sets before each IDR, no B-frames, BT.709 limited range, the
     negotiated profile and level.

6. **`input`, `transfer`.** Likely: the scan code table, blocked input reporting, clipboard
   formats (text, HTML, files as `text/uri-list`), Windows paths in uploads and file URIs.

7. **`session`, then `app`.** Likely: `cfg` gaps in the shared Linux host loop
   (`src/linux.rs`, `src/system_linux.rs`), `src/windows.rs`, and the CLI. Run the tests, then
   the program from a console: `cargo run --release`.

8. **Behaviour on a real machine**, in this order:
   1. The console shows the link, the pairing code and a readable QR code; a second copy says
      the host is already running; `polter status`, `polter stop`, `polter start` (starts a
      copy without a console, logging to `%LOCALAPPDATA%\Polter\host.log`).
   2. The viewer shows the host as Windows: Ctrl labels, Cmd shortcuts from a Mac keyboard
      arrive as Ctrl shortcuts.
   3. `tailscale.exe` is found (installed and in `PATH`), the tailnet link works; direct mode
      shows the firewall advice.
   4. A UAC prompt, Ctrl+Alt+Del or the lock screen: the viewer shows input as blocked (secure
      desktop). With an elevated window (an administrator `cmd.exe`) in front: blocked, naming
      that program.
   5. Two monitors at 100 % and 150 %, one left of or above the primary (negative
      coordinates): run `cargo run --example diagnose` in win-system, then check the pointer
      reaches every corner of each monitor in the viewer.
   6. Typing into Notepad and Word, with a Vietnamese input method installed.
   7. Clipboard with Explorer (paste files) and Word or Chrome (HTML), with clipboard history
      and a clipboard manager running.
   8. `icacls %APPDATA%\Polter\settings.json` shows only your user.
   9. Ctrl+C, Ctrl+Break and closing the console stop the host cleanly
      (`cargo test -- --ignored ctrl_break_stops_a_console_program_cleanly` in win-system);
      sign-out and shutdown too. `polter autostart on`, then sign out and in: the host runs
      without a console window, and Settings > Apps > Startup lists it.
   10. Sleep and wake, a network change (Wi-Fi off and on): the host comes back on the tailnet.
   11. Capture recovery: resolution change, rotation, lock screen, a full-screen game, HDR on
       and off. Force a GPU reset (TDR): the stream continues on the software encoder.
   12. Sound: switch the default device, unplug it, a 44.1 kHz device, silence.
   13. Changing the resolution from the viewer, and putting it back.
   14. The packaged program: SmartScreen warning, icon and version in Explorer, a path longer
       than 260 characters.

## Not there yet

No Windows service, so nothing before sign-in and no control of the secure desktop. No virtual
displays. No installer and no code signing. Dropped files go to Downloads.

## Cross-building elsewhere

`Dockerfile`, `dev.sh` and `build.sh` cross-build with MinGW-w64 and run tests under Wine on an
x86_64 Linux machine. Wine is not Windows: results there show only that the code runs under
Wine. The container has no PowerShell: download `opus-1.6.1.tar.gz`, check its SHA-256 and set
`POLTER_OPUS_SRC`.

```sh
POLTER_CACHE=polter-windows-cache packaging/windows/dev.sh sh -c 'cd crates/win-system && cargo test'
packaging/windows/dev.sh packaging/windows/build.sh            # Polter.exe and the zip
```

`build.sh` makes a console program by default, as the host needs its console for the link and
the QR code; `--windowed` makes one without a console.
