//! Remote input through `SendInput`: absolute pointer moves on the virtual desktop, buttons,
//! wheel, physical keys by scan code and exact Unicode text.
//!
//! Windows drops injected input silently in two cases, and [`Injector`] reports both as
//! [`InjectError::Blocked`] so the session can tell the viewer instead of losing keystrokes:
//! the input desktop is a secure desktop (UAC prompt, Ctrl+Alt+Del, the sign-in screen), or the
//! foreground window belongs to a process with a higher integrity level (an elevated program;
//! User Interface Privilege Isolation keeps a normal process from driving it).

use std::collections::BTreeSet;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, GENERIC_ALL, HANDLE,
};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_JOURNALPLAYBACK, DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS,
    UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    VK_PAUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, WHEEL_DELTA, XBUTTON1, XBUTTON2,
};

use crate::display::{Monitor, Rect};
use crate::keys::{modifier_bit, scan_key, ScanKey};

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    /// Left (primary).
    Left,
    /// Middle (wheel press).
    Middle,
    /// Right.
    Right,
    /// Back (X1).
    Back,
    /// Forward (X2).
    Forward,
}

impl Button {
    /// The button for a DOM button number: 0 left, 1 middle, 2 right, 3 back, 4 forward.
    pub fn from_dom(dom: i64) -> Option<Button> {
        match dom {
            0 => Some(Button::Left),
            1 => Some(Button::Middle),
            2 => Some(Button::Right),
            3 => Some(Button::Back),
            4 => Some(Button::Forward),
            _ => None,
        }
    }

    fn bit(self) -> u8 {
        match self {
            Button::Left => 1,
            Button::Middle => 2,
            Button::Right => 4,
            Button::Back => 8,
            Button::Forward => 16,
        }
    }

    const ALL: [Button; 5] = [
        Button::Left,
        Button::Middle,
        Button::Right,
        Button::Back,
        Button::Forward,
    ];

    fn flags(self, down: bool) -> (u32, u32) {
        let (d, u, data) = match self {
            Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            Button::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
            Button::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
        };
        (if down { d } else { u }, data)
    }
}

/// A scroll, in DOM direction: positive `dy` shows content further down, positive `dx` content
/// further right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scroll {
    /// Pixel deltas from a trackpad or smooth wheel; one pixel is one wheel unit (120 per notch).
    Smooth {
        /// Horizontal pixels.
        dx: f64,
        /// Vertical pixels.
        dy: f64,
    },
    /// Whole wheel notches.
    Steps {
        /// Horizontal notches.
        dx: i32,
        /// Vertical notches.
        dy: i32,
    },
}

/// Why Windows is not delivering injected input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// A secure desktop has the input: a UAC prompt, Ctrl+Alt+Del or the sign-in screen.
    /// `desktop` is its name when it could be read.
    SecureDesktop {
        /// Desktop name (`Winlogon`, ...), empty when access was denied.
        desktop: String,
    },
    /// The foreground window belongs to a program running with higher rights.
    ElevatedWindow {
        /// File name of that program, empty when unknown.
        program: String,
    },
}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Blocked::SecureDesktop { .. } => f.write_str(
                "Windows is showing a secure screen (a UAC prompt, Ctrl+Alt+Del or the sign-in \
                 screen). Remote input cannot reach it; answer it at the computer.",
            ),
            Blocked::ElevatedWindow { program } if program.is_empty() => f.write_str(
                "The active window runs as administrator. Windows blocks remote input to it \
                 unless the host also runs as administrator.",
            ),
            Blocked::ElevatedWindow { program } => write!(
                f,
                "The active window ({program}) runs as administrator. Windows blocks remote \
                 input to it unless the host also runs as administrator."
            ),
        }
    }
}

/// An injection failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InjectError {
    /// Windows is not delivering input (see [`Blocked`]); the events were dropped.
    Blocked(Blocked),
    /// `SendInput` failed for another reason, with the system's message.
    Failed(String),
}

impl std::fmt::Display for InjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InjectError::Blocked(b) => b.fmt(f),
            InjectError::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for InjectError {}

impl From<InjectError> for String {
    fn from(e: InjectError) -> String {
        e.to_string()
    }
}

