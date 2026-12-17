//! Sharing one window instead of a whole display: the window list, fitting a window to the
//! viewer's screen and restoring it afterwards, and aiming input at it.
//!
//! The system calls sit behind [`WindowSystem`]; the rules (fit, restore, when a press may go
//! out) are plain code over it. Only macOS has a live system; elsewhere the feature is absent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use polter_json::Object;

/// How long a released window waits before it is restored, so that a quick reconnect of the
/// viewer finds it as it was left instead of jumping back and forth.
pub const RESTORE_GRACE: Duration = Duration::from_secs(5);
/// A window whose size moved further than this from the fitted size, in points, was resized
/// by someone else and is not restored.
pub const USER_RESIZE_SLOP: f64 = 24.0;
/// Size tolerance of "the window took the size", in points.
const SIZE_SLOP: f64 = 2.0;
/// Narrowest or lowest window listed, in points.
pub const SMALLEST_LISTED: f64 = 60.0;
/// Smallest fit edge accepted from a viewer, in points.
const SMALLEST_FIT: f64 = 100.0;
/// How long a window frame read for pointer moves stays good.
const FRAME_CACHE: Duration = Duration::from_millis(100);
/// How long "the window is in front" stays good for further presses and keys.
const FOCUS_CACHE: Duration = Duration::from_millis(300);
/// Checks, and the wait between them, for a window being brought forward.
const FOCUS_CHECKS: u32 = 6;
const FOCUS_CHECK_PAUSE: Duration = Duration::from_millis(40);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A rectangle in global points (top-left origin).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl Rect {
    /// A rectangle from its origin and size.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn same_size(&self, other: &Rect, slop: f64) -> bool {
        (self.width - other.width).abs() <= slop && (self.height - other.height).abs() <= slop
    }

    fn same_origin(&self, other: &Rect, slop: f64) -> bool {
        (self.x - other.x).abs() <= slop && (self.y - other.y).abs() <= slop
    }

    fn contains(&self, other: &Rect) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.x + other.width <= self.x + self.width
            && other.y + other.height <= self.y + self.height
    }

    fn intersects(&self, other: &Rect) -> bool {
        other.x < self.x + self.width
            && self.x < other.x + other.width
            && other.y < self.y + self.height
            && self.y < other.y + other.height
    }

    /// The global point of a position normalized within this rectangle (`x * width`, as the
    /// drop probe maps it).
    pub fn point_at(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.x + x.clamp(0.0, 1.0) * self.width,
            self.y + y.clamp(0.0, 1.0) * self.height,
        )
    }

    /// A global point normalized within this rectangle, clamped to it.
    pub fn normalize(&self, (x, y): (f64, f64)) -> Option<(f64, f64)> {
        if !(self.width > 0.0 && self.height > 0.0) {
            return None;
        }
        Some((
            ((x - self.x) / self.width).clamp(0.0, 1.0),
            ((y - self.y) / self.height).clamp(0.0, 1.0),
        ))
    }
}

/// One window as the system lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    /// Window number.
    pub id: u32,
    /// Owning process.
    pub pid: i32,
    /// Owning app's name.
    pub app: String,
    /// Title; private, never logged.
    pub title: String,
    /// Frame in global points.
    pub frame: Rect,
    /// Display holding most of the window.
    pub display: u32,
    /// Shown on screen.
    pub on_screen: bool,
}

/// The system's windows, as the sharing rules need them.
pub trait WindowSystem: Send + Sync {
    /// Normal app windows on screen (layer 0, not tiny, not this app's), front to back.
    fn list(&self) -> Vec<WindowInfo>;
    /// One window, on screen or not; `None` once it is gone.
    fn window(&self, id: u32) -> Option<WindowInfo>;
    /// Area of a display that windows may use (no menu bar or Dock), in global points.
    fn visible_area(&self, display: u32) -> Option<Rect>;
    /// Bounds of a display in global points.
    fn display_bounds(&self, display: u32) -> Option<Rect>;
    /// Windows can be moved, resized and raised (Accessibility is granted).
    fn can_arrange(&self) -> bool;
    /// The window fills its own full-screen Space.
    fn is_full_screen(&self, window: &WindowInfo) -> bool;
    /// Moves and resizes a window; its frame afterwards, `None` when it could not be done.
    fn set_frame(&self, window: &WindowInfo, frame: Rect) -> Option<Rect>;
    /// The frontmost normal window of another app than this one: number, owner, frame.
    fn front_window(&self) -> Option<(u32, i32, Rect)>;
    /// Activates the window's app and raises the window; false when it could not.
    fn raise(&self, window: &WindowInfo) -> bool;
}

