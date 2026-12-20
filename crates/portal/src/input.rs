//! Pointer and keyboard input through the RemoteDesktop portal's Notify methods.

use std::ffi::{c_void, CString};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::dbus::{lock, Message, Value, CALL_TIMEOUT};
use crate::ei::Eis;
use crate::session::{bus_error, DEST, DEVICE_KEYBOARD, DEVICE_POINTER, PATH, REMOTE_DESKTOP};
use crate::{Axis, Error, Session};

const XK_RETURN: u32 = 0xff0d;
const XK_TAB: u32 = 0xff09;
const XK_BACKSPACE: u32 = 0xff08;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_V: u32 = 0x76;
/// evdev KEY_F24: a key nothing uses, for waking the virtual keyboard.
const KEY_F24: u32 = 194;
/// mutter creates its virtual input devices on the first event and loses the events that
/// arrive while it does (seen with GNOME 50); this is how long that takes, with margin.
const DEVICE_WAKE: Duration = Duration::from_millis(150);
/// How long after a paste was delivered the application gets to insert it before the next key.
const PASTE_SETTLE: Duration = Duration::from_millis(60);
/// How long the focused application gets to ask for pasted text.
const PASTE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long an application gets to answer Ctrl+Shift+V before Ctrl+V is tried instead.
const SHIFT_PASTE_TIMEOUT: Duration = Duration::from_millis(400);
/// After the session takes the clipboard, programs that watch it (clipboard managers) fetch the
/// new content at once; a fetch counts as the paste only after this much quiet...
const WATCHERS_QUIET: Duration = Duration::from_millis(80);
/// ...or after this long at most.
const WATCHERS_MAX: Duration = Duration::from_millis(400);
/// Largest clipboard content saved to put back after typing by pasting.
const SAVE_LIMIT: usize = 16 << 20;

/// `xkb_utf32_to_keysym` from libxkbcommon, which knows the legacy keysyms layouts use
/// (for example `abreve` for ă), when the library is there.
fn xkb_utf32_to_keysym() -> Option<unsafe extern "C" fn(u32) -> u32> {
    static F: OnceLock<Option<unsafe extern "C" fn(u32) -> u32>> = OnceLock::new();
    *F.get_or_init(|| {
        let name = CString::new("libxkbcommon.so.0").ok()?;
        // SAFETY: dlopen with a valid C string; the handle is kept for the process lifetime.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        let sym = CString::new("xkb_utf32_to_keysym").ok()?;
        // SAFETY: valid handle and symbol name.
        let p = unsafe { libc::dlsym(handle, sym.as_ptr()) };
        if p.is_null() {
            return None;
        }
        // SAFETY: xkb_keysym_t xkb_utf32_to_keysym(uint32_t ucs), both 32-bit integers.
        Some(unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32) -> u32>(p) })
    })
}

/// The X keysym for a character.
pub fn keysym_for(c: char) -> u32 {
    let cp = c as u32;
    match c {
        '\n' | '\r' => return XK_RETURN,
        '\t' => return XK_TAB,
        '\u{8}' => return XK_BACKSPACE,
        _ => {}
    }
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        return cp;
    }
    if let Some(f) = xkb_utf32_to_keysym() {
        // SAFETY: pure function of its argument.
        let k = unsafe { f(cp) };
        if k != 0 {
            return k;
        }
    }
    0x0100_0000 | cp
}

impl Session {
    fn notify(&self, member: &str, args: Vec<Value>, wait: bool) -> Result<(), Error> {
        self.check_open()?;
        let mut body = vec![
            Value::path(&self.path),
            Value::dict(Vec::<(String, Value)>::new()),
        ];
        body.extend(args);
        let msg = Message::call(DEST, PATH, REMOTE_DESKTOP, member, body);
        *lock(&self.last_input) = Some(Instant::now());
        if wait {
            self.bus
                .call(msg, CALL_TIMEOUT)
                .map(|_| ())
                .map_err(bus_error)
        } else {
            self.bus.call_no_reply(msg).map_err(bus_error)
        }
    }

    /// The EIS connection when input goes through it (after checking the session is open).
    fn eis_input(&self) -> Result<Option<&Eis>, Error> {
        let Some(eis) = &self.eis else {
            return Ok(None);
        };
        self.check_open()?;
        *lock(&self.last_input) = Some(Instant::now());
        Ok(Some(eis))
    }

    /// Caps Lock as the desktop reports it; `None` where the session cannot learn it (input
    /// through the Notify methods).
    pub fn caps_lock(&self) -> Option<bool> {
        self.eis.as_ref()?.caps_lock()
    }

