//! Wayland injection through the wlr virtual pointer and the virtual keyboard protocols.
//!
//! The virtual keyboard carries its own keymap: the layout of the seat (or US when the seat has
//! none) plus spare keycodes that carry the characters of typed text. The keymap is sent again
//! whenever text needs a character it does not carry; key events after it are read with the new
//! keymap because both travel in order on the same connection.

use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use polter_desktop::Output;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use super::backend::{Button, FingerScroll, Injector, Scroll};
use super::keys::{self, KEY_BACKSPACE, KEY_CAPSLOCK, KEY_ENTER, KEY_NUMLOCK, KEY_TAB};
use super::slots::{Lend, SlotTable};

/// How long a lent keycode rests before it carries another character. Wayland clients get
/// the new keymap in order with the key events, so they need no rest; X clients behind
/// Xwayland translate keycodes when they read them, so a short one covers a busy X client.
const QUARANTINE: Duration = Duration::from_millis(250);
/// How long clients get to take a keyboard when ours is the seat's first.
const KEYBOARD_SETTLE: Duration = Duration::from_millis(300);

/// Axis units of one wheel notch, as libinput reports a notch.
const UNITS_PER_NOTCH: f64 = 15.0;
/// Pixels of smooth scrolling that make one notch (three lines of 16 pixels).
const PIXELS_PER_NOTCH: f64 = 48.0;
/// Subdivisions of a logical pixel in absolute motion.
const MOTION_SCALE: f64 = 16.0;
/// `WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1`.
const KEYMAP_FORMAT_XKB_V1: u32 = 1;

const MOD_SHIFT: u32 = 1;
const MOD_LOCK: u32 = 2;
const MOD_CONTROL: u32 = 4;
const MOD_MOD1: u32 = 8;
const MOD_MOD2: u32 = 16;
const MOD_MOD4: u32 = 64;
const MOD_MOD5: u32 = 128;

fn err(e: impl std::fmt::Display) -> String {
    format!("Wayland input: {e}")
}

/// The keymap components the virtual keyboard builds on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Base {
    pub keycodes: String,
    pub types: String,
    pub compat: String,
    pub symbols: String,
}

impl Default for Base {
    fn default() -> Self {
        Self {
            keycodes: "evdev+aliases(qwerty)".into(),
            types: "complete".into(),
            compat: "complete".into(),
            symbols: "pc+us+inet(evdev)".into(),
        }
    }
}

fn section_name(keymap: &str, section: &str) -> Option<String> {
    let at = keymap.find(section)? + section.len();
    let rest = keymap[at..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let name = &rest[..rest.find('"')?];
    let plain = !name.is_empty()
        && !name.starts_with('(')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+()_-:.,/".contains(c));
    plain.then(|| name.to_string())
}

/// The section name of the keymaps the injector uploads.
const OURS: &str = "polter";

/// The base of the last keymap this process uploaded.
static LAST_BASE: std::sync::Mutex<Option<Base>> = std::sync::Mutex::new(None);

impl Base {
    /// The components named in a keymap the compositor sent, where it names them. While another
    /// session's virtual keyboard is the seat's, the seat's keymap is one of ours, which names
    /// no files: its base is the one this process last used, or the default.
    pub(crate) fn from_keymap(keymap: &str) -> Base {
        if section_name(keymap, "xkb_keycodes").as_deref() == Some(OURS) {
            let last = LAST_BASE.lock().map(|b| b.clone()).unwrap_or_default();
            return last.unwrap_or_default();
        }
        let fallback = Base::default();
        Base {
            keycodes: section_name(keymap, "xkb_keycodes").unwrap_or(fallback.keycodes),
            types: section_name(keymap, "xkb_types").unwrap_or(fallback.types),
            compat: section_name(keymap, "xkb_compatibility").unwrap_or(fallback.compat),
            symbols: section_name(keymap, "xkb_symbols").unwrap_or(fallback.symbols),
        }
    }

    /// The modifier Right Alt sets: Mod1 on US layouts, else the third level (Mod5).
    pub(crate) fn right_alt_mask(&self) -> u32 {
        let layout = self.symbols.split('+').nth(1).unwrap_or("us");
        if layout == "us" || layout.starts_with("us:") {
            MOD_MOD1
        } else {
            MOD_MOD5
        }
    }
}

/// Keycodes (XKB numbering) text may use: those the viewer cannot press, minus the virtual
/// modifier keys of the `pc` symbols.
pub(crate) fn slot_keycodes() -> Vec<u32> {
    (9..=255u32)
        .filter(|&k| !keys::is_viewer_key(k - 8) && k != 92 && !(203..=207).contains(&k))
        .collect()
}

/// The name of a lent keycode. X key names have at most four characters: Xwayland compiles
/// the keymap with xkbcomp, which rejects a longer name and keeps the keymap it had.
fn slot_name(keycode: u32) -> String {
    format!("P{keycode:03}")
}

/// The XKB keymap text: the base layout plus the lent characters.
pub(crate) fn keymap_text(base: &Base, lent: &[(u32, char)]) -> String {
    let mut names = String::new();
    let mut symbols = String::new();
    for &(keycode, c) in lent {
        let name = slot_name(keycode);
        names.push_str(&format!("    <{name}> = {keycode};\n"));
        symbols.push_str(&format!(
            "    key <{name}> {{ type = \"ONE_LEVEL\", symbols[Group1] = [ U{:04X} ] }};\n",
            c as u32
        ));
    }
    format!(
        "xkb_keymap {{\n\
         xkb_keycodes \"{OURS}\" {{\n    include \"{}\"\n{names}}};\n\
         xkb_types \"{OURS}\" {{ include \"{}\" }};\n\
         xkb_compatibility \"{OURS}\" {{ include \"{}\" }};\n\
         xkb_symbols \"{OURS}\" {{\n    include \"{}\"\n{symbols}}};\n\
         }};\n",
        base.keycodes, base.types, base.compat, base.symbols
    )
}

#[derive(Default)]
struct State {
    keyboard_capable: bool,
    keymap: Option<String>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            state.keyboard_capable = caps.contains(wl_seat::Capability::Keyboard);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap { format, fd, size } = event {
            if format == WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) {
                state.keymap = read_keymap(fd, size);
            }
        }
    }
}

