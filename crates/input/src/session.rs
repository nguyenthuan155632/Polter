//! Injection of decoded input into the local session as Quartz events.

use std::collections::HashMap;
use std::sync::OnceLock;

use objc2_core_foundation::{CFIndex, CFRange, CFRetained, CFString, CGPoint, CGRect, CFUUID};
use objc2_core_graphics::{
    kCGNullDirectDisplay, CGDirectDisplayID, CGDisplayBounds, CGEvent, CGEventField, CGEventFlags,
    CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton,
    CGScrollEventUnit,
};

use crate::client::PrivilegedInputClient;
use crate::keymap::{
    cg_button_number, flags_from_bits, is_modifier_key, key_code, normalized, point_in_bounds,
    wheel_delta, FN_KEY_CODE, KEY_CODES,
};
use crate::message::{
    decode_input, BinaryInputFrame, InputEvent, JsonInputMessage, MagnifyPhase, PointerAction,
};
use crate::sys;

/// Callback that delivers one finished event.
pub type PostEvent = Box<dyn FnMut(&CGEvent) + Send>;

/// Window within which a second press counts as a multi-click, in seconds.
const MULTI_CLICK_INTERVAL: f64 = 0.48;
/// Largest distance between presses of a multi-click, in points.
const MULTI_CLICK_DISTANCE: f64 = 5.0;

/// Classification flags the system attaches to some keys (arrows, function, keypad, help).
const NATIVE_KEY_CLASSIFICATION_FLAGS: CGEventFlags = CGEventFlags::MaskNumericPad
    .union(CGEventFlags::MaskHelp)
    .union(CGEventFlags::MaskSecondaryFn);

/// Posts an event at the HID tap.
pub fn post_hid(event: &CGEvent) {
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
}

fn key_classification_flags() -> &'static HashMap<CGKeyCode, CGEventFlags> {
    static MAP: OnceLock<HashMap<CGKeyCode, CGEventFlags>> = OnceLock::new();
    MAP.get_or_init(|| {
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        let mut map = HashMap::new();
        for &(_, key) in KEY_CODES {
            if is_modifier_key(key) || map.contains_key(&key) {
                continue;
            }
            if let Some(event) = CGEvent::new_keyboard_event(source.as_deref(), key, true) {
                let flags =
                    CGEvent::flags(Some(&event)).intersection(NATIVE_KEY_CLASSIFICATION_FLAGS);
                if !flags.is_empty() {
                    map.insert(key, flags);
                }
            }
        }
        map
    })
}

/// Native classification flags for a virtual key, empty for ordinary keys.
pub fn key_classification(key: CGKeyCode) -> CGEventFlags {
    key_classification_flags()
        .get(&key)
        .copied()
        .unwrap_or(CGEventFlags::empty())
}

fn new_uuid_string() -> String {
    CFUUID::new(None)
        .and_then(|uuid| CFUUID::new_string(None, Some(&uuid)))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn current_cursor_location() -> Option<CGPoint> {
    CGEvent::new(None).map(|event| CGEvent::location(Some(&event)))
}

fn make_mouse_event(
    ty: CGEventType,
    point: CGPoint,
    cg_button_number: i64,
) -> Option<CFRetained<CGEvent>> {
    let button = match cg_button_number {
        0 => CGMouseButton::Left,
        1 => CGMouseButton::Right,
        _ => CGMouseButton::Center,
    };
    let event = CGEvent::new_mouse_event(None, ty, point, button)?;
    if cg_button_number >= 2 {
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::MouseEventButtonNumber,
            cg_button_number,
        );
    }
    Some(event)
}

fn button_event_type(cg_button_number: i64, down: bool) -> CGEventType {
    match (cg_button_number, down) {
        (0, true) => CGEventType::LeftMouseDown,
        (0, false) => CGEventType::LeftMouseUp,
        (1, true) => CGEventType::RightMouseDown,
        (1, false) => CGEventType::RightMouseUp,
        (_, true) => CGEventType::OtherMouseDown,
        (_, false) => CGEventType::OtherMouseUp,
    }
}