/// The frame a window gets for a viewer whose usable screen is `fit` points: the viewer's
/// size and shape, made smaller (keeping the shape) to fit the display's `visible` area, at the
/// window's current place moved as little as needed to stay inside that area.
pub fn fit_frame(fit: (f64, f64), visible: Rect, current: Rect) -> Rect {
    let (mut width, mut height) = fit;
    let scale = (visible.width / width)
        .min(visible.height / height)
        .min(1.0);
    width = (width * scale).floor();
    height = (height * scale).floor();
    let x = current
        .x
        .min(visible.x + visible.width - width)
        .max(visible.x);
    let y = current
        .y
        .min(visible.y + visible.height - height)
        .max(visible.y);
    Rect::new(x.round(), y.round(), width, height)
}

/// Reads a viewer's `windowFit` (`{"width","height"}` in points); `None` when absent or not
/// usable.
pub fn read_fit(body: &Object) -> Option<(f64, f64)> {
    let fit = body.object("windowFit")?;
    let (width, height) = (fit.double("width")?, fit.double("height")?);
    let usable = |v: f64| (SMALLEST_FIT..=100_000.0).contains(&v);
    (usable(width) && usable(height)).then_some((width, height))
}

/// Reads a window number given as a string (or a number, as older viewers sent it).
pub fn read_window_id(value: Option<&polter_json::Value>) -> Option<u32> {
    let value = value?;
    match value.as_str() {
        Some(text) => text.trim().parse().ok(),
        None => value.as_i64().and_then(|n| u32::try_from(n).ok()),
    }
}

/// What the answers say about a shared window.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowReport {
    /// The window.
    pub window: WindowInfo,
    /// Size now, in points.
    pub width: f64,
    /// Height now, in points.
    pub height: f64,
    /// The window took the viewer's size.
    pub resized: bool,
}

impl WindowReport {
    /// `{"id","app","title","width","height","resized"}`.
    pub fn to_json(&self) -> Object {
        polter_json::object! {
            "id" => self.window.id.to_string(),
            "app" => self.window.app.as_str(),
            "title" => self.window.title.as_str(),
            "width" => self.width.round() as i64,
            "height" => self.height.round() as i64,
            "resized" => self.resized,
        }
    }
}

/// The frame a window had before it was first fitted, and the one it was fitted to.
#[derive(Debug, Clone, Copy)]
struct Saved {
    original: Rect,
    fitted: Rect,
}

#[derive(Debug, Default)]
struct Share {
    users: usize,
    saved: Option<Saved>,
    generation: u64,
}

/// The windows sessions share: fits them, keeps their original frames and restores them once
/// no session shares them any more.
pub struct WindowShares {
    me: Weak<WindowShares>,
    system: Arc<dyn WindowSystem>,
    shares: Mutex<HashMap<u32, Share>>,
    grace: Duration,
}

impl WindowShares {
    /// Shares over `system`, restoring `grace` after the last session lets go.
    pub fn new(system: Arc<dyn WindowSystem>, grace: Duration) -> Arc<WindowShares> {
        Arc::new_cyclic(|me| WindowShares {
            me: me.clone(),
            system,
            shares: Mutex::new(HashMap::new()),
            grace,
        })
    }

    /// The system the shares work on.
    pub fn system(&self) -> &Arc<dyn WindowSystem> {
        &self.system
    }

    /// A session starts sharing window `id`, fitted to `fit` when given. `None` when the
    /// window is not open.
    pub fn share(&self, id: u32, fit: Option<(f64, f64)>) -> Option<WindowReport> {
        let window = self.system.window(id)?;
        {
            let mut shares = lock(&self.shares);
            let share = shares.entry(id).or_default();
            share.users += 1;
            share.generation += 1;
        }
        Some(self.fit(window, fit))
    }

    /// Fits a window a session already shares to a new `fit` (the viewer turned). `None` when
    /// the window is not open.
    pub fn refit(&self, id: u32, fit: Option<(f64, f64)>) -> Option<WindowReport> {
        let window = self.system.window(id)?;
        Some(self.fit(window, fit))
    }

    /// Whether a session shares window `id` now.
    pub fn is_shared(&self, id: u32) -> bool {
        lock(&self.shares).get(&id).is_some_and(|s| s.users > 0)
    }