fn read_keymap(fd: OwnedFd, size: u32) -> Option<String> {
    let mut text = Vec::new();
    std::fs::File::from(fd)
        .take(u64::from(size).min(4 << 20))
        .read_to_end(&mut text)
        .ok()?;
    while text.last() == Some(&0) {
        text.pop();
    }
    String::from_utf8(text).ok()
}

delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardV1);
delegate_noop!(State: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ignore ZwlrVirtualPointerV1);

fn now_ms(start: Instant) -> u32 {
    start.elapsed().as_millis() as u32
}

pub(crate) struct WaylandInjector {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    keyboard: ZwpVirtualKeyboardV1,
    pointer: ZwlrVirtualPointerV1,
    base: Base,
    slots: SlotTable,
    keymap_sent: Vec<(u32, char)>,
    started: Instant,
    held_keys: Vec<u32>,
    held_buttons: Vec<u32>,
    locked: u32,
    sent_modifiers: (u32, u32),
    finger: FingerScroll,
}

impl WaylandInjector {
    pub(crate) fn open() -> Result<Self, String> {
        let conn = Connection::connect_to_env().map_err(err)?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(err)?;
        let qh = queue.handle();
        let mut state = State::default();
        let seat: wl_seat::WlSeat = globals
            .bind(&qh, 1..=7, ())
            .map_err(|_| err("the compositor has no seat"))?;
        let keyboards: ZwpVirtualKeyboardManagerV1 =
            globals.bind(&qh, 1..=1, ()).map_err(|_| {
                "The Wayland compositor does not offer the virtual keyboard protocol.".to_string()
            })?;
        let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|_| {
            "The Wayland compositor does not offer the wlr virtual pointer protocol.".to_string()
        })?;
        queue.roundtrip(&mut state).map_err(err)?;
        // Build on the seat's own layout, read before our keyboard exists.
        if state.keyboard_capable {
            let keyboard = seat.get_keyboard(&qh, ());
            queue.roundtrip(&mut state).map_err(err)?;
            if wayland_client::Proxy::version(&keyboard) >= 3 {
                keyboard.release();
            }
        }
        let base = state
            .keymap
            .as_deref()
            .map(Base::from_keymap)
            .unwrap_or_default();
        let had_keyboard = state.keyboard_capable;
        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        let pointer = pointers.create_virtual_pointer(Some(&seat), &qh, ());
        let mut me = Self {
            conn,
            queue,
            state,
            keyboard,
            pointer,
            base,
            slots: SlotTable::with_quarantine(slot_keycodes(), QUARANTINE),
            keymap_sent: Vec::new(),
            started: Instant::now(),
            held_keys: Vec::new(),
            held_buttons: Vec::new(),
            locked: 0,
            sent_modifiers: (0, 0),
            finger: FingerScroll::default(),
        };
        me.send_keymap()?;
        me.queue.roundtrip(&mut me.state).map_err(err)?;
        if !had_keyboard {
            // The seat just gained its keyboard through ours; clients ask for a wl_keyboard
            // when they hear of it, and keys sent before that are lost to them.
            std::thread::sleep(KEYBOARD_SETTLE);
            me.queue.roundtrip(&mut me.state).map_err(err)?;
        }
        Ok(me)
    }

    fn send_keymap(&mut self) -> Result<(), String> {
        let mut lent = self.slots.lent();
        lent.sort_unstable();
        if let Ok(mut last) = LAST_BASE.lock() {
            *last = Some(self.base.clone());
        }
        let mut text = keymap_text(&self.base, &lent).into_bytes();
        text.push(0);
        // SAFETY: the name is a valid C string; the result is checked before use.
        let fd = unsafe { libc::memfd_create(c"polter-keymap".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(err(std::io::Error::last_os_error()));
        }
        // SAFETY: `fd` was just created and is owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut file = std::fs::File::from(fd);
        file.write_all(&text).map_err(err)?;
        self.keyboard
            .keymap(KEYMAP_FORMAT_XKB_V1, file.as_fd(), text.len() as u32);
        self.keymap_sent = lent;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        if let Some(e) = self.conn.protocol_error() {
            return Err(err(format!("protocol error {}", e.message)));
        }
        self.conn.flush().map_err(err)
    }

    fn depressed(&self) -> u32 {
        let mut mask = 0;
        for &key in &self.held_keys {
            mask |= match key {
                keys::KEY_LEFTSHIFT | keys::KEY_RIGHTSHIFT => MOD_SHIFT,
                keys::KEY_LEFTCTRL | keys::KEY_RIGHTCTRL => MOD_CONTROL,
                keys::KEY_LEFTALT => MOD_MOD1,
                keys::KEY_RIGHTALT => self.base.right_alt_mask(),
                keys::KEY_LEFTMETA | keys::KEY_RIGHTMETA => MOD_MOD4,
                _ => 0,
            };
        }
        mask
    }

    fn send_modifiers(&mut self, depressed: u32, locked: u32) {
        if self.sent_modifiers != (depressed, locked) {
            self.keyboard.modifiers(depressed, 0, locked, 0);
            self.sent_modifiers = (depressed, locked);
        }
    }

    fn press(&mut self, evdev: u32, down: bool) {
        let state = u32::from(down);
        self.keyboard.key(now_ms(self.started), evdev, state);
    }

    fn type_chars(&mut self, chars: &[char]) -> Result<(), String> {
        let mut i = 0;
        while i < chars.len() {
            let now = Instant::now();
            let mut pinned: Vec<u32> = Vec::new();
            let mut strokes: Vec<Option<u32>> = Vec::new();
            let mut wait = None;
            let mut j = i;
            while j < chars.len() {
                let c = chars[j];
                let key = match c {
                    '\n' | '\r' => Some(Some(KEY_ENTER + 8)),
                    '\t' => Some(Some(KEY_TAB + 8)),
                    '\u{8}' => Some(Some(KEY_BACKSPACE + 8)),
                    c if c.is_control() => Some(None),
                    _ => None,
                };
                if let Some(key) = key {
                    strokes.push(key);
                    j += 1;
                    continue;
                }
                match self.slots.lend(c, now, &pinned) {
                    Lend::Held(k) | Lend::Fresh(k) => {
                        if !pinned.contains(&k) {
                            pinned.push(k);
                        }
                        strokes.push(Some(k));
                    }
                    Lend::Wait(d) => {
                        wait = Some(d);
                        break;
                    }
                    Lend::Never if pinned.is_empty() => strokes.push(None),
                    Lend::Never => break,
                }
                j += 1;
            }
            let mut lent = self.slots.lent();
            lent.sort_unstable();
            if lent != self.keymap_sent {
                self.send_keymap()?;
            }
            let typed = Instant::now();
            for keycode in strokes.into_iter().flatten() {
                self.press(keycode - 8, true);
                self.press(keycode - 8, false);
                self.slots.touch(keycode, typed);
            }
            self.flush()?;
            i = j;
            if let Some(wait) = wait {
                std::thread::sleep(wait.min(QUARANTINE));
            }
        }
        Ok(())
    }
}