/// The 0..=65535 absolute coordinate that `SendInput` (with `MOUSEEVENTF_VIRTUALDESK`) maps
/// back to `pixel`: Windows computes `origin + abs * extent / 65536`, so the smallest `abs`
/// that lands on the pixel is the rounded-up inverse.
pub fn absolute_coordinate(pixel: i32, origin: i32, extent: i32) -> i32 {
    let extent = i64::from(extent.max(1));
    let offset = (i64::from(pixel) - i64::from(origin)).clamp(0, extent - 1);
    ((offset * 65536 + extent - 1) / extent).clamp(0, 65535) as i32
}

/// The virtual-desktop pixel for a normalized point (0..=1) inside `rect`.
pub fn pixel_in(rect: &Rect, nx: f64, ny: f64) -> (i32, i32) {
    let fx = if nx.is_finite() {
        nx.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fy = if ny.is_finite() {
        ny.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let x = rect.left + (fx * f64::from((rect.width() - 1).max(0))).round() as i32;
    let y = rect.top + (fy * f64::from((rect.height() - 1).max(0))).round() as i32;
    (x, y)
}

/// Where the events go: `SendInput`, or a recorder in tests.
type Sink = Box<dyn FnMut(&[INPUT]) -> u32 + Send>;

/// How long a blocked/not-blocked answer is reused; the checks open handles, and pointer moves
/// arrive up to a few hundred times a second.
const BLOCK_CHECK_TTL: Duration = Duration::from_millis(250);
/// Most events passed to one `SendInput` call; each call is atomic, so text of this size is
/// never interleaved with the user's own typing.
const BATCH: usize = 512;

/// Injects input into the interactive session. Keeps track of what it holds down, so
/// [`Injector::release_all`] (also run on drop) leaves no key or button stuck when a session ends.
pub struct Injector {
    keys: BTreeSet<ScanKey>,
    buttons: u8,
    wheel_rest: (f64, f64),
    sink: Option<Sink>,
    checked: Option<(Instant, Option<Blocked>)>,
}

impl Default for Injector {
    fn default() -> Self {
        Self::new()
    }
}

impl Injector {
    /// An injector that sends through `SendInput`.
    pub fn new() -> Injector {
        Injector {
            keys: BTreeSet::new(),
            buttons: 0,
            wheel_rest: (0.0, 0.0),
            sink: None,
            checked: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn recording(sink: Sink) -> Injector {
        let mut i = Injector::new();
        i.sink = Some(sink);
        i
    }

    /// Why input is blocked right now, if it is (cached for a quarter second).
    pub fn blocked(&mut self) -> Option<Blocked> {
        if self.sink.is_some() {
            return None;
        }
        if let Some((at, answer)) = &self.checked {
            if at.elapsed() < BLOCK_CHECK_TTL {
                return answer.clone();
            }
        }
        let answer = input_blocked();
        self.checked = Some((Instant::now(), answer.clone()));
        answer
    }

    fn send(&mut self, events: &[INPUT]) -> Result<(), InjectError> {
        for chunk in events.chunks(BATCH) {
            let sent = match self.sink.as_mut() {
                Some(sink) => sink(chunk),
                None => send_input(chunk),
            };
            if sent as usize != chunk.len() {
                // SAFETY: no arguments; reads the thread's last error.
                let code = unsafe { GetLastError() };
                self.checked = None;
                if let Some(b) = self.blocked() {
                    return Err(InjectError::Blocked(b));
                }
                if code == ERROR_ACCESS_DENIED {
                    return Err(InjectError::Blocked(Blocked::SecureDesktop {
                        desktop: String::new(),
                    }));
                }
                return Err(InjectError::Failed(format!(
                    "Windows accepted {sent} of {} input events: {}",
                    chunk.len(),
                    std::io::Error::from_raw_os_error(code as i32)
                )));
            }
        }
        Ok(())
    }

    /// Fails with [`InjectError::Blocked`] when the foreground cannot receive keys or clicks.
    fn check_focus(&mut self) -> Result<(), InjectError> {
        match self.blocked() {
            Some(b) => Err(InjectError::Blocked(b)),
            None => Ok(()),
        }
    }

    /// Moves the pointer to a virtual-desktop pixel.
    pub fn move_to_pixel(&mut self, x: i32, y: i32) -> Result<(), InjectError> {
        let v = crate::display::virtual_screen();
        let ax = absolute_coordinate(x, v.left, v.width());
        let ay = absolute_coordinate(y, v.top, v.height());
        let ev = mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ax,
            ay,
            0,
        );
        self.send(&[ev])?;
        // The cursor moves even over an elevated window; only the secure desktop stops it.
        match self.blocked() {
            Some(b @ Blocked::SecureDesktop { .. }) => Err(InjectError::Blocked(b)),
            _ => Ok(()),
        }
    }

    /// Moves the pointer to a normalized point (0..=1 each way) of `monitor`.
    pub fn move_to(&mut self, monitor: &Monitor, nx: f64, ny: f64) -> Result<(), InjectError> {
        let (x, y) = pixel_in(&monitor.rect, nx, ny);
        self.move_to_pixel(x, y)
    }

    /// Presses or releases a button at the pointer. A release of a button not held, or a press
    /// of one already held, does nothing.
    pub fn button(&mut self, button: Button, down: bool) -> Result<(), InjectError> {
        let held = self.buttons & button.bit() != 0;
        if held == down {
            return Ok(());
        }
        if down {
            self.check_focus()?;
        }
        let (flags, data) = button.flags(down);
        let result = self.send(&[mouse(flags, 0, 0, data)]);
        if down {
            if result.is_ok() {
                self.buttons |= button.bit();
            }
        } else {
            self.buttons &= !button.bit();
        }
        result
    }

    /// Scrolls at the pointer.
    pub fn scroll(&mut self, scroll: Scroll) -> Result<(), InjectError> {
        let (h, v) = match scroll {
            Scroll::Steps { dx, dy } => (
                i64::from(dx) * i64::from(WHEEL_DELTA),
                -i64::from(dy) * i64::from(WHEEL_DELTA),
            ),
            Scroll::Smooth { dx, dy } => {
                let fx = if dx.is_finite() { dx } else { 0.0 } + self.wheel_rest.0;
                let fy = -(if dy.is_finite() { dy } else { 0.0 }) + self.wheel_rest.1;
                let (h, v) = (fx.trunc(), fy.trunc());
                self.wheel_rest = (fx - h, fy - v);
                (h as i64, v as i64)
            }
        };
        let mut events = Vec::new();
        if v != 0 {
            let v = v.clamp(-12_000, 12_000) as i32;
            events.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, v as u32));
        }
        if h != 0 {
            let h = h.clamp(-12_000, 12_000) as i32;
            events.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, h as u32));
        }
        if events.is_empty() {
            return Ok(());
        }
        self.check_focus()?;
        self.send(&events)
    }

    /// Presses or releases the key for a DOM `code`. Returns `Ok(false)` for codes with no
    /// PC key. A release of a key not held is ignored; a press of a held key repeats it.
    pub fn key(&mut self, code: &str, down: bool) -> Result<bool, InjectError> {
        let Some(key) = scan_key(code) else {
            return Ok(false);
        };
        self.scan(key, down)?;
        Ok(true)
    }

    /// Presses or releases a physical key.
    pub fn scan(&mut self, key: ScanKey, down: bool) -> Result<(), InjectError> {
        if !down && !self.keys.contains(&key) {
            return Ok(());
        }
        if down {
            self.check_focus()?;
        }
        let result = self.send(&[key_event(key, !down)]);
        if down {
            if result.is_ok() {
                self.keys.insert(key);
            }
        } else {
            self.keys.remove(&key);
        }
        result
    }

    /// Releases held modifier keys whose bit (see [`crate::keys`]) is clear in `modifiers`, for
    /// when the viewer lost a key-up (window switch on the phone, focus loss).
    pub fn sync_modifiers(&mut self, modifiers: u8) -> Result<(), InjectError> {
        let stale: Vec<ScanKey> = self
            .keys
            .iter()
            .copied()
            .filter(|k| {
                let bit = modifier_bit(*k);
                bit != 0 && modifiers & bit == 0
            })
            .collect();
        for key in stale {
            self.scan(key, false)?;
        }
        Ok(())
    }

    /// Types `text` exactly, whatever the keyboard layout: every UTF-16 unit (both halves of a
    /// surrogate pair) as a `KEYEVENTF_UNICODE` press and release, in order, in as few
    /// `SendInput` calls as possible.
    pub fn text(&mut self, text: &str) -> Result<(), InjectError> {
        if text.is_empty() {
            return Ok(());
        }
        self.check_focus()?;
        self.send(&unicode_events(text))
    }

    /// Releases every key and button this injector holds. Errors are ignored: on a secure
    /// desktop nothing can be released, and the state is forgotten either way.
    pub fn release_all(&mut self) {
        let mut events: Vec<INPUT> = self.keys.iter().map(|k| key_event(*k, true)).collect();
        for b in Button::ALL {
            if self.buttons & b.bit() != 0 {
                let (flags, data) = b.flags(false);
                events.push(mouse(flags, 0, 0, data));
            }
        }
        self.keys.clear();
        self.buttons = 0;
        self.wheel_rest = (0.0, 0.0);
        if !events.is_empty() {
            let _ = self.send(&events);
        }
    }

    /// Whether any key or button is held.
    pub fn holds_anything(&self) -> bool {
        !self.keys.is_empty() || self.buttons != 0
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// The `INPUT` records that type `text`.
pub(crate) fn unicode_events(text: &str) -> Vec<INPUT> {
    let mut events = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        for up in [false, true] {
            events.push(keyboard(
                0,
                unit,
                KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
            ));
        }
    }
    events
}

