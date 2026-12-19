//! What the headless host (`linux.rs`, shared with Linux) needs from Windows: starting in the
//! background and stopping the running copy, the stop requests (Ctrl+C, console close, logoff,
//! shutdown and `polter stop`), one host per sign-in session, and following network changes
//! and system sleep.

use std::fs::OpenOptions;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use polter_brand::{APP_NAME, CLI_NAME};
use polter_net::tailnet;
use polter_win_system::run::{self, SingleInstance, StopReason};

/// No console window for the background copy.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Its own process group: Ctrl+C in the starting console does not reach it.
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// How often the network adapters are compared.
const NETWORK_POLL: Duration = Duration::from_secs(3);
/// Quiet time after a network change before Tailscale is checked again.
const NETWORK_SETTLE: Duration = Duration::from_millis(1500);

/// The argument a start at logon and `polter start` pass: no console window.
pub const BACKGROUND_ARG: &str = "--background";

/// Log file of a host started in the background: `%LOCALAPPDATA%\Polter\host.log`.
fn log_file() -> PathBuf {
    polter_win_system::paths::local_app_data()
        .join(APP_NAME)
        .join("host.log")
}

/// Starts the host in the background (`polter start`) without a console window, logging to a
/// file. Returns what was done.
pub fn launch_in_background() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let log = log_file();
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let out = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(|e| format!("{}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    Command::new(exe)
        .arg(BACKGROUND_ARG)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(format!("Started in the background; log: {}", log.display()))
}

/// Whether a host answers on the loopback port.
fn host_answers() -> bool {
    matches!(
        crate::cli::loopback_call(
            tailnet::LOOPBACK_PORT,
            "GET",
            "/api/status",
            None,
            Duration::from_secs(1)
        ),
        crate::cli::LocalResult::Response(..)
    )
}

/// Stops the running host of this sign-in session (`polter stop`) through its stop event.
/// Returns how many hosts were stopped.
pub fn stop_running() -> Result<usize, String> {
    if !run::signal_stop_event().map_err(|e| format!("Could not stop {APP_NAME}: {e}"))? {
        return Ok(0);
    }
    let deadline = Instant::now() + crate::linux::STOP_LIMIT + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !host_answers() {
            return Ok(1);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("{APP_NAME} did not stop in time."))
}

/// What claiming the one host of this sign-in session found.
pub(crate) enum Claim {
    /// This process is the host; the claim lasts as long as the value.
    Held(SingleInstance),
    /// Another copy is the host.
    Taken,
    /// The claim could not be made (logged); the loopback port still keeps a second host out.
    Unknown,
}

/// Claims the one host of this sign-in session.
pub(crate) fn single_instance() -> Claim {
    match SingleInstance::acquire_host() {
        Ok(Some(claim)) => Claim::Held(claim),
        Ok(None) => Claim::Taken,
        Err(e) => {
            eprintln!("One-copy check unavailable: {e}");
            Claim::Unknown
        }
    }
}

/// Stop requests of this process.
pub(crate) struct StopRequests;

impl StopRequests {
    /// Installs the console, session-end and stop-event handlers.
    pub(crate) fn install() -> StopRequests {
        if let Err(e) = run::install_stop_handlers() {
            eprintln!("Logoff and shutdown are not followed: {e}");
        }
        if let Err(e) = run::listen_for_stop_event() {
            eprintln!("`{CLI_NAME} stop` cannot reach this host: {e}");
        }
        StopRequests
    }

    /// Waits for the first stop request and names it.
    pub(crate) fn wait(&self) -> &'static str {
        loop {
            if let Some(reason) = run::wait_for_stop(Duration::from_secs(3600)) {
                return match reason {
                    StopReason::Interrupt => "stop request",
                    StopReason::ConsoleClosed => "console closed",
                    StopReason::Logoff => "sign-out",
                    StopReason::Shutdown => "shutdown",
                };
            }
        }
    }

    /// Windows reports only the first request; a stuck stop ends at the time limit instead.
    pub(crate) fn wait_again(&self) {
        loop {
            std::thread::park();
        }
    }

    /// Lets Windows end the process: a close, logoff or shutdown handler waits for this.
    pub(crate) fn finished(&self) {
        run::stop_finished();
    }
}

/// The adapters as compared for changes: index, state and IPv4 addresses.
fn network_snapshot() -> Vec<(u32, bool, Vec<(std::net::Ipv4Addr, u8)>)> {
    polter_win_system::net::interfaces()
        .into_iter()
        .map(|i| {
            (
                i.index,
                i.up,
                i.v4.iter().map(|a| (a.ip, a.prefix)).collect(),
            )
        })
        .collect()
}

/// Calls `changed` after adapters or their addresses changed and stayed quiet for a moment.
/// Polled: the change notifications of IP Helper are not wrapped yet.
pub(crate) fn watch_network(changed: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("network-watch".into())
        .spawn(move || {
            let mut last = network_snapshot();
            loop {
                std::thread::sleep(NETWORK_POLL);
                let now = network_snapshot();
                if now == last {
                    continue;
                }
                // Let the burst of a reconnect settle.
                let mut settled = now;
                loop {
                    std::thread::sleep(NETWORK_SETTLE);
                    let again = network_snapshot();
                    if again == settled {
                        break;
                    }
                    settled = again;
                }
                last = settled;
                changed();
            }
        });
}

/// Calls `woke` after the system slept: the performance counter keeps counting while the
/// computer sleeps and this thread does not run, so a short pause measures long.
pub(crate) fn watch_sleep(woke: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("sleep-watch".into())
        .spawn(move || loop {
            let pause = Duration::from_secs(2);
            let before = polter_win_system::clock::uptime_ns();
            std::thread::sleep(pause);
            let passed = polter_win_system::clock::uptime_ns().saturating_sub(before);
            if u128::from(passed) >= (pause + crate::linux::SLEEP_GAP).as_nanos() {
                woke();
            }
        });
}
