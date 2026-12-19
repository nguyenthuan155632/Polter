//! X11 injection through XTEST.
//!
//! Text is typed with the keys of the active layout where it has the character on its first
//! group, and through spare keycodes otherwise: a keycode with no symbols (or only vendor
//! multimedia symbols) is given the character for a while and given back after typing pauses.
//! Each such keycode carries two characters, the second typed with Shift.
//! See [`super::slots`] for why a keycode is not reused at once.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use polter_desktop::Output;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _, Keycode, Keysym, Mapping, Window};
use x11rb::protocol::xtest::{self, ConnectionExt as _};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::backend::{Button, Injector, Scroll};
use super::keys::{self, KEY_BACKSPACE, KEY_ENTER, KEY_TAB};
use super::slots::{Lend, SlotTable, CLOSE_RESTORE, IDLE_RESTORE, QUARANTINE};

/// Pixels of smooth scrolling that make one wheel click (three lines of 16 pixels).
const PIXELS_PER_CLICK: f64 = 48.0;
/// Most wheel clicks sent for one message.
const MAX_CLICKS: i32 = 100;
const NO_SYMBOL: Keysym = 0;
const CAPS_LOCK: Keysym = 0xffe5;
/// The vendor keysyms of multimedia keys (`XF86*`); their keycodes may be borrowed.
const VENDOR_KEYSYMS: std::ops::RangeInclusive<Keysym> = 0x1008_ff00..=0x1008_ffff;
const LOCK_MASK: u16 = 2;

fn err(e: impl std::fmt::Display) -> String {
    format!("X11 input: {e}")
}

/// The keysym that types `c`.
pub(crate) fn keysym_for(c: char) -> Keysym {
    let cp = c as u32;
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp
    } else {
        0x0100_0000 | cp
    }
}

/// The character a keysym types, for the keysyms [`keysym_for`] produces.
pub(crate) fn char_for(keysym: Keysym) -> Option<char> {
    let cp = if (0x20..=0x7e).contains(&keysym) || (0xa0..=0xff).contains(&keysym) {
        keysym
    } else if keysym & 0xff00_0000 == 0x0100_0000 {
        keysym & 0x00ff_ffff
    } else {
        return None;
    };
    char::from_u32(cp).filter(|c| !c.is_control())
}

/// How one character of text is typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stroke {
    /// A key by evdev code (Enter, Tab, Backspace).
    Key(u32),
    /// A keycode of the layout, with Shift for the second level.
    Layout(Keycode, bool),
    /// A borrowed keycode, with Shift for its second character.
    Slot(Keycode, bool),
    /// Nothing can type it.
    Skip,
}

/// A core keymap row as it was written: the server shows a one-group key with its first
/// group repeated in the later columns, and writing those back would add groups.
fn one_group_row(row: &[Keysym]) -> Vec<Keysym> {
    let mut row = row.to_vec();
    while row.last() == Some(&NO_SYMBOL) {
        row.pop();
    }
    let mirrored = row.len() > 2
        && row[2..]
            .iter()
            .enumerate()
            .all(|(i, &s)| s == NO_SYMBOL || s == row[i % 2]);
    if mirrored {
        row.truncate(2);
    }
    row
}

/// The slot number of a keycode's first or second (Shift) character.
fn slot_id(keycode: Keycode, second: bool) -> u32 {
    u32::from(keycode) << 1 | u32::from(second)
}

fn slot_parts(slot: u32) -> (Keycode, bool) {
    ((slot >> 1) as Keycode, slot & 1 == 1)
}

fn control_key(c: char) -> Option<u32> {
    match c {
        '\n' | '\r' => Some(KEY_ENTER),
        '\t' => Some(KEY_TAB),
        '\u{8}' => Some(KEY_BACKSPACE),
        _ => None,
    }
}