    /// Presses Caps Lock when the desktop reports the other state, and returns the state the
    /// desktop reports afterwards; `None` (and nothing pressed) where the session cannot learn
    /// the state.
    pub fn set_caps_lock(&self, on: bool) -> Result<Option<bool>, Error> {
        self.need(DEVICE_KEYBOARD)?;
        match self.eis_input()? {
            Some(eis) => eis.set_caps_lock(on).map(Some),
            None => Ok(None),
        }
    }

    /// Runs `f` on Mutter's session for finger scrolling, opening it first; `None` where Mutter
    /// offers none, so EIS scrolls (as a wheel) instead.
    fn with_finger_scroll(
        &self,
        f: impl FnOnce(&crate::mutter::FingerScroll) -> Result<(), Error>,
    ) -> Option<Result<(), Error>> {
        let mut finger = lock(&self.finger_scroll);
        if finger
            .as_ref()
            .is_some_and(|f| f.as_ref().is_some_and(|f| f.is_closed()))
        {
            *finger = None;
        }
        let scroll = finger
            .get_or_insert_with(|| crate::mutter::FingerScroll::open().ok())
            .as_ref()?;
        Some(f(scroll))
    }

    fn need(&self, device: u32) -> Result<(), Error> {
        if let Some(e) = &self.input_broken {
            return Err(e.clone());
        }
        if self.devices & device == 0 {
            Err(Error::InputNotAllowed)
        } else {
            Ok(())
        }
    }

    /// Moves the pointer to `(x, y)` in the logical coordinates of a stream.
    pub fn pointer_move(&self, stream: u32, x: f64, y: f64) -> Result<(), Error> {
        self.need(DEVICE_POINTER)?;
        let s = self.stream(stream)?;
        let x = x.clamp(0.0, (s.width.max(1) - 1) as f64);
        let y = y.clamp(0.0, (s.height.max(1) - 1) as f64);
        if let Some(eis) = self.eis_input()? {
            let mapping = self.mapping_ids.get(&stream).map(String::as_str);
            return eis.pointer_absolute(mapping, (s.x, s.y, s.width, s.height), x, y);
        }
        self.notify(
            "NotifyPointerMotionAbsolute",
            vec![Value::U32(stream), Value::F64(x), Value::F64(y)],
            false,
        )
    }

    /// Moves the pointer by `(dx, dy)` logical pixels.
    pub fn pointer_move_relative(&self, dx: f64, dy: f64) -> Result<(), Error> {
        self.need(DEVICE_POINTER)?;
        if let Some(eis) = self.eis_input()? {
            return eis.pointer_relative(dx, dy);
        }
        self.notify(
            "NotifyPointerMotion",
            vec![Value::F64(dx), Value::F64(dy)],
            false,
        )
    }

    /// Presses or releases a mouse button (evdev code such as [`crate::BTN_LEFT`]).
    pub fn pointer_button(&self, button: u32, pressed: bool) -> Result<(), Error> {
        self.need(DEVICE_POINTER)?;
        let code = i32::try_from(button).map_err(|_| Error::Portal("bad button".into()))?;
        if let Some(eis) = self.eis_input()? {
            return eis.button(button, pressed);
        }
        self.notify(
            "NotifyPointerButton",
            vec![Value::I32(code), Value::U32(pressed.into())],
            true,
        )
    }

    /// Smooth scrolling by `(dx, dy)` logical pixels (positive y scrolls down).
    pub fn scroll(&self, dx: f64, dy: f64) -> Result<(), Error> {
        self.need(DEVICE_POINTER)?;
        if let Some(eis) = self.eis_input()? {
            return match self.with_finger_scroll(|f| f.axis(dx, dy, false)) {
                Some(done) => done,
                None => eis.scroll(dx, dy),
            };
        }
        self.notify(
            "NotifyPointerAxis",
            vec![Value::F64(dx), Value::F64(dy)],
            false,
        )
    }

    /// Ends a smooth scroll sequence (lets kinetic scrolling start).
    pub fn scroll_stop(&self) -> Result<(), Error> {
        self.need(DEVICE_POINTER)?;
        if let Some(eis) = self.eis_input()? {
            return match self.with_finger_scroll(|f| f.axis(0.0, 0.0, true)) {
                Some(done) => done,
                None => eis.scroll_stop(),
            };
        }
        self.check_open()?;
        let body = vec![
            Value::path(&self.path),
            Value::dict([("finish", Value::Bool(true))]),
            Value::F64(0.0),
            Value::F64(0.0),
        ];
        self.bus
            .call_no_reply(Message::call(
                DEST,
                PATH,
                REMOTE_DESKTOP,
                "NotifyPointerAxis",
                body,
            ))
            .map_err(bus_error)
    }

