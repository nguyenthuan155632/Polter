//! Sharing one window instead of a whole display: the window list, fitting a window to the
//! viewer's screen and restoring it afterwards, and aiming input at it.
//!
//! A window that needs more room than its own display has can be given a virtual display for
//! the time it is shared ([`RoomDisplays`], [`choose_place`]).
//!
//! The system calls sit behind [`WindowSystem`]; the rules (fit, restore, when a press may go
//! out) are plain code over it. macOS and Linux under X11 (an EWMH window manager, in
//! `window_x11.rs`) have a live system; elsewhere the feature is absent.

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
/// How far a tab's left edge and width may be from the tab it replaced, in points.
const TAB_SIDE_SLOP: f64 = 2.0;
/// How far a tab's top and bottom edges may be from the tab it replaced, in points (the tab
/// bar comes and goes with the second tab).
const TAB_EDGE_SLOP: f64 = 40.0;
/// Old window numbers remembered as moved to another tab.
const MOVES_KEPT: usize = 64;
/// A fit that comes out smaller than this share of the size asked for on the window's own
/// display is worth a virtual display; one that gains less than the same share is not.
pub const ROOM_SHORTFALL: f64 = 0.9;
/// Points a room display has beyond the longest side fitted to it: its menu bar, and slack
/// for the Dock should it move there.
pub const ROOM_MARGIN: f64 = 96.0;
/// Room display sides are a multiple of this many points.
const ROOM_STEP: u32 = 16;
/// Menu bar height assumed on a display whose visible area the system does not tell yet.
const MENU_BAR_GUESS: f64 = 40.0;
/// Tries at moving a window onto a virtual display, and the wait between them (a display made
/// a moment ago may not take windows yet).
const ROOM_LAND_TRIES: u32 = 3;
const ROOM_LAND_PAUSE: Duration = Duration::from_millis(100);
/// Tries at removing the room display, one grace period apart (it is not removed while the
/// displays are being changed).
const ROOM_DROP_TRIES: u32 = 5;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Two windows belong to the same app: the same owner, when it is known (0 is unknown, as for
/// an X11 window without `_NET_WM_PID`).
fn same_app(a: i32, b: i32) -> bool {
    a != 0 && a == b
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
    /// Area the window's own frame may take when it is fitted: its display's visible area,
    /// less whatever the system draws around the frame (an X11 title bar and borders).
    fn fit_area(&self, window: &WindowInfo) -> Option<Rect> {
        self.visible_area(window.display)
    }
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
    /// The window's app is the one that receives keys. A window can be the front one listed
    /// while another app is active (this host's own window is never listed).
    fn is_active(&self, _window: &WindowInfo) -> bool {
        true
    }
    /// The window is minimised, or its app is hidden.
    fn is_set_aside(&self, _window: &WindowInfo) -> bool {
        false
    }
    /// The Spaces the window is placed on (empty while it is ordered out, as an unselected
    /// native tab is); `None` when unknown.
    fn spaces(&self, _window: &WindowInfo) -> Option<Vec<u64>> {
        None
    }
    /// Whether the window's app still counts it among its windows (Accessibility); `None` when
    /// that cannot be asked.
    fn in_app_windows(&self, _window: &WindowInfo) -> Option<bool> {
        None
    }
    /// The window shows a native tab bar (Accessibility); false when unknown.
    fn has_tabs(&self, _window: &WindowInfo) -> bool {
        false
    }
    /// A name of the window's app that stays the same across restarts (the bundle identifier);
    /// `None` when unknown.
    fn app_id(&self, _window: &WindowInfo) -> Option<String> {
        None
    }
    /// Pixels per point of a display; `None` when unknown.
    fn display_scale(&self, _display: u32) -> Option<f64> {
        None
    }
    /// Whether window `id` was picked at the computer in the desktop's sharing dialog and is
    /// shown by a stream of its own: `Some(true)` when input is aimed at that stream,
    /// `Some(false)` when it may only be watched; `None` for every other window.
    fn picked(&self, _id: u32) -> Option<bool> {
        None
    }
    /// Windows are picked at the computer (`window_portal.rs`) instead of from [`Self::list`].
    fn picks_at_computer(&self) -> bool {
        false
    }
}

/// [`WindowReport::to_json`], with `"picked":true` and `"viewOnly"` for a window picked at the
/// computer.
pub fn report_json(system: &dyn WindowSystem, report: &WindowReport) -> Object {
    let mut json = report.to_json();
    if let Some(control) = system.picked(report.window.id) {
        json.insert("picked", true);
        json.insert("viewOnly", !control);
    }
    json
}

/// Virtual displays a shared window can be given room on: the one the user made, never
/// changed here, and the room display, made, grown and removed here only.
pub trait RoomDisplays: Send + Sync {
    /// The virtual display the user made, if any.
    fn user_display(&self) -> Option<u32>;
    /// The room display, if it exists.
    fn room_display(&self) -> Option<u32>;
    /// Makes the room display, or grows it, to at least `side` x `side` points, HiDPI when
    /// asked; its id, or why it could not be made.
    fn ensure_room(&self, side: u32, hidpi: bool) -> Result<u32, String>;
    /// Removes the room display.
    fn remove_room(&self);
    /// The longest side a room display can have, in points.
    fn largest_side(&self, hidpi: bool) -> u32;
}

/// Where a fitted window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Its own display.
    Home,
    /// The virtual display the user made.
    User,
    /// The room display.
    Room,
}

/// How much of `fit` an `area` holds: the factor the fit is shrunk by to go in (1 when it
/// fits), keeping its shape.
fn fit_scale(fit: (f64, f64), area: Rect) -> f64 {
    if !(fit.0 > 0.0 && fit.1 > 0.0) {
        return 1.0;
    }
    (area.width / fit.0)
        .min(area.height / fit.1)
        .clamp(0.0, 1.0)
}

/// Where a window fitted to `fit` (points) goes, given the area it may take on its own display
/// (`home`), on the virtual display the user made (`user`), on a room display of the largest
/// size (`room`), and where it is now (`now`):
/// - a window already on a virtual display stays there while that holds as much as home, so
///   a phone turning does not carry it back and forth;
/// - a fit that comes out at least [`ROOM_SHORTFALL`] of its size at home stays home;
/// - else the user's display when it holds that much and gains enough, then the room display
///   when it gains enough, then the user's display when it gains enough; "enough" is a fit at
///   least 1 / [`ROOM_SHORTFALL`] times larger than at home (or whole).
pub fn choose_place(
    fit: (f64, f64),
    home: Rect,
    user: Option<Rect>,
    room: Option<Rect>,
    now: Choice,
) -> Choice {
    let at_home = fit_scale(fit, home);
    let user = user.map(|area| fit_scale(fit, area));
    let room = room.map(|area| fit_scale(fit, area));
    match now {
        Choice::User if user.is_some_and(|s| s >= at_home) => return Choice::User,
        Choice::Room if room.is_some_and(|s| s >= at_home) => return Choice::Room,
        _ => {}
    }
    if at_home >= ROOM_SHORTFALL {
        return Choice::Home;
    }
    let gains = (at_home / ROOM_SHORTFALL).min(1.0);
    if user.is_some_and(|s| s >= gains.max(ROOM_SHORTFALL)) {
        return Choice::User;
    }
    if room.is_some_and(|s| s >= gains) {
        return Choice::Room;
    }
    if user.is_some_and(|s| s >= gains) {
        return Choice::User;
    }
    Choice::Home
}

/// The side of a square room display for windows whose longest fitted side is `longest`
/// points: that plus [`ROOM_MARGIN`], rounded up to [`ROOM_STEP`], at most `largest`. Square,
/// so that a viewer turning between portrait and landscape never needs another size.
pub fn room_side(longest: f64, largest: u32) -> u32 {
    let wanted = (longest.max(0.0) + ROOM_MARGIN).ceil() as u32;
    wanted
        .div_ceil(ROOM_STEP)
        .saturating_mul(ROOM_STEP)
        .min(largest)
}

/// Whether the room display is HiDPI: when the window's own display is (its scale unknown
/// counts as HiDPI, as most Mac displays are), so that the viewer's Sharp factor, worked out
/// from that display, still gives one picture pixel per screen pixel.
pub fn room_hidpi(home_scale: Option<f64>) -> bool {
    home_scale.unwrap_or(2.0) >= 1.5
}

/// Where a shared window is now.
#[derive(Debug, Clone, PartialEq)]
pub enum Follow {
    /// On screen.
    Shown(WindowInfo),
    /// Minimised, its app hidden, on another Space, or off screen for an unknown reason.
    SetAside(WindowInfo),
    /// Off screen, and another window of the same app took its place: a native tab was
    /// switched to, opened or closed.
    Moved(WindowInfo),
    /// Closed.
    Gone,
}

/// The on-screen window of the same app that took `window`'s place: same left edge and width,
/// top and bottom within the tab bar's height, and not on another Space than the window (when
/// it is on one, `spaces`). Of several, the one showing tabs, else the frontmost.
pub fn successor(
    system: &dyn WindowSystem,
    window: &WindowInfo,
    spaces: Option<&[u64]>,
) -> Option<WindowInfo> {
    let (old, mut found) = (window.frame, Vec::new());
    let placed = spaces.filter(|spaces| !spaces.is_empty());
    for candidate in system.list() {
        let frame = candidate.frame;
        let in_place = same_app(candidate.pid, window.pid)
            && candidate.id != window.id
            && candidate.on_screen
            && (frame.x - old.x).abs() <= TAB_SIDE_SLOP
            && (frame.width - old.width).abs() <= TAB_SIDE_SLOP
            && (frame.y - old.y).abs() <= TAB_EDGE_SLOP
            && (frame.y + frame.height - old.y - old.height).abs() <= TAB_EDGE_SLOP;
        if !in_place {
            continue;
        }
        let elsewhere = placed.is_some_and(|old| {
            system
                .spaces(&candidate)
                .is_some_and(|new| !new.is_empty() && !new.iter().any(|s| old.contains(s)))
        });
        if !elsewhere {
            found.push(candidate);
        }
    }
    if found.len() > 1 {
        if let Some(at) = found.iter().position(|c| system.has_tabs(c)) {
            return Some(found.swap_remove(at));
        }
    }
    found.into_iter().next()
}

/// Looks window `id` up and, when it left the screen, tells a tab switch from a window set
/// aside or closed:
/// - not listed: closed, unless another window of the app is on screen where it was last
///   seen (`last`): the user closed the tab shown;
/// - minimised or its app hidden: set aside, never replaced by a tab;
/// - another window of the app on screen in its place, not on another Space: moved there;
/// - still placed on a Space (so on one not shown now): set aside;
/// - no longer among its app's windows (Accessibility): closed; otherwise set aside. Without
///   Accessibility a window still listed off screen is never called closed.
pub fn follow(system: &dyn WindowSystem, id: u32, last: Option<&WindowInfo>) -> Follow {
    let Some(window) = system.window(id) else {
        return match last.and_then(|last| successor(system, last, None)) {
            Some(next) => Follow::Moved(next),
            None => Follow::Gone,
        };
    };
    if window.on_screen {
        return Follow::Shown(window);
    }
    if system.is_set_aside(&window) {
        return Follow::SetAside(window);
    }
    let spaces = system.spaces(&window);
    if let Some(next) = successor(system, &window, spaces.as_deref()) {
        return Follow::Moved(next);
    }
    if spaces.is_some_and(|spaces| !spaces.is_empty()) {
        return Follow::SetAside(window);
    }
    match system.in_app_windows(&window) {
        Some(false) => Follow::Gone,
        _ => Follow::SetAside(window),
    }
}

