//! Synthesized native file drag-and-drop into the app under a point, without touching the
//! general pasteboard.
//!
//! Calls block the calling thread; run them off the main thread (the live drag needs the main
//! run loop free to deliver AppKit drag callbacks). Drags are serialized FIFO, and a drag
//! whose OS session outlives the call keeps the slot until the session ends.

use crate::cancel::CancelToken;
use crate::geometry::{CGPoint, CGRect, CGSize};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// How a drag attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropVerdict {
    /// The target accepted the drop.
    Dropped,
    /// The drag could not start or the target refused it.
    Rejected,
    /// The caller cancelled.
    Cancelled,
    /// The OS drag session did not report an end in time.
    Indeterminate,
}

/// Callback run once when a still-live OS drag session finally ends.
pub type SettledCallback = Box<dyn FnOnce() + Send>;
/// Registers a [`SettledCallback`] with a still-live OS drag session.
pub type SettleRegistrar = Box<dyn FnOnce(SettledCallback) + Send>;

/// Result of one drag executor run.
pub struct RunReport {
    /// Outcome of the attempt.
    pub outcome: DropVerdict,
    /// For a session that is still live, registers a callback for when it ends.
    pub when_drag_settles: Option<SettleRegistrar>,
}

impl RunReport {
    /// A result with no late-settle hook.
    pub fn new(outcome: DropVerdict) -> Self {
        Self {
            outcome,
            when_drag_settles: None,
        }
    }

    /// A result whose live session reports its end through `registrar`.
    pub fn with_settle(outcome: DropVerdict, registrar: SettleRegistrar) -> Self {
        Self {
            outcome,
            when_drag_settles: Some(registrar),
        }
    }
}

/// Points of a synthesized drag in global display coordinates (top-left origin), and the
/// AppKit frame (bottom-left origin) of the tiny source panel at the start point.
#[derive(Clone, Debug, PartialEq)]
pub struct DragLayout {
    /// Drop point.
    pub dest_quartz: CGPoint,
    /// Point where the mouse goes down.
    pub origin_quartz: CGPoint,
    /// Intermediate drag points, ending at the target.
    pub glide_points: Vec<CGPoint>,
    /// Source panel frame in AppKit coordinates.
    pub panel_rect_appkit: CGRect,
}

/// Runs one drag: `(files, geometry, timeout seconds, cancel)`.
pub type DragRunner = dyn Fn(&[PathBuf], &DragLayout, f64, &CancelToken) -> RunReport + Send + Sync;

/// Result of [`NativeFileDrag::perform_drop_with_fallback`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DropResult {
    /// The target accepted the native drop.
    pub dropped: bool,
    /// The files reached the target (dropped, or pasted by the fallback).
    pub pasted: bool,
    /// The call was cancelled.
    pub cancelled: bool,
    /// The OS drag session is still running; the outcome is unknown.
    pub pending: bool,
}

impl DropResult {
    fn new(dropped: bool, pasted: bool, cancelled: bool, pending: bool) -> Self {
        Self {
            dropped,
            pasted,
            cancelled,
            pending,
        }
    }
}

fn low_x(r: &CGRect) -> f64 {
    r.origin.x.min(r.origin.x + r.size.width)
}
fn high_x(r: &CGRect) -> f64 {
    r.origin.x.max(r.origin.x + r.size.width)
}
fn low_y(r: &CGRect) -> f64 {
    r.origin.y.min(r.origin.y + r.size.height)
}
fn high_y(r: &CGRect) -> f64 {
    r.origin.y.max(r.origin.y + r.size.height)
}
fn centre_x(r: &CGRect) -> f64 {
    (low_x(r) + high_x(r)) / 2.0
}
fn centre_y(r: &CGRect) -> f64 {
    (low_y(r) + high_y(r)) / 2.0
}

/// Whether `p` lies in `r` (min edges inclusive, max edges exclusive), as CoreGraphics tests.
pub fn rect_contains(r: &CGRect, p: CGPoint) -> bool {
    r.size.width != 0.0
        && r.size.height != 0.0
        && p.x >= low_x(r)
        && p.x < high_x(r)
        && p.y >= low_y(r)
        && p.y < high_y(r)
}

