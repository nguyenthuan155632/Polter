//! Client side of the privileged helper: forwards input over the local socket while secure
//! keyboard entry blocks injection from the app.

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::io::Write as _;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, MutexGuard, OnceLock};

use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGDirectDisplayID, CGDisplayBounds, CGEvent};

use crate::daemon::{socket_file, LINE_BUFFER_LIMIT};
use crate::json::{self, base64_encode, push_quoted, write_f64, Value};
use crate::keymap::{normalized, point_in_bounds};
use crate::message::{PackedInput, BIN_MOUSE_DOWN, BIN_MOUSE_MOVE, BIN_MOUSE_UP, BIN_WHEEL};
use crate::sys;

/// Presses of one button closer together than this, in seconds, extend a multi-click.
const MULTI_CLICK_WINDOW: f64 = 0.5;
/// Presses further apart than this, in points, start a new click sequence.
const MULTI_CLICK_SLOP: f64 = 5.0;
/// Longest run of clicks reported.
const MULTI_CLICK_LIMIT: i64 = 3;
/// Scroll distance of one wheel line, in pixels.
const LINE_SCROLL_PIXELS: f64 = 10.0;
/// Button number no press has been seen for yet.
const NO_BUTTON: u8 = 0xFF;
/// Longest socket path `sockaddr_un` can carry, including the terminator.
const SOCKET_PATH_CAPACITY: usize = 104;

/// Screen rectangle assumed when a display reports none.
pub const FALLBACK_SCREEN_RECT: CGRect = CGRect::new(CGPoint::ZERO, CGSize::new(1920.0, 1080.0));

/// The most recent button press, kept to recognise double and triple clicks.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Press {
    button: u8,
    at: (f64, f64),
    time: f64,
}

/// What the client remembers about one session's pointer between binary frames: they carry
/// neither the held buttons nor a click count, which the JSON form needs.
#[derive(Clone, Debug, PartialEq)]
pub struct PointerTrack {
    /// DOM `buttons` mask of the held buttons.
    held_mask: i64,
    /// Last normalized pointer position.
    position: Option<(f64, f64)>,
    last_press: Press,
    /// Length of the current click sequence.
    press_streak: i64,
}

impl Default for PointerTrack {
    fn default() -> Self {
        Self {
            held_mask: 0,
            position: None,
            last_press: Press {
                button: NO_BUTTON,
                at: (0.0, 0.0),
                time: 0.0,
            },
            press_streak: 1,
        }
    }
}

impl PointerTrack {
    /// DOM `buttons` mask of the buttons currently held.
    pub fn down_mask(&self) -> i64 {
        self.held_mask
    }

    /// The DOM `buttons` bit of a DOM `button` number.
    fn mask_of(button: u8) -> i64 {
        match button {
            0 => 1,
            1 => 4,
            2 => 2,
            3 => 8,
            4 => 16,
            _ => 0,
        }
    }

    /// Records a press and returns the click count to report for it.
    fn press(&mut self, button: u8, at: (f64, f64), now: f64, screen: CGSize) -> i64 {
        let last = self.last_press;
        let dx = (at.0 - last.at.0) * screen.width;
        let dy = (at.1 - last.at.1) * screen.height;
        let continues = last.button == button
            && now - last.time < MULTI_CLICK_WINDOW
            && dx.hypot(dy) < MULTI_CLICK_SLOP;
        self.press_streak = if continues {
            (self.press_streak + 1).min(MULTI_CLICK_LIMIT)
        } else {
            1
        };
        self.last_press = Press {
            button,
            at,
            time: now,
        };
        self.held_mask |= Self::mask_of(button);
        self.press_streak
    }

    /// Records a release and returns the click count of the sequence it ends.
    fn release(&mut self, button: u8) -> i64 {
        self.held_mask &= !Self::mask_of(button);
        self.press_streak
    }