impl Injector for WaylandInjector {
    fn move_pointer(
        &mut self,
        output: &Output,
        all: &[Output],
        x: f64,
        y: f64,
    ) -> Result<(), String> {
        // Absolute motion spans the box around every output.
        let left = all
            .iter()
            .map(|o| o.x)
            .min()
            .unwrap_or(output.x)
            .min(output.x);
        let top = all
            .iter()
            .map(|o| o.y)
            .min()
            .unwrap_or(output.y)
            .min(output.y);
        let right = all
            .iter()
            .map(|o| i64::from(o.x) + i64::from(o.width))
            .max()
            .unwrap_or(0)
            .max(i64::from(output.x) + i64::from(output.width));
        let bottom = all
            .iter()
            .map(|o| i64::from(o.y) + i64::from(o.height))
            .max()
            .unwrap_or(0)
            .max(i64::from(output.y) + i64::from(output.height));
        let width = (right - i64::from(left)).max(1) as f64;
        let height = (bottom - i64::from(top)).max(1) as f64;
        let gx = f64::from(output.x - left) + x;
        let gy = f64::from(output.y - top) + y;
        let scaled = |v: f64, extent: f64| (v * MOTION_SCALE).round().clamp(0.0, extent) as u32;
        let x_extent = (width * MOTION_SCALE).min(f64::from(u32::MAX));
        let y_extent = (height * MOTION_SCALE).min(f64::from(u32::MAX));
        self.pointer.motion_absolute(
            now_ms(self.started),
            scaled(gx, x_extent),
            scaled(gy, y_extent),
            x_extent as u32,
            y_extent as u32,
        );
        self.pointer.frame();
        self.flush()
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), String> {
        let code = match button {
            Button::Left => 0x110,
            Button::Right => 0x111,
            Button::Middle => 0x112,
            Button::Back => 0x113,
            Button::Forward => 0x114,
        };
        let state = if down {
            if !self.held_buttons.contains(&code) {
                self.held_buttons.push(code);
            }
            wl_pointer::ButtonState::Pressed
        } else {
            self.held_buttons.retain(|&b| b != code);
            wl_pointer::ButtonState::Released
        };
        self.pointer.button(now_ms(self.started), code, state);
        self.pointer.frame();
        self.flush()
    }