fn key_event(key: ScanKey, up: bool) -> INPUT {
    let up_flag = if up { KEYEVENTF_KEYUP } else { 0 };
    match key {
        ScanKey::Pause => keyboard(VK_PAUSE, 0, up_flag),
        ScanKey::Scan { code, extended } => keyboard(
            0,
            u16::from(code),
            KEYEVENTF_SCANCODE | up_flag | if extended { KEYEVENTF_EXTENDEDKEY } else { 0 },
        ),
    }
}

fn keyboard(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse(flags: u32, x: i32, y: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// `SendInput`, retried once after moving the thread to the current input desktop (it changes
/// when a secure desktop closes, and a thread stays on the desktop it started on).
fn send_input(events: &[INPUT]) -> u32 {
    let call = || {
        // SAFETY: `events` is a valid slice of INPUT records and the size matches the type.
        unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        }
    };
    let sent = call();
    if sent as usize == events.len() || sent != 0 {
        return sent;
    }
    follow_input_desktop();
    call()
}

/// Switches the calling thread to the input desktop when allowed (it is not while the thread
/// owns windows or hooks, which an injecting thread does not).
pub fn follow_input_desktop() -> bool {
    // SAFETY: plain calls; the desktop handle is closed when the switch fails, and kept open
    // (as Windows requires for the thread's desktop) when it succeeds.
    unsafe {
        // SendInput needs journal-playback access on the thread's desktop.
        let mut desk = OpenInputDesktop(0, 0, GENERIC_ALL);
        if desk.is_null() {
            desk = OpenInputDesktop(
                0,
                0,
                DESKTOP_READOBJECTS
                    | DESKTOP_WRITEOBJECTS
                    | DESKTOP_SWITCHDESKTOP
                    | DESKTOP_JOURNALPLAYBACK,
            );
        }
        if desk.is_null() {
            return false;
        }
        if SetThreadDesktop(desk) == 0 {
            CloseDesktop(desk);
            return false;
        }
        true
    }
}

/// Why injected input would be dropped right now, if it would.
pub fn input_blocked() -> Option<Blocked> {
    if let Some(b) = secure_desktop() {
        return Some(b);
    }
    elevated_foreground()
}

/// Whether a secure desktop (UAC prompt, Ctrl+Alt+Del, sign-in) has the input, the Windows
/// counterpart of macOS secure keyboard entry.
pub fn secure_typing_active() -> bool {
    secure_desktop().is_some()
}

fn secure_desktop() -> Option<Blocked> {
    // SAFETY: the handle is checked and closed; the name buffer is sized and writable.
    unsafe {
        let desk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desk.is_null() {
            return Some(Blocked::SecureDesktop {
                desktop: String::new(),
            });
        }
        let mut name = [0u16; 128];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            desk as HANDLE,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            (name.len() * 2) as u32,
            &mut needed,
        );
        CloseDesktop(desk);
        if ok == 0 {
            return None;
        }
        let name = crate::wide::from_wide(&name);
        (!name.eq_ignore_ascii_case("Default")).then_some(Blocked::SecureDesktop { desktop: name })
    }
}