    /// Where a wheel frame without coordinates applies: the tracked position, else the
    /// system cursor mapped into `screen_rect`, else the centre.
    fn wheel_anchor(&self, screen_rect: CGRect) -> (f64, f64) {
        if let Some(position) = self.position {
            return position;
        }
        let CGRect { origin, size } = screen_rect;
        if !(size.width > 0.0 && size.height > 0.0) {
            return (0.5, 0.5);
        }
        CGEvent::new(None)
            .map(|event| CGEvent::location(Some(&event)))
            .map_or((0.5, 0.5), |cursor| {
                (
                    ((cursor.x - origin.x) / size.width).clamp(0.0, 1.0),
                    ((cursor.y - origin.y) / size.height).clamp(0.0, 1.0),
                )
            })
    }
}

/// Writes the members of one flat JSON object in call order.
struct ObjectWriter {
    json: String,
}

impl ObjectWriter {
    fn new() -> Self {
        Self {
            json: String::from("{"),
        }
    }

    fn name(&mut self, name: &str) {
        if !self.json.ends_with('{') {
            self.json.push(',');
        }
        push_quoted(&mut self.json, name);
        self.json.push(':');
    }

    fn text(&mut self, name: &str, value: &str) -> &mut Self {
        self.name(name);
        push_quoted(&mut self.json, value);
        self
    }

    fn real(&mut self, name: &str, value: f64) -> &mut Self {
        self.name(name);
        write_f64(&mut self.json, value);
        self
    }

    /// A member whose `Display` form is already valid JSON (integers, booleans).
    fn bare(&mut self, name: &str, value: impl Display) -> &mut Self {
        self.name(name);
        // Writing to a String cannot fail.
        let _ = write!(self.json, "{value}");
        self
    }

    fn point(&mut self, (x, y): (f64, f64)) -> &mut Self {
        self.real("x", x).real("y", y)
    }

    fn finish(mut self) -> String {
        self.json.push('}');
        self.json
    }
}

/// Converts a binary frame (0x01-0x06) to a JSON message, tracking drag, click and pointer state.
pub fn frame_as_json(
    data: &[u8],
    track: &mut PointerTrack,
    screen_rect: CGRect,
    now: f64,
) -> Option<String> {
    let mut object = ObjectWriter::new();
    match PackedInput::decode(data)? {
        PackedInput::MouseMove {
            modifiers,
            x,
            y,
            seq,
        } => {
            let at = (normalized(x), normalized(y));
            track.position = Some(at);
            object
                .text("type", "pointer")
                .text("action", "move")
                .point(at)
                .bare("buttons", track.held_mask)
                .bare("modifiers", modifiers)
                .bare("seq", seq);
        }
        PackedInput::MouseButton {
            down,
            modifiers,
            button,
            x,
            y,
            seq,
        } => {
            let at = (normalized(x), normalized(y));
            track.position = Some(at);
            let clicks = if down {
                track.press(button, at, now, screen_rect.size)
            } else {
                track.release(button)
            };
            object
                .text("type", "pointer")
                .text("action", if down { "down" } else { "up" })
                .bare("button", button)
                .bare("clickCount", clicks)
                .point(at)
                .bare("modifiers", modifiers)
                .bare("seq", seq);
        }
        PackedInput::Wheel {
            modifiers,
            pixel_units,
            has_position,
            x,
            y,
            dx,
            dy,
        } => {
            if has_position {
                track.position = Some((normalized(x), normalized(y)));
            }
            let unit = if pixel_units { 1.0 } else { LINE_SCROLL_PIXELS };
            object
                .text("type", "wheel")
                .point(track.wheel_anchor(screen_rect))
                .real("dx", f64::from(dx) * unit)
                .real("dy", f64::from(dy) * unit)
                .bare("modifiers", modifiers);
        }
        PackedInput::Key {
            down,
            modifiers,
            auto_repeat,
            code,
        } => {
            object
                .text("type", "key")
                .text("action", if down { "down" } else { "up" })
                .text("code", &code)
                .bare("modifiers", modifiers)
                .bare("repeat", auto_repeat);
        }
    }
    Some(object.finish())
}

/// Normalized position within `to` of the normalized position `(x, y)` within `from`, using
/// the mapping of [`point_in_bounds`]; clamped to `to`.
fn renormalized(x: f64, y: f64, from: CGRect, to: CGRect) -> Option<(f64, f64)> {
    let global = point_in_bounds(from, x, y)?;
    let width = to.size.width.abs() - 1.0;
    let height = to.size.height.abs() - 1.0;
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let left = to.origin.x + to.size.width.min(0.0);
    let top = to.origin.y + to.size.height.min(0.0);
    Some((
        ((global.x - left) / width).clamp(0.0, 1.0),
        ((global.y - top) / height).clamp(0.0, 1.0),
    ))
}