    fn scroll(&mut self, scroll: Scroll) -> Result<(), String> {
        let time = now_ms(self.started);
        let axes = [
            (wl_pointer::Axis::VerticalScroll, 1usize),
            (wl_pointer::Axis::HorizontalScroll, 0usize),
        ];
        match scroll {
            Scroll::Smooth { dx, dy } => {
                let delta = [dx, dy];
                self.finger.note(dx, dy, Instant::now());
                self.pointer.axis_source(wl_pointer::AxisSource::Finger);
                for (axis, i) in axes {
                    let value = (delta[i] * UNITS_PER_NOTCH / PIXELS_PER_NOTCH).clamp(-1e4, 1e4);
                    if value != 0.0 {
                        self.pointer.axis(time, axis, value);
                    }
                }
            }
            Scroll::Steps { dx, dy } => {
                // A wheel turn after finger scrolling begins a new scroll.
                self.scroll_stop()?;
                let steps = [dx, dy];
                self.pointer.axis_source(wl_pointer::AxisSource::Wheel);
                for (axis, i) in axes {
                    let n = steps[i].clamp(-1000, 1000);
                    if n != 0 {
                        self.pointer
                            .axis_discrete(time, axis, f64::from(n) * UNITS_PER_NOTCH, n);
                    }
                }
            }
        }
        self.pointer.frame();
        self.flush()
    }

    fn scroll_stop(&mut self) -> Result<(), String> {
        let Some(moved) = self.finger.finish() else {
            return Ok(());
        };
        let time = now_ms(self.started);
        self.pointer.axis_source(wl_pointer::AxisSource::Finger);
        let axes = [
            wl_pointer::Axis::HorizontalScroll,
            wl_pointer::Axis::VerticalScroll,
        ];
        for (axis, moved) in axes.into_iter().zip(moved) {
            if moved {
                self.pointer.axis_stop(time, axis);
            }
        }
        self.pointer.frame();
        self.flush()
    }

    fn set_caps_lock(&mut self, on: bool) -> Result<(), String> {
        let locked = if on {
            self.locked | MOD_LOCK
        } else {
            self.locked & !MOD_LOCK
        };
        if locked == self.locked {
            return Ok(());
        }
        self.locked = locked;
        let depressed = self.depressed();
        self.send_modifiers(depressed, locked);
        self.flush()
    }

