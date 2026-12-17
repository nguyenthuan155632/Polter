//! Injection of decoded input into the local session as Quartz events.

use std::collections::HashMap;
use std::sync::OnceLock;

use objc2_core_foundation::{CFIndex, CFRange, CFRetained, CFString, CGPoint, CGRect, CFUUID};
use objc2_core_graphics::{
    kCGNullDirectDisplay, CGDirectDisplayID, CGDisplayBounds, CGEvent, CGEventField, CGEventFlags,
    CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType, CGGetDisplaysWithPoint,
    CGKeyCode, CGMouseButton, CGScrollEventUnit,
};

use crate::client::{retarget_input, HelperLink};
use crate::keymap::{
    flags_from_bits, is_modifier_key, mac_keycode, normalized, point_in_bounds, quartz_button,
    scroll_amount, FN_VIRTUAL_KEY, VIRTUAL_KEYS,
};
use crate::message::{
    decode_input, seq_delta, InputEvent, JsonInputMessage, MagnifyPhase, PackedInput, PointerAction,
};
use crate::sys;

/// Callback that delivers one finished event.
pub type EventSink = Box<dyn FnMut(&CGEvent) + Send>;

/// The one window a session's input is aimed at while the session shares a window.
pub trait WindowTarget: Send {
    /// The window's frame in global points (top-left origin); `fresh` reads it again instead
    /// of using a recent reading. `None` when the window is gone.
    fn frame(&mut self, fresh: bool) -> Option<CGRect>;
    /// Makes sure the window receives the next press or key, bringing it forward when it is
    /// not; false when it cannot be brought forward.
    fn bring_forward(&mut self) -> bool;
}

/// Window within which a second press counts as a multi-click, in seconds.
const MULTI_CLICK_INTERVAL: f64 = 0.48;
/// Largest distance between presses of a multi-click, in points.
const MULTI_CLICK_DISTANCE: f64 = 5.0;

/// Classification flags the system attaches to some keys (arrows, function, keypad, help).
const KEY_KIND_FLAG_MASK: CGEventFlags = CGEventFlags::MaskNumericPad
    .union(CGEventFlags::MaskHelp)
    .union(CGEventFlags::MaskSecondaryFn);

/// Posts an event at the HID tap.
pub fn post_hid(event: &CGEvent) {
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
}