/// Computes clamped target, start and step points and the source panel frame for a drag to
/// normalized `(unit_x, unit_y)` within `screen_rect`.
pub fn plan_drag(
    unit_x: f64,
    unit_y: f64,
    screen_rect: CGRect,
    main_screen_height: f64,
    steps: i64,
    origin_inset: f64,
    panel_extent: f64,
) -> DragLayout {
    let b = screen_rect;
    if !(b.size.width > 0.0 && b.size.height > 0.0) {
        let zero = CGPoint::new(0.0, 0.0);
        return DragLayout {
            dest_quartz: zero,
            origin_quartz: zero,
            glide_points: vec![zero],
            panel_rect_appkit: CGRect::new(zero, CGSize::new(panel_extent, panel_extent)),
        };
    }

    let cx = unit_x.ordered_clamp(0.0, 1.0);
    let cy = unit_y.ordered_clamp(0.0, 1.0);

    let wanted_x = b.origin.x + cx * b.size.width;
    let wanted_y = b.origin.y + cy * b.size.height;

    let goal_x = if b.size.width > 2.0 {
        (low_x(&b) + 1.0).ordered_max((high_x(&b) - 1.0).ordered_min(wanted_x))
    } else {
        centre_x(&b)
    };
    let goal_y = if b.size.height > 2.0 {
        (low_y(&b) + 1.0).ordered_max((high_y(&b) - 1.0).ordered_min(wanted_y))
    } else {
        centre_y(&b)
    };

    let target = CGPoint::new(goal_x, goal_y);
    let margin = (panel_extent / 2.0).ordered_max(2.0);

    let from_x = if b.size.width <= 2.0 * margin {
        centre_x(&b)
    } else {
        let candidate = if target.x - low_x(&b) >= origin_inset + margin {
            target.x - origin_inset
        } else {
            target.x + origin_inset
        };
        (low_x(&b) + margin).ordered_max((high_x(&b) - margin).ordered_min(candidate))
    };
    let from_y = if b.size.height <= 2.0 * margin {
        centre_y(&b)
    } else {
        let candidate = if target.y - low_y(&b) >= origin_inset + margin {
            target.y - origin_inset
        } else {
            target.y + origin_inset
        };
        (low_y(&b) + margin).ordered_max((high_y(&b) - margin).ordered_min(candidate))
    };

    let start = CGPoint::new(from_x, from_y);
    let glide_count = steps.max(1);
    let glide_steps = (1..=glide_count)
        .map(|i| {
            let t = i as f64 / glide_count as f64;
            CGPoint::new(
                start.x + (target.x - start.x) * t,
                start.y + (target.y - start.y) * t,
            )
        })
        .collect();

    let appkit_start_y = main_screen_height - start.y;
    let panel_rect_appkit = CGRect::new(
        CGPoint::new(
            start.x - panel_extent / 2.0,
            appkit_start_y - panel_extent / 2.0,
        ),
        CGSize::new(panel_extent, panel_extent),
    );

    DragLayout {
        dest_quartz: target,
        origin_quartz: start,
        glide_points: glide_steps,
        panel_rect_appkit,
    }
}

/// [`plan_drag`] with the default settings: 6 steps, 24 pt offset, 12 pt panel.
pub fn compute_drag_geometry_default(
    unit_x: f64,
    unit_y: f64,
    screen_rect: CGRect,
    main_screen_height: f64,
) -> DragLayout {
    plan_drag(
        unit_x,
        unit_y,
        screen_rect,
        main_screen_height,
        6,
        24.0,
        12.0,
    )
}

/// Comparison-based `min`/`max`/clamp that keep the receiver when the comparison is false,
/// so a NaN receiver is returned and a NaN argument is ignored (unlike `f64::min`/`max`).
trait OrderedMinMax {
    fn ordered_min(self, other: f64) -> f64;
    fn ordered_max(self, other: f64) -> f64;
    fn ordered_clamp(self, lo: f64, hi: f64) -> f64;
}

impl OrderedMinMax for f64 {
    // `other` if `other < self`, else `self`.
    fn ordered_min(self, other: f64) -> f64 {
        if other < self {
            other
        } else {
            self
        }
    }
    // `other` if `other >= self`, else `self`.
    fn ordered_max(self, other: f64) -> f64 {
        if other >= self {
            other
        } else {
            self
        }
    }
    // max(lo, min(hi, v)).
    fn ordered_clamp(self, lo: f64, hi: f64) -> f64 {
        lo.ordered_max(hi.ordered_min(self))
    }
}

/// Mouse events a drag sequence posts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEventKind {
    /// Cursor move without buttons.
    MouseMoved,
    /// Left button down.
    LeftMouseDown,
    /// Move with the left button held.
    LeftMouseDragged,
    /// Left button up.
    LeftMouseUp,
}

