# Polter: working notes

Remote desktop over Tailscale. A Rust host (macOS, Linux, Windows) serves a browser viewer;
an Android app wraps that viewer. Repository `nguyenthuan155632/Polter` (public), default
branch `main`.

## Layout

- `crates/*`: the host. No workspace: every crate has its own `Cargo.lock` and is built from
  its own folder. `crates/app` is the binary; `media` (capture, encoders), `input`, `portal`
  (GNOME/KDE portals, EIS, KWin), `desktop` (Sway, Hyprland, Wayfire, KDE, displays),
  `transfer` (files, clipboard, drops), `platform`, `session`, `rtc` and the protocol crates.
- `web/`: the viewer. Dependency-free ES modules, no build step. Each host serves its own
  copy, so a viewer change reaches a computer only when that host is rebuilt and restarted.
- `android/`: Kotlin WebView app, package `dev.polter.viewer`, Gradle 8.11.1, JDK 17.
- `packaging/`: macOS app (`build.sh`, `install.sh`), Linux (`linux/dev.sh`, `linux/release`,
  `linux/try`, `linux/portal`), Windows.
- The version lives in `packaging/Info.plist` (both strings); Linux packages read it there.

## Build, test, run

Do these without asking; report afterwards.

- **Viewer tests:** `node --test web/tests/`
- **macOS host:** `packaging/install.sh` builds, signs and installs `/Applications/Polter.app`
  and links the `polter` CLI. Restart with `polter stop`, then `open -a /Applications/Polter.app`;
  check with `polter status`. A restart drops the phone's session: say so.
  Rust checks: `cd crates/<crate> && cargo test` / `cargo clippy --all-targets`.
- **Linux host** (Docker through OrbStack, arm64, no GPU):
  `packaging/linux/dev.sh <command>` runs in the image `polter-linux-dev` with the repository at
  `/src`, for example
  `POLTER_CACHE=polter-linux-cache packaging/linux/dev.sh bash -c 'cd /src/crates/app && cargo clippy --all-targets && cargo test'`.
  After every merge that touches `crates/media/src/linux/portal.rs`, compile on Linux: clean
  merges have broken the `spawn(...)` call there several times.
- **Linux packages:** `packaging/linux/release/build.sh` writes `.deb` and `.tar.gz` to
  `packaging/build/linux/`.
- **Trial Linux desktop:** `packaging/linux/dev.sh sh -c 'cd crates/app && cargo build --release'`,
  then `packaging/linux/try/run.sh` (container `polter-try`, Xvnc, ports 7444/tcp and
  47000-47015/udp). It prints a LAN and a Tailscale link; the token changes on every restart.
  The phone reaches only the Tailscale link (`http://100.x.y.z:7444/?token=...`). Start a
  program on that desktop with `docker exec -d -e DISPLAY=:1 polter-try xterm ...`.
- **Android:** `cd android && ./gradlew --no-daemon testDebugUnitTest assembleDebug`; the APK is
  `android/app/build/outputs/apk/debug/app-debug.apk`.
- **GNOME / KDE portal tests:** scripts in `packaging/linux/portal/` (headless GNOME, KDE in
  QEMU through `kde-vm.sh`).

## The phone (wireless adb)

- If `adb devices` is empty although the phone is paired: `adb kill-server && adb start-server`.
- Install: `adb install -r android/app/build/outputs/apk/debug/app-debug.apk`.
- Before sending taps, look at what is in front
  (`adb shell dumpsys window | grep mCurrentFocus`). If it is another app, the owner is using
  the phone: read state only, or ask. When told to go ahead, restore what was changed
  (the computer that was open, saved entries, permissions).
- Read the screen: `adb shell uiautomator dump /sdcard/ui.xml` and read texts with bounds;
  `adb exec-out screencap -p > file.png` for the picture. The viewer's own controls are web
  content and do not appear in the dump: tap by coordinates from a screenshot. The control
  bar hides itself after a few seconds: reveal it (tap the handle near the top centre) and
  tap in the same command.