/// Signed distance between two wrapping sequence numbers.
pub fn seq_delta(seq: u32, last: u32) -> i32 {
    seq.wrapping_sub(last) as i32
}

/// One viewer's input on one display. Coordinates are normalized within the captured image.
pub struct PlatformInputSession {
    session_id: String,
    display: CGDirectDisplayID,
    bounds: CGRect,
    keys_down: Vec<CGKeyCode>,
    buttons_down: Vec<i64>,
    pinch_location: Option<CGPoint>,
    forwarded_to_daemon: bool,
    last_pointer_seq: u32,
    has_pointer_seq: bool,
    last_pointer_location: Option<CGPoint>,
    last_click_button: u8,
    last_click_time: f64,
    last_click_point: CGPoint,
    last_click_count: i64,
    post_event: PostEvent,
}

impl PlatformInputSession {
    /// A session on a display, posting at the HID tap. Call [`Self::update_bounds`] when the
    /// screen parameters change.
    pub fn new(display: CGDirectDisplayID) -> Self {
        Self::build(display, CGDisplayBounds(display), Box::new(post_hid))
    }

    /// A session on fixed bounds that hands mouse, wheel and key events to `post_event`.
    pub fn with_bounds(bounds: CGRect, post_event: PostEvent) -> Self {
        Self::build(kCGNullDirectDisplay, bounds, post_event)
    }

    fn build(display: CGDirectDisplayID, bounds: CGRect, post_event: PostEvent) -> Self {
        Self {
            session_id: new_uuid_string(),
            display,
            bounds,
            keys_down: Vec::new(),
            buttons_down: Vec::new(),
            pinch_location: None,
            forwarded_to_daemon: false,
            last_pointer_seq: 0,
            has_pointer_seq: false,
            last_pointer_location: None,
            last_click_button: 0xFF,
            last_click_time: 0.0,
            last_click_point: CGPoint::ZERO,
            last_click_count: 1,
            post_event,
        }
    }

    /// Identifier sent to the privileged helper.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The display this session drives.
    pub fn display(&self) -> CGDirectDisplayID {
        self.display
    }

    /// Current display bounds in global points.
    pub fn bounds(&self) -> CGRect {
        self.bounds
    }

    /// Re-reads the display bounds (on a screen-parameters change).
    pub fn update_bounds(&mut self) {
        self.bounds = CGDisplayBounds(self.display);
    }

    /// Switches to another display, releasing anything held first.
    pub fn set_display(&mut self, new_display: CGDirectDisplayID) {
        if new_display == self.display {
            return;
        }
        self.release_held();
        self.display = new_display;
        self.bounds = CGDisplayBounds(new_display);
    }

    /// Releases the pinch, held keys and held buttons, and the helper's copy of this session.
    pub fn release_held(&mut self) {
        if let Some(pinch) = self.pinch_location {
            post_magnify(pinch, 4, 0.0);
        }
        self.pinch_location = None;
        for &key in &self.keys_down {
            if let Some(event) = CGEvent::new_keyboard_event(None, key, false) {
                if is_modifier_key(key) {
                    CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
                }
                CGEvent::set_flags(Some(&event), CGEventFlags::empty());
                post_hid(&event);
            }
        }
        self.keys_down.clear();
        if !self.buttons_down.is_empty() {
            if let Some(point) = current_cursor_location().or(self.last_pointer_location) {
                for &button_number in &self.buttons_down {
                    let up = match button_number {
                        0 => CGEventType::LeftMouseUp,
                        1 => CGEventType::RightMouseUp,
                        _ => CGEventType::OtherMouseUp,
                    };
                    if let Some(event) = make_mouse_event(up, point, button_number) {
                        (self.post_event)(&event);
                    }
                }
            }
        }
        self.buttons_down.clear();
        if self.forwarded_to_daemon {
            self.forwarded_to_daemon = false;
            PrivilegedInputClient::shared().release(&self.session_id);
        }
    }

