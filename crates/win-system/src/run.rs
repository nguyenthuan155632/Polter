//! Running as a per-user program: one instance per sign-in session, start at logon through the
//! user's `Run` key (no administrator rights), and a clean stop on Ctrl+C, console close, logoff
//! and shutdown.
//!
//! There is no Windows service in this version, so the host cannot see or drive the secure
//! desktop (UAC prompts, Ctrl+Alt+Del, the sign-in screen) and does not run before the user
//! signs in. The firewall is never changed: [`firewall_advice`] says which rule a person with
//! administrator rights can add.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HANDLE, HWND,
    INVALID_HANDLE_VALUE, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::System::Console::{
    FreeConsole, GetConsoleMode, GetStdHandle, SetConsoleCtrlHandler, SetConsoleMode,
    CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    INFINITE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassExW,
    TranslateMessage, MSG, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSEXW,
};

use crate::wide::{from_wide, to_wide};

/// Holds the single-instance mutex until dropped.
pub struct SingleInstance(HANDLE);

// SAFETY: a mutex handle may be used and closed from any thread.
unsafe impl Send for SingleInstance {}

impl SingleInstance {
    /// Claims `name` for this sign-in session (`Local\` namespace). `Ok(None)` when another
    /// process of the session holds it.
    pub fn acquire(name: &str) -> std::io::Result<Option<SingleInstance>> {
        let w = to_wide(format!("Local\\{name}"));
        // SAFETY: `w` is NUL-terminated; the handle is closed on drop or below.
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, w.as_ptr());
            if h.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return Ok(None);
            }
            Ok(Some(SingleInstance(h)))
        }
    }

    /// The host's own claim, named after the bundle id.
    pub fn acquire_host() -> std::io::Result<Option<SingleInstance>> {
        Self::acquire(polter_brand::BUNDLE_ID)
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: our handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The command line for the `Run` entry: the quoted program path, then `args`.
pub fn run_command(exe: &Path, args: &str) -> String {
    let quoted = format!("\"{}\"", exe.display());
    if args.is_empty() {
        quoted
    } else {
        format!("{quoted} {args}")
    }
}

/// The `Run` entry named `name` of the current user, if any.
pub fn start_at_logon_entry(name: &str) -> Option<String> {
    let key = to_wide(RUN_KEY);
    let value = to_wide(name);
    let mut buf = vec![0u16; 4096];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: strings are NUL-terminated and the buffer is writable for `size` bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (rc == 0).then(|| from_wide(&buf))
}

/// Adds (`Some(command)`) or removes (`None`) the current user's `Run` entry `name`.
pub fn set_start_at_logon_entry(name: &str, command: Option<&str>) -> std::io::Result<()> {
    let key_path = to_wide(RUN_KEY);
    let value = to_wide(name);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: strings are NUL-terminated; the key is closed below.
    unsafe {
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key_path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        );
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc as i32));
        }
        let rc = match command {
            Some(cmd) => {
                let data = to_wide(cmd);
                RegSetValueExW(
                    key,
                    value.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                )
            }
            None => match RegDeleteValueW(key, value.as_ptr()) {
                2 => 0, // ERROR_FILE_NOT_FOUND: already absent.
                other => other,
            },
        };
        RegCloseKey(key);
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc as i32));
        }
    }
    Ok(())
}

/// Whether the host starts at logon.
pub fn starts_at_logon() -> bool {
    start_at_logon_entry(polter_brand::APP_NAME).is_some()
}

/// Turns start at logon on (for this program, started with `--background`) or off.
pub fn set_starts_at_logon(enabled: bool) -> std::io::Result<()> {
    if enabled {
        let exe = std::env::current_exe()?;
        set_start_at_logon_entry(
            polter_brand::APP_NAME,
            Some(&run_command(&exe, "--background")),
        )
    } else {
        set_start_at_logon_entry(polter_brand::APP_NAME, None)
    }
}

/// Why the process is asked to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Ctrl+C or Ctrl+Break in the console.
    Interrupt,
    /// The console window was closed.
    ConsoleClosed,
    /// The user is signing out.
    Logoff,
    /// Windows is shutting down or restarting.
    Shutdown,
}

impl StopReason {
    fn code(self) -> u32 {
        match self {
            StopReason::Interrupt => 1,
            StopReason::ConsoleClosed => 2,
            StopReason::Logoff => 3,
            StopReason::Shutdown => 4,
        }
    }

    fn from_code(code: u32) -> Option<StopReason> {
        match code {
            1 => Some(StopReason::Interrupt),
            2 => Some(StopReason::ConsoleClosed),
            3 => Some(StopReason::Logoff),
            4 => Some(StopReason::Shutdown),
            _ => None,
        }
    }
}