/// Side effects of a drag sequence, so the sequence logic can run without a real session.
pub trait DragEventSink {
    /// Posts a mouse event at `point` (`previous` for drag deltas); `false` if it could not.
    fn send_mouse(
        &mut self,
        kind: MouseEventKind,
        point: CGPoint,
        previous: Option<CGPoint>,
    ) -> bool;
    /// Posts an Escape key press to cancel a live drag.
    fn send_escape(&mut self) {}
    /// Waits for the drag session to start; `false` on timeout.
    fn await_drag_start(&mut self) -> bool;
    /// Waits for the drag session to end; its drag operation mask, or `None` on timeout.
    fn await_drag_end(&mut self) -> Option<usize>;
}

/// Pauses inside a drag sequence, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventTimings {
    /// Pause after each drag step.
    pub glide_pause_ms: u64,
    /// Pause between the initial move and mouse down.
    pub rest_ms: u64,
    /// Hover time at the target before mouse up.
    pub hover_ms: u64,
}

impl Default for EventTimings {
    fn default() -> Self {
        Self {
            glide_pause_ms: 12,
            rest_ms: 15,
            hover_ms: 40,
        }
    }
}

impl EventTimings {
    /// No pauses at all.
    pub const ZERO: EventTimings = EventTimings {
        glide_pause_ms: 0,
        rest_ms: 0,
        hover_ms: 0,
    };
}

fn points_equal(a: CGPoint, b: CGPoint) -> bool {
    a.x == b.x && a.y == b.y
}

/// Posts the drag event sequence. Whenever mouse down was posted, a mouse up is posted
/// before returning (after an Escape when cancelled, at the start point when cancelled or
/// when the up at the target failed).
pub fn play_events(
    geometry: &DragLayout,
    sink: &mut dyn DragEventSink,
    timings: EventTimings,
    cancel: &CancelToken,
) -> DropVerdict {
    let mut press_sent = false;
    let mut release_sent = false;
    let mut cursor_was = geometry.origin_quartz;

    let outcome = (|| {
        if cancel.is_cancelled() {
            return DropVerdict::Cancelled;
        }
        if !sink.send_mouse(MouseEventKind::MouseMoved, geometry.origin_quartz, None) {
            return DropVerdict::Rejected;
        }
        if timings.rest_ms > 0 {
            cancel.sleep_ms(timings.rest_ms);
            if cancel.is_cancelled() {
                return DropVerdict::Cancelled;
            }
        }

        if !sink.send_mouse(MouseEventKind::LeftMouseDown, geometry.origin_quartz, None) {
            return DropVerdict::Rejected;
        }
        press_sent = true;

        let started = sink.await_drag_start();
        if cancel.is_cancelled() {
            return DropVerdict::Cancelled;
        }
        if !started {
            return DropVerdict::Rejected;
        }

        for step in &geometry.glide_points {
            if cancel.is_cancelled() {
                return DropVerdict::Cancelled;
            }
            let prev = cursor_was;
            cursor_was = *step;
            let _ = sink.send_mouse(MouseEventKind::LeftMouseDragged, *step, Some(prev));
            if timings.glide_pause_ms > 0 {
                cancel.sleep_ms(timings.glide_pause_ms);
                if cancel.is_cancelled() {
                    return DropVerdict::Cancelled;
                }
            }
        }

        if timings.hover_ms > 0 {
            cancel.sleep_ms(timings.hover_ms);
            if cancel.is_cancelled() {
                return DropVerdict::Cancelled;
            }
        }

        if cancel.is_cancelled() {
            return DropVerdict::Cancelled;
        }
        cursor_was = geometry.dest_quartz;
        if sink.send_mouse(MouseEventKind::LeftMouseUp, geometry.dest_quartz, None) {
            release_sent = true;
        } else {
            return DropVerdict::Indeterminate;
        }

        match sink.await_drag_end() {
            None => DropVerdict::Indeterminate,
            Some(0) => DropVerdict::Rejected,
            Some(_) => DropVerdict::Dropped,
        }
    })();

    if press_sent && !release_sent {
        let cancelled = cancel.is_cancelled();
        if cancelled {
            sink.send_escape();
        }
        let let_go_at = if cancelled || points_equal(cursor_was, geometry.dest_quartz) {
            geometry.origin_quartz
        } else {
            cursor_was
        };
        let _ = sink.send_mouse(MouseEventKind::LeftMouseUp, let_go_at, None);
    }
    outcome
}

