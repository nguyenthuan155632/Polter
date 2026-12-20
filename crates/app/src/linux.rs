//! The Linux host: the HTTP server, the media engine and Tailscale sync running in the
//! foreground of a terminal or as a systemd user service, with no window. It prints how to
//! reach it (with a QR code in a terminal), says plainly what is missing, follows network
//! changes and system sleep, and stops cleanly on SIGTERM, SIGINT or SIGHUP.
//!
//! The Windows host is the same program in a console (or without one when started at logon);
//! its system hooks (stop requests, background start, one copy per session, network and sleep
//! watching) are in `windows.rs`.

use std::cell::RefCell;
#[cfg(target_os = "linux")]
use std::fs::OpenOptions;
use std::io::{IsTerminal, Write};
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use polter_brand::{APP_NAME, CLI_NAME};
use polter_desktop::Desktop;
use polter_json::{Object, Value};
#[cfg(target_os = "linux")]
use polter_net::settings::SettingsStore;
use polter_net::{direct, tailnet, TailnetMender};
use polter_platform::ScreenSet;
#[cfg(target_os = "linux")]
use polter_portal::Status as PortalStatus;
use polter_transfer::{ClipboardSync, PlatformTransfer, UploadRequest};

use crate::host::{AppEngineHooks, Host, HostSystem};
use crate::main_thread::{FileDisplayStore, MainExecutor, MainServices, ThreadMain};
use crate::server::{HostServer, ServerConfig};
use crate::web::WebAssets;
#[cfg(target_os = "windows")]
pub use crate::windows::{launch_in_background, stop_running};
#[cfg(target_os = "windows")]
use crate::windows::{watch_network, watch_sleep, StopRequests};

/// Exit code when the desktop can never be shared (a service manager should not retry).
pub const EXIT_UNSUPPORTED: i32 = 3;
/// How long the shared portal session stays open after the last viewer left.
#[cfg(target_os = "linux")]
const PORTAL_IDLE_CLOSE: Duration = Duration::from_secs(10);
/// Quiet time after a network change before Tailscale is checked again.
#[cfg(target_os = "linux")]
const NETWORK_SETTLE: Duration = Duration::from_millis(1500);
/// A gap between the boot clock and the monotonic clock growing by this much means sleep.
pub(crate) const SLEEP_GAP: Duration = Duration::from_secs(5);
/// Longest clean stop before the process exits anyway.
pub(crate) const STOP_LIMIT: Duration = Duration::from_secs(10);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The desktop this process was started in, detected once.
fn desktop() -> &'static Desktop {
    static DESKTOP: OnceLock<Desktop> = OnceLock::new();
    DESKTOP.get_or_init(polter_desktop::detect)
}

/// Whether this desktop lets the host switch display modes: RandR on X11, output management
/// on wlroots compositors, Mutter's display configuration on GNOME and `kscreen-doctor` on KDE
/// Plasma.
#[cfg(target_os = "linux")]
fn modes_switchable(desktop: &Desktop) -> bool {
    polter_desktop::modes_switchable(desktop)
}

/// Whether this desktop lets the host switch display modes: always on Windows.
#[cfg(target_os = "windows")]
fn modes_switchable(_desktop: &Desktop) -> bool {
    true
}

/// Whether a drop lands where it is released (in the folder, on the desktop or pasted into
/// the app there): on X11, which tells what window lies under a point, and on Sway, whose
/// layout tree does.
#[cfg(target_os = "linux")]
fn drops_at_point(desktop: &Desktop) -> bool {
    match desktop {
        Desktop::X11 => true,
        Desktop::Wlroots => polter_desktop::sway_ipc::version().is_some(),
        _ => false,
    }
}

/// Whether a drop lands where it is released: not yet on Windows.
#[cfg(target_os = "windows")]
fn drops_at_point(_desktop: &Desktop) -> bool {
    false
}

/// Fields `/api/status` adds on Linux and Windows: the desktop, what this host can offer (so
/// the viewer hides the rest), why video or sound is off, and the screen sharing approval state.
pub fn host_report() -> Object {
    let desktop = desktop();
    let mut report = polter_json::object! {
        "desktop" => desktop.label(),
        "virtualDisplays" => polter_desktop::virtual_offered(desktop),
        "displayModes" => modes_switchable(desktop),
        "dropAtPoint" => drops_at_point(desktop),
    };
    if let Some(why) = polter_media::encoder::encoder_unavailable_reason() {
        report.insert("videoProblem", why);
    }
    if let Some(why) = sound_problem() {
        report.insert("soundProblem", why.as_str());
    }
    #[cfg(target_os = "linux")]
    if *desktop == Desktop::Portal {
        let sharing = polter_portal::shared().status();
        // The portal asks the person at the computer; until they approve, neither the screen
        // nor input is granted.
        let approved = sharing_approved(&sharing, saved_approval());
        report.insert("screenRecording", approved);
        report.insert("accessibility", approved);
        report.insert("screenSharing", sharing_json(&sharing));
    }
    if let Some(why) = lock(&INPUT_PROBLEM).clone() {
        report.insert("inputProblem", why);
    }
    if let Some(Some(why)) = CLIPBOARD_PROBLEM.get() {
        report.insert("clipboardProblem", why.as_str());
    }
    report
}