/// A [`Follow`] as the media engine's window watch wants it.
fn to_lookup(found: Follow) -> polter_media::WindowLookup {
    use polter_media::{WindowGeometry, WindowLookup, WindowSuccessor};
    let geometry = |w: &WindowInfo, on_screen| WindowGeometry {
        x: w.frame.x,
        y: w.frame.y,
        width: w.frame.width,
        height: w.frame.height,
        on_screen,
    };
    match found {
        Follow::Shown(w) => WindowLookup::Present(geometry(&w, true)),
        Follow::SetAside(w) => WindowLookup::Present(geometry(&w, false)),
        Follow::Moved(w) => WindowLookup::Moved(WindowSuccessor {
            window: w.id,
            geometry: geometry(&w, true),
            app: w.app,
            title: w.title,
        }),
        Follow::Gone => WindowLookup::Gone,
    }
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

/// Reads a viewer's `windowRoom`: whether a window fitted for it may go to a virtual display
/// when its own display is too small. Only with a fit, and false when absent.
pub fn read_room(body: &Object) -> bool {
    read_fit(body).is_some() && body.bool("windowRoom") == Some(true)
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
    /// The largest size a window can take on its display (no menu bar or Dock), in points;
    /// known when a fit was asked for.
    pub usable: Option<(f64, f64)>,
    /// The window is on a virtual display for the time it is shared.
    pub on_virtual: bool,
    /// The area it may take there, in points.
    pub room: Option<(f64, f64)>,
}

impl WindowReport {
    /// `{"id","app","title","width","height","resized","virtualDisplay"}`,
    /// `"usable":{"width","height"}` when known: a larger fit is shrunk to it, keeping its
    /// shape, unless the window is on a virtual display, whose area is `"room"`.
    /// `"pointer": false` when the system does not say where the window is (a Wayland
    /// compositor without a way to ask), so the pointer cannot be aimed inside it: only keys
    /// reach it.
    pub fn to_json(&self) -> Object {
        let mut json = polter_json::object! {
            "id" => self.window.id.to_string(),
            "app" => self.window.app.as_str(),
            "title" => self.window.title.as_str(),
            "width" => self.width.round() as i64,
            "height" => self.height.round() as i64,
            "resized" => self.resized,
            "virtualDisplay" => self.on_virtual,
        };
        if let Some((width, height)) = self.room {
            json.insert(
                "room",
                polter_json::object! {
                    "width" => width.floor() as i64,
                    "height" => height.floor() as i64,
                },
            );
        }
        if !(self.window.frame.width > 0.0 && self.window.frame.height > 0.0) {
            json.insert("pointer", false);
        }
        if let Some((width, height)) = self.usable {
            json.insert(
                "usable",
                polter_json::object! {
                    "width" => width.floor() as i64,
                    "height" => height.floor() as i64,
                },
            );
        }
        json
    }
}

/// The frame a window had before it was first fitted, and the one it was fitted to.
#[derive(Debug, Clone, Copy)]
struct Saved {
    original: Rect,
    fitted: Rect,
}

/// A virtual display a shared window was moved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placed {
    display: u32,
    /// The room display (made here), not the user's.
    ours: bool,
}

#[derive(Debug, Default)]
struct Share {
    users: usize,
    saved: Option<Saved>,
    /// The viewer size the window was last fitted to.
    fit: Option<(f64, f64)>,
    generation: u64,
    /// The viewer allows a virtual display for the window.
    room_wanted: bool,
    /// The window could not be given room (no display, or it would not move): not tried again.
    room_refused: bool,
    /// The virtual display the window is on now.
    placed: Option<Placed>,
    /// The window's own display, while it is on a virtual one.
    home: Option<u32>,
}

impl Share {
    /// Takes over `other` (the same share under the window number of an earlier tab).
    fn absorb(&mut self, other: Share) {
        self.users += other.users;
        self.saved = other.saved.or(self.saved);
        self.fit = other.fit.or(self.fit);
        self.generation += other.generation + 1;
        self.room_wanted |= other.room_wanted;
        self.room_refused |= other.room_refused;
        self.placed = other.placed.or(self.placed);
        self.home = other.home.or(self.home);
    }
}

/// The windows sessions share: fits them, keeps their original frames and restores them once
/// no session shares them any more.
pub struct WindowShares {
    me: Weak<WindowShares>,
    system: Arc<dyn WindowSystem>,
    shares: Mutex<HashMap<u32, Share>>,
    /// Earlier tab -> the tab its share moved to.
    moves: Mutex<HashMap<u32, u32>>,
    /// Where windows were last seen, to find the tab shown after the one shown was closed.
    seen: Mutex<HashMap<u32, WindowInfo>>,
    grace: Duration,
    /// Virtual displays windows can be given room on; `None` where that is not offered.
    room: Option<Arc<dyn RoomDisplays>>,
    /// Windows no longer shared that would not leave the room display when restored, with
    /// the frame they had before: moved home again before the display is removed.
    left_behind: Mutex<HashMap<u32, Rect>>,
    /// Held while a window is fitted or restored and while the room display is made or
    /// removed, so that it is never removed between being made and a window landing on it.
    arranging: Mutex<()>,
}

impl WindowShares {
    /// Shares over `system`, restoring `grace` after the last session lets go.
    pub fn new(system: Arc<dyn WindowSystem>, grace: Duration) -> Arc<WindowShares> {
        WindowShares::with_room(system, grace, None)
    }

    /// [`Self::new`] that can give a window room on a virtual display of `room`.
    pub fn with_room(
        system: Arc<dyn WindowSystem>,
        grace: Duration,
        room: Option<Arc<dyn RoomDisplays>>,
    ) -> Arc<WindowShares> {
        Arc::new_cyclic(|me| WindowShares {
            me: me.clone(),
            system,
            shares: Mutex::new(HashMap::new()),
            moves: Mutex::new(HashMap::new()),
            seen: Mutex::new(HashMap::new()),
            grace,
            room,
            left_behind: Mutex::new(HashMap::new()),
            arranging: Mutex::new(()),
        })
    }

    /// Whether a window can be given room on a virtual display here.
    pub fn offers_room(&self) -> bool {
        self.room.is_some()
    }

    /// The system the shares work on.
    pub fn system(&self) -> &Arc<dyn WindowSystem> {
        &self.system
    }

    /// [`follow`] with where the window was last seen.
    pub fn follow(&self, id: u32) -> Follow {
        let last = lock(&self.seen).get(&id).cloned();
        let found = follow(self.system.as_ref(), id, last.as_ref());
        let mut seen = lock(&self.seen);
        if seen.len() >= MOVES_KEPT {
            seen.clear();
        }
        match &found {
            Follow::Shown(w) | Follow::SetAside(w) => {
                seen.insert(id, w.clone());
            }
            Follow::Moved(w) => {
                seen.insert(w.id, w.clone());
            }
            Follow::Gone => {
                seen.remove(&id);
            }
        }
        found
    }

    /// The engine's window watch looks window `id` up.
    pub fn lookup(&self, id: u32) -> polter_media::WindowLookup {
        to_lookup(self.follow(id))
    }

    /// Window `id` as it is now: itself, or the tab showing in its place. `None` once closed.
    pub fn current(&self, id: u32) -> Option<WindowInfo> {
        match self.follow(id) {
            Follow::Shown(w) | Follow::SetAside(w) | Follow::Moved(w) => Some(w),
            Follow::Gone => None,
        }
    }

    /// The number of window `id` now: the tab showing in its place, if one is.
    pub fn resolve(&self, id: u32) -> u32 {
        self.current(id).map_or(id, |w| w.id)
    }

    /// The share window `id` belongs to, following earlier tabs to the latest.
    fn latest(&self, mut id: u32) -> u32 {
        let moves = lock(&self.moves);
        for _ in 0..MOVES_KEPT {
            match moves.get(&id) {
                Some(&next) if next != id => id = next,
                _ => break,
            }
        }
        id
    }

    /// Notes that the share of window `from` now lives under `to`.
    fn carry(&self, shares: &mut HashMap<u32, Share>, from: u32, to: u32) {
        if from == to {
            return;
        }
        if let Some(share) = shares.remove(&from) {
            shares.entry(to).or_default().absorb(share);
        }
        let mut moves = lock(&self.moves);
        if moves.len() >= MOVES_KEPT {
            moves.clear();
        }
        moves.remove(&to);
        moves.insert(from, to);
    }

    /// A session starts sharing window `id` (or the tab now showing in its place), fitted to
    /// `fit` when given. `None` when the window is not open.
    pub fn share(&self, id: u32, fit: Option<(f64, f64)>) -> Option<WindowReport> {
        self.share_with(id, fit, false)
    }

    /// [`Self::share`], on a virtual display when `room` allows it and the window needs it.
    pub fn share_with(&self, id: u32, fit: Option<(f64, f64)>, room: bool) -> Option<WindowReport> {
        let window = self.current(id)?;
        {
            let mut shares = lock(&self.shares);
            // A reconnect naming an earlier tab finds the frame saved for the group.
            let earlier = self.latest(id);
            self.carry(&mut shares, earlier, window.id);
            self.carry(&mut shares, id, window.id);
            let share = shares.entry(window.id).or_default();
            share.users += 1;
            share.generation += 1;
        }
        // The window is brought forward at once: a wheel or a pointer move goes to whatever
        // is under the pointer, so a window left behind another would not scroll until a
        // press raised it.
        self.system.raise(&window);
        Some(self.fit(window, fit, room))
    }

    /// Fits a window a session already shares (or the tab now showing in its place) to a new
    /// `fit` (the viewer turned). `None` when the window is not open.
    pub fn refit(&self, id: u32, fit: Option<(f64, f64)>) -> Option<WindowReport> {
        self.refit_with(id, fit, false)
    }

    /// [`Self::refit`], on a virtual display when `room` allows it and the window needs it;
    /// a window on one goes back to its own display when `room` no longer allows it.
    pub fn refit_with(&self, id: u32, fit: Option<(f64, f64)>, room: bool) -> Option<WindowReport> {
        let window = self.current(id)?;
        {
            let mut shares = lock(&self.shares);
            let earlier = self.latest(id);
            self.carry(&mut shares, earlier, window.id);
            self.carry(&mut shares, id, window.id);
        }
        Some(self.fit(window, fit, room))
    }

    /// A session moved from window `from` to the tab `to` that took its place: the share,
    /// the saved frame and the last fit go with it, and a tab of another size is fitted again.
    pub fn moved(&self, from: u32, to: u32) {
        let fit = {
            let mut shares = lock(&self.shares);
            self.carry(&mut shares, from, to);
            shares
                .get(&to)
                .and_then(|share| Some((share.fit?, share.saved?, share.room_wanted)))
        };
        let Some((fit, saved, room)) = fit else {
            return;
        };
        let weak = self.me.clone();
        // Off the session's turn: the move itself stays quick.
        std::thread::spawn(move || {
            let Some(shares) = weak.upgrade() else {
                return;
            };
            let Some(window) = shares.system.window(to) else {
                return;
            };
            if !window.frame.same_size(&saved.fitted, SIZE_SLOP) {
                shares.fit(window, Some(fit), room);
            }
        });
    }

    /// Whether a session shares window `id`, or the tab its share moved to, now.
    pub fn is_shared(&self, id: u32) -> bool {
        let shares = lock(&self.shares);
        [id, self.latest(id)]
            .iter()
            .any(|id| shares.get(id).is_some_and(|s| s.users > 0))
    }