- Setup screen: `adb shell am start -a android.intent.action.EDIT -n dev.polter.viewer/.SetupActivity`
  (without the EDIT action it opens the current computer at once). Hand it a link with
  `-a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT '<link>'`.
  Switch computer as the icon shortcut does:
  `-a dev.polter.viewer.SWITCH --es dev.polter.viewer.HOST '<scheme://host:port>'`.
- Logs: `adb logcat -s PolterJobs` (finished-job notifications: ticks sent and answered, each
  decision), `adb logcat -s PolterVideo` (native video).
- The page inside the app: `adb forward tcp:9333 localabstract:webview_devtools_remote_$(adb shell pidof dev.polter.viewer)`,
  then `curl http://127.0.0.1:9333/json`; remove the forward afterwards.
- Notifications: `adb shell dumpsys notification --noredact`; launcher shortcuts:
  `adb shell dumpsys shortcut -p dev.polter.viewer`.

## Debugging

- Host state: `polter status` (sessions, encoder, link), `GET /api/status` on the host.
- No Android emulator is installed on this Mac; phone behaviour is checked on the real phone.
- Hardware encoders (VA-API, NVENC) and the DMA-BUF routes are tested with C fakes only
  (`vaapi_fake.rs`, `nvenc_fake.rs`, `egl_fake.rs`); real cards are not available here.
- A hidden WebView page has its timers stopped after about a minute and is then frozen. The
  app keeps a watched session's page running by reporting the window as shown
  (`ShellWebView.awakeOutOfSight`) and tells the viewer separately that it is out of sight.
- In shell one-liners, `A && B & loop` puts `A && B` in the background and runs the loop in the
  old directory: use `cd dir; (B) & loop`.

## Heavy work: subagents

- Large ports, multi-file features and broad investigations go to subagents on Opus, in
  parallel, each in its own git worktree. Keep the main session for briefing, review, merging
  and checks.
- A worktree starts from `main`: the brief must begin with `git fetch . && git reset --hard <work branch>`.
- Give each agent its own cache volume (`POLTER_CACHE=polter-cache-<name>`), to be removed when
  it finishes. Agents must not touch the container `polter-try`, the images `polter-linux-dev`,
  `polter-linux-try`, `polter-linux-release`, `polter-portal-desktop` or the volumes
  `polter-linux-cache`, `polter-linux-release`, and must never run `docker image prune` or
  `docker system prune`.
- Agents commit on their worktree branch and do not push. Merge with
  `git merge --no-ff <branch> -m "..."`, then lint and test on Linux and macOS and run the
  viewer tests before pushing.
- When done: `git worktree remove` each worktree, `git worktree prune`, keep the branches, empty
  the scratch folder, and say what was removed and kept.

## Git and releases

- Commits are plain imperative sentences in the repository's style, under the configured git
  identity, with no co-author trailer and no attribution of any kind. Before each push:
  `git log origin/<branch>..HEAD --format='%an %ae%n%B'` must show nothing of that sort.
- Work on a branch; pushing a work branch needs no question. Merging to `main`, tagging and
  releasing are done when asked.
- `.github/workflows/build.yml` runs on every pushed branch: viewer tests, macOS app, Linux
  packages, Android app. A tag `v*` also creates the GitHub release with all packages and
  `SHA256SUMS`; a tag with a suffix (`v2.1.0-rc.1`) becomes a pre-release.
- Release: bump both version strings in `packaging/Info.plist`, merge into `main`, push,
  `git tag vX.Y.Z && git push origin vX.Y.Z`, then watch the run with
  `gh run view <id> --json status,conclusion,jobs` (poll; `gh run watch` returns early).
- The Linux job restores a cache that the image's user cannot write: the workflow makes it
  writable after the restore step. Keep that order.

## Platform order and known limits

- Build and verify on macOS first; Linux and Windows follow.
- Limits that are the desktop's, not missing work: on GNOME Wayland a window is picked at the
  computer through the system dialog, windows cannot be resized for the phone, and characters
  outside the layout cannot be typed; on KDE a picked window is view-only; niri and Wayfire
  cannot share a single window; wlroots window capture never shows the cursor. X11 sessions
  have none of these limits.