/// Why remote input fails, as the last input session found.
static INPUT_PROBLEM: Mutex<Option<String>> = Mutex::new(None);
/// Why the clipboard cannot be synced, found at start-up.
static CLIPBOARD_PROBLEM: OnceLock<Option<String>> = OnceLock::new();
/// Sends a control message to every viewer.
type Broadcast = Arc<dyn Fn(&str) + Send + Sync>;
static BROADCAST: OnceLock<Broadcast> = OnceLock::new();

/// Records why input fails (or that it works again); a new reason is logged and sent to the
/// viewers as `{"type":"host-problem","area":"input","message":...}`.
pub fn note_input_problem(problem: Option<&str>) {
    let mut last = lock(&INPUT_PROBLEM);
    if last.as_deref() == problem {
        return;
    }
    *last = problem.map(str::to_string);
    drop(last);
    if let Some(why) = problem {
        eprintln!("Remote input: {why}");
        if let Some(send) = BROADCAST.get() {
            let message = polter_json::object! {
                "type" => "host-problem",
                "area" => "input",
                "message" => why,
            };
            send(&polter_json::to_string(&Value::Object(message)).unwrap_or_default());
        }
    }
}

fn sound_problem() -> &'static Option<String> {
    static PROBLEM: OnceLock<Option<String>> = OnceLock::new();
    PROBLEM.get_or_init(polter_audio::missing_sound_library)
}

/// `{"state": "...", ...}` for a portal status: `waiting` (with `seconds`), `ready`,
/// `opening`, `idle`, `closed`, or `failed` (with `message`).
#[cfg(target_os = "linux")]
pub fn sharing_json(status: &PortalStatus) -> Object {
    match status {
        PortalStatus::Idle => polter_json::object! { "state" => "idle" },
        PortalStatus::Opening => polter_json::object! { "state" => "opening" },
        PortalStatus::WaitingForApproval { seconds } => {
            polter_json::object! { "state" => "waiting", "seconds" => i64::from(*seconds) }
        }
        PortalStatus::Ready => polter_json::object! { "state" => "ready" },
        PortalStatus::Closed => polter_json::object! { "state" => "closed" },
        PortalStatus::Failed(e) => {
            polter_json::object! { "state" => "failed", "message" => e.to_string() }
        }
    }
}

/// Whether the screen may be shared and controlled through the portal: a session is open, or
/// an approval saved earlier lets the next one open without asking again.
#[cfg(target_os = "linux")]
pub fn sharing_approved(status: &PortalStatus, saved: bool) -> bool {
    match status {
        PortalStatus::Ready => true,
        PortalStatus::WaitingForApproval { .. } | PortalStatus::Failed(_) => false,
        PortalStatus::Idle | PortalStatus::Opening | PortalStatus::Closed => saved,
    }
}

/// Whether an approval of screen sharing is saved in the settings file.
#[cfg(target_os = "linux")]
fn saved_approval() -> bool {
    SettingsStore::new(polter_net::settings::default_path())
        .portal_restore_token()
        .is_some()
}

/// Control message for viewers about the screen sharing approval.
#[cfg(target_os = "linux")]
pub fn sharing_message(status: &PortalStatus) -> String {
    let mut message = sharing_json(status);
    message.insert("type", "screen-sharing");
    polter_json::to_string(&Value::Object(message)).unwrap_or_default()
}

/// Folder for the pid file: `$XDG_RUNTIME_DIR/polter`, else a private folder in /tmp.
#[cfg(target_os = "linux")]
fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join(CLI_NAME),
        // SAFETY: getuid has no preconditions.
        _ => std::env::temp_dir().join(format!("{CLI_NAME}-{}", unsafe { libc::getuid() })),
    }
}

#[cfg(target_os = "linux")]
fn pid_file() -> PathBuf {
    runtime_dir().join("host.pid")
}

/// Log file of a host started with `polter start` without the user service.
#[cfg(target_os = "linux")]
fn log_file() -> PathBuf {
    let base = match std::env::var_os("XDG_STATE_HOME") {
        Some(v) if std::path::Path::new(&v).is_absolute() => PathBuf::from(v),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"),
    };
    base.join(CLI_NAME).join("host.log")
}