/// Outcome after accounting for an OS session that started but has not ended: anything but
/// a cancel becomes indeterminate.
pub fn judge_live_drag(
    played_outcome: DropVerdict,
    started_flag: bool,
    ended_flag: bool,
) -> DropVerdict {
    if started_flag && !ended_flag {
        return if played_outcome == DropVerdict::Cancelled {
            DropVerdict::Cancelled
        } else {
            DropVerdict::Indeterminate
        };
    }
    played_outcome
}

#[derive(Default)]
struct SlotState {
    drag_running: bool,
    waiter_serial: u64,
    waiters: VecDeque<u64>,
    granted: HashSet<u64>,
}

/// FIFO slot serializing drags.
#[derive(Default)]
struct Slot {
    state: Mutex<SlotState>,
    cv: Condvar,
}

const SLOT_POLL: Duration = Duration::from_millis(5);

impl Slot {
    fn lock(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn acquire(&self, cancel: &CancelToken) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        let mut s = self.lock();
        if !s.drag_running {
            s.drag_running = true;
            return true;
        }
        s.waiter_serial = s.waiter_serial.wrapping_add(1);
        let id = s.waiter_serial;
        s.waiters.push_back(id);
        let acquired = loop {
            if s.granted.remove(&id) {
                break true;
            }
            if cancel.is_cancelled() {
                s.waiters.retain(|w| *w != id);
                break false;
            }
            s = match self.cv.wait_timeout(s, SLOT_POLL) {
                Ok((g, _)) => g,
                Err(e) => e.into_inner().0,
            };
        };
        drop(s);
        if !acquired {
            return false;
        }
        if cancel.is_cancelled() {
            self.release();
            return false;
        }
        true
    }

    fn release(&self) {
        let mut s = self.lock();
        match s.waiters.pop_front() {
            None => s.drag_running = false,
            Some(next) => {
                s.granted.insert(next);
            }
        }
        drop(s);
        self.cv.notify_all();
    }
}

/// Releases the slot on drop unless disarmed.
struct SlotGuard {
    slot: Arc<Slot>,
    armed: bool,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if self.armed {
            self.slot.release();
        }
    }
}

/// Whether the process may post synthetic input events.
pub type AccessCheck = Box<dyn Fn() -> bool + Send + Sync>;
/// Global bounds of a display id.
pub type BoundsProvider = Box<dyn Fn(u32) -> CGRect + Send + Sync>;
/// Height of the primary display.
pub type HeightProvider = Box<dyn Fn() -> f64 + Send + Sync>;

/// Native file drag dispatcher.
pub struct NativeFileDrag {
    may_post_events: AccessCheck,
    screen_rect_source: BoundsProvider,
    main_height_source: HeightProvider,
    limit_secs: f64,
    executor: Box<DragRunner>,
    slot: Arc<Slot>,
}

impl Default for NativeFileDrag {
    fn default() -> Self {
        Self::new()
    }
}

/// Default end-of-session timeout, in seconds.
pub const DEFAULT_DRAG_TIMEOUT_SECONDS: f64 = 1.5;

impl NativeFileDrag {
    /// A dispatcher using the real permission check, display bounds and live AppKit drag.
    #[cfg(target_os = "macos")]
    pub fn new() -> Self {
        Self::with_providers(
            Box::new(crate::drag_live::preflight_post_event_access),
            Box::new(crate::drag_live::screen_rect),
            Box::new(crate::drag_live::main_screen_height),
            DEFAULT_DRAG_TIMEOUT_SECONDS,
            None,
        )
    }

    /// A dispatcher using an XDND drag on X11 and a data-device drag on Sway; on other Linux
    /// desktops every drop goes to the fallback the caller passes (the clipboard), as when
    /// event posting is not allowed.
    #[cfg(target_os = "linux")]
    pub fn new() -> Self {
        Self::with_providers(
            Box::new(|| crate::linux::xdnd::available() || crate::linux::wl_drag::available()),
            Box::new(linux_screen_rect),
            Box::new(|| 0.0),
            DEFAULT_DRAG_TIMEOUT_SECONDS,
            None,
        )
    }