fn wire_coordinate(value: f64) -> [u8; 2] {
    ((value * 65535.0).round() as u16).to_le_bytes()
}

/// Rewrites the position of one input message, normalized within `from` (a shared window), as
/// a position normalized within `to` (the display the helper maps onto). Messages without a
/// position, and positions that cannot be mapped, are left as they are.
pub fn retarget_input(data: &[u8], from: CGRect, to: CGRect) -> Vec<u8> {
    let mut out = data.to_vec();
    if data.first() == Some(&b'{') {
        return retarget_json(data, from, to).unwrap_or(out);
    }
    let at = match (PackedInput::decode(data), data[0]) {
        (Some(_), BIN_MOUSE_MOVE) => 2,
        (Some(_), BIN_MOUSE_DOWN | BIN_MOUSE_UP | BIN_WHEEL) => 3,
        _ => return out,
    };
    let x = normalized(u16::from_le_bytes([data[at], data[at + 1]]));
    let y = normalized(u16::from_le_bytes([data[at + 2], data[at + 3]]));
    if let Some((x, y)) = renormalized(x, y, from, to) {
        out[at..at + 2].copy_from_slice(&wire_coordinate(x));
        out[at + 2..at + 4].copy_from_slice(&wire_coordinate(y));
    }
    out
}

fn retarget_json(data: &[u8], from: CGRect, to: CGRect) -> Option<Vec<u8>> {
    let message = json::parse(data)?;
    let (x, y) = (message.member("x")?, message.member("y")?);
    let (Some(old_x), Some(old_y)) = (x.value.as_f64(), y.value.as_f64()) else {
        return None;
    };
    if !matches!(x.value, Value::Int(_) | Value::Double(_)) {
        return None;
    }
    let (new_x, new_y) = renormalized(old_x, old_y, from, to)?;
    let mut spans = [(x.span.clone(), new_x), (y.span.clone(), new_y)];
    spans.sort_by_key(|(span, _)| span.start);
    let mut out = String::new();
    let mut copied = 0;
    let text = std::str::from_utf8(data).ok()?;
    for (span, value) in spans {
        out.push_str(&text[copied..span.start]);
        write_f64(&mut out, value);
        copied = span.end;
    }
    out.push_str(&text[copied..]);
    Some(out.into_bytes())
}

/// Builds one newline-terminated request line for the helper, reading the display's bounds.
pub fn relay_line(
    session_id: &str,
    display: CGDirectDisplayID,
    data: &[u8],
    track: &mut PointerTrack,
    now: f64,
) -> Option<String> {
    relay_line_in(
        session_id,
        display,
        CGDisplayBounds(display),
        data,
        track,
        now,
    )
}

/// Builds one request line given the display's bounds (zero-sized bounds mean 1920x1080).
///
/// A JSON message travels as `payload`; a binary frame travels base64-encoded, with its JSON
/// rendering alongside when it is one of the known frame types.
pub fn relay_line_in(
    session_id: &str,
    display: CGDirectDisplayID,
    reported_rect: CGRect,
    data: &[u8],
    track: &mut PointerTrack,
    now: f64,
) -> Option<String> {
    let mut line = format!("{{\"session\":\"{session_id}\",\"display\":{display}");
    if data.first() == Some(&b'{') {
        line.push_str(",\"payload\":");
        line.push_str(std::str::from_utf8(data).ok()?);
    } else {
        let usable = reported_rect.size.width > 0.0 && reported_rect.size.height > 0.0;
        let screen_rect = if usable {
            reported_rect
        } else {
            FALLBACK_SCREEN_RECT
        };
        line.push_str(",\"payloadB64\":\"");
        line.push_str(&base64_encode(data));
        line.push('"');
        if let Some(rendered) = frame_as_json(data, track, screen_rect, now) {
            line.push_str(",\"payload\":");
            line.push_str(&rendered);
        }
    }
    line.push_str("}\n");
    Some(line)
}