#[cfg(target_os = "linux")]
pub(crate) fn systemctl(args: &[&str]) -> Option<std::process::Output> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()
}

/// Whether the user service is installed (systemd knows the unit).
#[cfg(target_os = "linux")]
pub(crate) fn service_installed() -> bool {
    systemctl(&["cat", crate::system::SERVICE_UNIT]).is_some_and(|o| o.status.success())
}

/// Whether the host runs as the user service right now.
#[cfg(target_os = "linux")]
fn service_active() -> bool {
    systemctl(&["is-active", crate::system::SERVICE_UNIT])
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
}

/// Starts the host in the background (`polter start`): through the user service when it is
/// installed, else as a detached process logging to a file. Returns what was done.
#[cfg(target_os = "linux")]
pub fn launch_in_background() -> Result<String, String> {
    if service_installed() {
        let out = systemctl(&["start", crate::system::SERVICE_UNIT])
            .ok_or("systemctl could not be run")?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        return Ok(format!(
            "Started the {} user service; its log: journalctl --user -u {}",
            CLI_NAME,
            crate::system::SERVICE_UNIT
        ));
    }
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
        .arg("--headless")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        // Its own process group: Ctrl+C in this terminal and its closing do not reach it.
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(format!("Started in the background; log: {}", log.display()))
}

