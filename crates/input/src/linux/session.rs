//! One viewer's input on one output or one window, injected through the desktop's
//! [`Injector`]. Shared by Linux and Windows.

use std::time::{Duration, Instant};

use polter_desktop::Output;

use super::backend::{self, lock, Button, Scroll, SharedInjector};
use super::keys::{self, evdev_code};
use crate::keymap::normalized;
use crate::message::{
    decode_input, seq_delta, InputEvent, JsonInputMessage, MagnifyPhase, PackedInput, PointerAction,
};

/// Window within which a second press counts as part of a multi-click.
const MULTI_CLICK_INTERVAL: Duration = Duration::from_millis(480);
/// Presses closer than this (logical pixels) to the previous one land on the same spot, so a
/// double tap on a touch screen reaches the application as a double click.
const MULTI_CLICK_DISTANCE: f64 = 5.0;
/// How long the cached output list is trusted.
const OUTPUTS_LIFETIME: Duration = Duration::from_secs(3);
/// Wheel lines per notch, as browsers count them.
const LINES_PER_NOTCH: f64 = 3.0;
/// Magnification that makes one zoom step (Control and a wheel notch).
const MAGNIFY_PER_STEP: f64 = 0.1;
/// The modifier bit of Caps Lock in the viewer's messages.
const CAPS_LOCK_BIT: i64 = 16;
/// Rest between the click and the paste shortcut of [`PlatformInputSession::click_and_paste`],
/// for the window manager to give the clicked window the keyboard.
const PASTE_SETTLE: Duration = Duration::from_millis(150);

/// A window's place in the desktop's global coordinates, top-left origin: pixels on X11,
/// logical points on Wayland (see [`frames_in_points`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowFrame {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// The one window a session's input is aimed at while the session shares a window.
pub trait WindowTarget: Send {
    /// The window's frame in global coordinates (on X11 the client window's area in root window
    /// pixels, on Wayland the compositor's layout points); `fresh` reads it again instead of using a recent reading. `None` when the
    /// window is gone.
    fn frame(&mut self, fresh: bool) -> Option<WindowFrame>;
    /// Makes sure the window receives the next press or key, bringing it forward when it is
    /// not; false when it cannot be brought forward.
    fn bring_forward(&mut self) -> bool;
    /// Whether the lock screen or screen saver covers the window. Input then goes to the whole
    /// output, where the lock screen is: the window cannot come forward, and the password must
    /// not wait for it.
    fn covered(&self) -> bool {
        false
    }
    /// The number of a window the desktop streams on its own (a window picked in the portal's
    /// dialog): positions go to its stream, in the pixels of its frame (`0, 0, width,
    /// height`), wherever the window is, instead of onto an output.
    fn own_stream(&self) -> Option<u32> {
        None
    }
}

/// The output index of a spot on a window's own stream ([`WindowTarget::own_stream`]).
const OWN_STREAM: usize = usize::MAX;

/// One viewer's input on one display or window. Coordinates are normalized within the
/// captured output or window.
pub struct PlatformInputSession {
    session_id: String,
    display: u32,
    window: Option<Box<dyn WindowTarget>>,
    /// The window's frame is in logical points rather than pixels.
    frame_in_points: bool,
    outputs: Vec<Output>,
    outputs_read: Option<Instant>,
    /// Tests fix the output list instead of reading the desktop's.
    #[cfg(test)]
    outputs_fixed: bool,
    injector: Option<SharedInjector>,
    problem: Option<String>,
    /// `problem` says that the system withholds input (Windows), and clears when it no longer
    /// does.
    withheld: bool,
    keys_pressed: Vec<u32>,
    pressed_buttons: Vec<Button>,
    newest_seq: u32,
    seq_known: bool,
    pointer_spot: Option<(usize, f64, f64)>,
    last_press: Option<(Button, Instant, f64, f64)>,
    line_rest: (f64, f64),
    pinch: Option<f64>,
    /// A smooth scroll went out and has not been ended.
    scrolling: bool,
    /// The Caps Lock state the viewer reported with its last key press.
    caps_seen: Option<bool>,
}

impl PlatformInputSession {
    /// A session on an output, by [`Output::id`]; 0 or an unknown id means the primary output.
    pub fn new(display: u32) -> Self {
        Self {
            session_id: new_session_id(),
            display,
            window: None,
            frame_in_points: false,
            outputs: Vec::new(),
            outputs_read: None,
            #[cfg(test)]
            outputs_fixed: false,
            injector: None,
            problem: None,
            withheld: false,
            keys_pressed: Vec::new(),
            pressed_buttons: Vec::new(),
            newest_seq: 0,
            seq_known: false,
            pointer_spot: None,
            last_press: None,
            line_rest: (0.0, 0.0),
            pinch: None,
            scrolling: false,
            caps_seen: None,
        }
    }

    /// Identifier of this session.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The output this session drives.
    pub fn display(&self) -> u32 {
        self.display
    }

    /// Why input cannot be injected, when it cannot.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Re-reads the output layout (after a screen change).
    pub fn reload_rect(&mut self) {
        self.outputs_read = None;
    }

    /// Switches to another output, releasing anything held first.
    pub fn set_display(&mut self, display: u32) {
        if display == self.display {
            return;
        }
        self.release_held();
        self.display = display;
        self.pointer_spot = None;
        self.outputs_read = None;
    }

    /// Aims input at one window (positions within its frame, presses only once it is in front)
    /// or, with `None`, back at the display; releases anything held first.
    pub fn set_window(&mut self, window: Option<Box<dyn WindowTarget>>) {
        self.release_held();
        if window.is_some() {
            self.frame_in_points = frames_in_points();
        }
        self.window = window;
        self.pointer_spot = None;
    }

    /// Aims input at the window that took the shared window's place (a tab), keeping held keys
    /// and buttons: a shortcut that switched tabs may still be held.
    pub fn follow_window(&mut self, window: Box<dyn WindowTarget>) {
        self.frame_in_points = frames_in_points();
        self.window = Some(window);
    }