    fn fit(&self, window: WindowInfo, fit: Option<(f64, f64)>) -> WindowReport {
        let unchanged = |window: WindowInfo| WindowReport {
            width: window.frame.width,
            height: window.frame.height,
            window,
            resized: false,
        };
        let Some(fit) = fit else {
            return unchanged(window);
        };
        if !self.system.can_arrange() || self.system.is_full_screen(&window) {
            return unchanged(window);
        }
        let Some(visible) = self.system.visible_area(window.display) else {
            return unchanged(window);
        };
        let target = fit_frame(fit, visible, window.frame);
        let before = window.frame;
        let original = {
            let mut shares = lock(&self.shares);
            let share = shares.entry(window.id).or_default();
            share.saved.map_or(before, |saved| saved.original)
        };
        let Some(after) = self.system.set_frame(&window, target) else {
            return unchanged(window);
        };
        if let Some(share) = lock(&self.shares).get_mut(&window.id) {
            share.saved = Some(Saved {
                original,
                fitted: after,
            });
        }
        let resized = after.same_size(&target, SIZE_SLOP) || !after.same_size(&before, SIZE_SLOP);
        WindowReport {
            width: after.width,
            height: after.height,
            window: WindowInfo {
                frame: after,
                ..window
            },
            resized,
        }
    }

    /// A session stopped sharing window `id`; the last one lets it be restored after the
    /// grace period.
    pub fn release(&self, id: u32) {
        let generation = {
            let mut shares = lock(&self.shares);
            let Some(share) = shares.get_mut(&id) else {
                return;
            };
            share.users = share.users.saturating_sub(1);
            if share.users > 0 {
                return;
            }
            share.generation += 1;
            share.generation
        };
        let weak = self.me.clone();
        let grace = self.grace;
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            if let Some(shares) = weak.upgrade() {
                shares.restore_if_idle(id, generation);
            }
        });
    }

    fn restore_if_idle(&self, id: u32, generation: u64) {
        let saved = {
            let mut shares = lock(&self.shares);
            match shares.get(&id) {
                Some(share) if share.users == 0 && share.generation == generation => {
                    shares.remove(&id).and_then(|share| share.saved)
                }
                _ => return,
            }
        };
        if let Some(saved) = saved {
            self.restore(id, saved);
        }
    }

    /// Puts every fitted window back at once (the host is quitting).
    pub fn restore_all(&self) {
        let saved: Vec<(u32, Saved)> = lock(&self.shares)
            .drain()
            .filter_map(|(id, share)| share.saved.map(|saved| (id, saved)))
            .collect();
        for (id, saved) in saved {
            self.restore(id, saved);
        }
    }

    /// Restores the original size, and the original place unless the window was moved, of a
    /// window still at its fitted size; a window resized meanwhile is left alone.
    fn restore(&self, id: u32, saved: Saved) {
        let Some(window) = self.system.window(id) else {
            return;
        };
        if !window.frame.same_size(&saved.fitted, USER_RESIZE_SLOP)
            || !self.system.can_arrange()
            || self.system.is_full_screen(&window)
        {
            return;
        }
        let (x, y) = if window.frame.same_origin(&saved.fitted, SIZE_SLOP) {
            (saved.original.x, saved.original.y)
        } else {
            (window.frame.x, window.frame.y)
        };
        let frame = Rect::new(x, y, saved.original.width, saved.original.height);
        let _ = self.system.set_frame(&window, frame);
    }
}

/// Aims a session's input at one shared window: reads its frame (briefly cached for moves)
/// and makes sure it is in front before a press or key goes out.
pub struct WindowAim {
    system: Arc<dyn WindowSystem>,
    id: u32,
    frame: Option<(Instant, Option<WindowInfo>)>,
    in_front_at: Option<Instant>,
}

impl WindowAim {
    /// Input aimed at window `id`.
    pub fn new(system: Arc<dyn WindowSystem>, id: u32) -> WindowAim {
        WindowAim {
            system,
            id,
            frame: None,
            in_front_at: None,
        }
    }

    /// The window now, or the reading of the last [`FRAME_CACHE`] unless `fresh`.
    pub fn window(&mut self, fresh: bool) -> Option<WindowInfo> {
        if let (false, Some((at, window))) = (fresh, &self.frame) {
            if at.elapsed() < FRAME_CACHE {
                return window.clone();
            }
        }
        let window = self.system.window(self.id);
        self.frame = Some((Instant::now(), window.clone()));
        window
    }

