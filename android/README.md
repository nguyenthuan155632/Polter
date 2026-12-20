# Polter for Android

A thin Android app around the Polter web viewer. It shows the viewer that your host serves in a
full-screen WebView and adds what a browser tab cannot do:

- **A terminal-friendly keyboard.** In terminal mode the keyboard is asked for a field without
  suggestions, autocorrect, auto capitals or auto spacing, so `cd ..` and `ls --all` arrive as
  typed. Composing keyboards (Vietnamese Telex, accents) keep working. Switch to normal mode in
  Settings when you want the keyboard as it is in a browser.
- **Sessions that survive a switch to another app.** While a session is connected an ongoing
  notification keeps it running; tap **Disconnect** there to end it.
- **A notification when a long job finishes** while Polter is in the background. A job is a
  picture that keeps changing by itself (not from your typing or touches) for at least 20 busy
  seconds, with pauses shorter than 10 seconds; it is done after 10 seconds without change. The
  notification comes only if the job's last change happened while Polter was out of sight and
  Polter is still out of sight; switching apps neither ends a running job nor counts as its end.
  The setup screen says when notifications are off; `adb logcat -s PolterJobs` shows each step.
  This needs a host that serves the current viewer: a hidden page's timers stop after about a
  minute, and only the current viewer samples on the app's background ticks.
- **Native video.** The viewer hands the stream's encoded frames to the app, which decodes them
  with the phone's hardware decoder (low-latency mode where it has one) and draws them on a
  surface under the viewer, skipping the browser engine's longer way to the screen. The viewer
  still decodes the stream as well and shows its own picture again whenever the app's decoder
  cannot keep going. With the stats badge on, its second line then reads
  `native · <frames> shown · decode <mean>/<worst> ms · <ms> ms to screen`. Turn it off in
  Settings → Video → **Native video**; `adb logcat -s PolterVideo` shows what it does.
- Immersive full screen, the screen kept on during a session, file and photo upload, downloads
  into Downloads, and Back that steps back in the viewer before asking to leave.

The viewer itself is the same one browsers get; the app adds nothing to the host.

## Build

Needs JDK 17 and the Android SDK (platform 35). Point Gradle at the SDK once:

```sh
cd android
echo "sdk.dir=$HOME/Library/Android/sdk" > local.properties   # or set ANDROID_HOME
./gradlew assembleDebug
```

The APK is `app/build/outputs/apk/debug/app-debug.apk`.

## Install

Turn on USB debugging on the phone, connect it, then:

```sh
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

## Point it at a host

On first start the app asks for the host link — the same one you would open in a browser:

- Over Tailscale: `https://<machine>.<tailnet>.ts.net/` (Tailscale must be on on the phone).
- In LAN / VPN mode: the `http://<address>:<port>/?token=…` link the host shows. Keep the token
  in the link: the app loads it on every start, which signs it in again.

You can also share a link to Polter from another app, or open `polter://open?url=<link>`; the
host screen then shows it for you to confirm.

To change the host or the keyboard mode later, press Back until Polter asks whether to leave,
then tap **Settings** — or long-press the app icon and choose **Change host**.

The app remembers the computers it has opened (up to eight). They are listed under **Your
computers** on that screen: tap one to switch to it, touch and hold one to rename or forget it. The
others also appear in the menu of the app icon (touch and hold the icon), for a switch from
the home screen.