pub(crate) struct X11Injector {
    conn: Arc<RustConnection>,
    root: Window,
    min: Keycode,
    max: Keycode,
    per: usize,
    map: Vec<Keysym>,
    originals: HashMap<Keycode, Vec<Keysym>>,
    slots: SlotTable,
    layout: HashMap<char, (Keycode, bool)>,
    shift: Option<Keycode>,
    caps: Option<Keycode>,
    modifier_keycodes: Vec<Keycode>,
    held_keys: Vec<Keycode>,
    held_buttons: Vec<u8>,
    smooth_rest: (f64, f64),
    last_text: Option<Instant>,
}

impl X11Injector {
    pub(crate) fn open() -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(err)?;
        let root = conn
            .setup()
            .roots
            .get(screen)
            .ok_or_else(|| err("no screen"))?
            .root;
        if conn
            .extension_information(xtest::X11_EXTENSION_NAME)
            .map_err(err)?
            .is_none()
        {
            return Err("The X server has no XTEST extension, so input cannot be injected.".into());
        }
        conn.xtest_get_version(2, 2)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        if conn
            .extension_information(xkb::X11_EXTENSION_NAME)
            .map_err(err)?
            .is_some()
        {
            let _ = conn.xkb_use_extension(1, 0).map_err(err)?.reply();
        }
        let min = conn.setup().min_keycode.max(9);
        let max = conn.setup().max_keycode;
        let mut me = Self {
            conn: Arc::new(conn),
            root,
            min,
            max,
            per: 0,
            map: Vec::new(),
            originals: HashMap::new(),
            slots: SlotTable::default(),
            layout: HashMap::new(),
            shift: None,
            caps: None,
            modifier_keycodes: Vec::new(),
            held_keys: Vec::new(),
            held_buttons: Vec::new(),
            smooth_rest: (0.0, 0.0),
            last_text: None,
        };
        me.read_map()?;
        me.choose_slots();
        me.index_layout();
        Ok(me)
    }

    fn syms(&self, keycode: Keycode) -> &[Keysym] {
        let at = usize::from(keycode.saturating_sub(self.min)) * self.per;
        self.map.get(at..at + self.per).unwrap_or(&[])
    }

    fn read_map(&mut self) -> Result<(), String> {
        let count = self.max - self.min + 1;
        let reply = self
            .conn
            .get_keyboard_mapping(self.min, count)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        self.per = usize::from(reply.keysyms_per_keycode);
        self.map = reply.keysyms;
        let modmap = self
            .conn
            .get_modifier_mapping()
            .map_err(err)?
            .reply()
            .map_err(err)?;
        let per_mod = modmap.keycodes.len() / 8;
        self.modifier_keycodes = modmap
            .keycodes
            .iter()
            .copied()
            .filter(|&k| k != 0)
            .collect();
        self.shift = modmap.keycodes[..per_mod].iter().copied().find(|&k| k != 0);
        self.caps = (self.min..=self.max).find(|&k| self.syms(k).first() == Some(&CAPS_LOCK));
        Ok(())
    }

    /// Picks the keycodes text may borrow: free ones first, then multimedia ones.
    fn choose_slots(&mut self) {
        let mut empty = Vec::new();
        let mut vendor = Vec::new();
        for keycode in self.min..=self.max {
            if keys::is_viewer_key(u32::from(keycode) - 8)
                || self.modifier_keycodes.contains(&keycode)
            {
                continue;
            }
            let syms = self.syms(keycode);
            if syms.iter().all(|&s| s == NO_SYMBOL) {
                empty.push(keycode);
            } else if syms
                .iter()
                .all(|s| *s == NO_SYMBOL || VENDOR_KEYSYMS.contains(s))
            {
                vendor.push(keycode);
            }
        }
        let order: Vec<Keycode> = empty.into_iter().chain(vendor).collect();
        for &keycode in &order {
            self.originals
                .insert(keycode, one_group_row(self.syms(keycode)));
        }
        // First levels first: they need no Shift.
        let first = order.iter().map(|&k| slot_id(k, false));
        let second = order.iter().map(|&k| slot_id(k, true));
        self.slots = SlotTable::new(first.chain(second));
    }

    /// The symbols a borrowed keycode carries now. An unused level repeats the other one: a
    /// lone letter would be read as a lower and upper case pair.
    fn slot_row(&self, keycode: Keycode) -> Vec<Keysym> {
        let first = self.slots.char_of(slot_id(keycode, false));
        let second = self.slots.char_of(slot_id(keycode, true));
        match (first.or(second), second.or(first)) {
            (Some(a), Some(b)) => vec![keysym_for(a), keysym_for(b)],
            _ => vec![NO_SYMBOL, NO_SYMBOL],
        }
    }

    /// Characters the layout types on its first group, by keycode and Shift.
    fn index_layout(&mut self) {
        let mut layout = HashMap::new();
        for level in 0..2usize {
            for keycode in self.min..=self.max {
                if self.originals.contains_key(&keycode) {
                    continue;
                }
                let Some(&sym) = self.syms(keycode).get(level) else {
                    continue;
                };
                if let Some(c) = char_for(sym) {
                    layout.entry(c).or_insert((keycode, level == 1));
                }
            }
        }
        self.layout = layout;
    }

    /// Reads pending events; picks up keymap changes made by anyone.
    fn drain(&mut self) -> Result<(), String> {
        let mut changed = false;
        while let Some(event) = self.conn.poll_for_event().map_err(err)? {
            if let Event::MappingNotify(e) = event {
                if e.request != Mapping::POINTER {
                    changed = true;
                }
            }
        }
        if changed {
            self.read_map()?;
            for (slot, c) in self.slots.lent() {
                let (keycode, level) = slot_parts(slot);
                if self.syms(keycode).get(usize::from(level)) != Some(&keysym_for(c)) {
                    self.slots.forget(slot);
                }
            }
            self.index_layout();
        }
        Ok(())
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.conn
            .xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0)
            .map_err(err)?;
        Ok(())
    }

    fn fake_key(&self, keycode: Keycode, down: bool) -> Result<(), String> {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.fake(kind, keycode, 0, 0)
    }

    fn tap(&self, keycode: Keycode) -> Result<(), String> {
        self.fake_key(keycode, true)?;
        self.fake_key(keycode, false)
    }

    /// Sends what is queued and waits until the server has handled it. Without the round trip
    /// Xvfb was seen to leave the last XTEST motion unapplied.
    fn flush(&self) -> Result<(), String> {
        self.conn
            .get_input_focus()
            .map_err(err)?
            .reply()
            .map_err(err)?;
        Ok(())
    }

    /// Writes keysyms for keycodes: one request per run of consecutive keycodes, so no other
    /// key is rewritten (a rewrite through the core map can change its groups).
    fn remap(&mut self, changes: &[(Keycode, Vec<Keysym>)]) -> Result<(), String> {
        let mut sorted: Vec<&(Keycode, Vec<Keysym>)> = changes.iter().collect();
        sorted.sort_by_key(|c| c.0);
        let mut start = 0;
        while start < sorted.len() {
            let mut end = start + 1;
            while end < sorted.len() && sorted[end].0 == sorted[end - 1].0 + 1 {
                end += 1;
            }
            let run = &sorted[start..end];
            let per = run.iter().map(|c| c.1.len()).max().unwrap_or(1).max(1);
            let mut syms = Vec::with_capacity(run.len() * per);
            for (_, row) in run {
                let mut row = row.clone();
                row.resize(per, NO_SYMBOL);
                syms.extend_from_slice(&row);
            }
            self.conn
                .change_keyboard_mapping(run.len() as u8, run[0].0, per as u8, &syms)
                .map_err(err)?;
            for (keycode, row) in run {
                let at = usize::from(keycode - self.min) * self.per;
                if let Some(dest) = self.map.get_mut(at..at + self.per) {
                    dest.fill(NO_SYMBOL);
                    for (d, s) in dest.iter_mut().zip(row.iter()) {
                        *d = *s;
                    }
                }
            }
            start = end;
        }
        Ok(())
    }

    /// Gives every borrowed keycode its own symbols back.
    fn give_back(&mut self) -> Result<(), String> {
        let lent = self.slots.lent();
        if lent.is_empty() {
            return Ok(());
        }
        let mut keycodes: Vec<Keycode> = lent.iter().map(|&(s, _)| slot_parts(s).0).collect();
        keycodes.sort_unstable();
        keycodes.dedup();
        let changes: Vec<(Keycode, Vec<Keysym>)> = keycodes
            .into_iter()
            .map(|k| (k, self.originals.get(&k).cloned().unwrap_or_default()))
            .collect();
        self.remap(&changes)?;
        self.slots.clear();
        self.flush()
    }

    fn stroke(&self, c: char, use_layout: bool) -> Stroke {
        if let Some(key) = control_key(c) {
            return Stroke::Key(key);
        }
        if c.is_control() {
            return Stroke::Skip;
        }
        if use_layout {
            if let Some(&(keycode, shift)) = self.layout.get(&c) {
                if !shift || self.shift.is_some() {
                    return Stroke::Layout(keycode, shift);
                }
            }
        }
        Stroke::Skip
    }

    fn type_stroke(&self, stroke: Stroke) -> Result<(), String> {
        match stroke {
            Stroke::Key(evdev) => self.tap((evdev + 8) as Keycode),
            Stroke::Layout(keycode, false) | Stroke::Slot(keycode, false) => self.tap(keycode),
            Stroke::Layout(keycode, true) | Stroke::Slot(keycode, true) => {
                let Some(shift) = self.shift else {
                    return Ok(());
                };
                self.fake_key(shift, true)?;
                self.tap(keycode)?;
                self.fake_key(shift, false)
            }
            Stroke::Skip => Ok(()),
        }
    }

    fn type_text(&mut self, chars: &[char], use_layout: bool) -> Result<(), String> {
        let mut i = 0;
        while i < chars.len() {
            // Lend keycodes for as much of the text as possible, then change the keymap once.
            let now = Instant::now();
            let mut pinned: Vec<u32> = Vec::new();
            let mut changed: Vec<Keycode> = Vec::new();
            let mut strokes = Vec::new();
            let mut wait = None;
            let mut j = i;
            while j < chars.len() {
                let c = chars[j];
                let planned = self.stroke(c, use_layout);
                if planned != Stroke::Skip || c.is_control() {
                    strokes.push(planned);
                    j += 1;
                    continue;
                }
                match self.slots.lend(c, now, &pinned) {
                    Lend::Held(slot) | Lend::Fresh(slot) => {
                        if !pinned.contains(&slot) {
                            pinned.push(slot);
                        }
                        let (keycode, level) = slot_parts(slot);
                        if level && self.shift.is_none() {
                            strokes.push(Stroke::Skip);
                        } else {
                            if !changed.contains(&keycode)
                                && self.syms(keycode).get(..2) != Some(&self.slot_row(keycode)[..])
                            {
                                changed.push(keycode);
                            }
                            strokes.push(Stroke::Slot(keycode, level));
                        }
                    }
                    Lend::Wait(d) => {
                        wait = Some(d);
                        break;
                    }
                    Lend::Never if pinned.is_empty() => strokes.push(Stroke::Skip),
                    Lend::Never => break,
                }
                j += 1;
            }
            let changes: Vec<(Keycode, Vec<Keysym>)> =
                changed.iter().map(|&k| (k, self.slot_row(k))).collect();
            self.remap(&changes)?;
            let typed = Instant::now();
            for stroke in strokes {
                self.type_stroke(stroke)?;
                if let Stroke::Slot(keycode, level) = stroke {
                    self.slots.touch(slot_id(keycode, level), typed);
                }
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

impl Injector for X11Injector {
    fn move_pointer(
        &mut self,
        output: &Output,
        _all: &[Output],
        x: f64,
        y: f64,
    ) -> Result<(), String> {
        let gx = (f64::from(output.x) + x)
            .round()
            .clamp(0.0, f64::from(i16::MAX)) as i16;
        let gy = (f64::from(output.y) + y)
            .round()
            .clamp(0.0, f64::from(i16::MAX)) as i16;
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, gx, gy)?;
        self.flush()
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), String> {
        let number = match button {
            Button::Left => 1,
            Button::Middle => 2,
            Button::Right => 3,
            Button::Back => 8,
            Button::Forward => 9,
        };
        let kind = if down {
            self.held_buttons.push(number);
            xproto::BUTTON_PRESS_EVENT
        } else {
            self.held_buttons.retain(|&b| b != number);
            xproto::BUTTON_RELEASE_EVENT
        };
        self.fake(kind, number, 0, 0)?;
        self.flush()
    }

    fn scroll(&mut self, scroll: Scroll) -> Result<(), String> {
        let (sx, sy) = match scroll {
            Scroll::Steps { dx, dy } => (dx, dy),
            Scroll::Smooth { dx, dy } => {
                let step = |rest: &mut f64, delta: f64| {
                    if *rest != 0.0 && delta.signum() != rest.signum() {
                        *rest = 0.0;
                    }
                    *rest += delta / PIXELS_PER_CLICK;
                    let whole = rest.trunc();
                    *rest -= whole;
                    whole.clamp(-1e4, 1e4) as i32
                };
                let mut rest = self.smooth_rest;
                let steps = (step(&mut rest.0, dx), step(&mut rest.1, dy));
                self.smooth_rest = rest;
                steps
            }
        };
        // Buttons 4 and 5 scroll up and down, 6 and 7 left and right.
        for (count, negative, positive) in [(sy, 4u8, 5u8), (sx, 6, 7)] {
            let button = if count < 0 { negative } else { positive };
            for _ in 0..count.unsigned_abs().min(MAX_CLICKS as u32) {
                self.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0)?;
                self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0)?;
            }
        }
        self.flush()
    }

    fn key(&mut self, evdev: u32, down: bool) -> Result<(), String> {
        let Ok(keycode) = Keycode::try_from(evdev + 8) else {
            return Ok(());
        };
        if down {
            if !self.held_keys.contains(&keycode) {
                self.held_keys.push(keycode);
            }
        } else {
            self.held_keys.retain(|&k| k != keycode);
        }
        self.fake_key(keycode, down)?;
        self.flush()
    }

    fn set_caps_lock(&mut self, on: bool) -> Result<(), String> {
        let Some(caps) = self.caps else {
            return Ok(());
        };
        let Some(state) = self
            .conn
            .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return Ok(());
        };
        if (u16::from(state.locked_mods) & LOCK_MASK != 0) == on {
            return Ok(());
        }
        self.tap(caps)?;
        self.flush()
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        self.drain()?;
        let chars: Vec<char> = text.replace("\r\n", "\n").chars().collect();
        let state = self
            .conn
            .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
            .ok()
            .and_then(|c| c.reply().ok());
        let (group, locked) = state
            .map(|s| (u8::from(s.group), u16::from(s.locked_mods)))
            .unwrap_or((0, 0));
        // Text must not pick up Caps Lock or a held modifier.
        let caps = if locked & LOCK_MASK != 0 {
            self.caps
        } else {
            None
        };
        if let Some(caps) = caps {
            self.tap(caps)?;
        }
        let lifted: Vec<Keycode> = self
            .held_keys
            .iter()
            .copied()
            .filter(|&k| keys::modifier_bit(u32::from(k) - 8).is_some())
            .collect();
        for &k in &lifted {
            self.fake_key(k, false)?;
        }
        let result = self.type_text(&chars, group == 0);
        for &k in &lifted {
            self.fake_key(k, true)?;
        }
        if let Some(caps) = caps {
            self.tap(caps)?;
        }
        self.last_text = Some(Instant::now());
        result?;
        self.flush()
    }

    fn release_all(&mut self) -> Result<(), String> {
        for button in std::mem::take(&mut self.held_buttons) {
            self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0)?;
        }
        for key in std::mem::take(&mut self.held_keys) {
            self.fake_key(key, false)?;
        }
        self.flush()
    }

    fn maintain(&mut self) -> Result<(), String> {
        self.drain()?;
        let idle = self.last_text.is_none_or(|at| at.elapsed() >= IDLE_RESTORE);
        if idle {
            self.give_back()?;
        }
        Ok(())
    }
}