    /// The front window belongs to this one: it is this window, or a sheet, popover or
    /// panel of the same app over it. Menus are above the normal layer and never in the way.
    fn in_front(&self, window: &WindowInfo) -> bool {
        let Some((front, pid, frame)) = self.system.front_window() else {
            return false;
        };
        front == window.id
            || (pid == window.pid
                && (window.frame.contains(&frame)
                    || (window.frame.intersects(&frame)
                        && frame.width * frame.height < window.frame.width * window.frame.height)))
    }

    /// Brings the window forward when it is not in front; false when it cannot be.
    pub fn bring_forward(&mut self) -> bool {
        if self
            .in_front_at
            .is_some_and(|at| at.elapsed() < FOCUS_CACHE)
        {
            return true;
        }
        let Some(window) = self.window(true) else {
            return false;
        };
        let mut ready = self.in_front(&window);
        if !ready && self.system.raise(&window) {
            for _ in 0..FOCUS_CHECKS {
                std::thread::sleep(FOCUS_CHECK_PAUSE);
                if self.in_front(&window) {
                    ready = true;
                    break;
                }
            }
        }
        self.in_front_at = ready.then(Instant::now);
        ready
    }
}

#[cfg(target_os = "macos")]
impl polter_input::WindowTarget for WindowAim {
    fn frame(&mut self, fresh: bool) -> Option<objc2_core_foundation::CGRect> {
        let frame = self.window(fresh)?.frame;
        Some(objc2_core_foundation::CGRect::new(
            objc2_core_foundation::CGPoint::new(frame.x, frame.y),
            objc2_core_foundation::CGSize::new(frame.width, frame.height),
        ))
    }

    fn bring_forward(&mut self) -> bool {
        WindowAim::bring_forward(self)
    }
}

/// The live window system of this computer, when it has one.
#[cfg(target_os = "macos")]
pub fn live() -> Option<Arc<dyn WindowSystem>> {
    static LIVE: std::sync::OnceLock<Arc<dyn WindowSystem>> = std::sync::OnceLock::new();
    Some(LIVE.get_or_init(|| Arc::new(mac::MacWindows)).clone())
}