    /// Releases every key and button this session holds.
    pub fn release_held(&mut self) {
        self.pinch = None;
        if self.keys_pressed.is_empty() && self.pressed_buttons.is_empty() {
            return;
        }
        let keys = std::mem::take(&mut self.keys_pressed);
        let buttons = std::mem::take(&mut self.pressed_buttons);
        self.with_injector(|inj| {
            for &button in buttons.iter().rev() {
                inj.button(button, false)?;
            }
            for &key in keys.iter().rev() {
                inj.key(key, false)?;
            }
            Ok(())
        });
    }

    /// Handles one data-channel message.
    pub fn handle(&mut self, data: &[u8]) {
        self.apply_locally(data);
    }

    /// Decodes and injects one message.
    pub fn apply_locally(&mut self, data: &[u8]) {
        #[cfg(target_os = "windows")]
        if crate::windows::is_secure_attention(data) {
            // Reported like withheld input: the next event that goes through clears it.
            self.problem = Some(crate::windows::SECURE_ATTENTION_UNSUPPORTED.to_string());
            self.withheld = true;
            return;
        }
        if let Some(event) = decode_input(data) {
            self.handle_event(event);
        }
    }

    /// Injects one decoded message.
    pub fn handle_event(&mut self, event: InputEvent) {
        let wheel = matches!(
            event,
            InputEvent::Binary(PackedInput::Wheel { .. })
                | InputEvent::Json(JsonInputMessage::Wheel { .. })
        );
        if !wheel {
            self.end_scroll();
        }
        match event {
            InputEvent::Binary(frame) => self.apply_packed(frame),
            InputEvent::Json(message) => self.handle_json(message),
        }
    }

    fn with_injector(
        &mut self,
        work: impl FnOnce(&mut dyn super::backend::Injector) -> Result<(), String>,
    ) {
        if self.injector.is_none() {
            match backend::shared() {
                Ok(injector) => {
                    self.injector = Some(injector);
                    self.problem = None;
                }
                Err(why) => {
                    self.problem = Some(why);
                    return;
                }
            }
        }
        let Some(injector) = self.injector.clone() else {
            return;
        };
        let (result, withheld) = {
            let mut guard = lock(&injector);
            let result = work(guard.as_mut());
            (result, guard.take_blocked())
        };
        match withheld {
            Some(why) => {
                self.problem = Some(why);
                self.withheld = true;
            }
            None if self.withheld => {
                self.problem = None;
                self.withheld = false;
            }
            None => {}
        }
        if let Err(why) = result {
            // The display connection is gone; the next event reconnects.
            backend::discard(&injector);
            self.injector = None;
            self.problem = Some(why);
            self.withheld = false;
        }
    }

    fn refresh_outputs(&mut self) {
        #[cfg(test)]
        if self.outputs_fixed {
            return;
        }
        let fresh = self
            .outputs_read
            .is_some_and(|at| at.elapsed() < OUTPUTS_LIFETIME);
        if fresh && !self.outputs.is_empty() {
            return;
        }
        if let Ok(list) = polter_desktop::outputs() {
            self.outputs = list;
        }
        self.outputs_read = Some(Instant::now());
    }

    fn output_index(&mut self) -> Option<usize> {
        self.refresh_outputs();
        self.outputs
            .iter()
            .position(|o| o.id == self.display)
            .or_else(|| self.outputs.iter().position(|o| o.primary))
            .or(if self.outputs.is_empty() {
                None
            } else {
                Some(0)
            })
    }

    /// Output and logical point inside it for a normalized position: within the shared
    /// window's frame (read again when `fresh`), else within the session's output.
    fn point(&mut self, x: f64, y: f64, fresh: bool) -> Option<(usize, f64, f64)> {
        if let Some(window) = self.window_in_reach() {
            let frame = window.frame(fresh)?;
            if window.own_stream().is_some() {
                return stream_spot(frame, x, y);
            }
            self.refresh_outputs();
            return window_spot(&self.outputs, frame, x, y, self.frame_in_points);
        }
        let index = self.output_index()?;
        let output = &self.outputs[index];
        if output.width == 0 || output.height == 0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let px = x.clamp(0.0, 1.0) * (f64::from(output.width) - 1.0).max(0.0);
        let py = y.clamp(0.0, 1.0) * (f64::from(output.height) - 1.0).max(0.0);
        Some((index, px, py))
    }

    /// Whether a press or key may go out: always on a display; on a window once it is in front.
    fn may_press(&mut self) -> bool {
        self.window_in_reach()
            .is_none_or(|window| window.bring_forward())
    }

    /// The shared window input is aimed at, unless the lock screen covers it (input then goes
    /// to the output, as with no window).
    fn window_in_reach(&mut self) -> Option<&mut Box<dyn WindowTarget>> {
        match self.window.as_mut() {
            Some(window) if !window.covered() => Some(window),
            _ => None,
        }
    }

    fn move_to(&mut self, spot: (usize, f64, f64)) {
        self.pointer_spot = Some(spot);
        let (index, x, y) = spot;
        if index == OWN_STREAM {
            if let Some(id) = self.window.as_ref().and_then(|w| w.own_stream()) {
                self.with_injector(|inj| inj.move_in_window(id, x, y));
            }
            return;
        }
        let Some(output) = self.outputs.get(index).cloned() else {
            return;
        };
        let all = self.outputs.clone();
        self.with_injector(|inj| inj.move_pointer(&output, &all, x, y));
    }

    /// Accepts a pointer sequence number; `false` when a move is stale.
    fn accept_seq(&mut self, seq: u32, is_move: bool) -> bool {
        if seq == 0 {
            return true;
        }
        let delta = seq_delta(seq, self.newest_seq);
        if is_move && self.seq_known && delta <= 0 {
            return false;
        }
        if !self.seq_known || delta > 0 {
            self.newest_seq = seq;
            self.seq_known = true;
        }
        true
    }

    /// Presses or releases a button at `spot`; a release without a spot (the shared window is
    /// gone) goes out where the pointer is.
    fn press(
        &mut self,
        button: Button,
        down: bool,
        spot: Option<(usize, f64, f64)>,
        modifiers: i64,
    ) {
        if let Some(spot) = spot {
            self.press_at(button, down, spot);
        }
        if down {
            if !self.pressed_buttons.contains(&button) {
                self.pressed_buttons.push(button);
            }
        } else {
            self.pressed_buttons.retain(|&b| b != button);
        }
        let borrowed = if down {
            self.borrow_modifiers(modifiers)
        } else {
            Vec::new()
        };
        self.with_injector(|inj| inj.button(button, down));
        self.return_modifiers(borrowed);
    }