    /// Scrolls by wheel clicks (positive scrolls down or right).
    pub fn scroll_discrete(&self, axis: Axis, steps: i32) -> Result<(), Error> {
        self.need(DEVICE_POINTER)?;
        let axis = match axis {
            Axis::Vertical => 0,
            Axis::Horizontal => 1,
        };
        if let Some(eis) = self.eis_input()? {
            let clicks = steps.saturating_mul(120);
            return match axis {
                0 => eis.scroll_discrete(0, clicks),
                _ => eis.scroll_discrete(clicks, 0),
            };
        }
        self.notify(
            "NotifyPointerAxisDiscrete",
            vec![Value::U32(axis), Value::I32(steps)],
            true,
        )
    }

    /// Presses or releases a key by evdev key code (for example 30 for A).
    pub fn key(&self, keycode: u32, pressed: bool) -> Result<(), Error> {
        self.need(DEVICE_KEYBOARD)?;
        let code = i32::try_from(keycode).map_err(|_| Error::Portal("bad key code".into()))?;
        if let Some(eis) = self.eis_input()? {
            return eis.key(keycode, pressed);
        }
        self.notify(
            "NotifyKeyboardKeycode",
            vec![Value::I32(code), Value::U32(pressed.into())],
            true,
        )
    }

    /// Presses or releases a key by X keysym.
    pub fn keysym(&self, keysym: u32, pressed: bool) -> Result<(), Error> {
        self.need(DEVICE_KEYBOARD)?;
        if let Some(eis) = self.eis_input()? {
            return eis.keysym(keysym, pressed);
        }
        self.notify(
            "NotifyKeyboardKeysym",
            vec![Value::I32(keysym as i32), Value::U32(pressed.into())],
            true,
        )
    }

    /// Sends a harmless first event to each allowed device: mutter loses the first events of a
    /// session while it creates its virtual devices. A pointer nudge there and back, and F24.
    pub(crate) fn warm_up_input(&self) {
        let mut sent = false;
        if self.devices & DEVICE_POINTER != 0 {
            sent |= self.pointer_move_relative(1.0, 0.0).is_ok();
            sent |= self.pointer_move_relative(-1.0, 0.0).is_ok();
        }
        if self.devices & DEVICE_KEYBOARD != 0 {
            sent |= self.key(KEY_F24, true).is_ok();
            sent |= self.key(KEY_F24, false).is_ok();
        }
        if sent {
            std::thread::sleep(DEVICE_WAKE);
        }
    }

    /// Types text exactly and in order.
    ///
    /// On KDE Plasma every printable character goes as a keysym: KWin gives a keysym the
    /// layout lacks a spare keycode of its own for that one press. Elsewhere ASCII goes as
    /// keysyms, and GNOME (mutter) silently drops keysyms that the active keyboard layout lacks,
    /// which includes every Vietnamese letter with a diacritic on common layouts, so other
    /// characters are pasted: the session takes the clipboard with that piece of text, presses
    /// a paste shortcut, waits until the application has fetched it, and puts the previous
    /// clipboard back at the end.
    ///
    /// The shortcut is Ctrl+Shift+V first, which terminals need (their Ctrl+V sends a control
    /// character to the program inside) and browsers treat as a plain paste; when the
    /// application does not ask for the text within a moment, Ctrl+V follows. Pasting needs the
    /// clipboard ([`Session::clipboard_available`]). Keysyms pass through the computer's input
    /// method, if one is active.
    ///
    /// With input through EIS (GNOME), every character the keyboard layout has is typed on its
    /// key, and the others go as text where the compositor offers EIS's text interface, else
    /// they are pasted.
    pub fn type_text(&self, text: &str) -> Result<(), Error> {
        self.need(DEVICE_KEYBOARD)?;
        let _one_at_a_time = lock(&self.typing);
        let eis = self.eis_input()?;
        let runs = if kwin_types_any_keysym() {
            split_plain(text, typed_on_kde)
        } else if let Some(eis) = eis {
            split_runs_with(text, |c| {
                typed_control(c) || !c.is_control() && eis.has_keysym(keysym_for(c))
            })
        } else {
            split_runs(text)
        };
        let as_text = eis.is_some_and(Eis::has_text);
        let needs_paste = !as_text && runs.iter().any(|r| matches!(r, Run::Paste(_)));
        if needs_paste && !self.clipboard_available() {
            return Err(Error::CannotType(
                "it has characters the keyboard layout may lack, and the desktop does not share \
                 its clipboard for pasting them"
                    .into(),
            ));
        }
        let saved = if needs_paste {
            self.saved_clipboard()
        } else {
            None
        };
        let result = runs.iter().try_for_each(|run| match run {
            Run::Keys(syms) => syms.iter().try_for_each(|&k| {
                self.keysym(k, true)?;
                self.keysym(k, false)
            }),
            Run::Paste(piece) => match eis {
                Some(eis) if as_text => eis.text(piece),
                _ => self.paste(piece),
            },
        });
        if let Some(old) = saved {
            if !old.is_empty() {
                let _ = self.set_clipboard(old);
            }
        }
        result
    }

