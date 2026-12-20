//! Wakes the screen when a viewer connects and keeps it from blanking while viewers are
//! connected.
//!
//! - X11: DPMS is forced on and the screen saver reset; while active, the screen saver (and
//!   with it DPMS blanking) is suspended through the MIT-SCREEN-SAVER extension for as long as
//!   this process keeps its connection.
//! - wlroots: outputs are switched on through wlr-output-power-management. Wayland has no
//!   idle inhibition without a visible window, so the screen stays awake only through the
//!   logind inhibitor below and the remote input itself, which counts as activity.
//! - GNOME, KDE Plasma and other desktops with a screen saver service on the session bus: the
//!   screen saver is woken (`SimulateUserActivity`, GNOME's `SetActive(false)`) and, while
//!   active, inhibited through `org.freedesktop.ScreenSaver.Inhibit` for as long as this
//!   process keeps its bus connection. GNOME and KDE blank the screen on their own idle timer,
//!   which the logind inhibitor below does not stop.
//! - Every desktop: a `systemd-inhibit` child holds an idle and sleep inhibitor while active,
//!   when systemd is there. Its command reads the host's pipe until it closes, so it ends with
//!   the host even when the host is killed.

use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use polter_brand::APP_NAME;
use polter_desktop::Desktop;
use polter_portal::dbus::{Bus, Message, Value};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection as WlConnection, Dispatch, QueueHandle};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1, zwlr_output_power_v1,
};
use x11rb::connection::RequestConnection;
use x11rb::protocol::dpms::{self, ConnectionExt as _};
use x11rb::protocol::screensaver::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, ScreenSaver};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

struct PowerState {
    holds_awake: bool,
    /// X connection that keeps the screen saver suspended while it is open.
    x_suspend: Option<RustConnection>,
    /// Session bus inhibition of the desktop's screen saver.
    saver_inhibit: Option<SaverInhibit>,
    inhibitor: Option<Child>,
}

static STATE: Mutex<PowerState> = Mutex::new(PowerState {
    holds_awake: false,
    x_suspend: None,
    saver_inhibit: None,
    inhibitor: None,
});

/// The freedesktop screen saver service, its object and interface.
const SAVER: &str = "org.freedesktop.ScreenSaver";
const SAVER_PATH: &str = "/org/freedesktop/ScreenSaver";
/// GNOME's screen saver service, its object and interface.
const GNOME_SAVER: &str = "org.gnome.ScreenSaver";
const GNOME_SAVER_PATH: &str = "/org/gnome/ScreenSaver";
/// Why the screen is kept awake, as the desktop shows it.
const AWAKE_REASON: &str = "A remote viewer is connected";
/// How long a screen saver call may take.
const SAVER_CALL_LIMIT: Duration = Duration::from_secs(2);

/// Switches the screen on and resets the idle timer.
pub fn rouse_display() {
    match polter_desktop::detect() {
        Desktop::X11 => {
            if let Err(e) = rouse_x11() {
                eprintln!("Cannot wake the X display: {e}");
            }
        }
        Desktop::Wlroots => {
            if let Err(e) = rouse_wlroots() {
                eprintln!("Cannot wake the Wayland outputs: {e}");
            }
        }
        Desktop::Portal | Desktop::Unsupported(_) => {}
    }
    rouse_saver();
}