    /// Handles one data-channel message, through the privileged helper while secure input is on.
    pub fn handle(&mut self, data: &[u8]) {
        if sys::is_secure_event_input_enabled()
            && PrivilegedInputClient::shared().forward(&self.session_id, self.display, data)
        {
            self.forwarded_to_daemon = true;
            return;
        }
        self.handle_direct(data);
    }

    /// Decodes and injects one message in this process.
    pub fn handle_direct(&mut self, data: &[u8]) {
        if let Some(event) = decode_input(data) {
            self.handle_event(event);
        }
    }

    /// Injects one decoded message.
    pub fn handle_event(&mut self, event: InputEvent) {
        match event {
            InputEvent::Binary(frame) => self.handle_binary(frame),
            InputEvent::Json(message) => self.handle_json(message),
        }
    }

    fn point(&self, x: f64, y: f64) -> Option<CGPoint> {
        point_in_bounds(self.bounds, x, y)
    }

    fn handle_json(&mut self, message: JsonInputMessage) {
        match message {
            JsonInputMessage::Pointer {
                x,
                y,
                action,
                buttons,
                seq,
                button,
                click_count,
                modifiers,
            } => {
                let Some(point) = self.point(x, y) else {
                    return;
                };
                if seq != 0 {
                    let delta = seq_delta(seq, self.last_pointer_seq);
                    if action == PointerAction::Move && self.has_pointer_seq && delta <= 0 {
                        return;
                    }
                    if !self.has_pointer_seq || delta > 0 {
                        self.last_pointer_seq = seq;
                        self.has_pointer_seq = true;
                    }
                }
                self.last_pointer_location = Some(point);
                let (button_number, ty) = if action == PointerAction::Move {
                    if buttons & 1 != 0 {
                        (0, CGEventType::LeftMouseDragged)
                    } else if buttons & 2 != 0 {
                        (1, CGEventType::RightMouseDragged)
                    } else if buttons & 4 != 0 {
                        (2, CGEventType::OtherMouseDragged)
                    } else if buttons & 8 != 0 {
                        (3, CGEventType::OtherMouseDragged)
                    } else if buttons & 16 != 0 {
                        (4, CGEventType::OtherMouseDragged)
                    } else {
                        (0, CGEventType::MouseMoved)
                    }
                } else {
                    if action != PointerAction::Down && action != PointerAction::Up {
                        return;
                    }
                    let Some(mapped) = button.and_then(cg_button_number) else {
                        return;
                    };
                    (
                        mapped,
                        button_event_type(mapped, action == PointerAction::Down),
                    )
                };
                let Some(event) = make_mouse_event(ty, point, button_number) else {
                    return;
                };
                if action != PointerAction::Move {
                    if action == PointerAction::Down {
                        if !self.buttons_down.contains(&button_number) {
                            self.buttons_down.push(button_number);
                        }
                    } else {
                        self.buttons_down.retain(|&b| b != button_number);
                    }
                    CGEvent::set_integer_value_field(
                        Some(&event),
                        CGEventField::MouseEventClickState,
                        click_count.unwrap_or(1),
                    );
                }
                CGEvent::set_flags(Some(&event), flags_from_bits(modifiers));
                (self.post_event)(&event);
            }
            JsonInputMessage::Magnify {
                x,
                y,
                amount,
                phase,
            } => {
                let Some(point) = self.point(x, y) else {
                    return;
                };
                match phase {
                    MagnifyPhase::Begin => {
                        self.pinch_location = Some(point);
                        post_magnify(point, 1, 0.0);
                    }
                    MagnifyPhase::Change if self.pinch_location.is_some() => {
                        self.pinch_location = Some(point);
                        post_magnify(point, 2, amount);
                    }
                    MagnifyPhase::End if self.pinch_location.is_some() => {
                        post_magnify(point, 4, 0.0);
                        self.pinch_location = None;
                    }
                    _ => {}
                }
            }
            JsonInputMessage::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => {
                let Some(point) = self.point(x, y) else {
                    return;
                };
                let Some(event) = CGEvent::new_scroll_wheel_event2(
                    None,
                    CGScrollEventUnit::Pixel,
                    2,
                    wheel_delta(dy),
                    wheel_delta(dx),
                    0,
                ) else {
                    return;
                };
                CGEvent::set_location(Some(&event), point);
                CGEvent::set_flags(Some(&event), flags_from_bits(modifiers));
                (self.post_event)(&event);
            }
            JsonInputMessage::Key {
                code,
                down,
                modifiers,
                is_repeat,
            } => self.post_key(&code, down, modifiers, is_repeat),
            JsonInputMessage::Text { text } => post_text(&text),
        }
    }

