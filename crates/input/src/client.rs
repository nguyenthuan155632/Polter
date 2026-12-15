//! Client side of the privileged helper: forwards input over the local socket while secure
//! keyboard entry blocks injection from the app.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, MutexGuard, OnceLock};

use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGDirectDisplayID, CGDisplayBounds, CGEvent};

use crate::daemon::socket_path;
use crate::json::{base64_encode, write_f64, write_string};
use crate::keymap::normalized;
use crate::message::BinaryInputFrame;
use crate::sys;

/// Pointer state the client keeps per session to turn binary frames into JSON messages.
#[derive(Clone, Debug, PartialEq)]
pub struct PointerSessionState {
    /// DOM `buttons` mask of the held buttons.
    pub buttons: i64,
    /// Last normalized pointer position.
    pub last_point: Option<(f64, f64)>,
    /// DOM button of the last press (0xFF before any).
    pub last_click_button: u8,
    /// Uptime of the last press, in seconds.
    pub last_click_time: f64,
    /// Normalized position of the last press.
    pub last_click_point: (f64, f64),
    /// Current multi-click count.
    pub click_count: i64,
}

impl Default for PointerSessionState {
    fn default() -> Self {
        Self {
            buttons: 0,
            last_point: None,
            last_click_button: 0xFF,
            last_click_time: 0.0,
            last_click_point: (0.0, 0.0),
            click_count: 1,
        }
    }
}

/// Bounds assumed when a display reports none.
pub const DEFAULT_DISPLAY_BOUNDS: CGRect = CGRect::new(CGPoint::ZERO, CGSize::new(1920.0, 1080.0));

fn button_mask(button: u8) -> i64 {
    match button {
        0 => 1,
        1 => 4,
        2 => 2,
        3 => 8,
        4 => 16,
        _ => 0,
    }
}

fn key_value(out: &mut String, key: &str) {
    if !out.ends_with('{') {
        out.push(',');
    }
    write_string(out, key);
    out.push(':');
}