    /// Moves the pointer to where a press or release lands, keeping multi-clicks and taps on
    /// one spot.
    fn press_at(&mut self, button: Button, down: bool, mut spot: (usize, f64, f64)) {
        if down {
            let now = Instant::now();
            if let Some((last, at, x, y)) = self.last_press {
                let near = (spot.1 - x).hypot(spot.2 - y) < MULTI_CLICK_DISTANCE;
                if last == button && now.duration_since(at) < MULTI_CLICK_INTERVAL && near {
                    spot.1 = x;
                    spot.2 = y;
                }
            }
            self.last_press = Some((button, now, spot.1, spot.2));
        } else if let Some((_, _, x, y)) = self.last_press {
            // A release right where the press was keeps a tap from turning into a drag.
            if (spot.1 - x).hypot(spot.2 - y) < MULTI_CLICK_DISTANCE {
                spot.1 = x;
                spot.2 = y;
            }
        }
        if self.pointer_spot != Some(spot) {
            self.move_to(spot);
        }
    }

    /// Presses the modifiers the viewer reports but this session does not hold, so a click or
    /// key carries them; [`Self::return_modifiers`] releases them again.
    fn borrow_modifiers(&mut self, modifiers: i64) -> Vec<u32> {
        let mut held_bits = 0u8;
        for &key in &self.keys_pressed {
            held_bits |= keys::modifier_bit(key).unwrap_or(0);
        }
        let mut borrowed = Vec::new();
        for bit in [1u8, 2, 4, 8] {
            if modifiers & i64::from(bit) != 0 && held_bits & bit == 0 {
                if let Some(key) = keys::key_for_modifier_bit(bit) {
                    borrowed.push(key);
                }
            }
        }
        if !borrowed.is_empty() {
            let list = borrowed.clone();
            self.with_injector(|inj| list.iter().try_for_each(|&k| inj.key(k, true)));
        }
        borrowed
    }

    fn return_modifiers(&mut self, borrowed: Vec<u32>) {
        if borrowed.is_empty() {
            return;
        }
        self.with_injector(|inj| borrowed.iter().rev().try_for_each(|&k| inj.key(k, false)));
    }

    fn scroll(&mut self, scroll: Scroll, modifiers: i64) {
        let borrowed = self.borrow_modifiers(modifiers);
        self.with_injector(|inj| inj.scroll(scroll));
        self.return_modifiers(borrowed);
        self.scrolling = matches!(scroll, Scroll::Smooth { .. });
    }

    /// Ends a smooth scroll: something other than the wheel came in. The injector also ends one
    /// that went quiet.
    fn end_scroll(&mut self) {
        if std::mem::take(&mut self.scrolling) {
            self.with_injector(|inj| inj.scroll_stop());
        }
    }

    /// Clicks the left button at normalized `(x, y)` and presses the paste shortcut there:
    /// Control+V, or Control+Shift+V for a terminal (whose Control+V reaches the program
    /// inside). `false` when the point is off every output or input cannot be injected.
    pub fn click_and_paste(&mut self, x: f64, y: f64, terminal: bool) -> bool {
        self.end_scroll();
        let Some(spot) = self.point(x, y, true) else {
            return false;
        };
        self.move_to(spot);
        self.with_injector(|inj| {
            inj.button(Button::Left, true)?;
            inj.button(Button::Left, false)
        });
        if self.problem.is_some() {
            return false;
        }
        std::thread::sleep(PASTE_SETTLE);
        let Some(v) = evdev_code("KeyV") else {
            return false;
        };
        let chord: &[u32] = if terminal {
            &[keys::KEY_LEFTCTRL, keys::KEY_LEFTSHIFT, v]
        } else {
            &[keys::KEY_LEFTCTRL, v]
        };
        self.with_injector(|inj| {
            chord.iter().try_for_each(|&k| inj.key(k, true))?;
            chord.iter().rev().try_for_each(|&k| inj.key(k, false))
        });
        self.problem.is_none()
    }

    /// Brings Caps Lock to the state the viewer reports with a key press, when that state
    /// changed since its last press (or is the first one heard). A press of Caps Lock itself
    /// toggles it as usual, so a viewer that cannot tell the state (a phone's key strip) does
    /// not undo it.
    fn follow_caps_lock(&mut self, modifiers: i64) {
        let on = modifiers & CAPS_LOCK_BIT != 0;
        if self.caps_seen == Some(on) {
            return;
        }
        self.caps_seen = Some(on);
        self.with_injector(|inj| inj.set_caps_lock(on));
    }

    /// Whole notches for line deltas, keeping the remainder for the next message.
    fn line_steps(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        let step = |rest: &mut f64, delta: f64| {
            if delta.signum() != rest.signum() && *rest != 0.0 {
                *rest = 0.0;
            }
            *rest += delta / LINES_PER_NOTCH;
            let whole = rest.trunc();
            *rest -= whole;
            whole.clamp(-1000.0, 1000.0) as i32
        };
        let mut rest = self.line_rest;
        let steps = (step(&mut rest.0, dx), step(&mut rest.1, dy));
        self.line_rest = rest;
        steps
    }