    fn handle_binary(&mut self, frame: BinaryInputFrame) {
        match frame {
            BinaryInputFrame::MouseMove {
                modifiers,
                x,
                y,
                seq,
            } => {
                if seq != 0 {
                    if self.has_pointer_seq && seq_delta(seq, self.last_pointer_seq) <= 0 {
                        return;
                    }
                    self.last_pointer_seq = seq;
                    self.has_pointer_seq = true;
                }
                let Some(point) = self.point(normalized(x), normalized(y)) else {
                    return;
                };
                self.last_pointer_location = Some(point);
                let (button_number, ty) = if self.buttons_down.contains(&0) {
                    (0, CGEventType::LeftMouseDragged)
                } else if self.buttons_down.contains(&1) {
                    (1, CGEventType::RightMouseDragged)
                } else if let Some(&other) = self.buttons_down.iter().find(|&&b| b >= 2) {
                    (other, CGEventType::OtherMouseDragged)
                } else {
                    (0, CGEventType::MouseMoved)
                };
                let Some(event) = make_mouse_event(ty, point, button_number) else {
                    return;
                };
                CGEvent::set_flags(Some(&event), flags_from_bits(i64::from(modifiers)));
                (self.post_event)(&event);
            }
            BinaryInputFrame::MouseButton {
                down,
                modifiers,
                button,
                x,
                y,
                seq,
            } => {
                if seq != 0 && (!self.has_pointer_seq || seq_delta(seq, self.last_pointer_seq) > 0)
                {
                    self.last_pointer_seq = seq;
                    self.has_pointer_seq = true;
                }
                let Some(point) = self.point(normalized(x), normalized(y)) else {
                    return;
                };
                self.last_pointer_location = Some(point);
                let Some(button_number) = cg_button_number(i64::from(button)) else {
                    return;
                };
                let ty = button_event_type(button_number, down);
                if down {
                    let now = sys::system_uptime();
                    let adjacent = (point.x - self.last_click_point.x)
                        .hypot(point.y - self.last_click_point.y)
                        < MULTI_CLICK_DISTANCE;
                    if button == self.last_click_button
                        && (now - self.last_click_time) < MULTI_CLICK_INTERVAL
                        && adjacent
                    {
                        self.last_click_count = (self.last_click_count + 1).min(3);
                    } else {
                        self.last_click_count = 1;
                    }
                    self.last_click_button = button;
                    self.last_click_time = now;
                    self.last_click_point = point;
                    if !self.buttons_down.contains(&button_number) {
                        self.buttons_down.push(button_number);
                    }
                } else {
                    self.buttons_down.retain(|&b| b != button_number);
                }
                let Some(event) = make_mouse_event(ty, point, button_number) else {
                    return;
                };
                CGEvent::set_integer_value_field(
                    Some(&event),
                    CGEventField::MouseEventClickState,
                    self.last_click_count,
                );
                CGEvent::set_flags(Some(&event), flags_from_bits(i64::from(modifiers)));
                (self.post_event)(&event);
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
                let location = if has_coords {
                    let Some(point) = self.point(normalized(x), normalized(y)) else {
                        return;
                    };
                    self.last_pointer_location = Some(point);
                    Some(point)
                } else {
                    self.last_pointer_location.or_else(current_cursor_location)
                };
                let units = if is_pixel {
                    CGScrollEventUnit::Pixel
                } else {
                    CGScrollEventUnit::Line
                };
                let Some(event) = CGEvent::new_scroll_wheel_event2(
                    None,
                    units,
                    2,
                    wheel_delta(f64::from(dy)),
                    wheel_delta(f64::from(dx)),
                    0,
                ) else {
                    return;
                };
                if let Some(location) = location {
                    CGEvent::set_location(Some(&event), location);
                }
                CGEvent::set_flags(Some(&event), flags_from_bits(i64::from(modifiers)));
                (self.post_event)(&event);
            }
            BinaryInputFrame::Key {
                down,
                modifiers,
                is_repeat,
                code,
            } => self.post_key(&code, down, i64::from(modifiers), is_repeat),
        }
    }

