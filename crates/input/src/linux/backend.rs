//! The seam between the input session and a display server: one [`Injector`] per kind of
//! desktop, shared by every session of the process (on Windows the `SendInput` one).

use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use polter_desktop::{Desktop, Output};

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Button {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

impl Button {
    /// The button for a DOM button number: 0 left, 1 middle, 2 right, 3 back, 4 forward.
    pub(crate) fn from_dom(dom: i64) -> Option<Button> {
        match dom {
            0 => Some(Button::Left),
            1 => Some(Button::Middle),
            2 => Some(Button::Right),
            3 => Some(Button::Back),
            4 => Some(Button::Forward),
            _ => None,
        }
    }
}

/// A scroll, in DOM direction: positive `dy` shows content further down, positive `dx`
/// content further right (the direction the macOS host scrolls for the same message).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Scroll {
    /// Pixel deltas, from a trackpad or a smooth wheel.
    Smooth { dx: f64, dy: f64 },
    /// Whole wheel notches.
    Steps { dx: i32, dy: i32 },
}

/// Injection into one display server. Every call returns `Err` once the connection is unusable;
/// the caller then drops the injector and opens a new one.
pub(crate) trait Injector: Send {
    /// Moves the pointer to `(x, y)` in logical coordinates inside `output`; `all` is every
    /// output of the desktop.
    fn move_pointer(
        &mut self,
        output: &Output,
        all: &[Output],
        x: f64,
        y: f64,
    ) -> Result<(), String>;
    /// Moves the pointer to `(x, y)` in the picture pixels of a window the desktop streams on
    /// its own (a window picked in the portal's dialog), by the number it is shared under.
    fn move_in_window(&mut self, _window: u32, _x: f64, _y: f64) -> Result<(), String> {
        Err("This desktop cannot aim the pointer at a single window.".into())
    }
    /// Presses or releases a button at the pointer.
    fn button(&mut self, button: Button, down: bool) -> Result<(), String>;
    /// Scrolls at the pointer.
    fn scroll(&mut self, scroll: Scroll) -> Result<(), String>;
    /// Ends the smooth scroll under way, if any, so applications know the fingers lifted (and
    /// may start kinetic scrolling).
    fn scroll_stop(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Presses or releases a key, by evdev code.
    fn key(&mut self, evdev: u32, down: bool) -> Result<(), String>;
    /// Types text exactly, whatever the keyboard layout.
    fn text(&mut self, text: &str) -> Result<(), String>;
    /// Turns Caps Lock on or off when it is not so already; nothing where its state is unknown.
    fn set_caps_lock(&mut self, _on: bool) -> Result<(), String> {
        Ok(())
    }
    /// Releases every key and button this injector holds.
    fn release_all(&mut self) -> Result<(), String>;
    /// Housekeeping, called every [`MAINTAIN_INTERVAL`] (gives back borrowed keycodes after a
    /// pause, ends a smooth scroll that went quiet).
    fn maintain(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Why the system dropped the events of the last calls without an error, if it did: on
    /// Windows an elevated foreground window or a secure desktop. Asking clears it.
    fn take_blocked(&mut self) -> Option<String> {
        None
    }
}

/// A smooth scroll under way: which axes moved (horizontal, vertical) and when it last moved.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FingerScroll {
    moved: Option<(Instant, [bool; 2])>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl FingerScroll {
    /// Notes smooth movement along the axes whose delta is not zero.
    pub(crate) fn note(&mut self, dx: f64, dy: f64, now: Instant) {
        let before = self.moved.map(|(_, axes)| axes).unwrap_or_default();
        let axes = [before[0] || dx != 0.0, before[1] || dy != 0.0];
        if axes != [false, false] {
            self.moved = Some((now, axes));
        }
    }

    /// Whether the scroll has had no movement for [`SCROLL_QUIET`] by `now`.
    pub(crate) fn quiet(&self, now: Instant) -> bool {
        self.moved
            .is_some_and(|(at, _)| now.saturating_duration_since(at) >= SCROLL_QUIET)
    }

    /// Ends the scroll: the axes that moved, `None` when no scroll was under way.
    pub(crate) fn finish(&mut self) -> Option<[bool; 2]> {
        self.moved.take().map(|(_, axes)| axes)
    }
}

/// The virtual-desktop pixel of a logical point `(x, y)` of `output`. Outputs on Windows have
/// their origin in physical pixels and their size in logical ones.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn output_pixel(output: &Output, x: f64, y: f64) -> (i32, i32) {
    let along = |v: f64, logical: u32, pixels: u32| -> i32 {
        let span = f64::from(logical.saturating_sub(1).max(1));
        let f = if v.is_finite() {
            (v / span).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (f * f64::from(pixels.saturating_sub(1))).round() as i32
    };
    (
        output
            .x
            .saturating_add(along(x, output.width, output.pixel_width)),
        output
            .y
            .saturating_add(along(y, output.height, output.pixel_height)),
    )
}

/// How often [`Injector::maintain`] runs.
const MAINTAIN_INTERVAL: Duration = Duration::from_millis(100);
/// A smooth scroll with no new movement for this long has ended.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const SCROLL_QUIET: Duration = Duration::from_millis(150);

/// The injector shared by the sessions of the process.
pub(crate) type SharedInjector = Arc<Mutex<Box<dyn Injector>>>;
type WeakInjector = Weak<Mutex<Box<dyn Injector>>>;

static SHARED: Mutex<Option<WeakInjector>> = Mutex::new(None);

pub(crate) fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens an injector for a desktop.
fn open(desktop: &Desktop) -> Result<Box<dyn Injector>, String> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => Ok(Box::new(super::x11::X11Injector::open()?)),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => Ok(Box::new(super::wayland::WaylandInjector::open()?)),
        #[cfg(target_os = "linux")]
        Desktop::Portal => Ok(Box::new(super::portal::PortalInjector::open()?)),
        #[cfg(target_os = "windows")]
        Desktop::Windows => Ok(Box::new(crate::windows::WinInjector::new())),
        Desktop::Unsupported(why) => Err(why.clone()),
    }
}

