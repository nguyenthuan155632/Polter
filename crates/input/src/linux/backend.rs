//! The seam between the input session and a display server: one [`Injector`] per kind of
//! desktop, shared by every session of the process.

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
        Desktop::X11 => Ok(Box::new(super::x11::X11Injector::open()?)),
        Desktop::Wlroots => Ok(Box::new(super::wayland::WaylandInjector::open()?)),
        Desktop::Portal => Ok(Box::new(super::portal::PortalInjector::open()?)),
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