/// The live window system of this computer, when it has one.
#[cfg(not(target_os = "macos"))]
pub fn live() -> Option<Arc<dyn WindowSystem>> {
    None
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSScreen};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        kCGNullWindowID, CGDisplayBounds, CGError, CGGetActiveDisplayList, CGWindowListOption,
    };
    use objc2_foundation::{NSNumber, NSString};
    use polter_transfer::ax::{self, AxElement};

    use super::{Rect, WindowInfo, WindowSystem, SMALLEST_LISTED};

    /// Seconds each Accessibility call may wait for the window's app.
    const AX_LIMIT_SECS: f32 = 0.5;

    pub(super) struct MacWindows;

    fn rect(r: CGRect) -> Rect {
        Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
    }

    fn own_pid() -> i32 {
        std::process::id() as i32
    }

    fn active_displays() -> Vec<u32> {
        let mut ids = [0u32; 16];
        let mut count = 0u32;
        // SAFETY: room for 16 ids and a valid count pointer.
        let status = unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) };
        if status != CGError::Success {
            return Vec::new();
        }
        ids[..count as usize].to_vec()
    }

    /// The display holding most of `frame`.
    fn display_of(frame: &Rect) -> u32 {
        active_displays()
            .into_iter()
            .map(|id| {
                let b = rect(CGDisplayBounds(id));
                let w = (frame.x + frame.width).min(b.x + b.width) - frame.x.max(b.x);
                let h = (frame.y + frame.height).min(b.y + b.height) - frame.y.max(b.y);
                (id, w.max(0.0) * h.max(0.0))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(0, |(id, _)| id)
    }

    fn info(entry: &polter_transfer::WindowInfo) -> Option<WindowInfo> {
        let frame = rect(entry.bounds?);
        Some(WindowInfo {
            id: u32::try_from(entry.number?).ok()?,
            pid: entry.owner_pid?,
            app: entry
                .owner_name
                .clone()
                .unwrap_or_default()
                .trim()
                .to_string(),
            title: entry.title.clone().unwrap_or_default(),
            display: display_of(&frame),
            frame,
            on_screen: entry.on_screen,
        })
    }

    fn is_normal(entry: &polter_transfer::WindowInfo) -> bool {
        entry.layer == Some(0)
            && entry.owner_pid.is_some_and(|pid| pid != own_pid())
            && entry.alpha.is_none_or(|alpha| alpha > 0.0)
            && entry.bounds.is_some_and(|b| {
                b.size.width >= SMALLEST_LISTED && b.size.height >= SMALLEST_LISTED
            })
    }

    /// The Accessibility element of window `window`: by window number, else by frame.
    fn ax_window(window: &WindowInfo) -> Option<AxElement> {
        let app = AxElement::application(window.pid, AX_LIMIT_SECS)?;
        let candidates = app.elements_attribute(ax::K_AX_WINDOWS);
        let mut by_frame = None;
        for candidate in candidates {
            match candidate.window_number() {
                Some(number) if number == window.id => return Some(candidate),
                Some(_) => continue,
                None => {}
            }
            let same = candidate.frame().is_some_and(|(origin, size)| {
                (origin.x - window.frame.x).abs() < 1.0
                    && (origin.y - window.frame.y).abs() < 1.0
                    && (size.width - window.frame.width).abs() < 1.0
                    && (size.height - window.frame.height).abs() < 1.0
            });
            if same && by_frame.is_none() {
                by_frame = Some(candidate);
            }
        }
        by_frame
    }

    /// Runs `f` on the main thread (AppKit's screens live there).
    fn on_main<R: Send>(f: impl FnOnce(MainThreadMarker) -> R + Send) -> R {
        if let Some(mtm) = MainThreadMarker::new() {
            return f(mtm);
        }
        let mut out = None;
        let slot = &mut out;
        dispatch2::DispatchQueue::main().exec_sync(move || {
            // SAFETY: the main queue runs on the main thread.
            *slot = Some(f(unsafe { MainThreadMarker::new_unchecked() }));
        });
        out.expect("the main queue ran the job")
    }

    impl WindowSystem for MacWindows {
        fn list(&self) -> Vec<WindowInfo> {
            polter_transfer::window_list()
                .unwrap_or_default()
                .iter()
                .filter(|entry| is_normal(entry))
                .filter_map(info)
                .filter(|window| !window.app.is_empty())
                .collect()
        }

        fn window(&self, id: u32) -> Option<WindowInfo> {
            polter_transfer::window_list_with(CGWindowListOption::OptionIncludingWindow, id)?
                .iter()
                .filter(|entry| entry.number == Some(i64::from(id)))
                .find_map(info)
        }

        fn visible_area(&self, display: u32) -> Option<Rect> {
            on_main(move |mtm| {
                let screens = NSScreen::screens(mtm);
                let primary_height = screens.firstObject()?.frame().size.height;
                let key = NSString::from_str("NSScreenNumber");
                let screen = screens.iter().find(|screen| {
                    screen
                        .deviceDescription()
                        .objectForKey(&key)
                        .and_then(|v| v.downcast::<NSNumber>().ok())
                        .is_some_and(|n| n.unsignedIntValue() == display)
                })?;
                let visible = screen.visibleFrame();
                Some(Rect::new(
                    visible.origin.x,
                    primary_height - visible.origin.y - visible.size.height,
                    visible.size.width,
                    visible.size.height,
                ))
            })
        }

        fn display_bounds(&self, display: u32) -> Option<Rect> {
            let bounds = rect(CGDisplayBounds(display));
            (bounds.width > 0.0 && bounds.height > 0.0).then_some(bounds)
        }

        fn can_arrange(&self) -> bool {
            ax::is_process_trusted()
        }

        fn is_full_screen(&self, window: &WindowInfo) -> bool {
            ax_window(window).and_then(|w| w.bool_attribute(ax::K_AX_FULL_SCREEN)) == Some(true)
        }

        fn set_frame(&self, window: &WindowInfo, frame: Rect) -> Option<Rect> {
            let element = ax_window(window)?;
            let origin = CGPoint::new(frame.x, frame.y);
            // Move first so the new size fits where it lands, and again in case the size
            // pushed the window back.
            element.set_position(origin);
            let sized = element.set_size(CGSize::new(frame.width, frame.height));
            element.set_position(origin);
            let (origin, size) = element.frame()?;
            if !sized && (size.width - window.frame.width).abs() < 1.0 {
                return None;
            }
            Some(Rect::new(origin.x, origin.y, size.width, size.height))
        }

        fn front_window(&self) -> Option<(u32, i32, Rect)> {
            let option =
                CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
            polter_transfer::window_list_with(option, kCGNullWindowID)?
                .iter()
                .filter(|entry| is_normal(entry))
                .find_map(|entry| {
                    Some((
                        u32::try_from(entry.number?).ok()?,
                        entry.owner_pid?,
                        rect(entry.bounds?),
                    ))
                })
        }

        fn raise(&self, window: &WindowInfo) -> bool {
            let Some(app) =
                NSRunningApplication::runningApplicationWithProcessIdentifier(window.pid)
            else {
                return false;
            };
            if let Some(element) = ax_window(window) {
                if element.bool_attribute(ax::K_AX_MINIMIZED) == Some(true) {
                    element.set_bool(ax::K_AX_MINIMIZED, false);
                }
                element.perform(ax::K_AX_RAISE);
            }
            #[allow(deprecated)]
            app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A window system on a table; records frames set and raises.
    #[derive(Default)]
    struct FakeWindows {
        windows: Mutex<Vec<WindowInfo>>,
        visible: Option<Rect>,
        arrange: bool,
        full_screen: bool,
        /// Smallest size a window accepts.
        smallest: (f64, f64),
        front: Mutex<Option<(u32, i32, Rect)>>,
        raise_brings_front: bool,
        sets: Mutex<Vec<Rect>>,
        lookups: AtomicUsize,
        raises: AtomicUsize,
    }

    impl FakeWindows {
        fn with(window: WindowInfo) -> FakeWindows {
            FakeWindows {
                windows: Mutex::new(vec![window]),
                visible: Some(Rect::new(0.0, 25.0, 1512.0, 920.0)),
                arrange: true,
                smallest: (200.0, 100.0),
                ..FakeWindows::default()
            }
        }

        fn frame(&self, id: u32) -> Rect {
            lock(&self.windows)
                .iter()
                .find(|w| w.id == id)
                .unwrap()
                .frame
        }

        fn user_sets(&self, id: u32, frame: Rect) {
            for w in lock(&self.windows).iter_mut() {
                if w.id == id {
                    w.frame = frame;
                }
            }
        }
    }

    impl WindowSystem for FakeWindows {
        fn list(&self) -> Vec<WindowInfo> {
            lock(&self.windows).clone()
        }
        fn window(&self, id: u32) -> Option<WindowInfo> {
            self.lookups.fetch_add(1, Ordering::SeqCst);
            lock(&self.windows).iter().find(|w| w.id == id).cloned()
        }
        fn visible_area(&self, _display: u32) -> Option<Rect> {
            self.visible
        }
        fn display_bounds(&self, _display: u32) -> Option<Rect> {
            Some(Rect::new(0.0, 0.0, 1512.0, 982.0))
        }
        fn can_arrange(&self) -> bool {
            self.arrange
        }
        fn is_full_screen(&self, _window: &WindowInfo) -> bool {
            self.full_screen
        }
        fn set_frame(&self, window: &WindowInfo, frame: Rect) -> Option<Rect> {
            let taken = Rect::new(
                frame.x,
                frame.y,
                frame.width.max(self.smallest.0),
                frame.height.max(self.smallest.1),
            );
            lock(&self.sets).push(taken);
            self.user_sets(window.id, taken);
            Some(taken)
        }
        fn front_window(&self) -> Option<(u32, i32, Rect)> {
            *lock(&self.front)
        }
        fn raise(&self, window: &WindowInfo) -> bool {
            self.raises.fetch_add(1, Ordering::SeqCst);
            if self.raise_brings_front {
                *lock(&self.front) = Some((window.id, window.pid, window.frame));
            }
            true
        }
    }

    fn terminal() -> WindowInfo {
        WindowInfo {
            id: 7,
            pid: 42,
            app: "Ghostty".into(),
            title: "~/work".into(),
            frame: Rect::new(300.0, 100.0, 1200.0, 800.0),
            display: 1,
            on_screen: true,
        }
    }

    #[test]
    fn fit_keeps_the_viewer_shape_inside_the_visible_area() {
        let visible = Rect::new(0.0, 25.0, 1512.0, 920.0);
        let current = Rect::new(300.0, 100.0, 1200.0, 800.0);
        // A phone in landscape fits as it is, where the window is.
        assert_eq!(
            fit_frame((844.0, 390.0), visible, current),
            Rect::new(300.0, 100.0, 844.0, 390.0)
        );
        assert_eq!(
            fit_frame((390.0, 844.0), visible, current),
            Rect::new(300.0, 100.0, 390.0, 844.0)
        );
        // In portrait a window lower down has too little room below it: it moves up.
        let lower = Rect::new(300.0, 300.0, 1200.0, 600.0);
        assert_eq!(
            fit_frame((390.0, 844.0), visible, lower),
            Rect::new(300.0, 101.0, 390.0, 844.0)
        );
        // Larger than the display: scaled down, same shape, moved inside the area.
        let big = fit_frame((2000.0, 1000.0), visible, current);
        assert_eq!(big, Rect::new(0.0, 100.0, 1512.0, 756.0));
        // A window left of the area comes back inside it.
        let off = fit_frame(
            (844.0, 390.0),
            visible,
            Rect::new(-500.0, 900.0, 300.0, 300.0),
        );
        assert_eq!(off, Rect::new(0.0, 555.0, 844.0, 390.0));
    }

    #[test]
    fn window_points_map_onto_the_display() {
        let window = Rect::new(100.0, 50.0, 400.0, 200.0);
        let display = Rect::new(0.0, 0.0, 1000.0, 500.0);
        assert_eq!(window.point_at(0.5, 0.5), (300.0, 150.0));
        assert_eq!(
            display.normalize(window.point_at(0.5, 0.5)),
            Some((0.3, 0.3))
        );
        assert_eq!(display.normalize((-5.0, 900.0)), Some((0.0, 1.0)));
        assert_eq!(Rect::default().normalize((1.0, 1.0)), None);
    }

    #[test]
    fn fit_reads_only_usable_sizes() {
        let body = |text: &str| polter_json::parse_object(text.as_bytes()).unwrap();
        assert_eq!(
            read_fit(&body(r#"{"windowFit":{"width":844,"height":390.5}}"#)),
            Some((844.0, 390.5))
        );
        assert_eq!(read_fit(&body(r#"{}"#)), None);
        assert_eq!(read_fit(&body(r#"{"windowFit":{"width":844}}"#)), None);
        assert_eq!(
            read_fit(&body(r#"{"windowFit":{"width":10,"height":390}}"#)),
            None
        );
        assert_eq!(read_window_id(Some(&"123".into())), Some(123));
        assert_eq!(read_window_id(Some(&polter_json::Value::from(9))), Some(9));
        assert_eq!(read_window_id(Some(&"x".into())), None);
        assert_eq!(read_window_id(None), None);
    }

    #[test]
    fn sharing_fits_and_refits_without_losing_the_original_frame() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(30));
        assert!(shares.share(99, Some((844.0, 390.0))).is_none());
        let report = shares.share(7, Some((844.0, 390.0))).unwrap();
        assert!(report.resized);
        assert_eq!((report.width, report.height), (844.0, 390.0));
        assert_eq!(report.to_json().str("id"), Some("7"), "the id is a string");
        // The phone turns: refit; the window refuses to be narrower than 200 points.
        let report = shares.refit(7, Some((150.0, 300.0))).unwrap();
        assert_eq!((report.width, report.height), (200.0, 300.0));
        assert!(report.resized);
        assert!(shares.is_shared(7));
        shares.release(7);
        assert!(!shares.is_shared(7));
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), Rect::new(300.0, 100.0, 1200.0, 800.0));
    }

    #[test]
    fn a_window_resized_by_the_user_is_not_restored() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(30));
        shares.share(7, Some((844.0, 390.0))).unwrap();
        system.user_sets(7, Rect::new(300.0, 100.0, 1000.0, 700.0));
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), Rect::new(300.0, 100.0, 1000.0, 700.0));
    }

    #[test]
    fn a_moved_window_gets_its_size_back_where_it_is() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(30));
        shares.share(7, Some((844.0, 390.0))).unwrap();
        system.user_sets(7, Rect::new(10.0, 40.0, 844.0, 390.0));
        shares.restore_all();
        assert_eq!(system.frame(7), Rect::new(10.0, 40.0, 1200.0, 800.0));
    }

    #[test]
    fn a_quick_reconnect_keeps_the_window_fitted() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(80));
        shares.share(7, Some((844.0, 390.0))).unwrap();
        shares.release(7);
        std::thread::sleep(Duration::from_millis(20));
        shares.share(7, Some((844.0, 390.0))).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(system.frame(7), Rect::new(300.0, 100.0, 844.0, 390.0));
        // Two sessions on one window: only the last release restores it.
        shares.share(7, None).unwrap();
        shares.release(7);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(system.frame(7).width, 844.0);
        shares.release(7);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(system.frame(7), Rect::new(300.0, 100.0, 1200.0, 800.0));
        assert_eq!(lock(&system.sets).len(), 3);
    }

    #[test]
    fn no_resize_without_accessibility_in_full_screen_or_without_a_fit() {
        let mut fake = FakeWindows::with(terminal());
        fake.arrange = false;
        let system = Arc::new(fake);
        let shares = WindowShares::new(system.clone(), Duration::from_millis(10));
        let report = shares.share(7, Some((844.0, 390.0))).unwrap();
        assert!(!report.resized);
        assert_eq!((report.width, report.height), (1200.0, 800.0));

        let mut fake = FakeWindows::with(terminal());
        fake.full_screen = true;
        let system = Arc::new(fake);
        let shares = WindowShares::new(system.clone(), Duration::from_millis(10));
        assert!(!shares.share(7, Some((844.0, 390.0))).unwrap().resized);

        let system = Arc::new(FakeWindows::with(terminal()));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(10));
        assert!(!shares.share(7, None).unwrap().resized);
        assert!(lock(&system.sets).is_empty());
        // Nothing was fitted, so nothing is restored.
        shares.restore_all();
        assert!(lock(&system.sets).is_empty());
    }

    #[test]
    fn a_window_that_refuses_the_size_reports_it() {
        let mut fake = FakeWindows::with(terminal());
        fake.smallest = (1200.0, 800.0);
        let shares = WindowShares::new(Arc::new(fake), Duration::from_millis(10));
        let report = shares.share(7, Some((844.0, 390.0))).unwrap();
        assert!(!report.resized);
        assert_eq!((report.width, report.height), (1200.0, 800.0));
    }

    #[test]
    fn aim_caches_frames_for_moves_but_not_for_presses() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let mut aim = WindowAim::new(system.clone(), 7);
        aim.window(false);
        aim.window(false);
        assert_eq!(system.lookups.load(Ordering::SeqCst), 1);
        system.user_sets(7, Rect::new(0.0, 0.0, 500.0, 500.0));
        assert_eq!(aim.window(false).unwrap().frame.width, 1200.0);
        assert_eq!(aim.window(true).unwrap().frame.width, 500.0);
        assert_eq!(system.lookups.load(Ordering::SeqCst), 2);
        lock(&system.windows).clear();
        assert!(aim.window(true).is_none());
    }

    #[test]
    fn presses_go_out_when_the_window_or_its_sheet_is_in_front() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let mut aim = WindowAim::new(system.clone(), 7);
        *lock(&system.front) = Some((7, 42, terminal().frame));
        assert!(aim.bring_forward());
        // A sheet of the same app over the window counts as the window.
        let mut aim = WindowAim::new(system.clone(), 7);
        *lock(&system.front) = Some((8, 42, Rect::new(500.0, 120.0, 400.0, 200.0)));
        assert!(aim.bring_forward());
        assert_eq!(system.raises.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_window_behind_another_app_is_raised_or_the_press_dropped() {
        let mut fake = FakeWindows::with(terminal());
        fake.raise_brings_front = true;
        let system = Arc::new(fake);
        *lock(&system.front) = Some((3, 9, Rect::new(0.0, 0.0, 1512.0, 982.0)));
        let mut aim = WindowAim::new(system.clone(), 7);
        assert!(aim.bring_forward());
        assert_eq!(system.raises.load(Ordering::SeqCst), 1);
        // Within the cache no more checks are made.
        *lock(&system.front) = None;
        assert!(aim.bring_forward());
        assert_eq!(system.raises.load(Ordering::SeqCst), 1);

        // Another window of the same app, larger than ours, is in front and stays there.
        let system = Arc::new(FakeWindows::with(terminal()));
        *lock(&system.front) = Some((8, 42, Rect::new(0.0, 0.0, 1512.0, 982.0)));
        let mut aim = WindowAim::new(system.clone(), 7);
        assert!(!aim.bring_forward());
        assert_eq!(system.raises.load(Ordering::SeqCst), 1);
        // A closed window cannot come forward.
        lock(&system.windows).clear();
        let mut aim = WindowAim::new(system.clone(), 7);
        assert!(!aim.bring_forward());
    }
}