    fn handle_json(&mut self, message: JsonInputMessage) {
        match message {
            JsonInputMessage::Pointer {
                x,
                y,
                action,
                seq,
                button,
                modifiers,
                ..
            } => {
                if action == PointerAction::Down && !self.may_press() {
                    return;
                }
                let spot = self.point(x, y, action != PointerAction::Move);
                if spot.is_none() && action != PointerAction::Up {
                    return;
                }
                if !self.accept_seq(seq, action == PointerAction::Move) {
                    return;
                }
                match action {
                    PointerAction::Move => {
                        if let Some(spot) = spot {
                            self.move_to(spot);
                        }
                    }
                    PointerAction::Down | PointerAction::Up => {
                        let Some(button) = button.and_then(Button::from_dom) else {
                            return;
                        };
                        self.press(button, action == PointerAction::Down, spot, modifiers);
                    }
                    PointerAction::Other => {}
                }
            }
            JsonInputMessage::Magnify {
                x,
                y,
                amount,
                phase,
            } => {
                let Some(spot) = self.point(x, y, false) else {
                    return;
                };
                match phase {
                    MagnifyPhase::Begin => self.pinch = Some(0.0),
                    MagnifyPhase::Change => {
                        let Some(rest) = self.pinch else {
                            return;
                        };
                        let total = rest + amount;
                        let steps = (total / MAGNIFY_PER_STEP).trunc();
                        self.pinch = Some(total - steps * MAGNIFY_PER_STEP);
                        if steps != 0.0 {
                            if self.pointer_spot != Some(spot) {
                                self.move_to(spot);
                            }
                            // Zooming in is Control with the wheel turned away from the user.
                            let dy = (-steps).clamp(-100.0, 100.0) as i32;
                            self.scroll(Scroll::Steps { dx: 0, dy }, 2);
                        }
                    }
                    MagnifyPhase::End => self.pinch = None,
                    MagnifyPhase::Other => {}
                }
            }
            JsonInputMessage::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => {
                let Some(spot) = self.point(x, y, false) else {
                    return;
                };
                if !dx.is_finite() || !dy.is_finite() {
                    return;
                }
                if self.pointer_spot != Some(spot) {
                    self.move_to(spot);
                }
                self.scroll(Scroll::Smooth { dx, dy }, modifiers);
            }
            JsonInputMessage::Key {
                code,
                down,
                modifiers,
                ..
            } => self.emit_key(&code, down, modifiers),
            JsonInputMessage::Text { text } => {
                if !text.is_empty() && self.may_press() {
                    self.with_injector(|inj| inj.text(&text));
                }
            }
        }
    }

    fn apply_packed(&mut self, frame: PackedInput) {
        match frame {
            PackedInput::MouseMove { x, y, seq, .. } => {
                if !self.accept_seq(seq, true) {
                    return;
                }
                if let Some(spot) = self.point(normalized(x), normalized(y), false) {
                    self.move_to(spot);
                }
            }
            PackedInput::MouseButton {
                down,
                modifiers,
                button,
                x,
                y,
                seq,
            } => {
                self.accept_seq(seq, false);
                let Some(button) = Button::from_dom(i64::from(button)) else {
                    return;
                };
                if down && !self.may_press() {
                    return;
                }
                let spot = self.point(normalized(x), normalized(y), true);
                if spot.is_none() && down {
                    return;
                }
                self.press(button, down, spot, i64::from(modifiers));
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
                    let Some(spot) = self.point(normalized(x), normalized(y), false) else {
                        return;
                    };
                    if self.pointer_spot != Some(spot) {
                        self.move_to(spot);
                    }
                }
                let scroll = if pixel_units {
                    Scroll::Smooth {
                        dx: f64::from(dx),
                        dy: f64::from(dy),
                    }
                } else {
                    let (sx, sy) = self.line_steps(f64::from(dx), f64::from(dy));
                    if sx == 0 && sy == 0 {
                        return;
                    }
                    Scroll::Steps { dx: sx, dy: sy }
                };
                self.scroll(scroll, i64::from(modifiers));
            }
            PackedInput::Key {
                down,
                modifiers,
                code,
                ..
            } => self.emit_key(&code, down, i64::from(modifiers)),
        }
    }

    fn emit_key(&mut self, code: &str, down: bool, modifiers: i64) {
        let Some(key) = evdev_code(code) else {
            return;
        };
        if down && !self.may_press() {
            return;
        }
        let is_modifier = keys::modifier_bit(key).is_some();
        if down {
            if !self.keys_pressed.contains(&key) {
                self.keys_pressed.push(key);
            }
        } else {
            // A release of a key this session never pressed still goes out: it may be stuck.
            self.keys_pressed.retain(|&k| k != key);
        }
        if down && !is_modifier && key != keys::KEY_CAPSLOCK {
            self.follow_caps_lock(modifiers);
        }
        let borrowed = if down && !is_modifier {
            self.borrow_modifiers(modifiers)
        } else {
            Vec::new()
        };
        self.with_injector(|inj| inj.key(key, down));
        self.return_modifiers(borrowed);
    }
}

/// Whether shared windows' frames are in logical points: on a wlroots compositor, whose layout
/// places windows and outputs in points; X11 frames count pixels.
#[cfg(target_os = "linux")]
fn frames_in_points() -> bool {
    polter_desktop::detect() == polter_desktop::Desktop::Wlroots
}

#[cfg(not(target_os = "linux"))]
fn frames_in_points() -> bool {
    false
}

/// A normalized position within a window shown by its own stream, as a spot on that stream.
fn stream_spot(frame: WindowFrame, x: f64, y: f64) -> Option<(usize, f64, f64)> {
    let finite = [x, y, frame.width, frame.height];
    if finite.iter().any(|v| !v.is_finite()) || frame.width <= 0.0 || frame.height <= 0.0 {
        return None;
    }
    Some((
        OWN_STREAM,
        x.clamp(0.0, 1.0) * (frame.width - 1.0).max(0.0),
        y.clamp(0.0, 1.0) * (frame.height - 1.0).max(0.0),
    ))
}