static REASON: AtomicU32 = AtomicU32::new(0);
static DONE: Mutex<bool> = Mutex::new(false);
static WAKE: Condvar = Condvar::new();
/// How long Windows lets a console handler or `WM_ENDSESSION` take before it ends the process.
const GRACE: Duration = Duration::from_millis(4500);

/// Records a stop request and wakes [`wait_for_stop`]. Called by the handlers; public so the
/// app can stop itself the same way (a "Quit" menu item).
pub fn request_stop(reason: StopReason) {
    let _ = REASON.compare_exchange(0, reason.code(), Ordering::SeqCst, Ordering::SeqCst);
    let _guard = DONE.lock().unwrap_or_else(|e| e.into_inner());
    WAKE.notify_all();
}

/// The stop request, if one came.
pub fn stop_requested() -> Option<StopReason> {
    StopReason::from_code(REASON.load(Ordering::SeqCst))
}

/// Waits up to `timeout` for a stop request.
pub fn wait_for_stop(timeout: Duration) -> Option<StopReason> {
    let deadline = Instant::now() + timeout;
    let mut guard = DONE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(r) = stop_requested() {
            return Some(r);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        guard = WAKE
            .wait_timeout(guard, deadline - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Tells the waiting handler that cleanup is finished, so Windows may end the process.
pub fn stop_finished() {
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    *done = true;
    WAKE.notify_all();
}

/// Blocks the calling handler until [`stop_finished`] or the grace time: Windows ends the
/// process as soon as a close, logoff or shutdown handler returns.
fn hold_until_finished() {
    let deadline = Instant::now() + GRACE;
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    while !*done {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        done = WAKE
            .wait_timeout(done, deadline - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

unsafe extern "system" fn console_handler(event: u32) -> i32 {
    let reason = match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => StopReason::Interrupt,
        CTRL_CLOSE_EVENT => StopReason::ConsoleClosed,
        CTRL_LOGOFF_EVENT => StopReason::Logoff,
        CTRL_SHUTDOWN_EVENT => StopReason::Shutdown,
        _ => return 0,
    };
    request_stop(reason);
    if reason != StopReason::Interrupt {
        hold_until_finished();
    }
    1
}

unsafe extern "system" fn session_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                // ENDSESSION_LOGOFF in lParam tells a sign-out from a shutdown.
                let reason = if lparam as u32 & 0x8000_0000 != 0 {
                    StopReason::Logoff
                } else {
                    StopReason::Shutdown
                };
                request_stop(reason);
                hold_until_finished();
            }
            0
        }
        // SAFETY: default handling with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Installs the stop handlers: a console control handler, and a hidden top-level window on a
/// thread of its own for `WM_ENDSESSION` (a program without a console gets no logoff event).
/// Returns that window's handle (as `usize`).
pub fn install_stop_handlers() -> std::io::Result<usize> {
    // SAFETY: a static handler function.
    if unsafe { SetConsoleCtrlHandler(Some(console_handler), 1) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("session-end".into())
        .spawn(move || {
            let class = to_wide("PolterSessionWindow");
            // SAFETY: class and window use our procedure; the loop runs for the process's life.
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(session_proc),
                    hInstance: instance,
                    lpszClassName: class.as_ptr(),
                    ..std::mem::zeroed()
                };
                RegisterClassExW(&wc);
                // A hidden top-level window: message-only windows do not get the session broadcasts.
                let hwnd = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    class.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                let _ = tx.send(hwnd as usize);
                if hwnd.is_null() {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })?;
    match rx.recv() {
        Ok(h) if h != 0 => Ok(h),
        _ => Err(std::io::Error::other(
            "the session window could not be created",
        )),
    }
}

/// Name of the host's stop event in the sign-in session.
fn stop_event_name() -> Vec<u16> {
    to_wide(format!("Local\\{}.stop", polter_brand::BUNDLE_ID))
}

/// Lets another process of the session stop this one with [`signal_stop_event`]: a named
/// event whose signal becomes a stop request ([`StopReason::Interrupt`]), watched by a thread
/// of its own for the life of the process.
pub fn listen_for_stop_event() -> std::io::Result<()> {
    let name = stop_event_name();
    // SAFETY: `name` is NUL-terminated; default security, auto-reset, not signaled. The handle
    // is kept open by the watching thread for the life of the process.
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
    if event.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let raw = event as usize;
    std::thread::Builder::new()
        .name("stop-event".into())
        .spawn(move || loop {
            // SAFETY: the event handle stays open for the whole loop.
            let woke = unsafe { WaitForSingleObject(raw as HANDLE, INFINITE) };
            if woke != WAIT_OBJECT_0 {
                return;
            }
            request_stop(StopReason::Interrupt);
        })?;
    Ok(())
}

/// Asks the host of this sign-in session to stop (see [`listen_for_stop_event`]).
/// `Ok(false)` when no host listens.
pub fn signal_stop_event() -> std::io::Result<bool> {
    let name = stop_event_name();
    // SAFETY: `name` is NUL-terminated; the handle is closed below.
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if event.is_null() {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            return Ok(false);
        }
        return Err(err);
    }
    // SAFETY: a live event handle opened with EVENT_MODIFY_STATE, closed once.
    let set = unsafe {
        let ok = SetEvent(event) != 0;
        CloseHandle(event);
        ok
    };
    if set {
        Ok(true)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Lets go of the console, so a host started at logon leaves no console window open.
pub fn detach_console() {
    // SAFETY: no arguments; failing (no console) is harmless.
    unsafe { FreeConsole() };
}

/// Turns on escape sequences (colours, the QR code) in the console window; false when
/// standard output is not a console that supports them.
pub fn enable_console_escapes() -> bool {
    // SAFETY: plain calls on the process's standard output handle with a valid out pointer.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut mode = 0;
        if GetConsoleMode(out, &mut mode) == 0 {
            return false;
        }
        SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

/// What to tell a person about the Windows firewall. The host never changes the firewall: it
/// needs an inbound rule only for direct (LAN) connections; connections over Tailscale arrive
/// on the Tailscale adapter, which Tailscale's own rule already allows.
pub fn firewall_advice(exe: &Path, port: u16) -> String {
    format!(
        "To accept direct connections from this network, Windows Firewall needs an inbound rule \
         that allows {app} (TCP port {port} for the web page, UDP for the media) on private \
         networks. Windows asks for it the first time {app} listens; choose \"Private \
         networks\". To add it yourself, run in an administrator command prompt:\n\
         netsh advfirewall firewall add rule name=\"{app}\" dir=in action=allow \
         program=\"{exe}\" enable=yes profile=private",
        app = polter_brand::APP_NAME,
        exe = exe.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    #[test]
    fn one_instance_per_session() {
        let name = format!("polter-test-{}", std::process::id());
        let first = SingleInstance::acquire(&name).unwrap();
        assert!(first.is_some());
        assert!(SingleInstance::acquire(&name).unwrap().is_none());
        drop(first);
        assert!(SingleInstance::acquire(&name).unwrap().is_some());
    }

    #[test]
    fn run_key_round_trip_seen_by_reg_exe() {
        let name = format!("PolterTest{}", std::process::id());
        let cmd = run_command(
            Path::new(r"C:\Program Files\Polter\Polter.exe"),
            "--background",
        );
        assert_eq!(cmd, r#""C:\Program Files\Polter\Polter.exe" --background"#);
        set_start_at_logon_entry(&name, Some(&cmd)).unwrap();
        assert_eq!(start_at_logon_entry(&name).as_deref(), Some(cmd.as_str()));
        let out = std::process::Command::new("reg.exe")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                &name,
            ])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains(&name) && text.contains("--background"),
            "{text}"
        );
        set_start_at_logon_entry(&name, None).unwrap();
        set_start_at_logon_entry(&name, None).unwrap();
        assert_eq!(start_at_logon_entry(&name), None);
    }

    #[test]
    fn logoff_message_requests_a_stop_and_waits_for_cleanup() {
        let hwnd = install_stop_handlers().unwrap();
        assert_eq!(stop_requested(), None);
        let cleaner = std::thread::spawn(|| {
            let r = wait_for_stop(Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(200));
            stop_finished();
            r
        });
        let t = Instant::now();
        // SAFETY: our own window; ENDSESSION_LOGOFF in lParam.
        unsafe { SendMessageW(hwnd as HWND, WM_ENDSESSION, 1, 0x8000_0000u32 as LPARAM) };
        let held = t.elapsed();
        assert_eq!(cleaner.join().unwrap(), Some(StopReason::Logoff));
        assert!(
            held >= Duration::from_millis(150) && held < GRACE,
            "{held:?}"
        );
        assert_eq!(stop_requested(), Some(StopReason::Logoff));
        // A Ctrl+C after that does not change the first reason.
        // SAFETY: calling our handler directly, as the console would.
        assert_eq!(unsafe { console_handler(CTRL_C_EVENT) }, 1);
        assert_eq!(stop_requested(), Some(StopReason::Logoff));
    }

    #[test]
    fn firewall_advice_names_the_rule() {
        let a = firewall_advice(Path::new(r"C:\Apps\Polter.exe"), 7443);
        assert!(a.contains("netsh advfirewall firewall add rule"));
        assert!(a.contains(r#"program="C:\Apps\Polter.exe""#));
        assert!(a.contains("7443"));
    }
}