#[cfg(target_os = "linux")]
fn read_pid() -> Option<i32> {
    std::fs::read_to_string(pid_file())
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Whether `pid` is a running copy of this program.
#[cfg(target_os = "linux")]
fn is_host_process(pid: i32) -> bool {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let mine = std::env::current_exe().ok();
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    pid != std::process::id() as i32 && (exe.is_some() && exe == mine || comm.trim() == CLI_NAME)
}

/// Stops the running host (`polter stop`): the user service, else the process in the pid
/// file. Returns how many hosts were stopped.
#[cfg(target_os = "linux")]
pub fn stop_running() -> Result<usize, String> {
    if service_active() {
        let out = systemctl(&["stop", crate::system::SERVICE_UNIT])
            .ok_or("systemctl could not be run")?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        return Ok(1);
    }
    let Some(pid) = read_pid().filter(|p| *p > 0 && is_host_process(*p)) else {
        return Ok(0);
    };
    // SAFETY: kill only sends a signal to the process the pid file names, checked above.
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return Err(format!(
            "Could not stop process {pid}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let deadline = Instant::now() + STOP_LIMIT + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return Ok(1);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("Process {pid} did not stop in time."))
}

/// Blocks the stop signals in this thread and every thread started after; [`wait_for_stop`]
/// receives them.
#[cfg(target_os = "linux")]
fn block_stop_signals() -> libc::sigset_t {
    // SAFETY: the set is initialized by sigemptyset before use; pthread_sigmask only reads it.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, sig);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

/// Waits for one of the blocked stop signals and returns it.
#[cfg(target_os = "linux")]
fn wait_for_stop(set: &libc::sigset_t) -> i32 {
    loop {
        let mut sig: libc::c_int = 0;
        // SAFETY: `set` was initialized by block_stop_signals; `sig` is a valid out pointer.
        if unsafe { libc::sigwait(set, &mut sig) } == 0 {
            return sig;
        }
    }
}

/// Stop requests of this process: SIGTERM, SIGINT and SIGHUP.
#[cfg(target_os = "linux")]
struct StopRequests(libc::sigset_t);

#[cfg(target_os = "linux")]
impl StopRequests {
    /// Blocks the stop signals in this thread and every thread started after.
    fn install() -> StopRequests {
        StopRequests(block_stop_signals())
    }

    /// Waits for a stop signal and names it.
    fn wait(&self) -> &'static str {
        signal_name(wait_for_stop(&self.0))
    }

    /// Waits for another stop signal.
    fn wait_again(&self) {
        let _ = wait_for_stop(&self.0);
    }

    /// Nothing waits for the cleanup on Linux.
    fn finished(&self) {}
}

/// Exit code when the desktop cannot be shared: final only for a running Wayland compositor
/// that offers no way to share it. No session yet, or a display server that does not answer
/// (yet), may change: a failure the service manager retries.
#[cfg(target_os = "linux")]
fn unsupported_exit_code() -> i32 {
    if wayland_compositor_running() {
        EXIT_UNSUPPORTED
    } else {
        1
    }
}

/// Exit code when the desktop cannot be shared.
#[cfg(target_os = "windows")]
fn unsupported_exit_code() -> i32 {
    EXIT_UNSUPPORTED
}

/// Arguments the host itself takes.
#[cfg(target_os = "linux")]
const HOST_ARGS: [&str; 1] = ["--headless"];
/// Arguments the host itself takes; `--background` (start at logon, `polter start`) also
/// lets go of the console.
#[cfg(target_os = "windows")]
const HOST_ARGS: [&str; 2] = ["--headless", crate::windows::BACKGROUND_ARG];

/// Prints `text` as a QR code with half-block characters, dark on light whatever the
/// terminal's colors, with the quiet zone the standard asks for.
pub fn qr_lines(text: &str) -> Option<Vec<String>> {
    let mut buf = [0u8; polter_qr::BUF_LEN];
    if !polter_qr::encode(text.as_bytes(), &mut buf) {
        return None;
    }
    let size = polter_qr::get_size(&buf);
    let quiet = 2;
    let dark = |x: i32, y: i32| {
        (0..size).contains(&x) && (0..size).contains(&y) && polter_qr::get_module(&buf, x, y)
    };
    let mut lines = Vec::new();
    let mut y = -quiet;
    while y < size + quiet {
        // Black text on a white background; each character holds two rows of modules.
        let mut line = String::from("\x1b[38;5;16;48;5;231m");
        for x in -quiet..size + quiet {
            line.push(match (dark(x, y), dark(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        line.push_str("\x1b[0m");
        lines.push(line);
        y += 2;
    }
    Some(lines)
}

/// What is printed once Tailscale has been checked: the addresses and, in a terminal, a QR
/// code to open the viewer from a phone.
fn print_access(host: &Host, tty: bool) {
    let mut out = std::io::stdout().lock();
    match host.access() {
        Some(access) => {
            let _ = writeln!(out, "Open this on your other devices: {}", access.url);
            if tty {
                for line in qr_lines(&access.url).unwrap_or_default() {
                    let _ = writeln!(out, "  {line}");
                }
            }
        }
        None => {
            let problem = host
                .tailnet_problem()
                .unwrap_or_else(|| "not connected".to_string());
            let _ = writeln!(out, "Tailscale: {problem}");
            let _ = writeln!(
                out,
                "  Without Tailscale, turn on the Direct Network for this network: `{CLI_NAME} direct on`."
            );
        }
    }
    let gate = host.gate_settings();
    if gate.enabled && !gate.token.is_empty() {
        let links: Vec<String> = direct::interfaces()
            .iter()
            .map(|nic| direct::invite_url(&nic.address, gate.port, &gate.token))
            .collect();
        if tty {
            // The links carry the access token: they are shown in a terminal only, not logged.
            let _ = writeln!(out, "Direct Network:");
            for link in &links {
                let _ = writeln!(out, "  {link}");
            }
            if let Some(first) = links.first() {
                for line in qr_lines(first).unwrap_or_default() {
                    let _ = writeln!(out, "  {line}");
                }
            }
        } else {
            let _ = writeln!(
                out,
                "Direct Network: on (port {}); `{CLI_NAME} status` shows the links.",
                gate.port
            );
        }
    }
    let _ = out.flush();
}

/// Prints what is missing for video, sound and screen capture.
fn print_checks(host: &Host) {
    // A screen that cannot be captured or controlled: shown in the viewer as the display error.
    if let Some(why) = polter_platform::permissions::problem() {
        eprintln!("Screen: {why}");
        host.set_screen_problem(Some(why));
    }
    if let Some(why) = polter_media::encoder::encoder_unavailable_reason() {
        eprintln!("Video: no encoder works, so no picture can be sent. {why}");
    }
    if let Some(why) = sound_problem() {
        eprintln!("Sound: off ({why}). The screen still works without it.");
    }
    #[cfg(target_os = "linux")]
    if *desktop() == Desktop::Portal {
        if let Err(e) = polter_portal::pipewire::library_version() {
            eprintln!("Screen capture: {e}");
        }
    }
    if let Some(Some(why)) = CLIPBOARD_PROBLEM.get() {
        eprintln!("Clipboard: not synced ({why})");
    }
    let displays = crate::main_thread::on_main(&**host.main(), |s| s.displays.borrow().list())
        .unwrap_or_default();
    if displays.is_empty() {
        let why = polter_desktop::outputs_of(desktop())
            .err()
            .unwrap_or_else(|| "the desktop reports no monitor".to_string());
        eprintln!("Displays: none ({why})");
    } else {
        for row in displays {
            println!(
                "Display:  {} {}x{}{}",
                row.name,
                row.width,
                row.height,
                if row.primary { " (main)" } else { "" }
            );
        }
    }
}

/// Saves the portal's restore tokens in the settings file and tells viewers and the terminal
/// about the approval question.
#[cfg(target_os = "linux")]
fn wire_portal(host: &Arc<Host>, settings: SettingsStore) {
    let shared = polter_portal::shared();
    let save = settings.clone();
    shared.set_token_store(polter_portal::TokenStore {
        load: Box::new(move || settings.portal_restore_token()),
        save: Box::new(move |token| {
            if let Err(e) = save.set_portal_restore_token(token) {
                eprintln!("Screen sharing approval could not be saved: {e}");
            }
        }),
    });
    let engine = host.media().clone();
    let asked = Arc::new(AtomicBool::new(false));
    shared.set_status_listener(Some(Arc::new(move |status: &PortalStatus| {
        engine.broadcast(&sharing_message(status));
        match status {
            PortalStatus::WaitingForApproval { .. } => {
                if !asked.swap(true, Ordering::SeqCst) {
                    println!(
                        "Screen sharing: approve the request shown on this computer's screen \
                         (choose the screens and allow remote control)."
                    );
                }
            }
            PortalStatus::Ready => {
                if asked.swap(false, Ordering::SeqCst) {
                    println!("Screen sharing: approved.");
                }
            }
            PortalStatus::Failed(e) => {
                asked.store(false, Ordering::SeqCst);
                eprintln!("Screen sharing: {e}");
            }
            PortalStatus::Closed => {
                println!(
                    "Screen sharing: ended on this computer; the next connection starts it again."
                );
            }
            PortalStatus::Idle | PortalStatus::Opening => {}
        }
    })));
}

/// Closes the shared portal session (and the desktop's "screen is shared" indicator) once no
/// viewer has been connected for a while.
#[cfg(target_os = "linux")]
fn close_idle_portal(host: Arc<Host>, stopping: Arc<AtomicBool>) {
    let mut idle_since: Option<Instant> = None;
    while !stopping.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(2));
        let shared = polter_portal::shared();
        if host.media().live_sessions() > 0 || shared.current().is_none() {
            idle_since = None;
            continue;
        }
        let since = *idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= PORTAL_IDLE_CLOSE {
            shared.close();
            idle_since = None;
        }
    }
}

/// Calls `changed` after network interfaces, addresses or routes changed and stayed quiet for
/// a moment (rtnetlink multicast groups).
#[cfg(target_os = "linux")]
fn watch_network(changed: impl Fn() + Send + 'static) {
    // SAFETY: plain socket call; the descriptor is checked and owned below.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        eprintln!(
            "Network changes are not followed: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    // SAFETY: `fd` is a new descriptor owned by nothing else.
    let fd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
    // SAFETY: an all-zero sockaddr_nl is valid; the fields are set below.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = (libc::RTMGRP_LINK
        | libc::RTMGRP_IPV4_IFADDR
        | libc::RTMGRP_IPV6_IFADDR
        | libc::RTMGRP_IPV4_ROUTE) as u32;
    // SAFETY: `addr` is a valid sockaddr_nl of the given size.
    let bound = unsafe {
        libc::bind(
            raw,
            std::ptr::addr_of!(addr).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if bound != 0 {
        eprintln!(
            "Network changes are not followed: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let _ = std::thread::Builder::new()
        .name("netlink".into())
        .spawn(move || {
            let _keep = fd;
            let mut buf = vec![0u8; 16 * 1024];
            let wait = |ms: i32| {
                let mut pfd = libc::pollfd {
                    fd: raw,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid pollfd.
                unsafe { libc::poll(&mut pfd, 1, ms) > 0 }
            };
            loop {
                if !wait(-1) {
                    continue;
                }
                // Drain this burst and everything that follows until the network is quiet.
                loop {
                    // SAFETY: `buf` is valid for its whole length.
                    let n = unsafe { libc::recv(raw, buf.as_mut_ptr().cast(), buf.len(), 0) };
                    if n < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.raw_os_error() != Some(libc::ENOBUFS)
                            && err.kind() != std::io::ErrorKind::Interrupted
                        {
                            eprintln!("Network changes are no longer followed: {err}");
                            return;
                        }
                    }
                    if !wait(NETWORK_SETTLE.as_millis() as i32) {
                        break;
                    }
                }
                changed();
            }
        });
}

#[cfg(target_os = "linux")]
fn clock_ns(clock: libc::clockid_t) -> i128 {
    // SAFETY: an all-zero timespec is valid and clock_gettime fills it.
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: `ts` is a valid out pointer.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec)
}

/// Calls `woke` after the system slept: the boot clock counts sleep, the monotonic one does
/// not, so their gap grows by the time asleep.
#[cfg(target_os = "linux")]
fn watch_sleep(woke: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("sleep-watch".into())
        .spawn(move || {
            let gap = || clock_ns(libc::CLOCK_BOOTTIME) - clock_ns(libc::CLOCK_MONOTONIC);
            let mut last = gap();
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let now = gap();
                if now - last >= SLEEP_GAP.as_nanos() as i128 {
                    woke();
                }
                last = now;
            }
        });
}

/// One Tailscale sync: publishes the result to the server and host; returns whether the
/// tailnet is reachable.
fn resync_tailnet(host: &Host, server: &HostServer, log_errors: bool) -> bool {
    let had_link = host.access().is_some();
    let problem_before = host.tailnet_problem();
    match tailnet::connect_retrying(
        had_link,
        tailnet::RETRY_PAUSE,
        tailnet::connect,
        std::thread::sleep,
    ) {
        Ok(access) => {
            server.set_tailnet_link(Some(&access.url));
            if log_errors && !had_link {
                println!("Tailscale: connected; open {}", access.url);
            }
            host.set_access(Some(access));
            host.set_tailnet_problem(None);
        }
        Err(e) => {
            server.set_tailnet_link(None);
            host.set_access(None);
            // Every network change checks again: say it once, not after each check.
            if log_errors && (had_link || problem_before.as_deref() != Some(e.message())) {
                eprintln!("Tailscale: {}", e.message());
            }
            host.set_tailnet_problem(Some(e.message().to_string()));
        }
    }
    host.access().is_some()
}

/// Whether another host already answers on the loopback port.
fn other_host_running() -> bool {
    matches!(
        crate::cli::loopback_call(
            tailnet::LOOPBACK_PORT,
            "GET",
            "/api/status",
            None,
            Duration::from_secs(2)
        ),
        crate::cli::LocalResult::Response(200, _)
    )
}

/// Whether a Wayland compositor's socket is there to connect to.
#[cfg(target_os = "linux")]
fn wayland_compositor_running() -> bool {
    let Some(name) = std::env::var_os("WAYLAND_DISPLAY").filter(|n| !n.is_empty()) else {
        return false;
    };
    let path = PathBuf::from(&name);
    let path = if path.is_absolute() {
        path
    } else {
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join(path)
    };
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Runs the host until a stop signal; returns the exit code.
pub fn run(args: Vec<String>) -> i32 {
    let signals = StopRequests::install();
    #[cfg(target_os = "windows")]
    if args.iter().any(|a| a == crate::windows::BACKGROUND_ARG) {
        polter_win_system::run::detach_console();
    }
    #[cfg(target_os = "windows")]
    let tty = std::io::stdout().is_terminal() && polter_win_system::run::enable_console_escapes();
    #[cfg(target_os = "linux")]
    let tty = std::io::stdout().is_terminal();
    println!(
        "{APP_NAME} {} on {} ({})",
        crate::system::host_version(),
        crate::system::os_version_string(),
        crate::system::arch()
    );
    if let Some(unknown) = args
        .iter()
        .skip(1)
        .find(|a| !HOST_ARGS.contains(&a.as_str()))
    {
        eprintln!("Unknown option {unknown}. Run `{CLI_NAME} --help`.");
        return 2;
    }
    let desktop = desktop();
    if let Desktop::Unsupported(why) = desktop {
        eprintln!("This desktop cannot be shared: {why}");
        return unsupported_exit_code();
    }
    println!("Desktop:  {}", desktop.label());
    if other_host_running() {
        eprintln!(
            "{APP_NAME} is already running on this computer. `{CLI_NAME} status` shows it, \
             `{CLI_NAME} stop` stops it."
        );
        return 1;
    }
    #[cfg(target_os = "windows")]
    let _one_copy = match crate::windows::single_instance() {
        crate::windows::Claim::Taken => {
            eprintln!(
                "{APP_NAME} is already running for this user. `{CLI_NAME} status` shows it, \
                 `{CLI_NAME} stop` stops it."
            );
            return 1;
        }
        claim => claim,
    };

    let settings_path = polter_net::settings::default_path();
    let transfer = PlatformTransfer::new();
    let (downloads_tx, downloads_rx) = mpsc::channel();
    let main_transfer = transfer.clone();
    let main: Arc<dyn MainExecutor> = ThreadMain::start(move || {
        let clipboard = ClipboardSync::new(main_transfer);
        let _ = CLIPBOARD_PROBLEM.set(clipboard.problem().map(str::to_string));
        let _ = downloads_tx.send(clipboard.downloads());
        let mut screens = ScreenSet::new(FileDisplayStore::new());
        // A virtual display saved by an earlier run is made again, as on macOS.
        if let Err(e) = screens.revive_virtual() {
            eprintln!("The saved virtual display could not be made again: {}", e.message());
        }
        MainServices {
            clipboard,
            displays: RefCell::new(Box::new(screens)),
        }
    });
    let Ok(downloads) = downloads_rx.recv() else {
        eprintln!("The clipboard service could not start.");
        return 1;
    };
    crate::transports::register_transports();
    let host = Host::new(
        HostSystem::live(settings_path.clone()),
        main,
        transfer.clone(),
        crate::transports::make_backend(),
        Arc::new(AppEngineHooks),
    );
    let engine = host.media().clone();
    let _ = BROADCAST.set(Arc::new(move |message: &str| engine.broadcast(message)));
    #[cfg(target_os = "linux")]
    if *desktop == Desktop::Portal {
        wire_portal(&host, SettingsStore::new(settings_path.clone()));
    }
    let handler_host = host.clone();
    let upload_transfer = transfer;
    let server = HostServer::new(ServerConfig {
        port: tailnet::LOOPBACK_PORT,
        web: Arc::new(WebAssets::embedded_or_folder(
            std::env::var(crate::web::WEB_FOLDER_VARIABLE)
                .ok()
                .as_deref(),
        )),
        handler: Arc::new(move |request| handler_host.handle(request)),
        open_upload: Arc::new(move |spec| {
            let mut request = UploadRequest::new(&spec.filename, &spec.destination);
            request.relative_path = spec.subpath.as_deref();
            request.transfer_id = spec.batch.as_deref();
            request.is_directory = spec.folder;
            request.destination_path = spec.target_dir.as_deref();
            request.lease_folder = true;
            upload_transfer.open_leased_upload(&request)
        }),
        find_download: Arc::new(move |token| {
            downloads.get(token).map(|entry| (entry.path, entry.name))
        }),
        apple_touch_icon: None,
        pacer: polter_http::TransferPacer::shared(),
    });
    let applier_server = server.clone();
    host.set_gate_applier(Some(Arc::new(move |config| {
        applier_server.apply_gate(config).map_err(|e| e.to_string())
    })));

    let report_faults = Arc::new(AtomicBool::new(false));
    let sync_host = host.clone();
    let sync_server = server.clone();
    let sync_log = report_faults.clone();
    let recovery = Arc::new(TailnetMender::new(
        polter_net::RecoveryTiming::default(),
        move || resync_tailnet(&sync_host, &sync_server, sync_log.load(Ordering::SeqCst)),
    ));

    let http = server.clone();
    let http_failed = Arc::new(Mutex::new(None::<String>));
    let http_error = http_failed.clone();
    let _ = std::thread::Builder::new()
        .name("http".into())
        .spawn(move || {
            if let Err(e) = http.run() {
                *lock(&http_error) = Some(e.to_string());
            }
        });
    if let Err(e) = server.wait_until_ready() {
        let detail = lock(&http_failed).clone().unwrap_or_else(|| e.to_string());
        eprintln!(
            "The local web server could not start on 127.0.0.1:{}: {detail}",
            tailnet::LOOPBACK_PORT
        );
        return 1;
    }
    #[cfg(target_os = "linux")]
    let pid_path = pid_file();
    #[cfg(target_os = "linux")]
    {
        if let Some(dir) = pid_path.parent() {
            let _ = std::fs::DirBuilder::new().recursive(true).create(dir);
        }
        let _ = std::fs::write(&pid_path, format!("{}\n", std::process::id()));
    }
    println!(
        "Hub:      http://127.0.0.1:{}{} on this computer (share links, Direct Network, who is connected)",
        tailnet::LOOPBACK_PORT,
        crate::web::HUB_PATH
    );
    if host.gate_settings().enabled {
        if let Err(e) = host.change_gate(Some(true), None, false) {
            eprintln!("Direct Network: {}", e.message);
        }
    }
    print_checks(&host);
    #[cfg(target_os = "linux")]
    crate::tray_linux::start(host.clone());
    #[cfg(target_os = "windows")]
    if host.gate_settings().enabled {
        if let Ok(exe) = std::env::current_exe() {
            eprintln!(
                "{}",
                polter_win_system::run::firewall_advice(&exe, host.gate_settings().port)
            );
        }
    }

    let stopping = Arc::new(AtomicBool::new(false));
    let access_host = host.clone();
    let first_sync = recovery.clone();
    let faults = report_faults.clone();
    let _ = std::thread::Builder::new()
        .name("tailnet".into())
        .spawn(move || {
            first_sync.recover_now(false);
            faults.store(true, Ordering::SeqCst);
            print_access(&access_host, tty);
        });
    let net_recovery = recovery.clone();
    let net_host = host.clone();
    watch_network(move || net_recovery.on_network_back(net_host.access().is_some()));
    let wake_recovery = recovery.clone();
    watch_sleep(move || wake_recovery.on_system_wake());

    #[cfg(target_os = "linux")]
    if *desktop == Desktop::Portal {
        let idle_host = host.clone();
        let idle_stop = stopping.clone();
        let _ = std::thread::Builder::new()
            .name("portal-idle".into())
            .spawn(move || close_idle_portal(idle_host, idle_stop));
        let settings = SettingsStore::new(settings_path);
        if settings.portal_restore_token().is_none() {
            // Ask now, while someone is likely at the computer that is being set up, so that
            // the first remote connection does not wait for an approval nobody can give.
            let ask_host = host.clone();
            let _ = std::thread::Builder::new()
                .name("portal-approval".into())
                .spawn(move || {
                    if polter_portal::shared().get_retrying().is_ok()
                        && ask_host.media().live_sessions() == 0
                    {
                        polter_portal::shared().close();
                    }
                });
        }
    }

    let signals = Arc::new(signals);
    println!("Stopping ({}).", signals.wait());
    stopping.store(true, Ordering::SeqCst);
    // A second signal, or a stop that hangs, ends the process at once.
    let guard_signals = signals.clone();
    let _ = std::thread::Builder::new()
        .name("stop-guard".into())
        .spawn(move || {
            let started = Instant::now();
            let (tx, rx) = mpsc::channel::<()>();
            std::thread::spawn(move || {
                guard_signals.wait_again();
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(STOP_LIMIT.saturating_sub(started.elapsed()));
            eprintln!("Stopped without finishing cleanup.");
            std::process::exit(1);
        });
    recovery.stop();
    #[cfg(target_os = "linux")]
    polter_portal::shared().cancel_open();
    host.media().close_all();
    // A shared window fitted to a phone gets its own size back now, not after the grace a
    // viewer has to come back (none on Windows, which shares no windows).
    host.restore_windows();
    host.lift_privacy_screen();
    #[cfg(target_os = "linux")]
    if *desktop == Desktop::Portal {
        polter_portal::shared().close();
    }
    let _ = crate::main_thread::on_main(&**host.main(), |s| {
        s.displays.borrow_mut().revert_physical();
    });
    server.stop();
    polter_platform::power::keep_awake(false);
    #[cfg(target_os = "linux")]
    if read_pid() == Some(std::process::id() as i32) {
        let _ = std::fs::remove_file(&pid_path);
    }
    println!("Stopped.");
    signals.finished();
    0
}

#[cfg(target_os = "linux")]
fn signal_name(sig: i32) -> &'static str {
    match sig {
        libc::SIGTERM => "SIGTERM",
        libc::SIGINT => "SIGINT",
        libc::SIGHUP => "SIGHUP",
        _ => "signal",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_code_has_quiet_zone_and_two_rows_per_line() {
        let lines = qr_lines("https://example.ts.net:7443").unwrap();
        let mut buf = [0u8; polter_qr::BUF_LEN];
        assert!(polter_qr::encode(b"https://example.ts.net:7443", &mut buf));
        let size = polter_qr::get_size(&buf) as usize;
        assert_eq!(lines.len(), (size + 4).div_ceil(2));
        let body = |l: &str| {
            l.trim_start_matches("\x1b[38;5;16;48;5;231m")
                .trim_end_matches("\x1b[0m")
                .chars()
                .count()
        };
        assert!(lines.iter().all(|l| body(l) == size + 4));
        // The first line is quiet zone; the next starts with the finder pattern's top edge.
        assert_eq!(body(&lines[0].replace(' ', "")), 0);
        assert!(lines[1].contains("  █▀▀▀▀▀█"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sharing_states_for_the_viewer() {
        assert_eq!(
            sharing_message(&PortalStatus::WaitingForApproval { seconds: 3 }),
            "{\"state\":\"waiting\",\"seconds\":3,\"type\":\"screen-sharing\"}"
        );
        let failed = sharing_json(&PortalStatus::Failed(polter_portal::Error::Denied));
        assert_eq!(failed.str("state"), Some("failed"));
        assert!(failed.str("message").unwrap().contains("refused"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sharing_is_granted_only_once_someone_approved_it() {
        assert!(sharing_approved(&PortalStatus::Ready, false));
        assert!(!sharing_approved(&PortalStatus::Idle, false));
        assert!(sharing_approved(&PortalStatus::Idle, true));
        assert!(sharing_approved(&PortalStatus::Closed, true));
        assert!(!sharing_approved(
            &PortalStatus::WaitingForApproval { seconds: 1 },
            true
        ));
        assert!(!sharing_approved(
            &PortalStatus::Failed(polter_portal::Error::Denied),
            true
        ));
    }
}