fn key_kind_flags() -> &'static HashMap<CGKeyCode, CGEventFlags> {
    static MAP: OnceLock<HashMap<CGKeyCode, CGEventFlags>> = OnceLock::new();
    MAP.get_or_init(|| {
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        let mut map = HashMap::new();
        for &(_, key) in VIRTUAL_KEYS {
            if is_modifier_key(key) || map.contains_key(&key) {
                continue;
            }
            if let Some(event) = CGEvent::new_keyboard_event(source.as_deref(), key, true) {
                let flags = CGEvent::flags(Some(&event)).intersection(KEY_KIND_FLAG_MASK);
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
    key_kind_flags()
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

fn mouse_event_at(
    ty: CGEventType,
    point: CGPoint,
    quartz_button: i64,
) -> Option<CFRetained<CGEvent>> {
    let button = match quartz_button {
        0 => CGMouseButton::Left,
        1 => CGMouseButton::Right,
        _ => CGMouseButton::Center,
    };
    let event = CGEvent::new_mouse_event(None, ty, point, button)?;
    if quartz_button >= 2 {
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::MouseEventButtonNumber,
            quartz_button,
        );
    }
    Some(event)
}

fn button_event_type(quartz_button: i64, down: bool) -> CGEventType {
    match (quartz_button, down) {
        (0, true) => CGEventType::LeftMouseDown,
        (0, false) => CGEventType::LeftMouseUp,
        (1, true) => CGEventType::RightMouseDown,
        (1, false) => CGEventType::RightMouseUp,
        (_, true) => CGEventType::OtherMouseDown,
        (_, false) => CGEventType::OtherMouseUp,
    }
}

/// One viewer's input on one display or window. Coordinates are normalized within the captured
/// image.
pub struct PlatformInputSession {
    session_id: String,
    display: CGDirectDisplayID,
    bounds: CGRect,
    window: Option<Box<dyn WindowTarget>>,
    keys_pressed: Vec<CGKeyCode>,
    pressed_buttons: Vec<i64>,
    pinch_anchor: Option<CGPoint>,
    sent_via_helper: bool,
    newest_seq: u32,
    seq_known: bool,
    pointer_spot: Option<CGPoint>,
    prev_press_button: u8,
    prev_press_time: f64,
    prev_press_spot: CGPoint,
    prev_click_run: i64,
    emit_event: EventSink,
}

impl PlatformInputSession {
    /// A session on a display, posting at the HID tap. Call [`Self::reload_rect`] when the
    /// screen parameters change.
    pub fn new(display: CGDirectDisplayID) -> Self {
        Self::build(display, CGDisplayBounds(display), Box::new(post_hid))
    }

    /// A session on fixed bounds that hands mouse, wheel and key events to `emit_event`.
    pub fn with_bounds(bounds: CGRect, emit_event: EventSink) -> Self {
        Self::build(kCGNullDirectDisplay, bounds, emit_event)
    }

    fn build(display: CGDirectDisplayID, bounds: CGRect, emit_event: EventSink) -> Self {
        Self {
            session_id: new_uuid_string(),
            display,
            bounds,
            window: None,
            keys_pressed: Vec::new(),
            pressed_buttons: Vec::new(),
            pinch_anchor: None,
            sent_via_helper: false,
            newest_seq: 0,
            seq_known: false,
            pointer_spot: None,
            prev_press_button: 0xFF,
            prev_press_time: 0.0,
            prev_press_spot: CGPoint::ZERO,
            prev_click_run: 1,
            emit_event,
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
    pub fn reload_rect(&mut self) {
        self.bounds = CGDisplayBounds(self.display);
    }

    /// Switches to another display, releasing anything held first.
    pub fn set_display(&mut self, created_screen: CGDirectDisplayID) {
        if created_screen == self.display {
            return;
        }
        self.release_held();
        self.display = created_screen;
        self.bounds = CGDisplayBounds(created_screen);
    }

    /// Aims input at one window (positions within its frame, presses only once it is in front)
    /// or, with `None`, back at the display; releases anything held first.
    pub fn set_window(&mut self, window: Option<Box<dyn WindowTarget>>) {
        self.release_held();
        self.window = window;
    }

    /// Aims input at the window that took the shared window's place (a native tab), keeping
    /// held keys and buttons: a shortcut that switched tabs may still be held.
    pub fn follow_window(&mut self, window: Box<dyn WindowTarget>) {
        self.window = Some(window);
    }

    /// Releases the pinch, held keys and held buttons, and the helper's copy of this session.
    pub fn release_held(&mut self) {
        if let Some(pinch) = self.pinch_anchor {
            emit_magnify(pinch, 4, 0.0);
        }
        self.pinch_anchor = None;
        for &key in &self.keys_pressed {
            if let Some(event) = CGEvent::new_keyboard_event(None, key, false) {
                if is_modifier_key(key) {
                    CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
                }
                CGEvent::set_flags(Some(&event), CGEventFlags::empty());
                post_hid(&event);
            }
        }
        self.keys_pressed.clear();
        if !self.pressed_buttons.is_empty() {
            if let Some(point) = current_cursor_location().or(self.pointer_spot) {
                for &button_number in &self.pressed_buttons {
                    let up = match button_number {
                        0 => CGEventType::LeftMouseUp,
                        1 => CGEventType::RightMouseUp,
                        _ => CGEventType::OtherMouseUp,
                    };
                    if let Some(event) = mouse_event_at(up, point, button_number) {
                        (self.emit_event)(&event);
                    }
                }
            }
        }
        self.pressed_buttons.clear();
        if self.sent_via_helper {
            self.sent_via_helper = false;
            HelperLink::shared().release(&self.session_id);
        }
    }

    /// Handles one data-channel message, through the privileged helper while secure input is on.
    pub fn handle(&mut self, data: &[u8]) {
        if sys::secure_typing_active() {
            let Some((display, relayed)) = self.helper_message(data) else {
                return;
            };
            if HelperLink::shared().forward(&self.session_id, display, &relayed) {
                self.sent_via_helper = true;
                return;
            }
        }
        self.apply_locally(data);
    }

    /// The display and message the helper gets; `None` when a press is dropped because the
    /// shared window cannot be brought forward. The helper maps positions on a display only
    /// (older helpers know nothing else), so a window's positions are rewritten for the display
    /// under the window's centre.
    fn helper_message(&mut self, data: &[u8]) -> Option<(CGDirectDisplayID, Vec<u8>)> {
        let Some(window) = self.window.as_mut() else {
            return Some((self.display, data.to_vec()));
        };
        let event = decode_input(data);
        let presses = event.as_ref().is_some_and(InputEvent::needs_focus);
        if presses && !window.bring_forward() {
            return None;
        }
        let Some(frame) = window.frame(presses) else {
            return Some((self.display, data.to_vec()));
        };
        let centre = CGPoint::new(
            frame.origin.x + frame.size.width / 2.0,
            frame.origin.y + frame.size.height / 2.0,
        );
        let display = display_at(centre).unwrap_or(self.display);
        Some((
            display,
            retarget_input(data, frame, CGDisplayBounds(display)),
        ))
    }

    /// Decodes and injects one message in this process.
    pub fn apply_locally(&mut self, data: &[u8]) {
        if let Some(event) = decode_input(data) {
            self.handle_event(event);
        }
    }

    /// Injects one decoded message.
    pub fn handle_event(&mut self, event: InputEvent) {
        match event {
            InputEvent::Binary(frame) => self.apply_packed(frame),
            InputEvent::Json(message) => self.handle_json(message),
        }
    }

    /// Global point of a normalized position: within the shared window's frame (read again
    /// when `fresh`), else within the display.
    fn point(&mut self, x: f64, y: f64, fresh: bool) -> Option<CGPoint> {
        match self.window.as_mut() {
            Some(window) => point_in_bounds(window.frame(fresh)?, x, y),
            None => point_in_bounds(self.bounds, x, y),
        }
    }

    /// Whether a press or key may go out: always on a display; on a window once it is in front.
    fn may_press(&mut self) -> bool {
        self.window
            .as_mut()
            .is_none_or(|window| window.bring_forward())
    }

    /// Where a release goes when the window's position is unknown: the last pointer position.
    fn release_point(&self) -> Option<CGPoint> {
        self.pointer_spot.or_else(current_cursor_location)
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
                click_run,
                modifiers,
            } => {
                if action == PointerAction::Down && !self.may_press() {
                    return;
                }
                let point = match self.point(x, y, action != PointerAction::Move) {
                    Some(point) => point,
                    None if action == PointerAction::Up => match self.release_point() {
                        Some(point) => point,
                        None => return,
                    },
                    None => return,
                };
                if seq != 0 {
                    let delta = seq_delta(seq, self.newest_seq);
                    if action == PointerAction::Move && self.seq_known && delta <= 0 {
                        return;
                    }
                    if !self.seq_known || delta > 0 {
                        self.newest_seq = seq;
                        self.seq_known = true;
                    }
                }
                self.pointer_spot = Some(point);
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
                    let Some(mapped) = button.and_then(quartz_button) else {
                        return;
                    };
                    (
                        mapped,
                        button_event_type(mapped, action == PointerAction::Down),
                    )
                };
                let Some(event) = mouse_event_at(ty, point, button_number) else {
                    return;
                };
                if action != PointerAction::Move {
                    if action == PointerAction::Down {
                        if !self.pressed_buttons.contains(&button_number) {
                            self.pressed_buttons.push(button_number);
                        }
                    } else {
                        self.pressed_buttons.retain(|&b| b != button_number);
                    }
                    CGEvent::set_integer_value_field(
                        Some(&event),
                        CGEventField::MouseEventClickState,
                        click_run.unwrap_or(1),
                    );
                }
                CGEvent::set_flags(Some(&event), flags_from_bits(modifiers));
                (self.emit_event)(&event);
            }
            JsonInputMessage::Magnify {
                x,
                y,
                amount,
                phase,
            } => {
                let Some(point) = self.point(x, y, false) else {
                    return;
                };
                match phase {
                    MagnifyPhase::Begin => {
                        self.pinch_anchor = Some(point);
                        emit_magnify(point, 1, 0.0);
                    }
                    MagnifyPhase::Change if self.pinch_anchor.is_some() => {
                        self.pinch_anchor = Some(point);
                        emit_magnify(point, 2, amount);
                    }
                    MagnifyPhase::End if self.pinch_anchor.is_some() => {
                        emit_magnify(point, 4, 0.0);
                        self.pinch_anchor = None;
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
                let Some(point) = self.point(x, y, false) else {
                    return;
                };
                let Some(event) = CGEvent::new_scroll_wheel_event2(
                    None,
                    CGScrollEventUnit::Pixel,
                    2,
                    scroll_amount(dy),
                    scroll_amount(dx),
                    0,
                ) else {
                    return;
                };
                CGEvent::set_location(Some(&event), point);
                CGEvent::set_flags(Some(&event), flags_from_bits(modifiers));
                (self.emit_event)(&event);
            }
            JsonInputMessage::Key {
                code,
                down,
                modifiers,
                auto_repeat,
            } => self.emit_key(&code, down, modifiers, auto_repeat),
            JsonInputMessage::Text { text } => {
                if self.may_press() {
                    post_text(&text);
                }
            }
        }
    }

    fn apply_packed(&mut self, frame: PackedInput) {
        match frame {
            PackedInput::MouseMove {
                modifiers,
                x,
                y,
                seq,
            } => {
                if seq != 0 {
                    if self.seq_known && seq_delta(seq, self.newest_seq) <= 0 {
                        return;
                    }
                    self.newest_seq = seq;
                    self.seq_known = true;
                }
                let Some(point) = self.point(normalized(x), normalized(y), false) else {
                    return;
                };
                self.pointer_spot = Some(point);
                let (button_number, ty) = if self.pressed_buttons.contains(&0) {
                    (0, CGEventType::LeftMouseDragged)
                } else if self.pressed_buttons.contains(&1) {
                    (1, CGEventType::RightMouseDragged)
                } else if let Some(&other) = self.pressed_buttons.iter().find(|&&b| b >= 2) {
                    (other, CGEventType::OtherMouseDragged)
                } else {
                    (0, CGEventType::MouseMoved)
                };
                let Some(event) = mouse_event_at(ty, point, button_number) else {
                    return;
                };
                CGEvent::set_flags(Some(&event), flags_from_bits(i64::from(modifiers)));
                (self.emit_event)(&event);
            }
            PackedInput::MouseButton {
                down,
                modifiers,
                button,
                x,
                y,
                seq,
            } => {
                if seq != 0 && (!self.seq_known || seq_delta(seq, self.newest_seq) > 0) {
                    self.newest_seq = seq;
                    self.seq_known = true;
                }
                if down && !self.may_press() {
                    return;
                }
                let point = match self.point(normalized(x), normalized(y), true) {
                    Some(point) => point,
                    None if !down => match self.release_point() {
                        Some(point) => point,
                        None => return,
                    },
                    None => return,
                };
                self.pointer_spot = Some(point);
                let Some(button_number) = quartz_button(i64::from(button)) else {
                    return;
                };
                let ty = button_event_type(button_number, down);
                if down {
                    let now = sys::uptime_seconds();
                    let adjacent = (point.x - self.prev_press_spot.x)
                        .hypot(point.y - self.prev_press_spot.y)
                        < MULTI_CLICK_DISTANCE;
                    if button == self.prev_press_button
                        && (now - self.prev_press_time) < MULTI_CLICK_INTERVAL
                        && adjacent
                    {
                        self.prev_click_run = (self.prev_click_run + 1).min(3);
                    } else {
                        self.prev_click_run = 1;
                    }
                    self.prev_press_button = button;
                    self.prev_press_time = now;
                    self.prev_press_spot = point;
                    if !self.pressed_buttons.contains(&button_number) {
                        self.pressed_buttons.push(button_number);
                    }
                } else {
                    self.pressed_buttons.retain(|&b| b != button_number);
                }
                let Some(event) = mouse_event_at(ty, point, button_number) else {
                    return;
                };
                CGEvent::set_integer_value_field(
                    Some(&event),
                    CGEventField::MouseEventClickState,
                    self.prev_click_run,
                );
                CGEvent::set_flags(Some(&event), flags_from_bits(i64::from(modifiers)));
                (self.emit_event)(&event);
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
                let location = if has_position {
                    let Some(point) = self.point(normalized(x), normalized(y), false) else {
                        return;
                    };
                    self.pointer_spot = Some(point);
                    Some(point)
                } else {
                    self.pointer_spot.or_else(current_cursor_location)
                };
                let units = if pixel_units {
                    CGScrollEventUnit::Pixel
                } else {
                    CGScrollEventUnit::Line
                };
                let Some(event) = CGEvent::new_scroll_wheel_event2(
                    None,
                    units,
                    2,
                    scroll_amount(f64::from(dy)),
                    scroll_amount(f64::from(dx)),
                    0,
                ) else {
                    return;
                };
                if let Some(location) = location {
                    CGEvent::set_location(Some(&event), location);
                }
                CGEvent::set_flags(Some(&event), flags_from_bits(i64::from(modifiers)));
                (self.emit_event)(&event);
            }
            PackedInput::Key {
                down,
                modifiers,
                auto_repeat,
                code,
            } => self.emit_key(&code, down, i64::from(modifiers), auto_repeat),
        }
    }

    fn emit_key(&mut self, code: &str, down: bool, modifiers: i64, auto_repeat: bool) {
        let Some(key) = mac_keycode(code) else {
            return;
        };
        if down && !self.may_press() {
            return;
        }
        let Some(event) = CGEvent::new_keyboard_event(None, key, down) else {
            return;
        };
        if down {
            if !self.keys_pressed.contains(&key) {
                self.keys_pressed.push(key);
            }
        } else {
            self.keys_pressed.retain(|&k| k != key);
        }
        if is_modifier_key(key) {
            CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
        }
        let mut flags = flags_from_bits(modifiers);
        if let Some(&classification) = key_kind_flags().get(&key) {
            flags |= classification;
        }
        if self.keys_pressed.contains(&FN_VIRTUAL_KEY) {
            flags |= CGEventFlags::MaskSecondaryFn;
        }
        CGEvent::set_flags(Some(&event), flags);
        if auto_repeat {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::KeyboardEventAutorepeat,
                1,
            );
        }
        (self.emit_event)(&event);
    }
}

/// The display showing a global point.
fn display_at(point: CGPoint) -> Option<CGDirectDisplayID> {
    let mut display: CGDirectDisplayID = 0;
    let mut count: u32 = 0;
    // SAFETY: Room for one display id and a valid count pointer.
    let status = unsafe { CGGetDisplaysWithPoint(point, 1, &mut display, &mut count) };
    (status == objc2_core_graphics::CGError::Success && count > 0).then_some(display)
}

/// Posts a trackpad magnify gesture event (the gesture fields WebKit's event tests use).
fn emit_magnify(point: CGPoint, phase: i64, amount: f64) {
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