/// Keeps the screen awake while at least one remote viewer is active.
pub fn keep_awake(active: bool) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if active {
        rouse_display();
        if state.holds_awake {
            return;
        }
        state.holds_awake = true;
        if polter_desktop::detect() == Desktop::X11 {
            state.x_suspend = suspend_x11_saver();
        }
        state.saver_inhibit = SaverInhibit::start();
        state.inhibitor = spawn_inhibitor();
    } else if state.holds_awake {
        state.holds_awake = false;
        // Closing the connection ends the suspension.
        state.x_suspend = None;
        state.saver_inhibit = None;
        if let Some(mut child) = state.inhibitor.take() {
            // The closed pipe ends the command the inhibitor runs.
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Whether the screen is being kept awake.
pub fn holds_awake() -> bool {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).holds_awake
}

fn rouse_x11() -> Result<(), String> {
    let (conn, _) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let has_dpms = conn
        .extension_information(dpms::X11_EXTENSION_NAME)
        .map_err(|e| e.to_string())?
        .is_some();
    if has_dpms {
        let capable = conn
            .dpms_capable()
            .map_err(|e| e.to_string())?
            .reply()
            .map(|r| r.capable)
            .unwrap_or(false);
        if capable {
            conn.dpms_force_level(dpms::DPMSMode::ON)
                .map_err(|e| e.to_string())?;
        }
    }
    conn.force_screen_saver(ScreenSaver::RESET)
        .map_err(|e| e.to_string())?;
    conn.sync().map_err(|e| e.to_string())?;
    Ok(())
}

fn suspend_x11_saver() -> Option<RustConnection> {
    let (conn, _) = x11rb::connect(None).ok()?;
    conn.extension_information(screensaver::X11_EXTENSION_NAME)
        .ok()??;
    conn.screensaver_query_version(1, 1).ok()?.reply().ok()?;
    conn.screensaver_suspend(1).ok()?;
    conn.sync().ok()?;
    Some(conn)
}

/// Wakes the desktop's screen saver through the session bus, where it has one: KDE and others
/// count `SimulateUserActivity` as input, GNOME takes `SetActive(false)`.
fn rouse_saver() {
    let Ok(bus) = Bus::session(Box::new(|_| {})) else {
        return;
    };
    let calls = [
        Message::call(SAVER, SAVER_PATH, SAVER, "SimulateUserActivity", vec![]),
        Message::call(
            GNOME_SAVER,
            GNOME_SAVER_PATH,
            GNOME_SAVER,
            "SetActive",
            vec![Value::Bool(false)],
        ),
    ];
    for call in calls {
        // A desktop without the service answers with an error at once.
        let _ = bus.call(call, SAVER_CALL_LIMIT);
    }
    bus.close();
}

/// An `org.freedesktop.ScreenSaver.Inhibit` cookie and the connection it lives on.
struct SaverInhibit {
    bus: Bus,
    cookie: u32,
}

impl SaverInhibit {
    /// Asks the desktop's screen saver not to start; `None` where there is no such service.
    fn start() -> Option<SaverInhibit> {
        let bus = Bus::session(Box::new(|_| {})).ok()?;
        let call = Message::call(
            SAVER,
            SAVER_PATH,
            SAVER,
            "Inhibit",
            vec![Value::str(APP_NAME), Value::str(AWAKE_REASON)],
        );
        let cookie = bus
            .call(call, SAVER_CALL_LIMIT)
            .ok()
            .and_then(|reply| reply.arg(0).and_then(Value::as_u32));
        match cookie {
            Some(cookie) => Some(SaverInhibit { bus, cookie }),
            None => {
                bus.close();
                None
            }
        }
    }
}

impl Drop for SaverInhibit {
    /// Lifts the inhibition; the desktop would also lift it once the connection closes.
    fn drop(&mut self) {
        let call = Message::call(
            SAVER,
            SAVER_PATH,
            SAVER,
            "UnInhibit",
            vec![Value::U32(self.cookie)],
        );
        let _ = self.bus.call(call, SAVER_CALL_LIMIT);
        self.bus.close();
    }
}

/// Holds a logind idle and sleep inhibitor. The command under it reads the host's end of a
/// pipe, which closes when the host exits however it exits, so the inhibitor never outlives it.
fn spawn_inhibitor() -> Option<Child> {
    Command::new("systemd-inhibit")
        .args(inhibitor_args())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

/// Arguments of `systemd-inhibit`: what is held, by whom, and `cat`, which runs until its
/// input (the host's pipe) closes.
fn inhibitor_args() -> [String; 5] {
    [
        "--what=idle:sleep".into(),
        format!("--who={APP_NAME}"),
        format!("--why={AWAKE_REASON}"),
        "--mode=block".into(),
        "cat".into(),
    ]
}

struct Outputs(Vec<wl_output::WlOutput>);

fn rouse_wlroots() -> Result<(), String> {
    let conn = WlConnection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, mut queue) = registry_queue_init::<Outputs>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let manager: zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .map_err(|_| "the compositor lacks wlr-output-power-management".to_string())?;
    let mut outputs = Outputs(Vec::new());
    globals.contents().with_list(|list| {
        for g in list.iter().filter(|g| g.interface == "wl_output") {
            outputs
                .0
                .push(globals.registry().bind(g.name, g.version.min(4), &qh, ()));
        }
    });
    let powers: Vec<_> = outputs
        .0
        .iter()
        .map(|o| {
            let power = manager.get_output_power(o, &qh, ());
            power.set_mode(zwlr_output_power_v1::Mode::On);
            power
        })
        .collect();
    queue.roundtrip(&mut outputs).map_err(|e| e.to_string())?;
    for power in powers {
        power.destroy();
    }
    manager.destroy();
    let _ = conn.flush();
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Outputs {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Outputs {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1, ()> for Outputs {
    fn event(
        _: &mut Self,
        _: &zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
        _: zwlr_output_power_manager_v1::Event,
        _: &(),
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_output_power_v1::ZwlrOutputPowerV1, ()> for Outputs {
    fn event(
        _: &mut Self,
        _: &zwlr_output_power_v1::ZwlrOutputPowerV1,
        _: zwlr_output_power_v1::Event,
        _: &(),
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inhibitor_runs_until_its_input_closes() {
        let args = inhibitor_args();
        assert_eq!(args[0], "--what=idle:sleep");
        assert_eq!(args.last().map(String::as_str), Some("cat"));
    }
}