/// Converts a binary frame (0x01-0x06) to a JSON message, tracking drag, click and pointer state.
pub fn binary_frame_to_json(
    data: &[u8],
    state: &mut PointerSessionState,
    display_bounds: CGRect,
    now: f64,
) -> Option<String> {
    let frame = BinaryInputFrame::decode(data)?;
    let mut out = String::from("{");
    match frame {
        BinaryInputFrame::MouseMove {
            modifiers,
            x,
            y,
            seq,
        } => {
            let (nx, ny) = (normalized(x), normalized(y));
            state.last_point = Some((nx, ny));
            key_value(&mut out, "type");
            write_string(&mut out, "pointer");
            key_value(&mut out, "action");
            write_string(&mut out, "move");
            key_value(&mut out, "x");
            write_f64(&mut out, nx);
            key_value(&mut out, "y");
            write_f64(&mut out, ny);
            key_value(&mut out, "buttons");
            out.push_str(&state.buttons.to_string());
            key_value(&mut out, "modifiers");
            out.push_str(&modifiers.to_string());
            key_value(&mut out, "seq");
            out.push_str(&seq.to_string());
        }
        BinaryInputFrame::MouseButton {
            down,
            modifiers,
            button,
            x,
            y,
            seq,
        } => {
            let (nx, ny) = (normalized(x), normalized(y));
            state.last_point = Some((nx, ny));
            let mask = button_mask(button);
            if down {
                let dx_pt = (nx - state.last_click_point.0) * display_bounds.size.width;
                let dy_pt = (ny - state.last_click_point.1) * display_bounds.size.height;
                let adjacent = dx_pt.hypot(dy_pt) < 5.0;
                if button == state.last_click_button
                    && (now - state.last_click_time) < 0.5
                    && adjacent
                {
                    state.click_count = (state.click_count + 1).min(3);
                } else {
                    state.click_count = 1;
                }
                state.last_click_button = button;
                state.last_click_time = now;
                state.last_click_point = (nx, ny);
                state.buttons |= mask;
            } else {
                state.buttons &= !mask;
            }
            key_value(&mut out, "type");
            write_string(&mut out, "pointer");
            key_value(&mut out, "action");
            write_string(&mut out, if down { "down" } else { "up" });
            key_value(&mut out, "button");
            out.push_str(&button.to_string());
            key_value(&mut out, "clickCount");
            out.push_str(&state.click_count.to_string());
            key_value(&mut out, "x");
            write_f64(&mut out, nx);
            key_value(&mut out, "y");
            write_f64(&mut out, ny);
            key_value(&mut out, "modifiers");
            out.push_str(&modifiers.to_string());
            key_value(&mut out, "seq");
            out.push_str(&seq.to_string());
        }
        BinaryInputFrame::Wheel {
            modifiers,
            is_pixel,
            has_coords,
            x,
            y,
            dx,
            dy,
        } => {
            let point = if has_coords {
                let point = (normalized(x), normalized(y));
                state.last_point = Some(point);
                point
            } else if let Some(tracked) = state.last_point {
                tracked
            } else {
                match CGEvent::new(None).map(|e| CGEvent::location(Some(&e))) {
                    Some(loc)
                        if display_bounds.size.width > 0.0 && display_bounds.size.height > 0.0 =>
                    {
                        let cx = ((loc.x - display_bounds.origin.x) / display_bounds.size.width)
                            .clamp(0.0, 1.0);
                        let cy = ((loc.y - display_bounds.origin.y) / display_bounds.size.height)
                            .clamp(0.0, 1.0);
                        (cx, cy)
                    }
                    _ => (0.5, 0.5),
                }
            };
            let scale = if is_pixel { 1.0 } else { 10.0 };
            key_value(&mut out, "type");
            write_string(&mut out, "wheel");
            key_value(&mut out, "x");
            write_f64(&mut out, point.0);
            key_value(&mut out, "y");
            write_f64(&mut out, point.1);
            key_value(&mut out, "dx");
            write_f64(&mut out, f64::from(dx) * scale);
            key_value(&mut out, "dy");
            write_f64(&mut out, f64::from(dy) * scale);
            key_value(&mut out, "modifiers");
            out.push_str(&modifiers.to_string());
        }
        BinaryInputFrame::Key {
            down,
            modifiers,
            is_repeat,
            code,
        } => {
            key_value(&mut out, "type");
            write_string(&mut out, "key");
            key_value(&mut out, "action");
            write_string(&mut out, if down { "down" } else { "up" });
            key_value(&mut out, "code");
            write_string(&mut out, &code);
            key_value(&mut out, "modifiers");
            out.push_str(&modifiers.to_string());
            key_value(&mut out, "repeat");
            out.push_str(if is_repeat { "true" } else { "false" });
        }
    }
    out.push('}');
    Some(out)
}

/// Builds one newline-terminated request line for the helper, reading the display's bounds.
pub fn build_forward_line(
    session_id: &str,
    display: CGDirectDisplayID,
    data: &[u8],
    state: &mut PointerSessionState,
    now: f64,
) -> Option<String> {
    build_forward_line_with_bounds(
        session_id,
        display,
        CGDisplayBounds(display),
        data,
        state,
        now,
    )
}

/// Builds one request line given the display's bounds (zero-sized bounds mean 1920x1080).
pub fn build_forward_line_with_bounds(
    session_id: &str,
    display: CGDirectDisplayID,
    raw_bounds: CGRect,
    data: &[u8],
    state: &mut PointerSessionState,
    now: f64,
) -> Option<String> {
    if data.first() != Some(&b'{') {
        let b64 = base64_encode(data);
        let bounds = if raw_bounds.size.width > 0.0 && raw_bounds.size.height > 0.0 {
            raw_bounds
        } else {
            DEFAULT_DISPLAY_BOUNDS
        };
        if let Some(payload_json) = binary_frame_to_json(data, state, bounds, now) {
            return Some(format!(
                "{{\"session\":\"{session_id}\",\"display\":{display},\"payloadB64\":\"{b64}\",\"payload\":{payload_json}}}\n"
            ));
        }
        return Some(format!(
            "{{\"session\":\"{session_id}\",\"display\":{display},\"payloadB64\":\"{b64}\"}}\n"
        ));
    }
    let payload = std::str::from_utf8(data).ok()?;
    Some(format!(
        "{{\"session\":\"{session_id}\",\"display\":{display},\"payload\":{payload}}}\n"
    ))
}