    /// The whole current clipboard (every type), to put back after pasting; `None` when it
    /// cannot be read or is too large to keep.
    fn saved_clipboard(&self) -> Option<Vec<(String, Vec<u8>)>> {
        if self.clipboard_is_ours() {
            return Some(self.clipboard_offer());
        }
        let mut total = 0;
        let mut items = Vec::new();
        for mime in self.clipboard_mime_types() {
            let data = self.read_clipboard(&mime).ok()?;
            total += data.len();
            if total > SAVE_LIMIT {
                return None;
            }
            items.push((mime, data));
        }
        Some(items)
    }

    /// Presses `keys` (keysyms) together and releases them in reverse order.
    fn chord(&self, keys: &[u32]) -> Result<(), Error> {
        let mut pressed = 0;
        let mut result = Ok(());
        for &k in keys {
            result = self.keysym(k, true);
            if result.is_err() {
                break;
            }
            pressed += 1;
        }
        for &k in keys[..pressed].iter().rev() {
            let released = self.keysym(k, false);
            if result.is_ok() {
                result = released;
            }
        }
        result
    }

    /// The count of finished transfers once the clipboard's watchers have had their fetch.
    fn served_after_watchers(&self) -> u64 {
        let started = Instant::now();
        loop {
            let count = self.shared.clip.served();
            if !self.shared.clip.wait_served(count, WATCHERS_QUIET)
                || started.elapsed() >= WATCHERS_MAX
            {
                return self.shared.clip.served();
            }
        }
    }

    fn paste(&self, piece: &str) -> Result<(), Error> {
        self.set_clipboard_text(piece)?;
        let served = self.served_after_watchers();
        self.chord(&[XK_CONTROL_L, XK_SHIFT_L, XK_V])?;
        if !self.shared.clip.wait_served(served, SHIFT_PASTE_TIMEOUT) {
            self.chord(&[XK_CONTROL_L, XK_V])?;
            if !self.shared.clip.wait_served(served, PASTE_TIMEOUT) {
                return Err(Error::CannotType(
                    "the focused application did not take the pasted text (characters missing \
                     from the keyboard layout are pasted with Ctrl+Shift+V or Ctrl+V)"
                        .into(),
                ));
            }
        }
        std::thread::sleep(PASTE_SETTLE);
        Ok(())
    }
}

/// Whether the desktop behind the portal is KDE Plasma, whose KWin types any keysym: one the
/// keyboard layout lacks goes on a spare keycode that KWin maps to it for that press
/// (`org_kde_kwin_fake_input.keyboard_keysym`, which xdg-desktop-portal-kde forwards
/// `NotifyKeyboardKeysym` to). Mutter drops such keysyms instead.
fn kwin_types_any_keysym() -> bool {
    static KDE: OnceLock<bool> = OnceLock::new();
    *KDE.get_or_init(|| std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| names_kde(&d)))
}

/// Whether an `XDG_CURRENT_DESKTOP` value names KDE (and not GNOME as well).
fn names_kde(desktops: &str) -> bool {
    let has = |name: &str| desktops.split(':').any(|p| p.eq_ignore_ascii_case(name));
    has("kde") && !has("gnome")
}

/// The control characters that have a key of their own: Return, Tab and BackSpace.
fn typed_control(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\t' | '\u{8}')
}

/// What KWin types as keysyms: every character but control characters without a key.
fn typed_on_kde(c: char) -> bool {
    !c.is_control() || typed_control(c)
}

/// A piece of text to type: keysyms, or text to paste.
#[derive(Debug, PartialEq)]
enum Run {
    Keys(Vec<u32>),
    Paste(String),
}

/// Splits text into keysym runs (ASCII, which every Latin layout has, and Return, Tab,
/// BackSpace) and paste runs (everything else). CR LF counts as one Return. Short single-line
/// ASCII between two pasted pieces is pasted with them, so a Vietnamese sentence becomes one
/// paste rather than one per word.
fn split_runs(text: &str) -> Vec<Run> {
    split_runs_with(text, |c| {
        c.is_ascii_graphic() || c == ' ' || typed_control(c)
    })
}