    /// Fits `window` to `fit`: on its own display, or on a virtual display when `room` allows
    /// it and [`choose_place`] picks one. A window that does not land on the virtual display
    /// is fitted on its own display instead, and a room display made for it is removed.
    fn fit(&self, window: WindowInfo, fit: Option<(f64, f64)>, room: bool) -> WindowReport {
        let _arranging = lock(&self.arranging);
        let (placed, home, refused) = {
            let shares = lock(&self.shares);
            let share = shares.get(&window.id);
            (
                share.and_then(|s| s.placed),
                share.and_then(|s| s.home),
                share.is_some_and(|s| s.room_refused),
            )
        };
        // A window on a virtual display belongs to the display it came from.
        let home = match placed {
            Some(_) => home.unwrap_or(window.display),
            None => window.display,
        };
        let home_window = WindowInfo {
            display: home,
            ..window.clone()
        };
        let visible = fit.and_then(|_| self.system.fit_area(&home_window));
        let usable = visible.map(|area| (area.width, area.height));
        let on_virtual = placed.is_some_and(|p| p.display == window.display);
        let unchanged = |window: WindowInfo| WindowReport {
            width: window.frame.width,
            height: window.frame.height,
            window,
            resized: false,
            usable,
            on_virtual,
            room: None,
        };
        let Some(fit) = fit else {
            return unchanged(window);
        };
        if !room {
            // Taken back before anything else, so that a window that cannot be arranged now
            // still lets the room display go (see `drop_unused_room`).
            if let Some(share) = lock(&self.shares).get_mut(&window.id) {
                share.room_wanted = false;
            }
        }
        if !self.system.can_arrange() || self.system.is_full_screen(&window) {
            if !room && placed.is_some_and(|p| p.ours) {
                self.drop_room_later();
            }
            return unchanged(window);
        }
        let Some(home_area) = visible else {
            return unchanged(window);
        };
        let before = window.frame;
        let original = {
            let mut shares = lock(&self.shares);
            let share = shares.entry(window.id).or_default();
            share.fit = Some(fit);
            share.room_wanted = room;
            // Turning the choice off forgets an earlier failure, so turning it on tries again.
            if !room {
                share.room_refused = false;
            }
            share.home = Some(home);
            share.saved.map_or(before, |saved| saved.original)
        };
        let (wanted, unmade) = match room && !refused {
            true => match self.room_for(&window, fit, home, home_area, placed) {
                Ok(wanted) => (wanted, false),
                Err(()) => (None, true),
            },
            false => (None, false),
        };
        let mut landed = None;
        if let Some((place, area)) = wanted {
            // At the top left of the room, or where it is when it is there already.
            let from = match window.display == place.display {
                true => window.frame,
                false => Rect::new(area.x, area.y, 0.0, 0.0),
            };
            let target = fit_frame(fit, area, from);
            // A display made a moment ago may not take windows yet: a few tries.
            for attempt in 0..ROOM_LAND_TRIES {
                if attempt > 0 {
                    std::thread::sleep(ROOM_LAND_PAUSE);
                }
                let Some(mut after) = self.system.set_frame(&window, target) else {
                    continue;
                };
                // A window that crosses to the room is still held to its old display's size
                // by the system; once it is there, the size is asked for again.
                let short = after.width + 1.0 < target.width || after.height + 1.0 < target.height;
                if short {
                    if let Some(again) = self.system.set_frame(&window, target) {
                        after = again;
                    }
                }
                if self.is_on(window.id, place.display) {
                    landed = Some((place, area, target, after));
                    break;
                }
            }
        }
        let (place, room_area, target, after) = match landed {
            Some((place, area, target, after)) => (Some(place), Some(area), target, after),
            None => {
                // From where it was before it was first moved away.
                let from = match window.display == home {
                    true => window.frame,
                    false => original,
                };
                let target = fit_frame(fit, home_area, from);
                let mut after = self.system.set_frame(&window, target);
                // Leaving a virtual display, the system may keep the window there at the
                // first try; it is asked again.
                let held = |shares: &Self| placed.filter(|p| shares.is_on(window.id, p.display));
                if held(self).is_some() {
                    after = self.system.set_frame(&window, target).or(after);
                }
                if let Some(place) = held(self) {
                    // Still there: it stays placed there, so that the display is not removed
                    // under it before the next try (`drop_unused_room` makes the last one).
                    if place.ours && !room {
                        self.drop_room_later();
                    }
                    let now = self.system.window(window.id).unwrap_or(window);
                    return WindowReport {
                        width: now.frame.width,
                        height: now.frame.height,
                        window: now,
                        resized: false,
                        usable,
                        on_virtual: true,
                        room: None,
                    };
                }
                // A window that left the virtual display although its size was refused is
                // no longer there all the same.
                let after = after.or_else(|| {
                    placed.and_then(|_| self.system.window(window.id).map(|w| w.frame))
                });
                match after {
                    Some(after) => (None, None, target, after),
                    None => return unchanged(window),
                }
            }
        };
        let failed = unmade || (wanted.is_some() && landed.is_none());
        if let Some(share) = lock(&self.shares).get_mut(&window.id) {
            share.saved = Some(Saved {
                original,
                fitted: after,
            });
            share.placed = place;
            share.room_refused |= failed;
        }
        let left_room = placed.is_some_and(|p| p.ours) && !place.is_some_and(|p| p.ours);
        if wanted.is_some_and(|(p, _)| p.ours) && landed.is_none() {
            // Made or grown for this window, which did not go there.
            self.drop_unused_room();
        } else if left_room {
            self.drop_room_later();
        }
        let resized = after.same_size(&target, SIZE_SLOP) || !after.same_size(&before, SIZE_SLOP);
        WindowReport {
            width: after.width,
            height: after.height,
            window: WindowInfo {
                frame: after,
                display: place.map_or(home, |p| p.display),
                ..window
            },
            resized,
            usable,
            on_virtual: place.is_some(),
            room: room_area.map(|area| (area.width, area.height)),
        }
    }

    /// Where a window gets more room than at home, and the area it may take there: the user's
    /// virtual display, or the room display made or grown for it, when [`choose_place`] picks
    /// one; `None` to stay home. An error when the room display cannot be made.
    fn room_for(
        &self,
        window: &WindowInfo,
        fit: (f64, f64),
        home: u32,
        home_area: Rect,
        placed: Option<Placed>,
    ) -> Result<Option<(Placed, Rect)>, ()> {
        let Some(rooms) = self.room.as_ref() else {
            return Ok(None);
        };
        let hidpi = room_hidpi(self.system.display_scale(home));
        let largest = rooms.largest_side(hidpi);
        let user = rooms.user_display().filter(|&id| id != home);
        let user_area = user.and_then(|id| self.area_on(window, id));
        let side = f64::from(largest);
        let offer = Rect::new(0.0, 0.0, side, side - ROOM_MARGIN);
        let now = match placed {
            Some(p) if p.ours => Choice::Room,
            Some(p) if Some(p.display) == user => Choice::User,
            _ => Choice::Home,
        };
        match choose_place(fit, home_area, user_area, Some(offer), now) {
            Choice::Home => Ok(None),
            Choice::User => Ok(user.zip(user_area).map(|(display, area)| {
                let place = Placed {
                    display,
                    ours: false,
                };
                (place, area)
            })),
            Choice::Room => {
                // Room for every window on it: they are fitted one over another.
                let longest = lock(&self.shares)
                    .iter()
                    .filter(|(id, share)| **id != window.id && share.placed.is_some_and(|p| p.ours))
                    .filter_map(|(_, share)| share.fit)
                    .fold(fit.0.max(fit.1), |most, fit| most.max(fit.0).max(fit.1));
                let side = room_side(longest, largest);
                let display = rooms.ensure_room(side, hidpi).map_err(|_| ())?;
                let Some(area) = self.area_on(window, display) else {
                    self.drop_unused_room();
                    return Err(());
                };
                let place = Placed {
                    display,
                    ours: true,
                };
                Ok(Some((place, area)))
            }
        }
    }

    /// The area `window` may take on `display`; on a display the system does not describe yet
    /// (made a moment ago), its bounds less a menu bar.
    fn area_on(&self, window: &WindowInfo, display: u32) -> Option<Rect> {
        let there = WindowInfo {
            display,
            ..window.clone()
        };
        self.system.fit_area(&there).or_else(|| {
            let b = self.system.display_bounds(display)?;
            Some(Rect::new(
                b.x,
                b.y + MENU_BAR_GUESS,
                b.width,
                b.height - MENU_BAR_GUESS,
            ))
        })
    }

    /// Whether window `id` is on `display` now.
    fn is_on(&self, id: u32, display: u32) -> bool {
        self.system.window(id).is_some_and(|w| w.display == display)
    }

    /// Moves window `id` off `display` to `frame`, asking twice (the system may keep a window
    /// on the display it leaves at the first try); true when it is off it, or gone.
    fn take_off(&self, id: u32, display: u32, frame: Rect) -> bool {
        for _ in 0..2 {
            match self.system.window(id) {
                Some(window) if window.display == display => {
                    let _ = self.system.set_frame(&window, frame);
                }
                _ => return true,
            }
        }
        !self.is_on(id, display)
    }

    /// Removes the room display when no share wants a window on it any more; `arranging` is
    /// held. A window still there although its viewer no longer wants the room, or left
    /// there by a restore, is moved home first: removing the display would leave it wherever
    /// the system puts it, at a size too large for that display.
    fn drop_unused_room(&self) -> bool {
        let Some(rooms) = &self.room else {
            return true;
        };
        let Some(display) = rooms.room_display() else {
            lock(&self.left_behind).clear();
            return true;
        };
        type Unwanted = (u32, Option<u32>, Option<(f64, f64)>, Option<Saved>);
        let unwanted: Vec<Unwanted> = {
            let shares = lock(&self.shares);
            let ours = |share: &Share| share.placed.is_some_and(|p| p.ours);
            if shares
                .values()
                .any(|share| ours(share) && share.room_wanted)
            {
                return true;
            }
            shares
                .iter()
                .filter(|(_, share)| ours(share))
                .map(|(&id, share)| (id, share.home, share.fit, share.saved))
                .collect()
        };
        // Fitted at home as a refit would, from the frame it had there.
        let unwanted = unwanted.into_iter().map(|(id, home, fit, saved)| {
            let area = home.and_then(|home| self.system.visible_area(home));
            let frame = saved.map(|saved| match (fit, area) {
                (Some(fit), Some(area)) => fit_frame(fit, area, saved.original),
                _ => saved.original,
            });
            (id, frame)
        });
        for (id, frame) in unwanted {
            let after = frame
                .filter(|&frame| self.take_off(id, display, frame))
                .and_then(|_| self.system.window(id));
            if let Some(share) = lock(&self.shares).get_mut(&id) {
                share.placed = None;
                if let (Some(saved), Some(after)) = (share.saved.as_mut(), after) {
                    saved.fitted = after.frame;
                }
            }
        }
        let stranded: Vec<(u32, Rect)> = lock(&self.left_behind).drain().collect();
        for (id, original) in stranded {
            self.take_off(id, display, original);
        }
        rooms.remove_room();
        rooms.room_display().is_none()
    }

    /// [`Self::drop_unused_room`] after the grace period, so that a window that comes straight
    /// back finds the room display still there; tried again while the display stays.
    fn drop_room_later(&self) {
        let weak = self.me.clone();
        let grace = self.grace;
        std::thread::spawn(move || {
            for _ in 0..ROOM_DROP_TRIES {
                std::thread::sleep(grace);
                let Some(shares) = weak.upgrade() else {
                    return;
                };
                let _arranging = lock(&shares.arranging);
                if shares.drop_unused_room() {
                    return;
                }
            }
        });
    }