impl Drop for X11Injector {
    fn drop(&mut self) {
        let _ = self.release_all();
        if self.slots.lent().is_empty() {
            return;
        }
        // Clients may still be reading the last presses: give the keycodes back after the rest.
        let rest = self
            .last_text
            .map(|at| CLOSE_RESTORE.saturating_sub(at.elapsed()))
            .unwrap_or_default();
        let mut keycodes: Vec<Keycode> = self
            .slots
            .lent()
            .iter()
            .map(|&(s, _)| slot_parts(s).0)
            .collect();
        keycodes.sort_unstable();
        keycodes.dedup();
        let me = Restore {
            conn: self.conn.clone(),
            rows: keycodes
                .into_iter()
                .map(|k| (k, self.originals.get(&k).cloned().unwrap_or_default()))
                .collect(),
        };
        let _ = std::thread::Builder::new()
            .name("input-restore".into())
            .spawn(move || {
                std::thread::sleep(rest);
                me.run();
            });
    }
}

struct Restore {
    conn: Arc<RustConnection>,
    rows: Vec<(Keycode, Vec<Keysym>)>,
}

impl Restore {
    fn run(self) {
        for (keycode, mut row) in self.rows {
            if row.is_empty() {
                row.push(NO_SYMBOL);
            }
            let _ = self
                .conn
                .change_keyboard_mapping(1, keycode, row.len() as u8, &row);
        }
        let _ = self.conn.flush();
        let _ = self.conn.get_input_focus().map(|c| c.reply());
    }
}

