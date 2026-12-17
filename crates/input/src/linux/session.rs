//! One viewer's input on one output, injected through the desktop's [`Injector`]. Shared by
//! Linux and Windows.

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

/// One viewer's input on one display. Coordinates are normalized within the captured output.
pub struct PlatformInputSession {
    session_id: String,
    display: u32,
    outputs: Vec<Output>,
    outputs_read: Option<Instant>,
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
}

impl PlatformInputSession {
    /// A session on an output, by [`Output::id`]; 0 or an unknown id means the primary output.
    pub fn new(display: u32) -> Self {
        Self {
            session_id: new_session_id(),
            display,
            outputs: Vec::new(),
            outputs_read: None,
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

    /// Logical point inside the output for a normalized position, clamped to the output.
    fn point(&mut self, x: f64, y: f64) -> Option<(usize, f64, f64)> {
        let index = self.output_index()?;
        let output = &self.outputs[index];
        if output.width == 0 || output.height == 0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let px = x.clamp(0.0, 1.0) * (f64::from(output.width) - 1.0).max(0.0);
        let py = y.clamp(0.0, 1.0) * (f64::from(output.height) - 1.0).max(0.0);
        Some((index, px, py))
    }

    fn move_to(&mut self, spot: (usize, f64, f64)) {
        self.pointer_spot = Some(spot);
        let (index, x, y) = spot;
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

    fn press(&mut self, button: Button, down: bool, mut spot: (usize, f64, f64), modifiers: i64) {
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
                let Some(spot) = self.point(x, y) else {
                    return;
                };
                if !self.accept_seq(seq, action == PointerAction::Move) {
                    return;
                }
                match action {
                    PointerAction::Move => self.move_to(spot),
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
                let Some(spot) = self.point(x, y) else {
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
                let Some(spot) = self.point(x, y) else {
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
                if !text.is_empty() {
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
                if let Some(spot) = self.point(normalized(x), normalized(y)) {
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
                let Some(spot) = self.point(normalized(x), normalized(y)) else {
                    return;
                };
                let Some(button) = Button::from_dom(i64::from(button)) else {
                    return;
                };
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
                    let Some(spot) = self.point(normalized(x), normalized(y)) else {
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
        let is_modifier = keys::modifier_bit(key).is_some();
        if down {
            if !self.keys_pressed.contains(&key) {
                self.keys_pressed.push(key);
            }
        } else {
            // A release of a key this session never pressed still goes out: it may be stuck.
            self.keys_pressed.retain(|&k| k != key);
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