/// Output and logical point inside it for a normalized position within a window's frame. The
/// frame is in the desktop's global coordinates, the space of the outputs' origins, where an
/// offset from an output's origin counts its pixels (on X11 a pixel is a logical point), or
/// its logical points when `in_points` (Wayland). A position off every output goes to the
/// nearest one, clamped to its edge.
fn window_spot(
    outputs: &[Output],
    frame: WindowFrame,
    x: f64,
    y: f64,
    in_points: bool,
) -> Option<(usize, f64, f64)> {
    let finite = [x, y, frame.x, frame.y, frame.width, frame.height];
    if finite.iter().any(|v| !v.is_finite()) || frame.width <= 0.0 || frame.height <= 0.0 {
        return None;
    }
    let gx = frame.x + x.clamp(0.0, 1.0) * (frame.width - 1.0).max(0.0);
    let gy = frame.y + y.clamp(0.0, 1.0) * (frame.height - 1.0).max(0.0);
    // How far a coordinate lies outside an output's span along one axis.
    // How far the frame's units reach across an output.
    let spans = |o: &Output| match in_points {
        true => (o.width, o.height),
        false => (o.pixel_width, o.pixel_height),
    };
    let outside = |v: f64, start: i32, pixels: u32| -> f64 {
        let start = f64::from(start);
        let end = start + f64::from(pixels) - 1.0;
        (start - v).max(v - end).max(0.0)
    };
    let index = outputs
        .iter()
        .enumerate()
        .filter(|(_, o)| o.pixel_width > 0 && o.pixel_height > 0 && o.width > 0 && o.height > 0)
        .map(|(i, o)| {
            let (w, h) = spans(o);
            let dx = outside(gx, o.x, w);
            let dy = outside(gy, o.y, h);
            (i, dx.hypot(dy))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))?
        .0;
    let output = &outputs[index];
    let (span_x, span_y) = spans(output);
    // A pixel offset from the output's origin as a logical coordinate, the inverse of what the
    // backends do with a logical point.
    let along = |v: f64, start: i32, pixels: u32, logical: u32| -> f64 {
        let last_pixel = f64::from(pixels.saturating_sub(1));
        let offset = (v - f64::from(start)).clamp(0.0, last_pixel);
        if last_pixel == 0.0 || pixels == logical {
            return offset;
        }
        offset / last_pixel * f64::from(logical.saturating_sub(1))
    };
    Some((
        index,
        along(gx, output.x, span_x, output.width),
        along(gy, output.y, span_y, output.height),
    ))
}

impl Drop for PlatformInputSession {
    fn drop(&mut self) {
        self.release_held();
    }
}

/// Fills `bytes` from the system random source; false when it failed.
#[cfg(target_os = "linux")]
fn system_random(bytes: &mut [u8; 16]) -> bool {
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, bytes))
        .is_ok()
}

/// Fills `bytes` from the system random source; false when it failed.
#[cfg(target_os = "windows")]
fn system_random(bytes: &mut [u8; 16]) -> bool {
    polter_win_system::random::fill_random(bytes)
}

fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    if !system_random(&mut bytes) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes = (nanos ^ u128::from(std::process::id())).to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use super::super::backend::Injector;

    /// What the fake injector was asked to do; moves are in desktop coordinates, as X11 has
    /// them (output origin plus the logical point).
    #[derive(Clone, Debug, PartialEq)]
    enum Call {
        Move(f64, f64),
        WindowMove(u32, f64, f64),
        Button(Button, bool),
        Scroll,
        ScrollStop,
        Caps(bool),
        Key(u32, bool),
        Text(String),
    }

    type Log = Arc<Mutex<Vec<Call>>>;

    /// Logs what it is asked; Caps Lock changes are logged only when they change its state,
    /// which starts off.
    struct FakeInjector(Log, bool);

    impl Injector for FakeInjector {
        fn move_pointer(
            &mut self,
            output: &Output,
            _all: &[Output],
            x: f64,
            y: f64,
        ) -> Result<(), String> {
            let call = Call::Move(f64::from(output.x) + x, f64::from(output.y) + y);
            self.0.lock().unwrap().push(call);
            Ok(())
        }
        fn move_in_window(&mut self, window: u32, x: f64, y: f64) -> Result<(), String> {
            self.0.lock().unwrap().push(Call::WindowMove(window, x, y));
            Ok(())
        }
        fn button(&mut self, button: Button, down: bool) -> Result<(), String> {
            self.0.lock().unwrap().push(Call::Button(button, down));
            Ok(())
        }
        fn scroll(&mut self, _scroll: Scroll) -> Result<(), String> {
            self.0.lock().unwrap().push(Call::Scroll);
            Ok(())
        }
        fn scroll_stop(&mut self) -> Result<(), String> {
            self.0.lock().unwrap().push(Call::ScrollStop);
            Ok(())
        }
        fn set_caps_lock(&mut self, on: bool) -> Result<(), String> {
            if self.1 != on {
                self.1 = on;
                self.0.lock().unwrap().push(Call::Caps(on));
            }
            Ok(())
        }
        fn key(&mut self, evdev: u32, down: bool) -> Result<(), String> {
            self.0.lock().unwrap().push(Call::Key(evdev, down));
            Ok(())
        }
        fn text(&mut self, text: &str) -> Result<(), String> {
            self.0.lock().unwrap().push(Call::Text(text.into()));
            Ok(())
        }
        fn release_all(&mut self) -> Result<(), String> {
            Ok(())
        }
    }

    fn output(id: u32, x: i32, y: i32, width: u32, height: u32, scale: u32) -> Output {
        Output {
            id,
            name: format!("OUT-{id}"),
            x,
            y,
            width,
            height,
            pixel_width: width * scale,
            pixel_height: height * scale,
            refresh_mhz: 60_000,
            primary: id == 1,
        }
    }

    /// Two outputs side by side: 1920 x 1080 at the origin and 2560 x 1440 to its right.
    fn session() -> (PlatformInputSession, Log) {
        let log: Log = Arc::default();
        let mut s = PlatformInputSession::new(1);
        s.outputs = vec![
            output(1, 0, 0, 1920, 1080, 1),
            output(2, 1920, 0, 2560, 1440, 1),
        ];
        s.outputs_fixed = true;
        let injector: Box<dyn Injector> = Box::new(FakeInjector(log.clone(), false));
        s.injector = Some(Arc::new(Mutex::new(injector)));
        (s, log)
    }

    fn take(log: &Log) -> Vec<Call> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    /// A shared window whose frame and focus a test controls; records how it was asked.
    #[derive(Clone, Default)]
    struct FakeWindow {
        state: Arc<Mutex<FakeWindowState>>,
    }

    #[derive(Default)]
    struct FakeWindowState {
        frame: Option<WindowFrame>,
        cached: Option<WindowFrame>,
        can_focus: bool,
        covered: bool,
        own_stream: Option<u32>,
        fresh_reads: usize,
        focus_asks: usize,
    }

    impl WindowTarget for FakeWindow {
        fn frame(&mut self, fresh: bool) -> Option<WindowFrame> {
            let mut state = self.state.lock().unwrap();
            if fresh || state.cached.is_none() {
                state.fresh_reads += 1;
                state.cached = state.frame;
            }
            state.cached
        }

        fn bring_forward(&mut self) -> bool {
            let mut state = self.state.lock().unwrap();
            state.focus_asks += 1;
            state.can_focus
        }

        fn covered(&self) -> bool {
            self.state.lock().unwrap().covered
        }

        fn own_stream(&self) -> Option<u32> {
            self.state.lock().unwrap().own_stream
        }
    }

    impl FakeWindow {
        fn at(frame: WindowFrame, can_focus: bool) -> Self {
            let window = Self::default();
            {
                let mut state = window.state.lock().unwrap();
                state.frame = Some(frame);
                state.can_focus = can_focus;
            }
            window
        }
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> WindowFrame {
        WindowFrame {
            x,
            y,
            width,
            height,
        }
    }

    fn mouse_move(x: u16, y: u16, seq: u32) -> InputEvent {
        InputEvent::Binary(PackedInput::MouseMove {
            modifiers: 0,
            x,
            y,
            seq,
        })
    }

    fn mouse_button(down: bool, x: u16, y: u16, seq: u32) -> InputEvent {
        InputEvent::Binary(PackedInput::MouseButton {
            down,
            modifiers: 0,
            button: 0,
            x,
            y,
            seq,
        })
    }

    fn key(down: bool, code: &str) -> InputEvent {
        key_with(down, code, 0)
    }

    fn key_with(down: bool, code: &str, modifiers: u8) -> InputEvent {
        InputEvent::Binary(PackedInput::Key {
            down,
            modifiers,
            auto_repeat: false,
            code: code.into(),
        })
    }

    fn wheel(pixel_units: bool, dy: f32) -> InputEvent {
        InputEvent::Binary(PackedInput::Wheel {
            modifiers: 0,
            pixel_units,
            has_position: false,
            x: 0,
            y: 0,
            dx: 0.0,
            dy,
        })
    }

    fn json(text: &str) -> InputEvent {
        InputEvent::Json(crate::message::decode_json_input(text.as_bytes()).unwrap())
    }

    #[test]
    fn a_window_with_its_own_stream_takes_positions_in_its_pixels() {
        let (mut s, log) = session();
        let window = FakeWindow::at(rect(0.0, 0.0, 801.0, 501.0), true);
        window.state.lock().unwrap().own_stream = Some(7);
        s.set_window(Some(Box::new(window.clone())));
        s.handle_event(mouse_move(0xFFFF, 0xFFFF, 1));
        assert_eq!(take(&log), vec![Call::WindowMove(7, 800.0, 500.0)]);
        s.handle_event(mouse_button(true, 0, 0, 2));
        assert_eq!(
            take(&log),
            vec![
                Call::WindowMove(7, 0.0, 0.0),
                Call::Button(Button::Left, true)
            ]
        );
    }

    #[test]
    fn window_input_maps_into_the_window_and_presses_use_a_fresh_frame() {
        let (mut s, log) = session();
        // On the second output.
        let window = FakeWindow::at(rect(2000.0, 100.0, 401.0, 301.0), true);
        s.set_window(Some(Box::new(window.clone())));
        s.handle_event(mouse_move(0xFFFF, 0xFFFF, 1));
        assert_eq!(take(&log), vec![Call::Move(2400.0, 400.0)]);

        // The window moved to the first output: moves may use the recent frame, a press reads
        // it again.
        window.state.lock().unwrap().frame = Some(rect(100.0, 200.0, 401.0, 301.0));
        s.handle_event(mouse_move(0, 0, 2));
        assert_eq!(take(&log), vec![Call::Move(2000.0, 100.0)]);
        s.handle_event(mouse_button(true, 0, 0, 3));
        assert_eq!(
            take(&log),
            vec![Call::Move(100.0, 200.0), Call::Button(Button::Left, true)]
        );
        // JSON positions map the same way.
        s.handle_event(json(
            r#"{"type":"pointer","action":"move","x":0.5,"y":0.5}"#,
        ));
        assert_eq!(take(&log), vec![Call::Move(300.0, 350.0)]);
        let state = window.state.lock().unwrap();
        assert_eq!(state.fresh_reads, 2);
        assert_eq!(state.focus_asks, 1);
    }

    #[test]
    fn presses_keys_and_text_are_dropped_when_the_window_cannot_come_forward() {
        let (mut s, log) = session();
        let window = FakeWindow::at(rect(0.0, 0.0, 101.0, 101.0), false);
        s.set_window(Some(Box::new(window.clone())));
        s.handle_event(mouse_button(true, 0x8000, 0x8000, 1));
        s.handle_event(key(true, "KeyA"));
        s.handle_event(json(
            r#"{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":0}"#,
        ));
        s.handle_event(json(r#"{"type":"text","text":"x"}"#));
        assert!(take(&log).is_empty());
        assert_eq!(window.state.lock().unwrap().focus_asks, 4);
        assert!(s.keys_pressed.is_empty() && s.pressed_buttons.is_empty());

        // Releases always go out, moves and wheel do not need focus.
        s.handle_event(mouse_button(false, 0xFFFF, 0xFFFF, 2));
        s.handle_event(key(false, "KeyA"));
        s.handle_event(mouse_move(0, 0, 3));
        s.handle_event(InputEvent::Binary(PackedInput::Wheel {
            modifiers: 0,
            pixel_units: true,
            has_position: true,
            x: 0xFFFF,
            y: 0xFFFF,
            dx: 0.0,
            dy: 3.0,
        }));
        let a = evdev_code("KeyA").unwrap();
        assert_eq!(
            take(&log),
            vec![
                Call::Move(100.0, 100.0),
                Call::Button(Button::Left, false),
                Call::Key(a, false),
                Call::Move(0.0, 0.0),
                Call::Move(100.0, 100.0),
                Call::Scroll,
            ]
        );
        assert_eq!(window.state.lock().unwrap().focus_asks, 4);
    }

    #[test]
    fn under_the_lock_screen_input_goes_to_the_output_without_asking_the_window() {
        let (mut s, log) = session();
        // A window that cannot come forward: the lock screen has the keyboard.
        let window = FakeWindow::at(rect(2000.0, 100.0, 401.0, 301.0), false);
        window.state.lock().unwrap().covered = true;
        s.set_window(Some(Box::new(window.clone())));
        let p = evdev_code("KeyP").unwrap();
        s.handle_event(mouse_button(true, 0xFFFF, 0, 1));
        s.handle_event(mouse_button(false, 0xFFFF, 0, 2));
        s.handle_event(key(true, "KeyP"));
        s.handle_event(key(false, "KeyP"));
        s.handle_event(json(r#"{"type":"text","text":"ass"}"#));
        assert_eq!(
            take(&log),
            vec![
                Call::Move(1919.0, 0.0),
                Call::Button(Button::Left, true),
                Call::Button(Button::Left, false),
                Call::Key(p, true),
                Call::Key(p, false),
                Call::Text("ass".into()),
            ]
        );
        let state = window.state.lock().unwrap();
        assert_eq!((state.focus_asks, state.fresh_reads), (0, 0));
        drop(state);

        // Unlocked: back on the window, which must come forward again.
        window.state.lock().unwrap().covered = false;
        s.handle_event(mouse_move(0xFFFF, 0xFFFF, 3));
        s.handle_event(key(true, "KeyP"));
        assert_eq!(take(&log), vec![Call::Move(2400.0, 400.0)]);
        assert_eq!(window.state.lock().unwrap().focus_asks, 1);
    }

    #[test]
    fn a_release_still_goes_out_when_the_window_is_gone() {
        let (mut s, log) = session();
        let window = FakeWindow::at(rect(10.0, 20.0, 101.0, 101.0), true);
        s.set_window(Some(Box::new(window.clone())));
        s.handle_event(mouse_button(true, 0, 0, 1));
        window.state.lock().unwrap().frame = None;
        // Gone: the release goes out where the pointer is.
        s.handle_event(mouse_button(false, 0xFFFF, 0xFFFF, 2));
        assert_eq!(
            take(&log),
            vec![
                Call::Move(10.0, 20.0),
                Call::Button(Button::Left, true),
                Call::Button(Button::Left, false),
            ]
        );
        assert!(s.pressed_buttons.is_empty());
        s.handle_event(json(
            r#"{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":0}"#,
        ));
        s.handle_event(json(
            r#"{"type":"pointer","action":"up","x":0.5,"y":0.5,"button":0}"#,
        ));
        assert_eq!(take(&log), vec![Call::Button(Button::Left, false)]);
    }

    #[test]
    fn following_a_tab_keeps_what_is_held_and_set_window_releases_it() {
        let (mut s, log) = session();
        let old_tab = FakeWindow::at(rect(0.0, 39.0, 421.0, 880.0), true);
        s.set_window(Some(Box::new(old_tab)));
        // Control held, then Tab switches the tab; the next tab takes the input.
        let control = evdev_code("ControlLeft").unwrap();
        let t = evdev_code("KeyT").unwrap();
        s.handle_event(key(true, "ControlLeft"));
        let new_tab = FakeWindow::at(rect(0.0, 39.0, 421.0, 880.0), true);
        take(&log);
        s.follow_window(Box::new(new_tab.clone()));
        assert!(take(&log).is_empty(), "nothing is released by following");
        s.handle_event(key(true, "KeyT"));
        s.handle_event(key(false, "KeyT"));
        assert_eq!(take(&log), vec![Call::Key(t, true), Call::Key(t, false)]);
        assert_eq!(new_tab.state.lock().unwrap().focus_asks, 1);

        // Aiming at another window, or back at the display, lets go of what is held.
        s.set_window(None);
        assert_eq!(take(&log), vec![Call::Key(control, false)]);
        s.handle_event(mouse_move(0xFFFF, 0, 4));
        assert_eq!(take(&log), vec![Call::Move(1919.0, 0.0)]);
    }

    #[test]
    fn window_positions_land_on_the_output_under_them() {
        let outputs = [
            output(1, 0, 0, 1920, 1080, 1),
            output(2, 1920, 0, 2560, 1440, 1),
            // 3840 x 2160 pixels at 200 %, below the first output (Windows places outputs
            // in pixels and sizes them in logical points).
            output(3, 0, 1440, 1920, 1080, 2),
        ];
        let frame = rect(1800.0, 50.0, 241.0, 101.0);
        assert_eq!(
            window_spot(&outputs, frame, 0.0, 0.0, false),
            Some((0, 1800.0, 50.0))
        );
        assert_eq!(
            window_spot(&outputs, frame, 1.0, 1.0, false),
            Some((1, 120.0, 150.0))
        );
        // Off every output: the nearest one, clamped to its edge.
        assert_eq!(
            window_spot(&outputs, rect(-300.0, -40.0, 101.0, 101.0), 0.0, 0.0, false),
            Some((0, 0.0, 0.0))
        );
        assert_eq!(
            window_spot(
                &outputs,
                rect(4000.0, 1300.0, 1001.0, 101.0),
                1.0,
                1.0,
                false
            ),
            Some((1, 2559.0, 1400.0))
        );
        // Pixels of a scaled output become logical points.
        let (index, x, y) =
            window_spot(&outputs, rect(0.0, 1440.0, 3840.0, 2160.0), 1.0, 1.0, false).unwrap();
        assert_eq!(index, 2);
        assert!((x - 1919.0).abs() < 1e-9 && (y - 1079.0).abs() < 1e-9);
        // Nothing to map onto.
        assert_eq!(
            window_spot(&outputs, rect(0.0, 0.0, 0.0, 10.0), 0.5, 0.5, false),
            None
        );
        assert_eq!(window_spot(&outputs, frame, f64::NAN, 0.5, false), None);
        assert_eq!(window_spot(&[], frame, 0.5, 0.5, false), None);
    }

    #[test]
    fn wayland_window_positions_are_in_points() {
        // Sway places a 3840 x 2160 output at 200 % right of a 1920 x 1080 one: its layout
        // origin and a window's frame are in points.
        let outputs = [
            output(1, 0, 0, 1920, 1080, 1),
            output(2, 1920, 0, 1920, 1080, 2),
        ];
        let frame = rect(2020.0, 100.0, 401.0, 301.0);
        assert_eq!(
            window_spot(&outputs, frame, 0.0, 0.0, true),
            Some((1, 100.0, 100.0))
        );
        assert_eq!(
            window_spot(&outputs, frame, 1.0, 1.0, true),
            Some((1, 500.0, 400.0))
        );
        // Past the right edge of the scaled output: clamped to its last point.
        assert_eq!(
            window_spot(&outputs, rect(3800.0, 0.0, 201.0, 11.0), 1.0, 0.0, true),
            Some((1, 1919.0, 0.0))
        );
        // Read as pixels, the same frame would land at about half the distance.
        let (_, x, _) = window_spot(&outputs, frame, 0.0, 0.0, false).unwrap();
        assert!((x - 50.0).abs() < 0.1, "{x}");
    }

    #[test]
    fn a_smooth_scroll_ends_when_other_input_comes() {
        let (mut s, log) = session();
        s.handle_event(wheel(true, 4.0));
        s.handle_event(json(r#"{"type":"wheel","x":0.5,"y":0.5,"dx":0,"dy":2}"#));
        s.handle_event(mouse_move(0, 0, 1));
        s.handle_event(mouse_move(0xFFFF, 0, 2));
        assert_eq!(
            take(&log),
            vec![
                Call::Scroll,
                Call::Move(959.5, 539.5),
                Call::Scroll,
                Call::ScrollStop,
                Call::Move(0.0, 0.0),
                Call::Move(1919.0, 0.0),
            ]
        );
        // Wheel notches need no end, and a notch after smooth scrolling is not an end either
        // (the injector starts a new scroll for it).
        s.handle_event(wheel(false, 3.0));
        s.handle_event(key(true, "KeyA"));
        s.handle_event(wheel(true, 1.0));
        s.handle_event(wheel(false, 3.0));
        s.handle_event(key(false, "KeyA"));
        let a = evdev_code("KeyA").unwrap();
        assert_eq!(
            take(&log),
            vec![
                Call::Scroll,
                Call::Key(a, true),
                Call::Scroll,
                Call::Scroll,
                Call::Key(a, false),
            ]
        );
        // A paste ends a scroll too.
        s.handle_event(wheel(true, 1.0));
        take(&log);
        assert!(s.click_and_paste(0.0, 0.0, false));
        assert_eq!(take(&log)[0], Call::ScrollStop);
    }

    #[test]
    fn caps_lock_follows_the_viewer_when_its_state_changes() {
        let (mut s, log) = session();
        let a = evdev_code("KeyA").unwrap();
        let caps = evdev_code("CapsLock").unwrap();
        s.handle_event(key_with(true, "KeyA", 16));
        s.handle_event(key_with(false, "KeyA", 16));
        s.handle_event(key_with(true, "KeyA", 16));
        assert_eq!(
            take(&log),
            vec![
                Call::Caps(true),
                Call::Key(a, true),
                Call::Key(a, false),
                Call::Key(a, true),
            ]
        );
        s.handle_event(key_with(false, "KeyA", 0));
        s.handle_event(key_with(true, "KeyA", 0));
        assert_eq!(
            take(&log),
            vec![Call::Key(a, false), Call::Caps(false), Call::Key(a, true)]
        );

        // A viewer that always reports Caps Lock off (a phone's key strip): its own Caps Lock
        // press toggles the computer's and later presses leave it alone.
        s.handle_event(key_with(true, "CapsLock", 0));
        s.handle_event(key_with(false, "CapsLock", 0));
        s.handle_event(key_with(true, "KeyB", 0));
        let b = evdev_code("KeyB").unwrap();
        assert_eq!(
            take(&log),
            vec![
                Call::Key(caps, true),
                Call::Key(caps, false),
                Call::Key(b, true),
            ]
        );
        // Modifiers and releases never change it.
        s.handle_event(key_with(true, "ShiftLeft", 16));
        s.handle_event(key_with(false, "KeyB", 16));
        let shift = evdev_code("ShiftLeft").unwrap();
        assert_eq!(
            take(&log),
            vec![Call::Key(shift, true), Call::Key(b, false)]
        );
    }

    #[test]
    fn click_and_paste_clicks_then_presses_the_paste_shortcut() {
        let (mut s, log) = session();
        let control = evdev_code("ControlLeft").unwrap();
        let shift = evdev_code("ShiftLeft").unwrap();
        let v = evdev_code("KeyV").unwrap();
        assert!(s.click_and_paste(0.5, 0.5, false));
        assert_eq!(
            take(&log),
            vec![
                Call::Move(959.5, 539.5),
                Call::Button(Button::Left, true),
                Call::Button(Button::Left, false),
                Call::Key(control, true),
                Call::Key(v, true),
                Call::Key(v, false),
                Call::Key(control, false),
            ]
        );
        s.set_display(2);
        assert!(s.click_and_paste(1.0, 0.0, true));
        assert_eq!(
            take(&log),
            vec![
                Call::Move(4479.0, 0.0),
                Call::Button(Button::Left, true),
                Call::Button(Button::Left, false),
                Call::Key(control, true),
                Call::Key(shift, true),
                Call::Key(v, true),
                Call::Key(v, false),
                Call::Key(shift, false),
                Call::Key(control, false),
            ]
        );
        assert!(!s.click_and_paste(f64::NAN, 0.5, false));
        assert!(take(&log).is_empty());
        assert!(s.keys_pressed.is_empty() && s.pressed_buttons.is_empty());
    }

    #[test]
    fn line_deltas_become_notches_with_remainder() {
        let mut s = PlatformInputSession::new(0);
        assert_eq!(s.line_steps(0.0, 3.0), (0, 1));
        assert_eq!(s.line_steps(0.0, 1.0), (0, 0));
        assert_eq!(s.line_steps(0.0, 2.0), (0, 1));
        assert_eq!(s.line_steps(0.0, -6.0), (0, -2));
        assert_eq!(s.line_steps(-4.5, 0.0), (-1, 0));
        // A change of direction drops the remainder.
        assert_eq!(s.line_steps(3.0, 0.0), (1, 0));
    }

    #[test]
    fn session_ids_are_unique() {
        assert_ne!(new_session_id(), new_session_id());
        assert_eq!(new_session_id().len(), 32);
    }
}