/// The request line that tells the helper to release a session.
pub fn release_request(session_id: &str) -> String {
    format!("{{\"session\":\"{session_id}\",\"action\":\"release\"}}\n")
}

/// The socket to the helper and the pointer tracking that is only valid while it stays open.
struct Link {
    socket: Option<UnixStream>,
    tracks: HashMap<String, PointerTrack>,
}

impl Link {
    fn open(&mut self) -> bool {
        let path = socket_file();
        if path.len() >= SOCKET_PATH_CAPACITY {
            return false;
        }
        let Ok(socket) = UnixStream::connect(&path) else {
            return false;
        };
        let enabled: i32 = 1;
        // SAFETY: the descriptor is open, and the option value is a live i32 of the given size.
        unsafe {
            sys::setsockopt(
                socket.as_raw_fd(),
                sys::SOL_SOCKET,
                sys::SO_NOSIGPIPE,
                (&raw const enabled).cast(),
                size_of::<i32>() as u32,
            )
        };
        self.socket = Some(socket);
        true
    }

    /// Drops the socket; the helper forgets its sessions with it, so the tracking goes too.
    fn reset(&mut self) {
        self.socket = None;
        self.tracks.clear();
    }

    /// True when the whole line went out in one write.
    fn write_line(&self, line: &str) -> bool {
        self.socket.as_ref().is_some_and(
            |mut socket| matches!(socket.write(line.as_bytes()), Ok(n) if n == line.len()),
        )
    }

    /// Writes a line that does not depend on pointer tracking, retrying once over a new
    /// socket when `may_open` allows opening one.
    fn deliver(&mut self, line: &str, may_open: bool) -> bool {
        if self.socket.is_none() && !(may_open && self.open()) {
            return false;
        }
        if self.write_line(line) {
            return true;
        }
        self.reset();
        if may_open && self.open() && self.write_line(line) {
            return true;
        }
        self.reset();
        false
    }

    /// Relays a binary frame. The frame is rendered against the session's tracking, which is
    /// committed only once the line is written; after a reconnect it is rendered again from
    /// a clean slate, because the helper has lost its side of the state.
    fn relay_frame(&mut self, session_id: &str, display: CGDirectDisplayID, data: &[u8]) -> bool {
        if self.socket.is_none() && !self.open() {
            return false;
        }
        let mut track = self.tracks.get(session_id).cloned().unwrap_or_default();
        for reopened in [false, true] {
            let Some(line) =
                relay_line(session_id, display, data, &mut track, sys::uptime_seconds())
            else {
                return false;
            };
            if self.write_line(&line) {
                self.tracks.insert(session_id.to_owned(), track);
                return true;
            }
            self.reset();
            if reopened || !self.open() {
                return false;
            }
            track = PointerTrack::default();
        }
        false
    }
}

/// Forwards input to the privileged helper over its local socket; one per process.
pub struct HelperLink {
    link: Mutex<Link>,
}

impl HelperLink {
    /// The process-wide client.
    pub fn shared() -> &'static HelperLink {
        static SHARED: OnceLock<HelperLink> = OnceLock::new();
        SHARED.get_or_init(|| HelperLink {
            link: Mutex::new(Link {
                socket: None,
                tracks: HashMap::new(),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sends one message for a session; `false` when the helper is unreachable.
    pub fn forward(&self, session_id: &str, display: CGDirectDisplayID, data: &[u8]) -> bool {
        if data.first() != Some(&b'{') {
            return self.lock().relay_frame(session_id, display, data);
        }
        // JSON messages are relayed verbatim and leave the tracking alone. One longer than
        // the helper's line buffer is not sent, as if the helper were unreachable: the helper
        // would close the link over it, releasing every session's held input.
        let mut untouched = PointerTrack::default();
        match relay_line(
            session_id,
            display,
            data,
            &mut untouched,
            sys::uptime_seconds(),
        ) {
            Some(line) if line.len() > LINE_BUFFER_LIMIT => false,
            Some(line) => self.lock().deliver(&line, true),
            None => false,
        }
    }

    /// Asks the helper to release a session, without connecting if not connected.
    pub fn release(&self, session_id: &str) {
        let mut link = self.lock();
        link.tracks.remove(session_id);
        link.deliver(&release_request(session_id), false);
    }
}
