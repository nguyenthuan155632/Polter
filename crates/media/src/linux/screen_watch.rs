//! Display hot-plug and wake watch on Linux, the counterpart of the macOS display
//! reconfiguration and wake observers.
//!
//! While sessions exist a thread watches the desktop for output changes (RandR notifications
//! on X11; `wl_output` globals and their `done` events on Wayland; Mutter's `MonitorsChanged`
//! on GNOME) and logind for the end of a suspend. Output events only prompt a fresh look at
//! the output list: the engine is told when an output was added, removed, enabled or
//! disabled, as on macOS. Mode and position changes are left out: every capture backend
//! follows the size and place of its own output, and other outputs do not touch its capture.
//! The virtual displays the host makes itself are left out too: making one is followed by the
//! stream switch the user asked for, and a restart on top would tear the stream down twice.

use std::collections::BTreeSet;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use polter_desktop::{Desktop, Output, VirtualSlot};
use polter_portal::dbus::{Bus, Incoming, Message, Value};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, QueueHandle};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::Event;

use crate::sys::ScreensChanged;

/// Quiet time after the last output event before the outputs are listed, so one change that
/// arrives as a burst of events is looked at once, after it is complete.
const SETTLE: Duration = Duration::from_millis(200);
/// Longest wait of a watch thread between checks of its stop flag.
const STOP_POLL: Duration = Duration::from_millis(250);

const MUTTER_DISPLAY_CONFIG: &str = "org.gnome.Mutter.DisplayConfig";
const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_MANAGER: &str = "org.freedesktop.login1.Manager";
const SYSTEM_BUS: &str = "unix:path=/var/run/dbus/system_bus_socket";

/// What a watch thread saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Poke {
    /// Outputs may have changed.
    Outputs,
    /// The computer woke from sleep.
    Woke,
}

/// The outputs shown, and which of them are virtual displays this host made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Layout {
    shown: BTreeSet<u32>,
    own: BTreeSet<u32>,
}

impl Layout {
    fn new(outputs: &[Output], own: impl IntoIterator<Item = u32>) -> Layout {
        Layout {
            shown: outputs.iter().map(|o| o.id).collect(),
            own: own.into_iter().collect(),
        }
    }

    /// The current layout; `None` when the outputs cannot be listed.
    fn read(desktop: &Desktop) -> Option<Layout> {
        let outputs = polter_desktop::outputs_of(desktop).ok()?;
        let own = VirtualSlot::ALL
            .iter()
            .filter_map(|slot| polter_desktop::virtual_output(desktop, *slot));
        Some(Layout::new(&outputs, own))
    }
}

/// True when going from `before` to `after` added, removed, enabled or disabled an output
/// other than the host's own virtual displays.
fn needs_restart(before: &Layout, after: &Layout) -> bool {
    let own: BTreeSet<u32> = before.own.union(&after.own).copied().collect();
    let others =
        |layout: &Layout| -> BTreeSet<u32> { layout.shown.difference(&own).copied().collect() };
    others(before) != others(after)
}

/// Whether `msg` is logind's notice that the computer came back from sleep.
fn is_wake(msg: &Message) -> bool {
    msg.is(LOGIN_MANAGER, "PrepareForSleep") && msg.arg(0).and_then(Value::as_bool) == Some(false)
}

/// Whether `msg` is Mutter's notice that the monitor configuration changed.
fn is_monitors_changed(msg: &Message) -> bool {
    msg.is(MUTTER_DISPLAY_CONFIG, "MonitorsChanged")
}

/// One activation of the watch: its stop flag and the bus connections to close on stop.
#[derive(Default)]
struct Run {
    stopped: AtomicBool,
    buses: Mutex<Vec<Bus>>,
}