    fn post_key(&mut self, code: &str, down: bool, modifiers: i64, is_repeat: bool) {
        let Some(key) = key_code(code) else {
            return;
        };
        let Some(event) = CGEvent::new_keyboard_event(None, key, down) else {
            return;
        };
        if down {
            if !self.keys_down.contains(&key) {
                self.keys_down.push(key);
            }
        } else {
            self.keys_down.retain(|&k| k != key);
        }
        if is_modifier_key(key) {
            CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
        }
        let mut flags = flags_from_bits(modifiers);
        if let Some(&classification) = key_classification_flags().get(&key) {
            flags |= classification;
        }
        if self.keys_down.contains(&FN_KEY_CODE) {
            flags |= CGEventFlags::MaskSecondaryFn;
        }
        CGEvent::set_flags(Some(&event), flags);
        if is_repeat {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::KeyboardEventAutorepeat,
                1,
            );
        }
        (self.post_event)(&event);
    }
}

/// Posts a trackpad magnify gesture event (the gesture fields WebKit's event tests use).
fn post_magnify(point: CGPoint, phase: i64, amount: f64) {
    let Some(event) = CGEvent::new(None) else {
        return;
    };
    CGEvent::set_type(Some(&event), CGEventType(29));
    CGEvent::set_location(Some(&event), point);
    CGEvent::set_integer_value_field(Some(&event), CGEventField(110), 8);
    CGEvent::set_integer_value_field(Some(&event), CGEventField(132), phase);
    CGEvent::set_double_value_field(Some(&event), CGEventField(113), amount);
    post_hid(&event);
}

/// Splits text into composed character sequences, each as UTF-16 code units.
pub fn composed_characters(text: &str) -> Vec<Vec<u16>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let string = CFString::from_str(text);
    let mut out = Vec::new();
    let mut index: usize = 0;
    while index < units.len() {
        // SAFETY: `index` is within the string's UTF-16 length.
        let range: CFRange =
            unsafe { string.range_of_composed_characters_at_index(index as CFIndex) };
        let start = usize::try_from(range.location).unwrap_or(index);
        let len = usize::try_from(range.length).unwrap_or(0);
        let end = (start + len).clamp(index + 1, units.len());
        out.push(units[index..end].to_vec());
        index = end;
    }
    out
}

/// Types text as Unicode keyboard events, one down/up pair per character.
fn post_text(text: &str) {
    for units in composed_characters(text) {
        for down in [true, false] {
            let Some(event) = CGEvent::new_keyboard_event(None, 0, down) else {
                return;
            };
            CGEvent::set_flags(Some(&event), CGEventFlags::empty());
            // SAFETY: `units` outlives the call and holds exactly `units.len()` UTF-16 units.
            unsafe {
                CGEvent::keyboard_set_unicode_string(Some(&event), units.len() as _, units.as_ptr())
            };
            post_hid(&event);
        }
    }
}