/// As [`split_runs`], typing the characters `typed` accepts.
fn split_runs_with(text: &str, typed: impl Fn(char) -> bool) -> Vec<Run> {
    let mut merged: Vec<Run> = Vec::new();
    let mut runs = split_plain(text, typed).into_iter().peekable();
    while let Some(run) = runs.next() {
        let between = matches!(merged.last(), Some(Run::Paste(_)))
            && matches!(runs.peek(), Some(Run::Paste(_)));
        match (run, merged.last_mut()) {
            (Run::Keys(keys), Some(Run::Paste(p))) if between && keys.len() <= 32 => {
                let plain: Option<String> = keys
                    .iter()
                    .map(|&k| char::from_u32(k).filter(|c| c.is_ascii_graphic() || *c == ' '))
                    .collect();
                match plain {
                    Some(t) => p.push_str(&t),
                    None => merged.push(Run::Keys(keys)),
                }
            }
            (Run::Paste(more), Some(Run::Paste(p))) => p.push_str(&more),
            (run, _) => merged.push(run),
        }
    }
    merged
}

/// Splits text into keysym runs of the characters `typed` accepts and paste runs of the rest.
/// CR LF counts as one Return.
fn split_plain(text: &str, typed: impl Fn(char) -> bool) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut prev_cr = false;
    for c in text.chars() {
        if c == '\n' && prev_cr {
            prev_cr = false;
            continue;
        }
        prev_cr = c == '\r';
        match (typed(c), runs.last_mut()) {
            (true, Some(Run::Keys(k))) => k.push(keysym_for(c)),
            (true, _) => runs.push(Run::Keys(vec![keysym_for(c)])),
            (false, Some(Run::Paste(p))) => p.push(c),
            (false, _) => runs.push(Run::Paste(c.to_string())),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_splits_into_typed_and_pasted_runs() {
        assert_eq!(
            split_runs("Việt Nam\r\nok"),
            vec![
                Run::Keys(vec![0x56, 0x69]),
                Run::Paste("ệ".into()),
                Run::Keys(vec![0x74, 0x20, 0x4e, 0x61, 0x6d, XK_RETURN, 0x6f, 0x6b]),
            ]
        );
        assert_eq!(split_runs("đã"), vec![Run::Paste("đã".into())]);
        // ASCII between pasted pieces joins them; a line break does not.
        assert_eq!(
            split_runs("Tiếng Việt: ạ!\nx"),
            vec![
                Run::Keys(vec![0x54, 0x69]),
                Run::Paste("ếng Việt: ạ".into()),
                Run::Keys(vec![0x21, XK_RETURN, 0x78]),
            ]
        );
        assert_eq!(
            split_runs("ạ\nạ"),
            vec![
                Run::Paste("ạ".into()),
                Run::Keys(vec![XK_RETURN]),
                Run::Paste("ạ".into())
            ]
        );
        assert!(split_runs("").is_empty());
    }

    #[test]
    fn kde_types_every_printable_character() {
        let kde = |text| split_plain(text, typed_on_kde);
        assert_eq!(
            kde("Việt\r\nđ€"),
            vec![Run::Keys(vec![
                0x56,
                0x69,
                0x0100_1ec7,
                0x74,
                XK_RETURN,
                keysym_for('đ'),
                keysym_for('€'),
            ])]
        );
        // A control character without a key of its own is still pasted.
        assert_eq!(
            kde("a\u{1b}b"),
            vec![
                Run::Keys(vec![0x61]),
                Run::Paste("\u{1b}".into()),
                Run::Keys(vec![0x62]),
            ]
        );
        assert!(names_kde("KDE"));
        assert!(names_kde("ubuntu:kde"));
        assert!(!names_kde("ubuntu:GNOME"));
        assert!(!names_kde("GNOME:KDE"));
        assert!(!names_kde(""));
    }

    #[test]
    fn keysyms_for_text() {
        assert_eq!(keysym_for('a'), 0x61);
        assert_eq!(keysym_for('é'), 0xe9);
        assert_eq!(keysym_for('\n'), XK_RETURN);
        assert_eq!(keysym_for('\t'), XK_TAB);
        // Vietnamese: ạ has no legacy keysym, ư neither; ă has the legacy `abreve`.
        assert_eq!(keysym_for('ạ'), 0x0100_1ea1);
        assert_eq!(keysym_for('ư'), 0x0100_01b0);
        let abreve = keysym_for('ă');
        assert!(abreve == 0x1e3 || abreve == 0x0100_0103);
    }
}