    /// A session stopped sharing window `id`; the last one lets it be restored after the
    /// grace period.
    pub fn release(&self, id: u32) {
        let id = match lock(&self.shares).contains_key(&id) {
            true => id,
            false => self.latest(id),
        };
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
        let _arranging = lock(&self.arranging);
        let (saved, placed) = {
            let mut shares = lock(&self.shares);
            match shares.get(&id) {
                Some(share) if share.users == 0 && share.generation == generation => {
                    match shares.remove(&id) {
                        Some(share) => (share.saved, share.placed),
                        None => return,
                    }
                }
                _ => return,
            }
        };
        if let Some(saved) = saved {
            let ours = placed.is_some_and(|p| p.ours);
            if !self.restore(id, saved, placed) && ours {
                lock(&self.left_behind).insert(id, saved.original);
            }
        }
        // Also when the window was closed on it.
        if placed.is_some_and(|p| p.ours) && !self.drop_unused_room() {
            self.drop_room_later();
        }
    }

    /// Puts every fitted window back at once (the host is quitting). The room display is left
    /// to go with the process: removing it needs the main thread, which may be the caller.
    pub fn restore_all(&self) {
        let saved: Vec<(u32, Saved, Option<Placed>)> = lock(&self.shares)
            .drain()
            .filter_map(|(id, share)| share.saved.map(|saved| (id, saved, share.placed)))
            .collect();
        for (id, saved, placed) in saved {
            let _ = self.restore(id, saved, placed);
        }
    }

    /// Restores the original size, and the original place unless the window was moved, of a
    /// window still at its fitted size; a window resized meanwhile is left alone. A window
    /// moved to a virtual display (`placed`) gets its whole original frame back: while it is
    /// still there, whatever happened to it there, since nobody at the Mac sees it there; once
    /// the system moved it off (the display went away), while it has its fitted size. Taken
    /// off and resized by the user, it is left alone. False when it is still on the virtual
    /// display after two tries.
    fn restore(&self, id: u32, saved: Saved, placed: Option<Placed>) -> bool {
        // Through whichever tab of the group shows now.
        let Some(window) = self.current(id) else {
            return true;
        };
        let there = placed.is_some_and(|p| p.display == window.display);
        if !self.system.can_arrange() || self.system.is_full_screen(&window) {
            return !there;
        }
        let fitted = window.frame.same_size(&saved.fitted, USER_RESIZE_SLOP);
        if let Some(place) = placed {
            if there {
                return self.take_off(window.id, place.display, saved.original);
            }
            if fitted {
                let _ = self.system.set_frame(&window, saved.original);
            }
            return true;
        }
        if !fitted {
            return true;
        }
        let (x, y) = if window.frame.same_origin(&saved.fitted, SIZE_SLOP) {
            (saved.original.x, saved.original.y)
        } else {
            (window.frame.x, window.frame.y)
        };
        let frame = Rect::new(x, y, saved.original.width, saved.original.height);
        let _ = self.system.set_frame(&window, frame);
        true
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
        if !self.system.is_active(window) {
            return false;
        }
        front == window.id
            || (same_app(pid, window.pid)
                && (window.frame.contains(&frame)
                    || (window.frame.intersects(&frame)
                        && frame.width * frame.height < window.frame.width * window.frame.height)))
    }