/// The process's injector, opened on first use.
pub(crate) fn shared() -> Result<SharedInjector, String> {
    let mut slot = lock(&SHARED);
    if let Some(live) = slot.as_ref().and_then(Weak::upgrade) {
        return Ok(live);
    }
    let injector: SharedInjector = Arc::new(Mutex::new(open(&polter_desktop::detect())?));
    *slot = Some(Arc::downgrade(&injector));
    let weak = Arc::downgrade(&injector);
    let _ = std::thread::Builder::new()
        .name("input-maintain".into())
        .spawn(move || loop {
            std::thread::sleep(MAINTAIN_INTERVAL);
            let Some(injector) = weak.upgrade() else {
                return;
            };
            let _ = lock(&injector).maintain();
        });
    Ok(injector)
}

/// Forgets a broken injector so the next [`shared`] call opens a new one.
pub(crate) fn discard(broken: &SharedInjector) {
    let mut slot = lock(&SHARED);
    if slot
        .as_ref()
        .and_then(Weak::upgrade)
        .is_some_and(|live| Arc::ptr_eq(&live, broken))
    {
        *slot = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(x: i32, y: i32, width: u32, height: u32, scale: u32) -> Output {
        Output {
            id: 1,
            name: "DISPLAY2".into(),
            x,
            y,
            width,
            height,
            pixel_width: width * scale,
            pixel_height: height * scale,
            refresh_mhz: 60_000,
            primary: false,
        }
    }

    #[test]
    fn logical_points_become_desktop_pixels() {
        // 2560 x 1440 pixels at 200 % left of the primary display.
        let o = output(-2560, 0, 1280, 720, 2);
        assert_eq!(output_pixel(&o, 0.0, 0.0), (-2560, 0));
        assert_eq!(output_pixel(&o, 1279.0, 719.0), (-1, 1439));
        assert_eq!(output_pixel(&o, 639.5, 359.5), (-1280, 720));
        assert_eq!(output_pixel(&o, 5000.0, -3.0), (-1, 0));
        assert_eq!(output_pixel(&o, f64::NAN, f64::INFINITY), (-2560, 0));
        let one = output(0, 0, 1, 1, 1);
        assert_eq!(output_pixel(&one, 0.0, 0.0), (0, 0));
    }

    #[test]
    fn a_smooth_scroll_ends_after_a_quiet_moment() {
        let start = Instant::now();
        let mut finger = FingerScroll::default();
        assert!(!finger.quiet(start + SCROLL_QUIET));
        assert_eq!(finger.finish(), None);
        // Zero deltas do not start a scroll.
        finger.note(0.0, 0.0, start);
        assert_eq!(finger.finish(), None);

        finger.note(0.0, 4.0, start);
        finger.note(-2.0, 0.0, start + Duration::from_millis(100));
        assert!(!finger.quiet(start + SCROLL_QUIET));
        assert!(finger.quiet(start + Duration::from_millis(100) + SCROLL_QUIET));
        assert_eq!(finger.finish(), Some([true, true]));
        assert!(!finger.quiet(start + SCROLL_QUIET * 10));
        assert_eq!(finger.finish(), None);

        finger.note(0.0, 1.0, start);
        assert_eq!(finger.finish(), Some([false, true]));
    }
}