/// Resets the screen saver, which also turns a blanked screen back on.
pub(crate) fn reset_screen_saver() {
    if let Ok((conn, _)) = x11rb::connect(None) {
        let _ = conn.force_screen_saver(xproto::ScreenSaver::RESET);
        let _ = conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysyms_round_trip() {
        for c in [
            'a', 'Z', ' ', '~', 'é', 'ÿ', 'đ', 'Đ', 'ữ', 'Ỵ', '€', '😀', '\u{301}',
        ] {
            assert_eq!(char_for(keysym_for(c)), Some(c), "{c}");
        }
        assert_eq!(keysym_for('a'), 0x61);
        assert_eq!(keysym_for('é'), 0xe9);
        assert_eq!(keysym_for('đ'), 0x0100_0111);
        assert_eq!(char_for(0xffe5), None);
        assert_eq!(char_for(0x1008_ff11), None);
        assert_eq!(char_for(0x0100_000a), None);
    }

    #[test]
    fn one_group_rows_lose_their_mirror() {
        let launch = 0x1008_ff43;
        assert_eq!(
            one_group_row(&[launch, 0, launch, 0, 0, 0, 0]),
            vec![launch, 0]
        );
        assert_eq!(one_group_row(&[0x31, 0x21, 0x31, 0x21]), vec![0x31, 0x21]);
        assert_eq!(one_group_row(&[0, 0, 0]), Vec::<Keysym>::new());
        // Two real groups stay.
        assert_eq!(one_group_row(&[0x61, 0x41, 0x6c1, 0x6e1]).len(), 4);
    }

    #[test]
    fn slot_numbers_round_trip() {
        for keycode in [9u8, 200, 255] {
            for level in [false, true] {
                assert_eq!(slot_parts(slot_id(keycode, level)), (keycode, level));
            }
        }
    }

    #[test]
    fn control_characters_are_keys() {
        assert_eq!(control_key('\n'), Some(KEY_ENTER));
        assert_eq!(control_key('\t'), Some(KEY_TAB));
        assert_eq!(control_key('\u{8}'), Some(KEY_BACKSPACE));
        assert_eq!(control_key('a'), None);
    }
}