    /// A dispatcher for Windows, which has no synthesized native drag: every drop goes to the
    /// fallback the caller passes (the clipboard), as when event posting is not allowed.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn new() -> Self {
        Self::with_providers(
            Box::new(|| false),
            Box::new(|_| CGRect::ZERO),
            Box::new(|| 0.0),
            DEFAULT_DRAG_TIMEOUT_SECONDS,
            None,
        )
    }

    /// A dispatcher with injected providers; `executor: None` uses the live AppKit drag (the
    /// XDND drag on Linux, a drag that is always rejected on Windows).
    pub fn with_providers(
        may_post_events: AccessCheck,
        screen_rect_source: BoundsProvider,
        main_height_source: HeightProvider,
        limit_secs: f64,
        executor: Option<Box<DragRunner>>,
    ) -> Self {
        Self {
            may_post_events,
            screen_rect_source,
            main_height_source,
            limit_secs,
            executor: executor.unwrap_or_else(|| Box::new(live_drag)),
            slot: Arc::new(Slot::default()),
        }
    }

    /// Drags `files` onto normalized `(unit_x, unit_y)` of `display_id`, running `fallback`
    /// (in the same FIFO slot) only when there is no permission, no display, or the drop was
    /// definitively rejected.
    pub fn perform_drop_with_fallback(
        &self,
        files: &[PathBuf],
        unit_x: f64,
        unit_y: f64,
        display_id: u32,
        cancel: &CancelToken,
        fallback: impl FnOnce() -> bool,
    ) -> DropResult {
        if files.is_empty() || !unit_x.is_finite() || !unit_y.is_finite() {
            return DropResult::default();
        }
        if !self.slot.acquire(cancel) {
            return DropResult::new(false, false, true, false);
        }
        let mut guard = SlotGuard {
            slot: self.slot.clone(),
            armed: true,
        };

        if !(self.may_post_events)() {
            if cancel.is_cancelled() {
                return DropResult::new(false, false, true, false);
            }
            let pasted = fallback();
            return DropResult::new(false, pasted, false, false);
        }

        let bounds = (self.screen_rect_source)(display_id);
        if !(bounds.size.width > 0.0 && bounds.size.height > 0.0) {
            if cancel.is_cancelled() {
                return DropResult::new(false, false, true, false);
            }
            let pasted = fallback();
            return DropResult::new(false, pasted, false, false);
        }

        let main_height = (self.main_height_source)();
        let geometry = compute_drag_geometry_default(unit_x, unit_y, bounds, main_height);

        if cancel.is_cancelled() {
            return DropResult::new(false, false, true, false);
        }

        let exec = (self.executor)(files, &geometry, self.limit_secs, cancel);
        let hold_until_settled = |guard: &mut SlotGuard, registrar: Option<SettleRegistrar>| {
            if let Some(register) = registrar {
                guard.armed = false;
                let slot = guard.slot.clone();
                register(Box::new(move || slot.release()));
            }
        };
        match exec.outcome {
            DropVerdict::Dropped => DropResult::new(true, true, false, false),
            DropVerdict::Cancelled => {
                hold_until_settled(&mut guard, exec.when_drag_settles);
                DropResult::new(false, false, true, false)
            }
            DropVerdict::Indeterminate => {
                // Hold the slot until the OS drag session ends.
                hold_until_settled(&mut guard, exec.when_drag_settles);
                DropResult::new(false, false, false, true)
            }
            DropVerdict::Rejected => {
                if cancel.is_cancelled() {
                    return DropResult::new(false, false, true, false);
                }
                let pasted = fallback();
                DropResult::new(false, pasted, false, false)
            }
        }
    }

    /// Drags without a fallback; `true` only when the target accepted the drop.
    pub fn perform_drop(
        &self,
        files: &[PathBuf],
        unit_x: f64,
        unit_y: f64,
        display_id: u32,
        cancel: &CancelToken,
    ) -> bool {
        self.perform_drop_with_fallback(files, unit_x, unit_y, display_id, cancel, || false)
            .dropped
    }
}

#[cfg(target_os = "macos")]
use crate::drag_live::drive_live_drag as live_drag;

/// The bounds of a display: root pixels on X11, layout points on Sway.
#[cfg(target_os = "linux")]
fn linux_screen_rect(display_id: u32) -> CGRect {
    if crate::linux::xdnd::available() {
        crate::linux::xdnd::screen_rect(display_id)
    } else {
        crate::linux::wl_drag::screen_rect(display_id)
    }
}

/// The XDND drag on X11, the data-device drag on Sway.
#[cfg(target_os = "linux")]
fn live_drag(
    files: &[PathBuf],
    geometry: &DragLayout,
    limit_secs: f64,
    cancel: &CancelToken,
) -> RunReport {
    if crate::linux::wl_drag::available() {
        crate::linux::wl_drag::drag_files(files, geometry, limit_secs, cancel)
    } else {
        crate::linux::xdnd::drag_files(files, geometry, limit_secs, cancel)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn live_drag(_: &[PathBuf], _: &DragLayout, _: f64, _: &CancelToken) -> RunReport {
    RunReport::new(DropVerdict::Rejected)
}

#[cfg(test)]
#[path = "drag_tests.rs"]
mod tests;