    fn key(&mut self, evdev: u32, down: bool) -> Result<(), String> {
        if down {
            if !self.held_keys.contains(&evdev) {
                self.held_keys.push(evdev);
            }
            if evdev == KEY_CAPSLOCK {
                self.locked ^= MOD_LOCK;
            } else if evdev == KEY_NUMLOCK {
                self.locked ^= MOD_MOD2;
            }
        } else {
            self.held_keys.retain(|&k| k != evdev);
        }
        // Keys are read with the modifiers in force; a modifier's own change follows its key.
        let depressed = self.depressed();
        if keys::modifier_bit(evdev).is_none() {
            self.send_modifiers(depressed, self.locked);
        }
        self.press(evdev, down);
        self.send_modifiers(depressed, self.locked);
        self.flush()
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        let chars: Vec<char> = text.replace("\r\n", "\n").chars().collect();
        // Lent keys have one level; no modifier and no Caps Lock may change them.
        self.send_modifiers(0, 0);
        let result = self.type_chars(&chars);
        let depressed = self.depressed();
        self.send_modifiers(depressed, self.locked);
        result?;
        self.flush()
    }

    fn release_all(&mut self) -> Result<(), String> {
        let time = now_ms(self.started);
        for code in std::mem::take(&mut self.held_buttons) {
            self.pointer
                .button(time, code, wl_pointer::ButtonState::Released);
        }
        self.pointer.frame();
        for key in std::mem::take(&mut self.held_keys) {
            self.press(key, false);
        }
        self.send_modifiers(0, self.locked);
        self.flush()
    }

    fn maintain(&mut self) -> Result<(), String> {
        // Read what the compositor sent, so errors surface and the socket never fills.
        if let Some(guard) = self.queue.prepare_read() {
            let mut fds = [libc::pollfd {
                fd: std::os::fd::AsRawFd::as_raw_fd(&guard.connection_fd()),
                events: libc::POLLIN,
                revents: 0,
            }];
            // SAFETY: `fds` is a valid array of one pollfd for the duration of the call.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) };
            if ready > 0 {
                guard.read().map_err(err)?;
            }
        }
        self.queue.dispatch_pending(&mut self.state).map_err(err)?;
        if self.finger.quiet(Instant::now()) {
            self.scroll_stop()?;
        }
        self.flush()
    }
}

impl Drop for WaylandInjector {
    fn drop(&mut self) {
        let _ = self.release_all();
        // Keys still queued are dropped with the device: let the compositor take them first.
        let _ = self.queue.roundtrip(&mut self.state);
        self.keyboard.destroy();
        self.pointer.destroy();
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENT: &str =
        "xkb_keymap {\nxkb_keycodes \"evdev+aliases(qwertz)\" {\n\tminimum = 8;\n};\n\
        xkb_types \"complete\" {\n};\nxkb_compatibility \"complete\" {\n};\n\
        xkb_symbols \"pc+de+inet(evdev)+level3(ralt_switch)\" {\n};\n};\n";

    #[test]
    fn base_follows_the_seat_keymap() {
        let base = Base::from_keymap(SENT);
        assert_eq!(base.keycodes, "evdev+aliases(qwertz)");
        assert_eq!(base.symbols, "pc+de+inet(evdev)+level3(ralt_switch)");
        assert_eq!(base.right_alt_mask(), MOD_MOD5);
        assert_eq!(Base::default().right_alt_mask(), MOD_MOD1);
        let unnamed = "xkb_keymap { xkb_keycodes \"(unnamed)\" { }; xkb_symbols \"a\\\"b\" {}; };";
        assert_eq!(Base::from_keymap(unnamed), Base::default());
        assert_eq!(Base::from_keymap(""), Base::default());
    }

    #[test]
    fn keymap_text_carries_lent_characters() {
        let text = keymap_text(&Base::default(), &[(210, 'ữ'), (211, '😀')]);
        assert!(text.contains("include \"evdev+aliases(qwerty)\""));
        assert!(text.contains("<P210> = 210;"));
        assert!(text.contains("key <P210> { type = \"ONE_LEVEL\", symbols[Group1] = [ U1EEF ] };"));
        // X key names have at most four characters.
        assert!(keymap_text(&Base::default(), &[(93, 'a')]).contains("<P093> = 93;"));
        assert!(text.contains("[ U1F600 ]"));
        assert!(text.contains("include \"pc+us+inet(evdev)\""));
        // Read back from the seat, our keymap names no files to include.
        let ours = keymap_text(&Base::from_keymap(SENT), &[(93, 'a')]);
        assert!(!Base::from_keymap(&ours).symbols.contains(OURS));
    }

    #[test]
    fn slots_avoid_viewer_keys_and_virtual_modifiers() {
        let slots = slot_keycodes();
        assert!(slots.len() > 100, "{}", slots.len());
        for k in &slots {
            assert!(!keys::is_viewer_key(k - 8));
        }
        assert!(!slots.contains(&92));
        assert!(!slots.contains(&(30 + 8)));
        assert!(slots.iter().all(|&k| (9..=255).contains(&k)));
    }
}