impl Run {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        for bus in lock(&self.buses).drain(..) {
            bus.close();
        }
    }

    /// Keeps `bus` open until the run stops (at once when it already did).
    fn keep(&self, bus: Bus) {
        lock(&self.buses).push(bus);
        if self.stopped() {
            self.stop();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Watches displays while sessions exist and tells the engine about relevant changes.
pub(crate) struct ScreenWatch {
    notify: ScreensChanged,
    run: Option<Arc<Run>>,
}

impl ScreenWatch {
    pub(crate) fn new(notify: ScreensChanged) -> ScreenWatch {
        ScreenWatch { notify, run: None }
    }

    /// Watches while `active`. Nothing throttles a background process here, so there is no
    /// activity to hold.
    pub(crate) fn set_active(&mut self, active: bool, _reason: &str) {
        if !active {
            if let Some(run) = self.run.take() {
                run.stop();
            }
            return;
        }
        if self.run.is_some() {
            return;
        }
        let run = Arc::new(Run::default());
        let notify = self.notify.clone();
        let started = {
            let run = Arc::clone(&run);
            std::thread::Builder::new()
                .name("polter-screen-watch".into())
                .spawn(move || watch(&run, &notify))
        };
        if started.is_ok() {
            self.run = Some(run);
        }
    }
}

impl Drop for ScreenWatch {
    fn drop(&mut self) {
        self.set_active(false, "");
    }
}

/// Starts the event sources for the detected desktop and checks the outputs on each event.
fn watch(run: &Arc<Run>, notify: &ScreensChanged) {
    let desktop = polter_desktop::detect();
    let (tx, rx) = mpsc::channel();
    match &desktop {
        Desktop::X11 => spawn_source("polter-randr-watch", run, &tx, watch_x11),
        Desktop::Wlroots | Desktop::Portal => {
            spawn_source("polter-output-watch", run, &tx, watch_wayland)
        }
        Desktop::Unsupported(_) => return,
    }
    if desktop == Desktop::Portal {
        watch_bus(run, &tx, false);
    }
    watch_bus(run, &tx, true);
    drop(tx);
    let start = Layout::read(&desktop);
    check_loop(&rx, run, start, || Layout::read(&desktop), &|| notify());
}

/// Waits for events, lists the outputs once a burst of them is over, and calls `notify` for
/// a wake or a relevant output change. Returns once `run` stops or every source ended.
fn check_loop(
    rx: &Receiver<Poke>,
    run: &Run,
    mut known: Option<Layout>,
    read: impl Fn() -> Option<Layout>,
    notify: &dyn Fn(),
) {
    loop {
        let first = match rx.recv_timeout(STOP_POLL) {
            Ok(poke) => poke,
            Err(RecvTimeoutError::Timeout) if !run.stopped() => continue,
            Err(_) => return,
        };
        let mut woke = first == Poke::Woke;
        loop {
            match rx.recv_timeout(SETTLE) {
                Ok(poke) => woke |= poke == Poke::Woke,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        if run.stopped() {
            return;
        }
        let next = read();
        let changed = matches!((&known, &next), (Some(a), Some(b)) if needs_restart(a, b));
        if next.is_some() {
            known = next;
        }
        if woke || changed {
            notify();
        }
    }
}

fn spawn_source(name: &str, run: &Arc<Run>, tx: &Sender<Poke>, body: fn(&Run, &Sender<Poke>)) {
    let (run, tx) = (Arc::clone(run), tx.clone());
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || body(&run, &tx));
}

/// Listens on the session bus for Mutter's monitor changes, or with `system` on the system
/// bus for logind's wake notice. Without that bus nothing is watched.
fn watch_bus(run: &Run, tx: &Sender<Poke>, system: bool) {
    let tx = tx.clone();
    let handler = Box::new(move |incoming: Incoming| {
        if let Incoming::Signal(msg) = incoming {
            if is_wake(&msg) {
                let _ = tx.send(Poke::Woke);
            } else if is_monitors_changed(&msg) {
                let _ = tx.send(Poke::Outputs);
            }
        }
    });
    let bus = if system {
        let address = std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
            .ok()
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| SYSTEM_BUS.into());
        Bus::connect(&address, handler)
    } else {
        Bus::session(handler)
    };
    let Ok(bus) = bus else {
        return;
    };
    let rule = if system {
        format!(
            "type='signal',sender='{LOGIN}',interface='{LOGIN_MANAGER}',member='PrepareForSleep'"
        )
    } else {
        format!(
            "type='signal',sender='{MUTTER_DISPLAY_CONFIG}',\
             interface='{MUTTER_DISPLAY_CONFIG}',member='MonitorsChanged'"
        )
    };
    if bus.daemon("AddMatch", vec![Value::str(&rule)]).is_err() {
        bus.close();
        return;
    }
    run.keep(bus);
}

/// Waits until `fd` is readable or `timeout` passed.
fn wait_readable(fd: RawFd, timeout: Duration) {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: `pfd` is one valid pollfd structure.
    unsafe { libc::poll(&mut pfd, 1, ms) };
}

/// RandR screen, CRTC and output notifications on the default X display.
fn watch_x11(run: &Run, tx: &Sender<Poke>) {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
        return;
    };
    let has_randr = conn
        .extension_information(randr::X11_EXTENSION_NAME)
        .is_ok_and(|info| info.is_some());
    let version = conn
        .randr_query_version(1, 3)
        .ok()
        .and_then(|c| c.reply().ok());
    if !has_randr || version.is_none() {
        return;
    }
    let selected = conn.randr_select_input(
        root,
        randr::NotifyMask::SCREEN_CHANGE
            | randr::NotifyMask::CRTC_CHANGE
            | randr::NotifyMask::OUTPUT_CHANGE,
    );
    if selected.is_err() || conn.flush().is_err() {
        return;
    }
    let fd = conn.stream().as_raw_fd();
    while !run.stopped() {
        loop {
            match conn.poll_for_event() {
                Ok(Some(Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_))) => {
                    if tx.send(Poke::Outputs).is_err() {
                        return;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => return,
            }
        }
        wait_readable(fd, STOP_POLL);
    }
}

/// `wl_output` globals and their changes on the Wayland display.
#[derive(Default)]
struct Outputs {
    /// Registry names of the `wl_output` globals.
    globals: Vec<u32>,
    /// The first state after binding has arrived; events before it are no change.
    ready: bool,
    changed: bool,
}

impl Outputs {
    fn note(&mut self) {
        if self.ready {
            self.changed = true;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Outputs {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_output" => {
                registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                state.globals.push(name);
                state.note();
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(at) = state.globals.iter().position(|g| *g == name) {
                    state.globals.remove(at);
                    state.note();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Outputs {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Geometry, mode and scale changes end with `done`.
        if let wl_output::Event::Done = event {
            state.note();
        }
    }
}

fn watch_wayland(run: &Run, tx: &Sender<Poke>) {
    let Ok(conn) = Connection::connect_to_env() else {
        return;
    };
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut state = Outputs::default();
    // The globals, then the first state of each output.
    for _ in 0..2 {
        if queue.roundtrip(&mut state).is_err() {
            return;
        }
    }
    state.ready = true;
    while !run.stopped() {
        if queue.dispatch_pending(&mut state).is_err() {
            return;
        }
        if std::mem::take(&mut state.changed) && tx.send(Poke::Outputs).is_err() {
            return;
        }
        if queue.flush().is_err() {
            return;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        wait_readable(guard.connection_fd().as_raw_fd(), STOP_POLL);
        match guard.read() {
            Ok(_) => {}
            Err(wayland_client::backend::WaylandError::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use super::*;

    fn output(name: &str) -> Output {
        Output {
            id: polter_desktop::output_id(name),
            name: name.into(),
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            pixel_width: 1280,
            pixel_height: 720,
            refresh_mhz: 60_000,
            primary: false,
        }
    }

    fn layout(names: &[&str], own: &[&str]) -> Layout {
        let outputs: Vec<Output> = names.iter().map(|n| output(n)).collect();
        Layout::new(&outputs, own.iter().map(|n| polter_desktop::output_id(n)))
    }

    #[test]
    fn added_and_removed_outputs_need_a_restart() {
        let one = layout(&["DP-1"], &[]);
        let two = layout(&["DP-1", "HDMI-1"], &[]);
        assert!(needs_restart(&one, &two));
        assert!(needs_restart(&two, &one));
        assert!(needs_restart(&one, &layout(&["HDMI-1"], &[])));
        assert!(!needs_restart(&two, &layout(&["HDMI-1", "DP-1"], &[])));
    }

    #[test]
    fn mode_and_position_changes_need_none() {
        let before = Layout::new(&[output("DP-1"), output("HDMI-1")], []);
        let mut moved = output("HDMI-1");
        (moved.x, moved.pixel_width, moved.width) = (1920, 2560, 2560);
        let after = Layout::new(&[output("DP-1"), moved], []);
        assert!(!needs_restart(&before, &after));
    }

    #[test]
    fn own_virtual_displays_are_left_out() {
        let plain = layout(&["HEADLESS-1"], &[]);
        let with_own = layout(&["HEADLESS-1", "HEADLESS-2"], &["HEADLESS-2"]);
        assert!(!needs_restart(&plain, &with_own));
        // Once gone it is no longer known as the host's: the layout before still says so.
        assert!(!needs_restart(&with_own, &plain));
        // Another output coming at the same time still counts.
        let more = layout(&["HEADLESS-1", "HEADLESS-2", "DP-1"], &["HEADLESS-2"]);
        assert!(needs_restart(&plain, &more));
    }

    #[test]
    fn signals_are_told_apart() {
        let sleep = |going: bool| {
            Message::signal(
                "/org/freedesktop/login1",
                LOGIN_MANAGER,
                "PrepareForSleep",
                vec![Value::Bool(going)],
            )
        };
        assert!(is_wake(&sleep(false)));
        assert!(!is_wake(&sleep(true)));
        let monitors = Message::signal(
            "/org/gnome/Mutter/DisplayConfig",
            MUTTER_DISPLAY_CONFIG,
            "MonitorsChanged",
            vec![],
        );
        assert!(is_monitors_changed(&monitors));
        assert!(!is_wake(&monitors));
        assert!(!is_monitors_changed(&sleep(false)));
    }

    #[test]
    fn output_events_count_only_once_ready() {
        let mut state = Outputs::default();
        state.note();
        assert!(!state.changed);
        state.ready = true;
        state.note();
        assert!(state.changed);
    }

    /// Runs `check_loop` over `pokes` sent at once, with layouts read in turn from `layouts`
    /// (the first is the one known at the start); the number of notices.
    fn notices(pokes: &[Poke], layouts: Vec<Layout>) -> usize {
        let (tx, rx) = mpsc::channel();
        for poke in pokes {
            tx.send(*poke).unwrap();
        }
        drop(tx);
        let mut layouts = layouts.into_iter();
        let start = layouts.next();
        let rest = Mutex::new(layouts);
        let count = AtomicUsize::new(0);
        let run = Run::default();
        check_loop(&rx, &run, start, || lock(&rest).next(), &|| {
            count.fetch_add(1, Ordering::SeqCst);
        });
        count.load(Ordering::SeqCst)
    }

    #[test]
    fn a_burst_of_events_is_one_check() {
        let one = layout(&["DP-1"], &[]);
        let two = layout(&["DP-1", "HDMI-1"], &[]);
        assert_eq!(notices(&[Poke::Outputs; 6], vec![one.clone(), two]), 1);
        assert_eq!(
            notices(&[Poke::Outputs; 6], vec![one.clone(), one.clone()]),
            0
        );
        // The first check fails: nothing to compare, nothing told.
        assert_eq!(notices(&[Poke::Outputs], vec![]), 0);
        // A wake is told even with the same outputs.
        assert_eq!(
            notices(&[Poke::Outputs, Poke::Woke], vec![one.clone(), one]),
            1
        );
    }

    #[test]
    fn a_stopped_run_tells_nothing() {
        let (tx, rx) = mpsc::channel();
        tx.send(Poke::Woke).unwrap();
        let run = Run::default();
        run.stop();
        let told = AtomicBool::new(false);
        check_loop(&rx, &run, None, || None, &|| {
            told.store(true, Ordering::SeqCst)
        });
        assert!(!told.load(Ordering::SeqCst));
    }

    // Live tests. They change the process environment, so they run one at a time.

    static LIVE: Mutex<()> = Mutex::new(());

    fn installed(program: &str) -> bool {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.join(program).is_file())
    }

    /// A watch that counts its notices.
    fn counting_watch() -> (ScreenWatch, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        let mut watch = ScreenWatch::new(Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        watch.set_active(true, "test");
        // The watch connects and reads the first layout.
        std::thread::sleep(Duration::from_millis(800));
        (watch, count)
    }

    /// Waits up to two seconds for `count` to reach `want`, then a moment longer to see that
    /// it stays there.
    fn settles_at(count: &AtomicUsize, want: usize) -> usize {
        let deadline = Instant::now() + Duration::from_secs(2);
        while count.load(Ordering::SeqCst) < want && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(SETTLE * 4);
        count.load(Ordering::SeqCst)
    }

    fn run(program: &str, args: &[&str]) {
        let status = Command::new(program)
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap_or_else(|e| panic!("{program}: {e}"));
        assert!(status.success(), "{program} {args:?} failed");
    }

    struct Killed(Child);

    impl Drop for Killed {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn x11_env(display: &str) {
        std::env::remove_var("WAYLAND_DISPLAY");
        std::env::remove_var("WAYLAND_SOCKET");
        std::env::remove_var("XDG_SESSION_TYPE");
        std::env::set_var("DISPLAY", display);
    }

    /// On Xvfb a mode change is no restart, and neither is the host's own virtual display.
    #[test]
    fn xvfb_mode_changes_and_own_displays_are_quiet() {
        let _live = lock(&LIVE);
        if !installed("xrandr") {
            eprintln!("xrandr is not installed: test skipped");
            return;
        }
        let Some(display) = crate::linux::xvfb::VirtualDisplay::start() else {
            return;
        };
        x11_env(&display.name);
        let (watch, count) = counting_watch();
        let d = display.name.as_str();
        let mode = [
            "320x240", "6.00", "320", "336", "360", "400", "240", "243", "247", "250",
        ];
        run("xrandr", &[&["-d", d, "--newmode"][..], &mode[..]].concat());
        run("xrandr", &["-d", d, "--addmode", "screen", "320x240"]);
        run(
            "xrandr",
            &["-d", d, "--output", "screen", "--mode", "320x240"],
        );
        assert_eq!(settles_at(&count, 1), 0, "a mode change is no restart");
        let id = polter_desktop::add_virtual(&Desktop::X11, VirtualSlot::Display, 320, 240, false)
            .expect("virtual display");
        assert!(polter_desktop::outputs_of(&Desktop::X11)
            .unwrap()
            .iter()
            .any(|o| o.id == id));
        assert_eq!(settles_at(&count, 1), 0, "the own display is no restart");
        polter_desktop::remove_virtual(&Desktop::X11, VirtualSlot::Display).unwrap();
        assert_eq!(settles_at(&count, 1), 0, "removing it is none either");
        drop(watch);
    }

    /// Xvnc: turning its output off and on again is a restart each time; a mode change is not.
    #[test]
    fn xvnc_outputs_turned_on_and_off_are_told() {
        let _live = lock(&LIVE);
        if !installed("Xvnc") || !installed("xrandr") {
            eprintln!("Xvnc or xrandr is not installed: test skipped");
            return;
        }
        let name = format!(":{}", 700 + std::process::id() % 200);
        let server = Command::new("Xvnc")
            .args([&name, "-geometry", "800x600", "-SecurityTypes", "None"])
            .args(["-nolisten", "tcp", "-rfbport", "-1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvnc starts");
        let _server = Killed(server);
        let deadline = Instant::now() + Duration::from_secs(10);
        while x11rb::connect(Some(&name)).is_err() {
            assert!(Instant::now() < deadline, "Xvnc accepts clients");
            std::thread::sleep(Duration::from_millis(50));
        }
        x11_env(&name);
        let names = || -> Vec<String> {
            let list = polter_desktop::outputs_of(&Desktop::X11).unwrap();
            list.into_iter().map(|o| o.name).collect()
        };
        assert_eq!(names(), ["VNC-0"]);
        let (watch, count) = counting_watch();
        run("xrandr", &["--output", "VNC-0", "--mode", "1024x768"]);
        assert_eq!(settles_at(&count, 1), 0, "a mode change is no restart");
        run("xrandr", &["--output", "VNC-0", "--off"]);
        // With no output on, the whole screen stands in for one.
        assert_eq!(names(), ["screen"]);
        assert_eq!(settles_at(&count, 1), 1, "an output turned off");
        run("xrandr", &["--output", "VNC-0", "--mode", "800x600"]);
        assert_eq!(names(), ["VNC-0"]);
        assert_eq!(settles_at(&count, 2), 2, "an output turned on");
        drop(watch);
    }

    /// Headless Sway: an output made and unplugged is a restart each time; a mode change is
    /// not.
    #[test]
    fn sway_outputs_made_and_unplugged_are_told() {
        let _live = lock(&LIVE);
        if !installed("sway") || !installed("swaymsg") {
            eprintln!("sway is not installed: test skipped");
            return;
        }
        let runtime = std::env::temp_dir().join(format!("polter-watch-{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = runtime.join("config");
        std::fs::write(&config, "output * resolution 1280x720\n").unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
        std::env::remove_var("DISPLAY");
        let sway = Command::new("sway")
            .arg("-c")
            .arg(&config)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_RENDERER", "pixman")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("sway starts");
        let _sway = Killed(sway);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let entries: Vec<String> = std::fs::read_dir(&runtime)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            let wayland = entries
                .iter()
                .find(|n| n.starts_with("wayland-") && !n.ends_with(".lock"));
            let sock = entries.iter().find(|n| n.starts_with("sway-ipc."));
            if let (Some(w), Some(s)) = (wayland, sock) {
                std::env::set_var("WAYLAND_DISPLAY", w);
                std::env::set_var("SWAYSOCK", runtime.join(s));
                break;
            }
            assert!(Instant::now() < deadline, "sway starts its sockets");
            std::thread::sleep(Duration::from_millis(50));
        }
        while polter_desktop::outputs()
            .map(|l| l.is_empty())
            .unwrap_or(true)
        {
            assert!(Instant::now() < deadline, "sway shows an output");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(polter_desktop::detect(), Desktop::Wlroots);
        let (watch, count) = counting_watch();
        run("swaymsg", &["create_output"]);
        assert_eq!(settles_at(&count, 1), 1, "an output made");
        run("swaymsg", &["output", "HEADLESS-2", "mode", "800x600"]);
        assert_eq!(settles_at(&count, 2), 1, "a mode change is no restart");
        let mut told = 1;
        // Sway 1.7 cannot commit a disabled headless output and has no `unplug`: those steps
        // are skipped there.
        if sway_changes(&["output", "HEADLESS-2", "disable"], false) {
            told += 1;
            assert_eq!(settles_at(&count, told), told, "an output disabled");
            assert!(sway_changes(&["output", "HEADLESS-2", "enable"], true));
            told += 1;
            assert_eq!(settles_at(&count, told), told, "an output enabled");
        } else {
            eprintln!("This Sway cannot disable a headless output: step skipped");
        }
        if sway_changes(&["output", "HEADLESS-2", "unplug"], false) {
            told += 1;
            assert_eq!(settles_at(&count, told), told, "an output unplugged");
        } else {
            eprintln!("This Sway cannot unplug an output: step skipped");
        }
        if polter_desktop::virtual_offered(&Desktop::Wlroots) {
            let slot = VirtualSlot::Display;
            polter_desktop::add_virtual(&Desktop::Wlroots, slot, 640, 480, false).unwrap();
            assert_eq!(
                settles_at(&count, told + 1),
                told,
                "the own display is no restart"
            );
            polter_desktop::remove_virtual(&Desktop::Wlroots, slot).unwrap();
            assert_eq!(
                settles_at(&count, told + 1),
                told,
                "removing it is none either"
            );
        } else {
            eprintln!("This Sway cannot remove a virtual display: step skipped");
        }
        drop(watch);
        // The watch threads see the stop before Sway goes away.
        std::thread::sleep(STOP_POLL * 2);
        let _ = std::fs::remove_dir_all(&runtime);
    }

    /// Runs a Sway command on `HEADLESS-2`; whether the output is then shown as `shown`.
    fn sway_changes(args: &[&str], shown: bool) -> bool {
        let _ = Command::new("swaymsg")
            .args(args)
            .stdout(Stdio::null())
            .status();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let now = polter_desktop::outputs()
                .unwrap_or_default()
                .iter()
                .any(|o| o.name == "HEADLESS-2");
            if now == shown {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// GNOME (run under `packaging/linux/portal/gnome-session.sh`): Mutter reports a monitor
    /// made by another program, and the watch tells it when it comes and goes; the host's own
    /// virtual display is no restart.
    #[test]
    fn gnome_monitors_of_others_are_told() {
        let _live = lock(&LIVE);
        if polter_desktop::detect() != Desktop::Portal
            || !polter_portal::mutter::virtual_available()
        {
            eprintln!("No GNOME session: test skipped");
            return;
        }
        let run = Arc::new(Run::default());
        let (tx, rx) = mpsc::channel();
        watch_bus(&run, &tx, false);
        let (watch, count) = counting_watch();
        let other = polter_portal::mutter::VirtualMonitor::open(800, 600).expect("monitor");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(Poke::Outputs),
            "MonitorsChanged"
        );
        assert_eq!(settles_at(&count, 1), 1, "a monitor made");
        let slot = VirtualSlot::Display;
        polter_desktop::add_virtual(&Desktop::Portal, slot, 640, 480, false).unwrap();
        assert_eq!(settles_at(&count, 2), 1, "the own display is no restart");
        polter_desktop::remove_virtual(&Desktop::Portal, slot).unwrap();
        assert_eq!(settles_at(&count, 2), 1, "removing it is none either");
        drop(other);
        assert_eq!(settles_at(&count, 2), 2, "a monitor removed");
        drop(watch);
        run.stop();
    }

    /// A wake notice on a stand-in system bus is told.
    #[test]
    fn logind_wake_is_told() {
        let _live = lock(&LIVE);
        if !installed("dbus-daemon") {
            eprintln!("dbus-daemon is not installed: test skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("polter-wake-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("bus");
        let address = format!("unix:path={}", socket.display());
        let daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--address", &address])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon starts");
        let _daemon = Killed(daemon);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "dbus-daemon makes its socket");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", &address);
        let run = Arc::new(Run::default());
        let (tx, rx) = mpsc::channel();
        watch_bus(&run, &tx, true);
        assert_eq!(lock(&run.buses).len(), 1, "the watch listens");
        let logind = Bus::connect(&address, Box::new(|_| {})).unwrap();
        assert!(logind.request_name(LOGIN, 0).unwrap());
        let path = "/org/freedesktop/login1";
        logind
            .emit(
                path,
                LOGIN_MANAGER,
                "PrepareForSleep",
                vec![Value::Bool(true)],
            )
            .unwrap();
        logind
            .emit(
                path,
                LOGIN_MANAGER,
                "PrepareForSleep",
                vec![Value::Bool(false)],
            )
            .unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Poke::Woke));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        run.stop();
        logind.close();
        std::env::remove_var("DBUS_SYSTEM_BUS_ADDRESS");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