    /// The window input goes to now.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Brings the window forward when it is not in front; false when it cannot be. A window
    /// that left the screen for another tab is followed first, so the old tab is never raised
    /// over the new one.
    pub fn bring_forward(&mut self) -> bool {
        // A picked window cannot be raised; input lands on it wherever it is shown.
        if let Some(control) = self.system.picked(self.id) {
            return control;
        }
        if self
            .in_front_at
            .is_some_and(|at| at.elapsed() < FOCUS_CACHE)
        {
            return true;
        }
        let last = self.frame.as_ref().and_then(|(_, w)| w.clone());
        let Some(mut window) = self.window(true).or_else(|| {
            // The tab shown was closed: the one shown after it takes the input.
            let next = successor(self.system.as_ref(), last.as_ref()?, None)?;
            self.id = next.id;
            self.frame = Some((Instant::now(), Some(next.clone())));
            Some(next)
        }) else {
            return false;
        };
        if !window.on_screen {
            match follow(self.system.as_ref(), window.id, None) {
                Follow::Moved(next) => {
                    self.id = next.id;
                    self.frame = Some((Instant::now(), Some(next.clone())));
                    window = next;
                }
                Follow::Gone => return false,
                Follow::Shown(_) | Follow::SetAside(_) => {}
            }
        }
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

/// On X11 the frame is the client window's area in root pixels, the space of the outputs the
/// input session maps onto. Windows has the trait (its input shares the Linux session) but no
/// window system, so no aim is ever made there.
#[cfg(any(target_os = "linux", target_os = "windows"))]
impl polter_input::WindowTarget for WindowAim {
    fn frame(&mut self, fresh: bool) -> Option<polter_input::WindowFrame> {
        // A window that may only be watched takes no pointer.
        if self.system.picked(self.id) == Some(false) {
            return None;
        }
        let frame = self.window(fresh)?.frame;
        Some(polter_input::WindowFrame {
            x: frame.x,
            y: frame.y,
            width: frame.width,
            height: frame.height,
        })
    }

    fn bring_forward(&mut self) -> bool {
        WindowAim::bring_forward(self)
    }

    /// Asked at every event, so the password typed at a lock screen never waits for the
    /// window, even before the window watch has moved the session to the display.
    fn covered(&self) -> bool {
        polter_platform::screen_covered()
    }

    /// A window picked at the computer takes positions on its own stream, in its pixels.
    fn own_stream(&self) -> Option<u32> {
        (self.system.picked(self.id) == Some(true)).then_some(self.id)
    }
}

/// The live window system of this computer, when it has one.
#[cfg(target_os = "macos")]
pub fn live() -> Option<Arc<dyn WindowSystem>> {
    static LIVE: std::sync::OnceLock<Arc<dyn WindowSystem>> = std::sync::OnceLock::new();
    Some(LIVE.get_or_init(|| Arc::new(mac::MacWindows)).clone())
}

/// The live window system of this computer, when it has one: an X11 session whose window
/// manager keeps the EWMH client list, or a wlroots compositor that lists and copies its
/// toplevels (`window_wayland.rs`; whole on Sway), or on GNOME and KDE Plasma a portal that
/// lets the user at the computer pick single windows (`window_portal.rs`; no list).
#[cfg(target_os = "linux")]
pub fn live() -> Option<Arc<dyn WindowSystem>> {
    static LIVE: std::sync::OnceLock<Arc<dyn WindowSystem>> = std::sync::OnceLock::new();
    if let Some(live) = LIVE.get() {
        return Some(live.clone());
    }
    // Not kept when it fails: a window manager started after the host is found next time.
    let system: Arc<dyn WindowSystem> = match polter_desktop::detect() {
        polter_desktop::Desktop::X11 => Arc::new(crate::window_x11::X11Windows::connect(None)?),
        polter_desktop::Desktop::Wlroots => crate::window_wayland::connect()?,
        polter_desktop::Desktop::Portal => crate::window_portal::connect()?,
        _ => return None,
    };
    Some(LIVE.get_or_init(|| system).clone())
}

/// The live window system of this computer, when it has one.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn live() -> Option<Arc<dyn WindowSystem>> {
    None
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSScreen};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        kCGNullWindowID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGError,
        CGGetActiveDisplayList, CGWindowListOption,
    };
    use objc2_foundation::{NSNumber, NSString};
    use polter_transfer::ax::{self, AxElement};

    use super::{Rect, WindowInfo, WindowSystem, SMALLEST_LISTED};

    /// Seconds each Accessibility call may wait for the window's app.
    const AX_LIMIT_SECS: f32 = 0.5;
    /// Set on an app by assistive tools; while it is on, some apps refuse a size set from outside.
    const AX_ENHANCED_UI: &str = "AXEnhancedUserInterface";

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

    /// The Accessibility element of window `window` by its number only (an off-screen tab has
    /// the frame of the tab shown in its place).
    fn ax_numbered(window: &WindowInfo) -> Option<AxElement> {
        let app = AxElement::application(window.pid, AX_LIMIT_SECS)?;
        app.elements_attribute(ax::K_AX_WINDOWS)
            .into_iter()
            .find(|candidate| candidate.window_number() == Some(window.id))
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
            // An app told that an assistive tool drives it (Chrome, after any such tool asked)
            // animates its windows and turns a size set from outside down: the mark is taken
            // off while the window is placed, then put back.
            let app = AxElement::application(window.pid, AX_LIMIT_SECS);
            let assisted = app
                .as_ref()
                .filter(|app| app.bool_attribute(AX_ENHANCED_UI) == Some(true));
            if let Some(app) = assisted {
                app.set_bool(AX_ENHANCED_UI, false);
            }
            let origin = CGPoint::new(frame.x, frame.y);
            let wanted = CGSize::new(frame.width, frame.height);
            // Move first so the new size fits where it lands, and again in case the size
            // pushed the window back.
            element.set_position(origin);
            let mut sized = element.set_size(wanted);
            if !sized {
                sized = element.set_size(wanted);
            }
            element.set_position(origin);
            let placed = element.frame();
            if let Some(app) = assisted {
                app.set_bool(AX_ENHANCED_UI, true);
            }
            let (origin, size) = placed?;
            let same = (size.width - window.frame.width).abs() < 1.0
                && (size.height - window.frame.height).abs() < 1.0;
            if !sized && same {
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

        fn is_set_aside(&self, window: &WindowInfo) -> bool {
            let hidden = NSRunningApplication::runningApplicationWithProcessIdentifier(window.pid)
                .is_some_and(|app| app.isHidden());
            hidden
                || (ax::is_process_trusted()
                    && ax_numbered(window)
                        .and_then(|w| w.bool_attribute(ax::K_AX_MINIMIZED))
                        .unwrap_or(false))
        }

        fn spaces(&self, window: &WindowInfo) -> Option<Vec<u64>> {
            ax::window_spaces(window.id)
        }

        fn in_app_windows(&self, window: &WindowInfo) -> Option<bool> {
            if !ax::is_process_trusted() {
                return None;
            }
            let app = AxElement::application(window.pid, AX_LIMIT_SECS)?;
            let numbers: Vec<Option<u32>> = app
                .elements_attribute(ax::K_AX_WINDOWS)
                .iter()
                .map(AxElement::window_number)
                .collect();
            if numbers.contains(&Some(window.id)) {
                return Some(true);
            }
            // An app that answered without window numbers tells nothing.
            (!numbers.is_empty() && numbers.iter().all(Option::is_some)).then_some(false)
        }

        fn has_tabs(&self, window: &WindowInfo) -> bool {
            ax::is_process_trusted()
                && ax_numbered(window).is_some_and(|w| {
                    w.elements_attribute(ax::K_AX_CHILDREN).iter().any(|child| {
                        child.string_attribute(ax::K_AX_ROLE).as_deref() == Some("AXTabGroup")
                    })
                })
        }

        fn app_id(&self, window: &WindowInfo) -> Option<String> {
            NSRunningApplication::runningApplicationWithProcessIdentifier(window.pid)?
                .bundleIdentifier()
                .map(|id| id.to_string())
                .filter(|id| !id.is_empty())
        }

        fn display_scale(&self, display: u32) -> Option<f64> {
            let mode = CGDisplayCopyDisplayMode(display)?;
            let points = CGDisplayMode::width(Some(&mode)) as f64;
            let pixels = CGDisplayMode::pixel_width(Some(&mode)) as f64;
            (points > 0.0 && pixels > 0.0).then(|| pixels / points)
        }

        fn is_active(&self, window: &WindowInfo) -> bool {
            if !ax::is_process_trusted() {
                return true;
            }
            AxElement::application(window.pid, AX_LIMIT_SECS)
                .and_then(|app| app.bool_attribute(ax::K_AX_FRONTMOST))
                .unwrap_or(true)
        }

        fn raise(&self, window: &WindowInfo) -> bool {
            let Some(app) =
                NSRunningApplication::runningApplicationWithProcessIdentifier(window.pid)
            else {
                return false;
            };
            let mut raised = false;
            if let Some(element) = ax_window(window) {
                if element.bool_attribute(ax::K_AX_MINIMIZED) == Some(true) {
                    element.set_bool(ax::K_AX_MINIMIZED, false);
                }
                raised = element.perform(ax::K_AX_RAISE);
                element.set_bool(ax::K_AX_MAIN, true);
            }
            // The system may refuse an activation asked by an app that is not in front itself;
            // Accessibility may still put the app in front.
            let front = AxElement::application(window.pid, AX_LIMIT_SECS)
                .is_some_and(|app| app.set_bool(ax::K_AX_FRONTMOST, true));
            #[allow(deprecated)]
            let activated =
                app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
            activated || (raised && front)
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
        /// Another app is the active one until a raise.
        other_app_active: std::sync::atomic::AtomicBool,
        sets: Mutex<Vec<Rect>>,
        lookups: AtomicUsize,
        raises: AtomicUsize,
        /// Windows raised, in order.
        raised: Mutex<Vec<u32>>,
        /// Minimised windows, or windows of hidden apps.
        set_aside: Mutex<Vec<u32>>,
        /// Spaces per window; `None`: the window server cannot be asked.
        spaces: Mutex<Option<HashMap<u32, Vec<u64>>>>,
        /// The windows apps list (Accessibility); `None`: not trusted.
        app_windows: Mutex<Option<Vec<u32>>>,
        /// Windows showing a tab bar.
        tabbed: Mutex<Vec<u32>>,
        /// What the system draws around a window's frame: left, top, right, bottom.
        decoration: Option<(f64, f64, f64, f64)>,
        /// Displays by id: bounds and visible area. Empty: one display, `visible`.
        screens: Mutex<Vec<(u32, Rect, Rect)>>,
        /// A display windows refuse to be moved onto.
        refused: Mutex<Option<u32>>,
        /// How many moves onto `refused` are refused; `None`: all.
        refusals: Mutex<Option<usize>>,
        /// A display windows stay on for this many moves off it.
        held: Mutex<Option<(u32, usize)>>,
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

        fn display_of(&self, id: u32) -> u32 {
            lock(&self.windows)
                .iter()
                .find(|w| w.id == id)
                .unwrap()
                .display
        }

        /// Display 1 of 1512 x 982 points, as `with` has it, as a listed screen.
        fn with_screens(window: WindowInfo) -> FakeWindows {
            let fake = FakeWindows::with(window);
            lock(&fake.screens).push((
                1,
                Rect::new(0.0, 0.0, 1512.0, 982.0),
                Rect::new(0.0, 25.0, 1512.0, 920.0),
            ));
            fake
        }

        /// The listed screen under the centre of `frame`, if screens are listed.
        fn screen_at(&self, frame: Rect) -> Option<u32> {
            let (x, y) = frame.point_at(0.5, 0.5);
            lock(&self.screens)
                .iter()
                .find(|(_, b, _)| x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height)
                .map(|(id, _, _)| *id)
        }

        fn user_sets(&self, id: u32, frame: Rect) {
            for w in lock(&self.windows).iter_mut() {
                if w.id == id {
                    w.frame = frame;
                }
            }
        }

        /// A tab group of Ghostty (pid 42) at the same frame, `shown` on screen, the rest
        /// ordered out; plus long-closed windows Ghostty keeps listed off screen.
        fn tabs(ids: &[u32], shown: u32) -> FakeWindows {
            let fake = FakeWindows::with(tab(ids[0], ids[0] == shown));
            for &id in &ids[1..] {
                lock(&fake.windows).push(tab(id, id == shown));
            }
            for closed in 500..503 {
                lock(&fake.windows).push(tab(closed, false));
            }
            *lock(&fake.app_windows) = Some(ids.to_vec());
            *lock(&fake.spaces) = Some(HashMap::new());
            fake
        }

        /// The user selects tab `id`: it comes on screen in front, at the group's frame;
        /// the other tabs leave the screen.
        fn select(&self, id: u32) {
            let mut windows = lock(&self.windows);
            let group = lock(&self.app_windows).clone().unwrap_or_default();
            let frame = windows
                .iter()
                .find(|w| w.on_screen && group.contains(&w.id))
                .map(|w| w.frame);
            for w in windows.iter_mut() {
                if group.contains(&w.id) {
                    w.on_screen = w.id == id;
                    if let Some(frame) = frame {
                        w.frame = frame;
                    }
                }
            }
            let at = windows.iter().position(|w| w.id == id).unwrap();
            let front = windows.remove(at);
            windows.insert(0, front);
        }

        /// Cmd+T: a new tab `id` is shown with a tab bar (the frame keeps its place).
        fn open_tab(&self, id: u32) {
            lock(&self.app_windows)
                .get_or_insert_with(Vec::new)
                .push(id);
            let frame = lock(&self.windows)
                .iter()
                .find(|w| w.on_screen && w.pid == 42)
                .map(|w| w.frame);
            let mut new = tab(id, true);
            new.frame = frame.unwrap_or(new.frame);
            lock(&self.windows).insert(0, new);
            self.select(id);
        }

        /// Closes window `id` for good: the app forgets it and it leaves the list.
        fn close(&self, id: u32) {
            lock(&self.windows).retain(|w| w.id != id);
            if let Some(windows) = lock(&self.app_windows).as_mut() {
                windows.retain(|w| *w != id);
            }
        }

        fn shown(&self) -> Vec<u32> {
            lock(&self.windows)
                .iter()
                .filter(|w| w.on_screen)
                .map(|w| w.id)
                .collect()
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
        fn visible_area(&self, display: u32) -> Option<Rect> {
            let screens = lock(&self.screens);
            if screens.is_empty() {
                return self.visible;
            }
            screens
                .iter()
                .find(|(id, _, _)| *id == display)
                .map(|(_, _, visible)| *visible)
        }
        fn fit_area(&self, window: &WindowInfo) -> Option<Rect> {
            let area = self.visible_area(window.display)?;
            let Some((left, top, right, bottom)) = self.decoration else {
                return Some(area);
            };
            Some(Rect::new(
                area.x + left,
                area.y + top,
                area.width - left - right,
                area.height - top - bottom,
            ))
        }
        fn display_bounds(&self, display: u32) -> Option<Rect> {
            let screens = lock(&self.screens);
            if screens.is_empty() {
                return Some(Rect::new(0.0, 0.0, 1512.0, 982.0));
            }
            screens
                .iter()
                .find(|(id, _, _)| *id == display)
                .map(|(_, bounds, _)| *bounds)
        }
        fn display_scale(&self, _display: u32) -> Option<f64> {
            Some(2.0)
        }
        fn can_arrange(&self) -> bool {
            self.arrange
        }
        fn is_full_screen(&self, _window: &WindowInfo) -> bool {
            self.full_screen
        }
        fn set_frame(&self, window: &WindowInfo, frame: Rect) -> Option<Rect> {
            let mut taken = Rect::new(
                frame.x,
                frame.y,
                frame.width.max(self.smallest.0),
                frame.height.max(self.smallest.1),
            );
            let display = self.screen_at(taken);
            let on = self.window(window.id)?.display;
            if let Some((held, times)) = lock(&self.held).as_mut() {
                if on == *held && display != Some(*held) && *times > 0 {
                    // The system keeps the window where it is.
                    *times -= 1;
                    let now = self.window(window.id)?.frame;
                    lock(&self.sets).push(now);
                    return Some(now);
                }
            }
            let refuse = |refusals: &mut Option<usize>| match refusals {
                None => true,
                Some(0) => false,
                Some(left) => {
                    *left -= 1;
                    true
                }
            };
            if display.is_some()
                && display == *lock(&self.refused)
                && refuse(&mut lock(&self.refusals))
            {
                // The app keeps the window where it is, taking only the size.
                let now = self.window(window.id)?.frame;
                taken = Rect::new(now.x, now.y, taken.width, taken.height);
            }
            lock(&self.sets).push(taken);
            self.user_sets(window.id, taken);
            if let Some(display) = self.screen_at(taken) {
                for w in lock(&self.windows).iter_mut() {
                    if w.id == window.id {
                        w.display = display;
                    }
                }
            }
            Some(taken)
        }
        fn front_window(&self) -> Option<(u32, i32, Rect)> {
            *lock(&self.front)
        }
        fn is_set_aside(&self, window: &WindowInfo) -> bool {
            lock(&self.set_aside).contains(&window.id)
        }
        fn spaces(&self, window: &WindowInfo) -> Option<Vec<u64>> {
            lock(&self.spaces)
                .as_ref()
                .map(|spaces| spaces.get(&window.id).cloned().unwrap_or_default())
        }
        fn in_app_windows(&self, window: &WindowInfo) -> Option<bool> {
            lock(&self.app_windows)
                .as_ref()
                .map(|windows| windows.contains(&window.id))
        }
        fn has_tabs(&self, window: &WindowInfo) -> bool {
            lock(&self.tabbed).contains(&window.id)
        }
        fn is_active(&self, _window: &WindowInfo) -> bool {
            !self.other_app_active.load(Ordering::SeqCst)
        }
        fn raise(&self, window: &WindowInfo) -> bool {
            lock(&self.raised).push(window.id);
            self.raises.fetch_add(1, Ordering::SeqCst);
            self.other_app_active.store(false, Ordering::SeqCst);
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

    /// A Ghostty tab at its group's frame.
    fn tab(id: u32, on_screen: bool) -> WindowInfo {
        WindowInfo {
            id,
            pid: 42,
            app: "Ghostty".into(),
            title: format!("tab {id}"),
            frame: Rect::new(0.0, 39.0, 420.0, 879.0),
            display: 1,
            on_screen,
        }
    }

    fn moved_to(found: Follow) -> Option<u32> {
        match found {
            Follow::Moved(w) => Some(w.id),
            _ => None,
        }
    }

    #[test]
    fn a_tab_switch_moves_to_the_tab_in_place() {
        let system = FakeWindows::tabs(&[10, 11, 12], 10);
        assert!(matches!(follow(&system, 10, None), Follow::Shown(_)));
        system.select(11);
        assert_eq!(moved_to(follow(&system, 10, None)), Some(11));
        // Long-closed windows Ghostty keeps listed are never the successor.
        system.select(12);
        assert_eq!(moved_to(follow(&system, 11, None)), Some(12));
        assert_eq!(moved_to(follow(&system, 10, None)), Some(12));
    }

    #[test]
    fn a_new_tab_and_a_closed_tab_move_too() {
        let system = FakeWindows::tabs(&[10], 10);
        // Cmd+T: the new tab is shown; the tab bar takes 28 points of the old frame.
        system.open_tab(11);
        system.user_sets(11, Rect::new(0.0, 39.0, 420.0, 851.0));
        assert_eq!(moved_to(follow(&system, 10, None)), Some(11));
        // Closing the tab shown: it leaves the list and the tab beside it is shown.
        let seen = system.window(11).unwrap();
        system.close(11);
        system.select(10);
        assert_eq!(moved_to(follow(&system, 11, Some(&seen))), Some(10));
        // Without a successor in place, a window that left the list is closed.
        system.close(10);
        assert_eq!(follow(&system, 10, Some(&tab(10, true))), Follow::Gone);
    }

    #[test]
    fn a_second_window_over_the_shown_one_is_not_taken() {
        let system = FakeWindows::tabs(&[10, 11], 10);
        // Another Ghostty window right on top of the shared one, which is still on screen.
        let mut other = tab(20, true);
        other.frame = Rect::new(0.0, 39.0, 420.0, 879.0);
        lock(&system.windows).insert(0, other);
        assert!(matches!(follow(&system, 10, None), Follow::Shown(_)));
    }

    #[test]
    fn minimised_hidden_and_other_space_windows_stay_set_aside() {
        // Minimised (or its app hidden): the window behind it in the same place is not a tab.
        let system = FakeWindows::tabs(&[10], 10);
        lock(&system.windows).push(tab(20, true));
        lock(&system.windows)[0].on_screen = false;
        lock(&system.set_aside).push(10);
        assert!(matches!(follow(&system, 10, None), Follow::SetAside(_)));

        // Another Space: the window is still placed on its Space; the app's window on the
        // Space now shown is in the same place but on another Space.
        let system = FakeWindows::tabs(&[10], 10);
        lock(&system.windows)[0].on_screen = false;
        lock(&system.windows).push(tab(20, true));
        let spaces = [(10, vec![1]), (20, vec![2])].into_iter().collect();
        *lock(&system.spaces) = Some(spaces);
        assert!(matches!(follow(&system, 10, None), Follow::SetAside(_)));
        // Back on its Space it is shown again.
        lock(&system.windows)[0].on_screen = true;
        assert!(matches!(follow(&system, 10, None), Follow::Shown(_)));
    }

    #[test]
    fn closed_and_hidden_are_told_apart_by_the_app_windows_when_trusted() {
        let system = FakeWindows::tabs(&[10], 10);
        // Off screen, nothing in its place, no longer among the app's windows: closed (as
        // Ghostty's closed windows that stay listed).
        lock(&system.windows)[0].on_screen = false;
        lock(&system.app_windows).as_mut().unwrap().clear();
        assert_eq!(follow(&system, 10, None), Follow::Gone);
        // Without Accessibility the same window only counts as set aside.
        *lock(&system.app_windows) = None;
        assert!(matches!(follow(&system, 10, None), Follow::SetAside(_)));
        // Among the app's windows: set aside.
        *lock(&system.app_windows) = Some(vec![10]);
        assert!(matches!(follow(&system, 10, None), Follow::SetAside(_)));
    }

    #[test]
    fn of_several_windows_in_place_the_tabbed_then_the_frontmost_wins() {
        let system = FakeWindows::tabs(&[10, 11], 11);
        lock(&system.windows).push(tab(30, true));
        // 11 is in front of 30.
        assert_eq!(moved_to(follow(&system, 10, None)), Some(11));
        lock(&system.tabbed).push(30);
        assert_eq!(moved_to(follow(&system, 10, None)), Some(30));
    }

    #[test]
    fn a_front_window_of_an_app_that_is_not_active_is_raised_before_a_press() {
        let fake = FakeWindows::tabs(&[10], 10);
        fake.other_app_active.store(true, Ordering::SeqCst);
        let system = Arc::new(fake);
        // The host's own window is in front and never listed: the shared one is listed first.
        *lock(&system.front) = Some((10, 42, tab(10, true).frame));
        let mut aim = WindowAim::new(system.clone(), 10);
        assert!(aim.bring_forward());
        assert_eq!(*lock(&system.raised), vec![10]);
    }

    #[test]
    fn a_press_right_after_a_switch_goes_to_the_new_tab_without_raising_the_old() {
        let mut fake = FakeWindows::tabs(&[10, 11], 10);
        fake.raise_brings_front = true;
        let system = Arc::new(fake);
        *lock(&system.front) = Some((10, 42, tab(10, true).frame));
        let mut aim = WindowAim::new(system.clone(), 10);
        assert!(aim.bring_forward());
        // Cmd+Shift+] switched tabs; the very next press comes before the watch noticed.
        system.select(11);
        *lock(&system.front) = Some((11, 42, tab(11, true).frame));
        aim.in_front_at = None;
        assert!(aim.bring_forward());
        assert_eq!(aim.id(), 11);
        assert!(
            lock(&system.raised).is_empty(),
            "the old tab is never raised"
        );
        // Behind another app now: the new tab is the one raised.
        *lock(&system.front) = Some((3, 9, Rect::new(0.0, 0.0, 1512.0, 982.0)));
        aim.in_front_at = None;
        system.select(10);
        assert!(aim.bring_forward());
        assert_eq!(*lock(&system.raised), vec![10]);
        assert_eq!(aim.id(), 10);
        // The tab shown was closed: the press follows to the tab shown after it.
        system.close(10);
        system.select(11);
        *lock(&system.front) = Some((11, 42, tab(11, true).frame));
        aim.in_front_at = None;
        assert!(aim.bring_forward());
        assert_eq!(aim.id(), 11);
        assert_eq!(*lock(&system.raised), vec![10]);
    }

    #[test]
    fn a_share_follows_its_tabs_and_restores_through_the_one_shown() {
        let system = Arc::new(FakeWindows::tabs(&[10, 11, 12], 10));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(40));
        let original = system.frame(10);
        shares.share(10, Some((844.0, 390.0))).unwrap();
        system.select(11);
        assert_eq!(shares.resolve(10), 11);
        shares.moved(10, 11);
        assert!(shares.is_shared(11));
        assert!(shares.is_shared(10), "an earlier tab still names the share");
        // A refit naming the old tab fits the tab shown and answers with its number.
        let report = shares.refit(10, Some((390.0, 844.0))).unwrap();
        assert_eq!(report.window.id, 11);
        system.select(12);
        shares.moved(11, 12);
        // The session ends, naming the tab it started on: the group is restored once,
        // through the tab shown, to the frame from before the first fit.
        shares.release(10);
        assert!(!shares.is_shared(12));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(system.frame(12).width, original.width);
        assert_eq!(system.frame(12).height, original.height);
        assert_eq!(system.shown(), vec![12]);
    }

    #[test]
    fn a_reconnect_after_a_tab_change_keeps_the_original_frame() {
        let system = Arc::new(FakeWindows::tabs(&[10, 11], 10));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(80));
        let original = system.frame(10);
        shares.share(10, Some((844.0, 390.0))).unwrap();
        shares.release(10);
        // The viewer is gone for a moment; meanwhile the user switches tabs.
        system.select(11);
        let report = shares.share(10, Some((844.0, 390.0))).unwrap();
        assert_eq!(report.window.id, 11);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            system.frame(11).width,
            844.0,
            "still fitted after the grace"
        );
        shares.release(11);
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(
            (system.frame(11).width, system.frame(11).height),
            (original.width, original.height)
        );
    }

    #[test]
    fn a_tab_of_another_size_is_fitted_again_to_the_last_fit() {
        let system = Arc::new(FakeWindows::tabs(&[10, 11], 10));
        let shares = WindowShares::new(system.clone(), Duration::from_secs(5));
        shares.share(10, Some((390.0, 700.0))).unwrap();
        assert_eq!(system.frame(10).width, 390.0);
        // A refit is under way when the user switches to a tab that kept another size.
        shares.refit(10, Some((400.0, 700.0))).unwrap();
        system.select(11);
        system.user_sets(11, Rect::new(0.0, 39.0, 420.0, 879.0));
        shares.moved(10, 11);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            (system.frame(11).width, system.frame(11).height),
            (400.0, 700.0)
        );
        // A tab already at the fitted size is left alone.
        let sets = lock(&system.sets).len();
        system.select(10);
        system.user_sets(10, system.frame(11));
        shares.moved(11, 10);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(lock(&system.sets).len(), sets);
    }

    #[test]
    fn rapid_switching_lands_on_the_last_tab_shown() {
        let system = Arc::new(FakeWindows::tabs(&[10, 11, 12, 13], 10));
        let shares = WindowShares::new(system.clone(), Duration::from_secs(5));
        shares.share(10, None).unwrap();
        let mut at = 10;
        for next in [11, 12, 13, 12, 11, 10, 13] {
            system.select(next);
            // The watch catches some switches only after several happened.
            if next % 2 == 1 {
                continue;
            }
            // Switched away and back in between: still the same tab, nothing moved.
            if let Some(found) = moved_to(shares.follow(at)) {
                shares.moved(at, found);
                at = found;
            }
        }
        let found = moved_to(shares.follow(at)).unwrap();
        shares.moved(at, found);
        assert_eq!(found, 13);
        assert!(shares.is_shared(13));
        assert!(!lock(&shares.shares).contains_key(&10));
        assert_eq!(shares.resolve(10), 13);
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
    fn a_fit_larger_than_the_screen_shrinks_by_one_factor() {
        // A phone stage x 1.5 on a 1800 x 1169 point display, menu bar and Dock taken off.
        let visible = Rect::new(0.0, 25.0, 1800.0, 1080.0);
        let fitted = fit_frame(
            (630.0, 1318.0),
            visible,
            Rect::new(900.0, 300.0, 1200.0, 800.0),
        );
        assert_eq!(fitted.height, 1080.0, "as tall as the screen allows");
        assert_eq!(fitted.width, (630.0 * 1080.0 / 1318.0_f64).floor());
        let asked = 630.0 / 1318.0;
        assert!((fitted.width / fitted.height - asked).abs() * fitted.height < 1.0);
        // Moved only as far as needed to stay inside the area.
        assert_eq!((fitted.x, fitted.y), (900.0, 25.0));
        let right = fit_frame(
            (630.0, 1318.0),
            visible,
            Rect::new(1700.0, 500.0, 400.0, 300.0),
        );
        assert_eq!(right.x + right.width, 1800.0);
        // Wider than the screen too: the smaller factor wins for both sides.
        let wide = fit_frame((4000.0, 1000.0), visible, Rect::default());
        assert_eq!((wide.width, wide.height), (1800.0, 450.0));
    }

    #[test]
    fn a_window_without_a_frame_is_reported_as_taking_keys_only() {
        let report = WindowReport {
            window: WindowInfo {
                frame: Rect::default(),
                ..terminal()
            },
            width: 0.0,
            height: 0.0,
            resized: false,
            usable: None,
            on_virtual: false,
            room: None,
        };
        assert_eq!(report.to_json().bool("pointer"), Some(false));
    }

    #[test]
    fn a_large_fit_reports_the_usable_size_and_restores_the_original() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(30));
        let report = shares.share(7, Some((630.0, 1318.0))).unwrap();
        assert_eq!(report.usable, Some((1512.0, 920.0)));
        let json = report.to_json();
        let usable = json.object("usable").unwrap();
        assert_eq!(
            (usable.int("width"), usable.int("height")),
            (Some(1512), Some(920))
        );
        assert_eq!(report.height, 920.0);
        assert!(report.resized);
        // No fit asked: nothing said about the screen.
        assert_eq!(shares.refit(7, None).unwrap().to_json().get("usable"), None);
        assert_eq!(
            json.get("pointer"),
            None,
            "a window with a frame takes the pointer"
        );
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), terminal().frame);
    }

    #[test]
    fn a_decorated_window_is_fitted_inside_the_area_with_its_title_bar() {
        let mut fake = FakeWindows::with(terminal());
        fake.decoration = Some((1.0, 24.0, 1.0, 1.0));
        let system = Arc::new(fake);
        let shares = WindowShares::new(system.clone(), Duration::from_millis(30));
        let report = shares.share(7, Some((630.0, 1318.0))).unwrap();
        // 920 points of visible height, less the title bar and the bottom border.
        assert_eq!(report.usable, Some((1510.0, 895.0)));
        assert_eq!(report.height, 895.0);
        let frame = system.frame(7);
        assert_eq!(
            frame.y,
            25.0 + 24.0,
            "the title bar stays below the visible top"
        );
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), terminal().frame);
    }

    #[test]
    fn windows_of_unknown_owners_are_never_one_app() {
        // Two X11 windows without `_NET_WM_PID` in the same place: not tabs of one app.
        let mut shown = tab(11, true);
        shown.pid = 0;
        let mut left = tab(10, false);
        left.pid = 0;
        let system = FakeWindows::with(left.clone());
        lock(&system.windows).push(shown);
        assert_eq!(moved_to(follow(&system, 10, None)), None);
        system.close(10);
        assert_eq!(follow(&system, 10, Some(&left)), Follow::Gone);
        // Nor is an unknown owner's window in front taken for a sheet of ours.
        let mut ours = terminal();
        ours.pid = 0;
        let system = Arc::new(FakeWindows::with(ours));
        *lock(&system.front) = Some((8, 0, Rect::new(500.0, 120.0, 400.0, 200.0)));
        let mut aim = WindowAim::new(system.clone(), 7);
        assert!(!aim.bring_forward());
        assert_eq!(system.raises.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_window_with_a_minimum_size_reports_what_it_took() {
        let mut fake = FakeWindows::with(terminal());
        fake.smallest = (700.0, 100.0);
        let system = Arc::new(fake);
        let shares = WindowShares::new(system.clone(), Duration::from_millis(30));
        let report = shares.share(7, Some((630.0, 1318.0))).unwrap();
        // 630 x 1318 shrinks to 439 x 920; the window will not be narrower than 700.
        assert_eq!((report.width, report.height), (700.0, 920.0));
        assert!(report.resized, "it changed size, if not to the shape asked");
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), terminal().frame);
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
    fn a_window_is_brought_forward_when_it_is_shared_but_not_when_refitted() {
        let system = Arc::new(FakeWindows::with(terminal()));
        let shares = WindowShares::new(system.clone(), Duration::from_millis(30));
        assert!(shares.share(99, None).is_none());
        assert!(
            lock(&system.raised).is_empty(),
            "a closed window raises nothing"
        );
        shares.share(7, Some((844.0, 390.0))).unwrap();
        assert_eq!(*lock(&system.raised), vec![7]);
        shares.refit(7, Some((390.0, 844.0))).unwrap();
        assert_eq!(*lock(&system.raised), vec![7]);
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

    /// Virtual displays over a [`FakeWindows`]: the room display is listed right of display 1
    /// as display 50 while it exists.
    struct FakeRoom {
        system: Arc<FakeWindows>,
        user: Option<u32>,
        fail: std::sync::atomic::AtomicBool,
        side: Mutex<Option<u32>>,
        made: AtomicUsize,
        grown: AtomicUsize,
        removed: AtomicUsize,
        /// Removals ignored, as while the displays are being changed.
        kept: Mutex<usize>,
    }

    const ROOM_ID: u32 = 50;

    impl FakeRoom {
        fn over(system: Arc<FakeWindows>) -> Arc<FakeRoom> {
            Arc::new(FakeRoom {
                system,
                user: None,
                fail: Default::default(),
                side: Mutex::new(None),
                made: AtomicUsize::new(0),
                grown: AtomicUsize::new(0),
                removed: AtomicUsize::new(0),
                kept: Mutex::new(0),
            })
        }

        fn side(&self) -> Option<u32> {
            *lock(&self.side)
        }
    }

    impl RoomDisplays for FakeRoom {
        fn user_display(&self) -> Option<u32> {
            self.user
        }
        fn room_display(&self) -> Option<u32> {
            self.side().map(|_| ROOM_ID)
        }
        fn ensure_room(&self, side: u32, _hidpi: bool) -> Result<u32, String> {
            if self.fail.load(Ordering::SeqCst) {
                return Err("refused".into());
            }
            let mut now = lock(&self.side);
            match *now {
                Some(have) if have >= side => return Ok(ROOM_ID),
                Some(_) => self.grown.fetch_add(1, Ordering::SeqCst),
                None => self.made.fetch_add(1, Ordering::SeqCst),
            };
            *now = Some(side);
            let mut screens = lock(&self.system.screens);
            screens.retain(|(id, _, _)| *id != ROOM_ID);
            let side = f64::from(side);
            screens.push((
                ROOM_ID,
                Rect::new(1512.0, 0.0, side, side),
                Rect::new(1512.0, 24.0, side, side - 24.0),
            ));
            Ok(ROOM_ID)
        }
        fn remove_room(&self) {
            let kept = {
                let mut kept = lock(&self.kept);
                let keep = *kept > 0;
                *kept = kept.saturating_sub(1);
                keep
            };
            if kept {
                return;
            }
            self.removed.fetch_add(1, Ordering::SeqCst);
            *lock(&self.side) = None;
            lock(&self.system.screens).retain(|(id, _, _)| *id != ROOM_ID);
            // The system moves what was left there onto the main display, size kept.
            for w in lock(&self.system.windows).iter_mut() {
                if w.display == ROOM_ID {
                    w.display = 1;
                    w.frame.x = 40.0;
                    w.frame.y = 30.0;
                }
            }
        }
        fn largest_side(&self, hidpi: bool) -> u32 {
            if hidpi {
                4096
            } else {
                8192
            }
        }
    }

    /// The measured phone: 1258 x 2800 device pixels at 2x, so 629 x 1400 points in Sharp.
    const PHONE: (f64, f64) = (629.0, 1400.0);

    fn second_window() -> WindowInfo {
        WindowInfo {
            id: 8,
            pid: 43,
            app: "Notes".into(),
            title: "list".into(),
            frame: Rect::new(100.0, 200.0, 700.0, 500.0),
            display: 1,
            on_screen: true,
        }
    }

    fn roomy(grace: Duration) -> (Arc<FakeWindows>, Arc<FakeRoom>, Arc<WindowShares>) {
        let system = Arc::new(FakeWindows::with_screens(terminal()));
        lock(&system.windows).push(second_window());
        let room = FakeRoom::over(system.clone());
        let shares = WindowShares::with_room(system.clone(), grace, Some(room.clone()));
        (system, room, shares)
    }

    #[test]
    fn a_window_goes_to_a_virtual_display_only_for_a_real_shortfall() {
        let home = Rect::new(0.0, 25.0, 1800.0, 1080.0);
        let room = Some(Rect::new(0.0, 0.0, 4096.0, 4000.0));
        // Fits at home, or nearly: stays.
        assert_eq!(
            choose_place((844.0, 390.0), home, None, room, Choice::Home),
            Choice::Home
        );
        assert_eq!(
            choose_place((600.0, 1150.0), home, None, room, Choice::Home),
            Choice::Home,
            "6% smaller is not worth a display"
        );
        // The measured phone: 1080 of 1400 points tall at home (77%).
        assert_eq!(
            choose_place(PHONE, home, None, room, Choice::Home),
            Choice::Room
        );
        // No room display possible: home.
        assert_eq!(
            choose_place(PHONE, home, None, None, Choice::Home),
            Choice::Home
        );
        // A room display that gains too little is not made.
        let small = Some(Rect::new(0.0, 0.0, 1150.0, 1150.0));
        assert_eq!(
            choose_place(PHONE, home, None, small, Choice::Home),
            Choice::Home
        );
    }

    #[test]
    fn the_users_virtual_display_is_used_when_it_is_large_enough() {
        let home = Rect::new(0.0, 25.0, 1800.0, 1080.0);
        let room = Some(Rect::new(0.0, 0.0, 4096.0, 4000.0));
        let user = Some(Rect::new(1800.0, 25.0, 1290.0, 2770.0));
        assert_eq!(
            choose_place(PHONE, home, user, room, Choice::Home),
            Choice::User
        );
        // Too small to hold most of the fit: the room display, which can.
        let short = Some(Rect::new(1800.0, 25.0, 1000.0, 1250.0));
        assert_eq!(
            choose_place(PHONE, home, short, room, Choice::Home),
            Choice::Room
        );
        // Without a room display, a user display that gains enough still helps.
        assert_eq!(
            choose_place(PHONE, home, short, None, Choice::Home),
            Choice::User
        );
    }

    #[test]
    fn a_window_on_a_virtual_display_stays_there_when_the_viewer_turns() {
        let home = Rect::new(0.0, 25.0, 1800.0, 1080.0);
        let room = Some(Rect::new(0.0, 0.0, 4096.0, 4000.0));
        // Turned to landscape the fit would fit at home, but the window is not carried back.
        assert_eq!(
            choose_place((1400.0, 629.0), home, None, room, Choice::Room),
            Choice::Room
        );
        assert_eq!(
            choose_place((1400.0, 629.0), home, None, room, Choice::Home),
            Choice::Home
        );
        // The user's display went away: home again.
        assert_eq!(
            choose_place(PHONE, home, None, room, Choice::User),
            Choice::Room
        );
    }

    #[test]
    fn the_room_display_is_square_with_a_margin_and_never_too_large() {
        assert_eq!(room_side(1400.0, 4096), 1504);
        assert_eq!(room_side(1400.0, 4096) % 16, 0);
        assert!(f64::from(room_side(1400.0, 4096)) >= 1400.0 + ROOM_MARGIN);
        assert_eq!(room_side(9000.0, 4096), 4096);
        assert_eq!(room_side(0.0, 4096), 96);
        assert!(room_hidpi(Some(2.0)));
        assert!(!room_hidpi(Some(1.0)));
        assert!(room_hidpi(None));
    }

    #[test]
    fn room_is_read_only_with_a_fit() {
        let body = |text: &str| polter_json::parse_object(text.as_bytes()).unwrap();
        assert!(read_room(&body(
            r#"{"windowFit":{"width":629,"height":1400},"windowRoom":true}"#
        )));
        assert!(!read_room(&body(
            r#"{"windowFit":{"width":629,"height":1400}}"#
        )));
        assert!(!read_room(&body(r#"{"windowRoom":true}"#)));
    }

    #[test]
    fn a_tall_fit_moves_to_the_room_turns_there_and_comes_back() {
        let (system, room, shares) = roomy(Duration::from_millis(40));
        let original = system.frame(7);
        let report = shares.share_with(7, Some(PHONE), true).unwrap();
        // Whole, one point per point asked: 1:1 with the viewer's pixels at 2x.
        assert_eq!((report.width, report.height), PHONE);
        assert!(report.on_virtual && report.resized);
        assert_eq!(report.window.display, ROOM_ID);
        assert_eq!(system.display_of(7), ROOM_ID);
        assert_eq!(room.side(), Some(1504));
        assert_eq!(report.usable, Some((1512.0, 920.0)), "home's area");
        let json = report.to_json();
        assert_eq!(json.bool("virtualDisplay"), Some(true));
        assert_eq!(json.object("room").unwrap().int("height"), Some(1480));
        // The phone turns: the window stays on the room display, which needs no new size.
        let report = shares.refit_with(7, Some((1400.0, 629.0)), true).unwrap();
        assert_eq!((report.width, report.height), (1400.0, 629.0));
        assert!(report.on_virtual);
        assert_eq!(room.made.load(Ordering::SeqCst), 1);
        assert_eq!(room.grown.load(Ordering::SeqCst), 0);
        // The session ends: after the grace the window is back as it was, and the room gone.
        shares.release(7);
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(system.display_of(7), ROOM_ID, "not before the grace");
        assert_eq!(room.removed.load(Ordering::SeqCst), 0);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), original);
        assert_eq!(system.display_of(7), 1);
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
        assert_eq!(room.side(), None);
    }

    #[test]
    fn without_the_choice_a_window_never_leaves_its_display() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        let report = shares.share_with(7, Some(PHONE), false).unwrap();
        assert!(!report.on_virtual);
        assert_eq!(report.height, 920.0);
        assert_eq!(system.display_of(7), 1);
        assert_eq!(room.made.load(Ordering::SeqCst), 0);
        assert_eq!(report.to_json().bool("virtualDisplay"), Some(false));
        // A fit that holds at home never makes a display either.
        let report = shares.refit_with(7, Some((844.0, 390.0)), true).unwrap();
        assert!(!report.on_virtual);
        assert_eq!(room.made.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn turning_the_choice_off_brings_the_window_home_and_the_room_goes_later() {
        let (system, room, shares) = roomy(Duration::from_millis(40));
        let original = system.frame(7);
        shares.share_with(7, Some(PHONE), true).unwrap();
        let report = shares.refit_with(7, Some(PHONE), false).unwrap();
        assert!(!report.on_virtual);
        assert_eq!(system.display_of(7), 1);
        // Fitted at home from where it was before it went away.
        assert_eq!(report.height, 920.0);
        assert_eq!(system.frame(7).x, original.x);
        assert_eq!(room.removed.load(Ordering::SeqCst), 0, "not at once");
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), original);
    }

    #[test]
    fn two_viewers_share_one_room_display_grown_for_both() {
        let (system, room, shares) = roomy(Duration::from_millis(40));
        let originals = (system.frame(7), system.frame(8));
        shares.share_with(7, Some(PHONE), true).unwrap();
        // A tablet's taller fit grows the display; the first window keeps its place.
        let report = shares.share_with(8, Some((900.0, 1900.0)), true).unwrap();
        assert!(report.on_virtual);
        assert_eq!((report.width, report.height), (900.0, 1900.0));
        assert_eq!(room.side(), Some(2000));
        assert_eq!(
            (
                room.made.load(Ordering::SeqCst),
                room.grown.load(Ordering::SeqCst)
            ),
            (1, 1)
        );
        assert_eq!(system.display_of(7), ROOM_ID);
        // The first viewer leaves: its window comes back, the display stays for the second.
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), originals.0);
        assert_eq!(room.removed.load(Ordering::SeqCst), 0);
        assert_eq!(system.display_of(8), ROOM_ID);
        shares.release(8);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(8), originals.1);
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn switching_windows_quickly_keeps_one_room_display() {
        let (system, room, shares) = roomy(Duration::from_millis(60));
        // The viewer goes from one window to the other and back, each share before the
        // release of the one before, as a switch in a session does.
        shares.share_with(7, Some(PHONE), true).unwrap();
        shares.share_with(8, Some(PHONE), true).unwrap();
        shares.release(7);
        shares.share_with(7, Some(PHONE), true).unwrap();
        shares.release(8);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(room.made.load(Ordering::SeqCst), 1);
        assert_eq!(room.removed.load(Ordering::SeqCst), 0);
        assert_eq!(system.display_of(7), ROOM_ID);
        assert_eq!(system.display_of(8), 1, "the window left is restored");
        // A release and a share again within the grace: nothing made or removed.
        shares.release(7);
        std::thread::sleep(Duration::from_millis(10));
        shares.share_with(7, Some(PHONE), true).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(room.made.load(Ordering::SeqCst), 1);
        assert_eq!(room.removed.load(Ordering::SeqCst), 0);
        assert_eq!(system.display_of(7), ROOM_ID);
    }

    #[test]
    fn the_users_virtual_display_is_borrowed_but_never_changed() {
        let system = Arc::new(FakeWindows::with_screens(terminal()));
        lock(&system.screens).push((
            9,
            Rect::new(-1300.0, 0.0, 1290.0, 2796.0),
            Rect::new(-1300.0, 24.0, 1290.0, 2772.0),
        ));
        let mut room = FakeRoom::over(system.clone());
        Arc::get_mut(&mut room).unwrap().user = Some(9);
        let shares = WindowShares::with_room(
            system.clone(),
            Duration::from_millis(30),
            Some(room.clone()),
        );
        let original = system.frame(7);
        let report = shares.share_with(7, Some(PHONE), true).unwrap();
        assert!(report.on_virtual);
        assert_eq!(report.window.display, 9);
        assert_eq!((report.width, report.height), PHONE);
        assert_eq!(room.made.load(Ordering::SeqCst), 0);
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), original);
        assert_eq!(room.removed.load(Ordering::SeqCst), 0);
        assert!(lock(&system.screens).iter().any(|(id, _, _)| *id == 9));
    }

    #[test]
    fn a_room_display_that_cannot_be_made_leaves_the_fit_at_home() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        room.fail.store(true, Ordering::SeqCst);
        let report = shares.share_with(7, Some(PHONE), true).unwrap();
        assert!(!report.on_virtual);
        assert_eq!(report.height, 920.0);
        assert_eq!(system.display_of(7), 1);
        // Not tried again at every turn of the phone.
        room.fail.store(false, Ordering::SeqCst);
        shares.refit_with(7, Some(PHONE), true).unwrap();
        assert_eq!(room.made.load(Ordering::SeqCst), 0);
        assert_eq!(system.display_of(7), 1);
    }

    #[test]
    fn a_window_that_will_not_move_is_fitted_at_home_and_the_room_removed() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        *lock(&system.refused) = Some(ROOM_ID);
        let report = shares.share_with(7, Some(PHONE), true).unwrap();
        assert!(!report.on_virtual);
        assert_eq!(system.display_of(7), 1);
        assert_eq!(report.height, 920.0);
        assert_eq!(room.made.load(Ordering::SeqCst), 1);
        assert_eq!(room.removed.load(Ordering::SeqCst), 1, "at once");
        // Nor without Accessibility or in full screen is anything made.
        let mut fake = FakeWindows::with_screens(terminal());
        fake.arrange = false;
        let system = Arc::new(fake);
        let room = FakeRoom::over(system.clone());
        let shares = WindowShares::with_room(
            system.clone(),
            Duration::from_millis(30),
            Some(room.clone()),
        );
        assert!(!shares.share_with(7, Some(PHONE), true).unwrap().on_virtual);
        assert_eq!(room.made.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_window_closed_on_the_room_display_lets_it_go() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        shares.share_with(7, Some(PHONE), true).unwrap();
        system.close(7);
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
        assert_eq!(room.side(), None);
    }

    #[test]
    fn a_window_the_system_moved_off_a_vanished_display_gets_its_frame_back() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        let original = system.frame(7);
        shares.share_with(7, Some(PHONE), true).unwrap();
        // The room display went away under the window: the system put it on display 1 at
        // the size it had there, taller than that display.
        room.remove_room();
        assert_eq!(system.display_of(7), 1);
        assert_eq!(system.frame(7).height, PHONE.1);
        shares.restore_all();
        assert_eq!(system.frame(7), original);
    }

    #[test]
    fn quitting_puts_a_window_on_the_room_display_back() {
        let (system, _room, shares) = roomy(Duration::from_secs(5));
        let original = system.frame(7);
        shares.share_with(7, Some(PHONE), true).unwrap();
        // Moved, even resized, there by someone who found it: it still comes back whole.
        system.user_sets(7, Rect::new(1600.0, 100.0, 500.0, 500.0));
        shares.restore_all();
        assert_eq!(system.frame(7), original);
        assert_eq!(system.display_of(7), 1);
    }

    #[test]
    fn a_window_taken_home_and_resized_by_the_user_is_left_alone() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        shares.share_with(7, Some(PHONE), true).unwrap();
        system.user_sets(7, Rect::new(50.0, 60.0, 900.0, 600.0));
        lock(&system.windows)[0].display = 1;
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), Rect::new(50.0, 60.0, 900.0, 600.0));
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn input_finds_a_window_on_the_room_display() {
        let (system, _room, shares) = roomy(Duration::from_secs(5));
        shares.share_with(7, Some(PHONE), true).unwrap();
        let frame = system.frame(7);
        // A press: the window is the front one, on the room display.
        *lock(&system.front) = Some((7, 42, frame));
        let mut aim = WindowAim::new(system.clone(), 7);
        assert!(aim.bring_forward());
        assert_eq!(
            system.raises.load(Ordering::SeqCst),
            1,
            "only the share raised"
        );
        assert_eq!(aim.window(true).unwrap().display, ROOM_ID);
        // A point in the window maps into the room display's bounds, as drops and the
        // input helper map it.
        let bounds = system.display_bounds(ROOM_ID).unwrap();
        let centre = bounds.normalize(frame.point_at(0.5, 0.5)).unwrap();
        assert!(centre.0 > 0.0 && centre.0 < 1.0 && centre.1 > 0.0 && centre.1 < 1.0);
        // Behind another app on the main display: raised before the press.
        let mut fake_front = aim;
        fake_front.in_front_at = None;
        *lock(&system.front) = Some((3, 9, Rect::new(0.0, 0.0, 1512.0, 982.0)));
        assert!(
            !fake_front.bring_forward(),
            "the fake raise does not bring it forward"
        );
        assert_eq!(*lock(&system.raised), vec![7, 7]);
    }

    #[test]
    fn turning_the_choice_off_asks_again_when_the_window_is_held_on_the_room() {
        let (system, room, shares) = roomy(Duration::from_millis(40));
        shares.share_with(7, Some(PHONE), true).unwrap();
        // The system keeps the window on the room display at the first try.
        *lock(&system.held) = Some((ROOM_ID, 1));
        let report = shares.refit_with(7, Some(PHONE), false).unwrap();
        assert!(!report.on_virtual);
        assert_eq!(system.display_of(7), 1, "home at the second try");
        assert_eq!(report.window.display, 1);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_window_that_will_not_leave_the_room_is_reported_there_and_taken_home_before_it_goes() {
        let (system, room, shares) = roomy(Duration::from_millis(40));
        shares.share_with(7, Some(PHONE), true).unwrap();
        *lock(&system.held) = Some((ROOM_ID, 3));
        let report = shares.refit_with(7, Some(PHONE), false).unwrap();
        // Still there: the viewer is told so, and the display is not removed under it.
        assert!(report.on_virtual);
        assert_eq!(report.window.display, ROOM_ID);
        assert_eq!(room.removed.load(Ordering::SeqCst), 0);
        // After the grace the window is asked home once more, then the display goes.
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
        assert_eq!(system.display_of(7), 1);
        let frame = system.frame(7);
        assert!(
            frame.height <= 920.0,
            "fitted at home, not thrown there: {frame:?}"
        );
        assert_ne!((frame.x, frame.y), (40.0, 30.0));
        // The viewer leaves: the window gets its frame back.
        let original = Rect::new(300.0, 100.0, 1200.0, 800.0);
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(system.frame(7), original);
    }

    #[test]
    fn a_window_restored_off_the_room_at_the_last_try_keeps_its_frame() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        let original = system.frame(7);
        shares.share_with(7, Some(PHONE), true).unwrap();
        // Both tries of the restore leave it there; it is moved home before the display goes.
        *lock(&system.held) = Some((ROOM_ID, 2));
        shares.release(7);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(room.removed.load(Ordering::SeqCst), 1);
        assert_eq!(system.frame(7), original);
        assert_eq!(system.display_of(7), 1);
    }

    #[test]
    fn a_room_display_slow_to_take_windows_is_tried_again() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        *lock(&system.refused) = Some(ROOM_ID);
        *lock(&system.refusals) = Some(1);
        let report = shares.share_with(7, Some(PHONE), true).unwrap();
        assert!(report.on_virtual);
        assert_eq!(system.display_of(7), ROOM_ID);
        assert_eq!(room.removed.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_room_display_kept_at_the_first_removal_is_removed_later() {
        let (system, room, shares) = roomy(Duration::from_millis(30));
        shares.share_with(7, Some(PHONE), true).unwrap();
        *lock(&room.kept) = 1;
        shares.refit_with(7, Some(PHONE), false).unwrap();
        assert_eq!(system.display_of(7), 1);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(room.side(), None, "the room display never outlives its use");
    }
}