/// Integrity level RID of a process token (0x2000 medium, 0x3000 high, 0x4000 system).
fn integrity_of(process: HANDLE) -> Option<u32> {
    // SAFETY: the token handle is closed below; the buffer is sized by the first call and the
    // SID pointer inside it stays valid while the buffer lives.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut len = 0u32;
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buf.as_mut_ptr().cast(),
            len,
            &mut len,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

fn elevated_foreground() -> Option<Blocked> {
    // SAFETY: plain calls; the process handle is closed before returning.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, &mut pid);
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }
        let ours = integrity_of(GetCurrentProcess())?;
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let theirs = integrity_of(process);
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let program = if QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) != 0 {
            let full = String::from_utf16_lossy(&path[..len as usize]);
            full.rsplit('\\').next().unwrap_or_default().to_string()
        } else {
            String::new()
        };
        CloseHandle(process);
        // A token we may not even open belongs to a more privileged process.
        let higher = match theirs {
            Some(level) => level > ours,
            None => true,
        };
        higher.then_some(Blocked::ElevatedWindow { program })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<(u32, u16, u16, u32, u32)>>>;

    fn recorder() -> (Injector, Log) {
        let log: Log = Arc::default();
        let l = log.clone();
        let inj = Injector::recording(Box::new(move |events: &[INPUT]| {
            let mut l = l.lock().unwrap();
            for e in events {
                // SAFETY: the union member read matches the record's type tag.
                unsafe {
                    if e.r#type == INPUT_KEYBOARD {
                        let k = e.Anonymous.ki;
                        l.push((e.r#type, k.wVk, k.wScan, k.dwFlags, 0));
                    } else {
                        let m = e.Anonymous.mi;
                        l.push((e.r#type, 0, 0, m.dwFlags, m.mouseData));
                    }
                }
            }
            events.len() as u32
        }));
        (inj, log)
    }

    #[test]
    fn absolute_coordinates_round_trip_through_the_windows_formula() {
        for (origin, extent) in [(0, 1920), (-1280, 4480), (-3840, 7680), (0, 1), (-200, 333)] {
            for px in [origin, origin + 1, origin + extent / 2, origin + extent - 1] {
                if px >= origin + extent {
                    continue;
                }
                let abs = absolute_coordinate(px, origin, extent);
                assert!((0..=65535).contains(&abs));
                let back = origin + ((i64::from(abs) * i64::from(extent)) >> 16) as i32;
                assert_eq!(back, px, "origin {origin} extent {extent}");
            }
        }
        assert_eq!(absolute_coordinate(-99_999, 0, 1920), 0);
        assert_eq!(
            absolute_coordinate(99_999, 0, 1920),
            absolute_coordinate(1919, 0, 1920)
        );
    }

    #[test]
    fn normalized_points_land_inside_the_monitor() {
        let r = Rect {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        assert_eq!(pixel_in(&r, 0.0, 0.0), (-1920, -200));
        assert_eq!(pixel_in(&r, 1.0, 1.0), (-1, 879));
        assert_eq!(pixel_in(&r, 2.0, f64::NAN), (-1, -200));
    }

    #[test]
    fn surrogate_pairs_become_two_unicode_units() {
        let events = unicode_events("aệ😀");
        assert_eq!(events.len(), 8);
        let units: Vec<u16> = events
            .iter()
            .step_by(2)
            // SAFETY: keyboard records.
            .map(|e| unsafe { e.Anonymous.ki.wScan })
            .collect();
        assert_eq!(units, vec![0x61, 0x1EC7, 0xD83D, 0xDE00]);
        // SAFETY: keyboard records.
        unsafe {
            assert_eq!(events[0].Anonymous.ki.dwFlags, KEYEVENTF_UNICODE);
            assert_eq!(
                events[1].Anonymous.ki.dwFlags,
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
            );
        }
    }

    #[test]
    fn keys_and_buttons_are_tracked_and_released() {
        let (mut inj, log) = recorder();
        assert_eq!(inj.key("ShiftLeft", true), Ok(true));
        assert_eq!(inj.key("ArrowLeft", true), Ok(true));
        assert_eq!(inj.key("NoSuchKey", true), Ok(false));
        inj.button(Button::Left, true).unwrap();
        inj.button(Button::Left, true).unwrap();
        inj.button(Button::Back, true).unwrap();
        assert_eq!(inj.key("KeyQ", false), Ok(true)); // not held: nothing sent
        assert!(inj.holds_anything());
        let before = log.lock().unwrap().len();
        assert_eq!(before, 4);
        {
            let l = log.lock().unwrap();
            assert_eq!(l[0], (INPUT_KEYBOARD, 0, 0x2A, KEYEVENTF_SCANCODE, 0));
            assert_eq!(
                l[1],
                (
                    INPUT_KEYBOARD,
                    0,
                    0x4B,
                    KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY,
                    0
                )
            );
            assert_eq!(
                l[3],
                (INPUT_MOUSE, 0, 0, MOUSEEVENTF_XDOWN, u32::from(XBUTTON1))
            );
        }
        inj.release_all();
        assert!(!inj.holds_anything());
        let l = log.lock().unwrap();
        let released: Vec<_> = l[before..].to_vec();
        assert_eq!(released.len(), 4);
        assert!(released.iter().take(2).all(|e| e.3 & KEYEVENTF_KEYUP != 0));
        assert!(released.contains(&(INPUT_MOUSE, 0, 0, MOUSEEVENTF_LEFTUP, 0)));
        assert!(released.contains(&(INPUT_MOUSE, 0, 0, MOUSEEVENTF_XUP, u32::from(XBUTTON1))));
    }

    #[test]
    fn modifier_sync_releases_only_stale_modifiers() {
        let (mut inj, log) = recorder();
        inj.key("ControlLeft", true).unwrap();
        inj.key("ShiftRight", true).unwrap();
        inj.key("KeyA", true).unwrap();
        inj.sync_modifiers(crate::keys::MODIFIER_SHIFT).unwrap();
        let l = log.lock().unwrap();
        assert_eq!(l.len(), 4);
        assert_eq!(
            l[3],
            (
                INPUT_KEYBOARD,
                0,
                0x1D,
                KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP,
                0
            )
        );
    }

    #[test]
    fn wheel_keeps_fractions_and_steps_use_notches() {
        let (mut inj, log) = recorder();
        inj.scroll(Scroll::Smooth { dx: 0.0, dy: 0.6 }).unwrap();
        assert!(log.lock().unwrap().is_empty());
        inj.scroll(Scroll::Smooth { dx: 0.0, dy: 0.6 }).unwrap();
        inj.scroll(Scroll::Steps { dx: 1, dy: 2 }).unwrap();
        let l = log.lock().unwrap();
        assert_eq!(l[0], (INPUT_MOUSE, 0, 0, MOUSEEVENTF_WHEEL, (-1i32) as u32));
        assert_eq!(
            l[1],
            (INPUT_MOUSE, 0, 0, MOUSEEVENTF_WHEEL, (-240i32) as u32)
        );
        assert_eq!(l[2], (INPUT_MOUSE, 0, 0, MOUSEEVENTF_HWHEEL, 120));
    }

    #[test]
    fn pause_goes_as_a_virtual_key() {
        let (mut inj, log) = recorder();
        inj.key("Pause", true).unwrap();
        assert_eq!(log.lock().unwrap()[0], (INPUT_KEYBOARD, VK_PAUSE, 0, 0, 0));
    }

    #[test]
    fn the_test_desktop_is_not_blocked() {
        assert_eq!(input_blocked(), None);
        assert!(!secure_typing_active());
    }
}