/// The request line that tells the helper to release a session.
pub fn release_line(session_id: &str) -> String {
    format!("{{\"session\":\"{session_id}\",\"action\":\"release\"}}\n")
}

struct ClientInner {
    stream: Option<UnixStream>,
    session_states: HashMap<String, PointerSessionState>,
}

/// Forwards input to the privileged helper over its local socket; one per process.
pub struct PrivilegedInputClient {
    inner: Mutex<ClientInner>,
}

impl PrivilegedInputClient {
    /// The process-wide client.
    pub fn shared() -> &'static PrivilegedInputClient {
        static SHARED: OnceLock<PrivilegedInputClient> = OnceLock::new();
        SHARED.get_or_init(|| PrivilegedInputClient {
            inner: Mutex::new(ClientInner {
                stream: None,
                session_states: HashMap::new(),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ClientInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sends one message for a session; `false` when the helper is unreachable.
    pub fn forward(&self, session_id: &str, display: CGDirectDisplayID, data: &[u8]) -> bool {
        if data.first() == Some(&b'{') {
            let mut unused = PointerSessionState::default();
            let Some(line) =
                build_forward_line(session_id, display, data, &mut unused, sys::system_uptime())
            else {
                return false;
            };
            return self.send_line(&line, true);
        }
        let mut inner = self.lock();
        if inner.stream.is_none() && !connect_locked(&mut inner) {
            return false;
        }
        let mut next_state = inner
            .session_states
            .get(session_id)
            .cloned()
            .unwrap_or_default();
        let Some(line) = build_forward_line(
            session_id,
            display,
            data,
            &mut next_state,
            sys::system_uptime(),
        ) else {
            return false;
        };
        if send_bytes_locked(&inner, &line) {
            inner
                .session_states
                .insert(session_id.to_owned(), next_state);
            return true;
        }
        close_connection_locked(&mut inner);
        if !connect_locked(&mut inner) {
            return false;
        }
        let mut fresh_state = PointerSessionState::default();
        let Some(retry_line) = build_forward_line(
            session_id,
            display,
            data,
            &mut fresh_state,
            sys::system_uptime(),
        ) else {
            return false;
        };
        if !send_bytes_locked(&inner, &retry_line) {
            close_connection_locked(&mut inner);
            return false;
        }
        inner
            .session_states
            .insert(session_id.to_owned(), fresh_state);
        true
    }

    /// Asks the helper to release a session, without connecting if not connected.
    pub fn release(&self, session_id: &str) {
        self.lock().session_states.remove(session_id);
        let _ = self.send_line(&release_line(session_id), false);
    }

    fn send_line(&self, line: &str, connect_if_needed: bool) -> bool {
        let mut inner = self.lock();
        if inner.stream.is_none() && !(connect_if_needed && connect_locked(&mut inner)) {
            return false;
        }
        if send_bytes_locked(&inner, line) {
            return true;
        }
        close_connection_locked(&mut inner);
        if !(connect_if_needed && connect_locked(&mut inner)) {
            return false;
        }
        if !send_bytes_locked(&inner, line) {
            close_connection_locked(&mut inner);
            return false;
        }
        true
    }
}

fn send_bytes_locked(inner: &ClientInner, line: &str) -> bool {
    let Some(stream) = inner.stream.as_ref() else {
        return false;
    };
    let bytes = line.as_bytes();
    let mut writer = stream;
    matches!(writer.write(bytes), Ok(n) if n == bytes.len())
}

fn connect_locked(inner: &mut ClientInner) -> bool {
    let path = socket_path();
    if path.len() >= 104 {
        return false;
    }
    let Ok(stream) = UnixStream::connect(&path) else {
        return false;
    };
    let nosigpipe: i32 = 1;
    // SAFETY: the descriptor is open, and the option value is a live i32 of the given size.
    unsafe {
        sys::setsockopt(
            stream.as_raw_fd(),
            sys::SOL_SOCKET,
            sys::SO_NOSIGPIPE,
            (&nosigpipe as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    };
    inner.stream = Some(stream);
    true
}

fn close_connection_locked(inner: &mut ClientInner) {
    inner.stream = None;
    inner.session_states.clear();
}
