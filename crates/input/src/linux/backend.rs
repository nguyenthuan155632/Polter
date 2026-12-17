//! The seam between the input session and a display server: one [`Injector`] per kind of
//! desktop, shared by every session of the process (on Windows the `SendInput` one).

use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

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
    /// Presses or releases a button at the pointer.
    fn button(&mut self, button: Button, down: bool) -> Result<(), String>;
    /// Scrolls at the pointer.
    fn scroll(&mut self, scroll: Scroll) -> Result<(), String>;
    /// Presses or releases a key, by evdev code.
    fn key(&mut self, evdev: u32, down: bool) -> Result<(), String>;
    /// Types text exactly, whatever the keyboard layout.
    fn text(&mut self, text: &str) -> Result<(), String>;
    /// Releases every key and button this injector holds.
    fn release_all(&mut self) -> Result<(), String>;
    /// Housekeeping, called about twice a second (gives back borrowed keycodes after a pause).
    fn maintain(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Why the system dropped the events of the last calls without an error, if it did: on
    /// Windows an elevated foreground window or a secure desktop. Asking clears it.
    fn take_blocked(&mut self) -> Option<String> {
        None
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
            std::thread::sleep(Duration::from_millis(500));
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
}
