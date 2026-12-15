//! Synthesized native file drag-and-drop into the app under a point, without touching the
//! general pasteboard.
//!
//! Calls block the calling thread; run them off the main thread (the live drag needs the main
//! run loop free to deliver AppKit drag callbacks). Drags are serialized FIFO, and a drag
//! whose OS session outlives the call keeps the slot until the session ends.

use crate::cancel::CancelToken;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// How a drag attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropOutcome {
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
pub struct ExecutionResult {
    /// Outcome of the attempt.
    pub outcome: DropOutcome,
    /// For a session that is still live, registers a callback for when it ends.
    pub on_session_settled: Option<SettleRegistrar>,
}

impl ExecutionResult {
    /// A result with no late-settle hook.
    pub fn new(outcome: DropOutcome) -> Self {
        Self {
            outcome,
            on_session_settled: None,
        }
    }

    /// A result whose live session reports its end through `registrar`.
    pub fn with_settle(outcome: DropOutcome, registrar: SettleRegistrar) -> Self {
        Self {
            outcome,
            on_session_settled: Some(registrar),
        }
    }
}

/// Points of a synthesized drag in global display coordinates (top-left origin), and the
/// AppKit frame (bottom-left origin) of the tiny source panel at the start point.
#[derive(Clone, Debug, PartialEq)]
pub struct DragGeometry {
    /// Drop point.
    pub target_cg: CGPoint,
    /// Point where the mouse goes down.
    pub start_cg: CGPoint,
    /// Intermediate drag points, ending at the target.
    pub drag_steps_cg: Vec<CGPoint>,
    /// Source panel frame in AppKit coordinates.
    pub panel_frame_ns: CGRect,
}

/// Runs one drag: `(files, geometry, timeout seconds, cancel)`.
pub type DragExecutor =
    dyn Fn(&[PathBuf], &DragGeometry, f64, &CancelToken) -> ExecutionResult + Send + Sync;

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

fn min_x(r: &CGRect) -> f64 {
    r.origin.x.min(r.origin.x + r.size.width)
}
fn max_x(r: &CGRect) -> f64 {
    r.origin.x.max(r.origin.x + r.size.width)
}
fn min_y(r: &CGRect) -> f64 {
    r.origin.y.min(r.origin.y + r.size.height)
}
fn max_y(r: &CGRect) -> f64 {
    r.origin.y.max(r.origin.y + r.size.height)
}
fn mid_x(r: &CGRect) -> f64 {
    (min_x(r) + max_x(r)) / 2.0
}
fn mid_y(r: &CGRect) -> f64 {
    (min_y(r) + max_y(r)) / 2.0
}

/// Whether `p` lies in `r` (min edges inclusive, max edges exclusive), as CoreGraphics tests.
pub fn rect_contains(r: &CGRect, p: CGPoint) -> bool {
    r.size.width != 0.0
        && r.size.height != 0.0
        && p.x >= min_x(r)
        && p.x < max_x(r)
        && p.y >= min_y(r)
        && p.y < max_y(r)
}

/// Computes clamped target, start and step points and the source panel frame for a drag to
/// normalized `(norm_x, norm_y)` within `display_bounds`.
pub fn compute_drag_geometry(
    norm_x: f64,
    norm_y: f64,
    display_bounds: CGRect,
    primary_display_height: f64,
    steps: i64,
    start_offset: f64,
    panel_size: f64,
) -> DragGeometry {
    let b = display_bounds;
    if !(b.size.width > 0.0 && b.size.height > 0.0) {
        let zero = CGPoint::new(0.0, 0.0);
        return DragGeometry {
            target_cg: zero,
            start_cg: zero,
            drag_steps_cg: vec![zero],
            panel_frame_ns: CGRect::new(zero, CGSize::new(panel_size, panel_size)),
        };
    }

    let cx = norm_x.ordered_clamp(0.0, 1.0);
    let cy = norm_y.ordered_clamp(0.0, 1.0);

    let raw_target_x = b.origin.x + cx * b.size.width;
    let raw_target_y = b.origin.y + cy * b.size.height;

    let target_x = if b.size.width > 2.0 {
        (min_x(&b) + 1.0).ordered_max((max_x(&b) - 1.0).ordered_min(raw_target_x))
    } else {
        mid_x(&b)
    };
    let target_y = if b.size.height > 2.0 {
        (min_y(&b) + 1.0).ordered_max((max_y(&b) - 1.0).ordered_min(raw_target_y))
    } else {
        mid_y(&b)
    };

    let target = CGPoint::new(target_x, target_y);
    let margin = (panel_size / 2.0).ordered_max(2.0);

    let start_x = if b.size.width <= 2.0 * margin {
        mid_x(&b)
    } else {
        let candidate = if target.x - min_x(&b) >= start_offset + margin {
            target.x - start_offset
        } else {
            target.x + start_offset
        };
        (min_x(&b) + margin).ordered_max((max_x(&b) - margin).ordered_min(candidate))
    };
    let start_y = if b.size.height <= 2.0 * margin {
        mid_y(&b)
    } else {
        let candidate = if target.y - min_y(&b) >= start_offset + margin {
            target.y - start_offset
        } else {
            target.y + start_offset
        };
        (min_y(&b) + margin).ordered_max((max_y(&b) - margin).ordered_min(candidate))
    };

    let start = CGPoint::new(start_x, start_y);
    let step_count = steps.max(1);
    let drag_steps = (1..=step_count)
        .map(|i| {
            let t = i as f64 / step_count as f64;
            CGPoint::new(
                start.x + (target.x - start.x) * t,
                start.y + (target.y - start.y) * t,
            )
        })
        .collect();

    let ns_start_y = primary_display_height - start.y;
    let panel_frame_ns = CGRect::new(
        CGPoint::new(start.x - panel_size / 2.0, ns_start_y - panel_size / 2.0),
        CGSize::new(panel_size, panel_size),
    );

    DragGeometry {
        target_cg: target,
        start_cg: start,
        drag_steps_cg: drag_steps,
        panel_frame_ns,
    }
}

/// [`compute_drag_geometry`] with the default settings: 6 steps, 24 pt offset, 12 pt panel.
pub fn compute_drag_geometry_default(
    norm_x: f64,
    norm_y: f64,
    display_bounds: CGRect,
    primary_display_height: f64,
) -> DragGeometry {
    compute_drag_geometry(
        norm_x,
        norm_y,
        display_bounds,
        primary_display_height,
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
    fn post_mouse_event(
        &mut self,
        kind: MouseEventKind,
        point: CGPoint,
        previous: Option<CGPoint>,
    ) -> bool;
    /// Posts an Escape key press to cancel a live drag.
    fn post_cancel_key(&mut self) {}
    /// Waits for the drag session to start; `false` on timeout.
    fn wait_for_session_start(&mut self) -> bool;
    /// Waits for the drag session to end; its drag operation mask, or `None` on timeout.
    fn wait_for_session_end(&mut self) -> Option<usize>;
}

/// Pauses inside a drag sequence, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventTimings {
    /// Pause after each drag step.
    pub step_delay_ms: u64,
    /// Pause between the initial move and mouse down.
    pub settle_before_down_ms: u64,
    /// Hover time at the target before mouse up.
    pub hover_before_up_ms: u64,
}

impl Default for EventTimings {
    fn default() -> Self {
        Self {
            step_delay_ms: 12,
            settle_before_down_ms: 15,
            hover_before_up_ms: 40,
        }
    }
}

impl EventTimings {
    /// No pauses at all.
    pub const ZERO: EventTimings = EventTimings {
        step_delay_ms: 0,
        settle_before_down_ms: 0,
        hover_before_up_ms: 0,
    };
}

fn points_equal(a: CGPoint, b: CGPoint) -> bool {
    a.x == b.x && a.y == b.y
}

/// Posts the drag event sequence. Whenever mouse down was posted, a mouse up is posted
/// before returning (after an Escape when cancelled, at the start point when cancelled or
/// when the up at the target failed).
pub fn run_event_sequence(
    geometry: &DragGeometry,
    sink: &mut dyn DragEventSink,
    timings: EventTimings,
    cancel: &CancelToken,
) -> DropOutcome {
    let mut mouse_down_posted = false;
    let mut mouse_up_posted = false;
    let mut last_cursor = geometry.start_cg;

    let outcome = (|| {
        if cancel.is_cancelled() {
            return DropOutcome::Cancelled;
        }
        if !sink.post_mouse_event(MouseEventKind::MouseMoved, geometry.start_cg, None) {
            return DropOutcome::Rejected;
        }
        if timings.settle_before_down_ms > 0 {
            cancel.sleep_ms(timings.settle_before_down_ms);
            if cancel.is_cancelled() {
                return DropOutcome::Cancelled;
            }
        }

        if !sink.post_mouse_event(MouseEventKind::LeftMouseDown, geometry.start_cg, None) {
            return DropOutcome::Rejected;
        }
        mouse_down_posted = true;

        let started = sink.wait_for_session_start();
        if cancel.is_cancelled() {
            return DropOutcome::Cancelled;
        }
        if !started {
            return DropOutcome::Rejected;
        }

        for step in &geometry.drag_steps_cg {
            if cancel.is_cancelled() {
                return DropOutcome::Cancelled;
            }
            let prev = last_cursor;
            last_cursor = *step;
            let _ = sink.post_mouse_event(MouseEventKind::LeftMouseDragged, *step, Some(prev));
            if timings.step_delay_ms > 0 {
                cancel.sleep_ms(timings.step_delay_ms);
                if cancel.is_cancelled() {
                    return DropOutcome::Cancelled;
                }
            }
        }

        if timings.hover_before_up_ms > 0 {
            cancel.sleep_ms(timings.hover_before_up_ms);
            if cancel.is_cancelled() {
                return DropOutcome::Cancelled;
            }
        }

        if cancel.is_cancelled() {
            return DropOutcome::Cancelled;
        }
        last_cursor = geometry.target_cg;
        if sink.post_mouse_event(MouseEventKind::LeftMouseUp, geometry.target_cg, None) {
            mouse_up_posted = true;
        } else {
            return DropOutcome::Indeterminate;
        }

        match sink.wait_for_session_end() {
            None => DropOutcome::Indeterminate,
            Some(0) => DropOutcome::Rejected,
            Some(_) => DropOutcome::Dropped,
        }
    })();

    if mouse_down_posted && !mouse_up_posted {
        let cancelled = cancel.is_cancelled();
        if cancelled {
            sink.post_cancel_key();
        }
        let release_point = if cancelled || points_equal(last_cursor, geometry.target_cg) {
            geometry.start_cg
        } else {
            last_cursor
        };
        let _ = sink.post_mouse_event(MouseEventKind::LeftMouseUp, release_point, None);
    }
    outcome
}

/// Outcome after accounting for an OS session that started but has not ended: anything but
/// a cancel becomes indeterminate.
pub fn resolve_live_outcome(
    sequence_outcome: DropOutcome,
    has_started: bool,
    has_ended: bool,
) -> DropOutcome {
    if has_started && !has_ended {
        return if sequence_outcome == DropOutcome::Cancelled {
            DropOutcome::Cancelled
        } else {
            DropOutcome::Indeterminate
        };
    }
    sequence_outcome
}

#[derive(Default)]
struct SlotState {
    in_flight: bool,
    next_waiter_id: u64,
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
        if !s.in_flight {
            s.in_flight = true;
            return true;
        }
        s.next_waiter_id = s.next_waiter_id.wrapping_add(1);
        let id = s.next_waiter_id;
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
            None => s.in_flight = false,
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
    has_post_event_access: AccessCheck,
    display_bounds_provider: BoundsProvider,
    primary_display_height_provider: HeightProvider,
    timeout_seconds: f64,
    executor: Box<DragExecutor>,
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
    pub fn new() -> Self {
        Self::with_providers(
            Box::new(crate::drag_live::preflight_post_event_access),
            Box::new(crate::drag_live::display_bounds),
            Box::new(crate::drag_live::primary_display_height),
            DEFAULT_DRAG_TIMEOUT_SECONDS,
            None,
        )
    }

    /// A dispatcher with injected providers; `executor: None` uses the live AppKit drag.
    pub fn with_providers(
        has_post_event_access: AccessCheck,
        display_bounds_provider: BoundsProvider,
        primary_display_height_provider: HeightProvider,
        timeout_seconds: f64,
        executor: Option<Box<DragExecutor>>,
    ) -> Self {
        Self {
            has_post_event_access,
            display_bounds_provider,
            primary_display_height_provider,
            timeout_seconds,
            executor: executor.unwrap_or_else(|| Box::new(crate::drag_live::run_live_drag)),
            slot: Arc::new(Slot::default()),
        }
    }

    /// Drags `files` onto normalized `(norm_x, norm_y)` of `display_id`, running `fallback`
    /// (in the same FIFO slot) only when there is no permission, no display, or the drop was
    /// definitively rejected.
    pub fn perform_drop_with_fallback(
        &self,
        files: &[PathBuf],
        norm_x: f64,
        norm_y: f64,
        display_id: u32,
        cancel: &CancelToken,
        fallback: impl FnOnce() -> bool,
    ) -> DropResult {
        if files.is_empty() || !norm_x.is_finite() || !norm_y.is_finite() {
            return DropResult::default();
        }
        if !self.slot.acquire(cancel) {
            return DropResult::new(false, false, true, false);
        }
        let mut guard = SlotGuard {
            slot: self.slot.clone(),
            armed: true,
        };

        if !(self.has_post_event_access)() {
            if cancel.is_cancelled() {
                return DropResult::new(false, false, true, false);
            }
            let pasted = fallback();
            return DropResult::new(false, pasted, false, false);
        }

        let bounds = (self.display_bounds_provider)(display_id);
        if !(bounds.size.width > 0.0 && bounds.size.height > 0.0) {
            if cancel.is_cancelled() {
                return DropResult::new(false, false, true, false);
            }
            let pasted = fallback();
            return DropResult::new(false, pasted, false, false);
        }

        let primary_height = (self.primary_display_height_provider)();
        let geometry = compute_drag_geometry_default(norm_x, norm_y, bounds, primary_height);

        if cancel.is_cancelled() {
            return DropResult::new(false, false, true, false);
        }

        let exec = (self.executor)(files, &geometry, self.timeout_seconds, cancel);
        let hold_until_settled = |guard: &mut SlotGuard, registrar: Option<SettleRegistrar>| {
            if let Some(register) = registrar {
                guard.armed = false;
                let slot = guard.slot.clone();
                register(Box::new(move || slot.release()));
            }
        };
        match exec.outcome {
            DropOutcome::Dropped => DropResult::new(true, true, false, false),
            DropOutcome::Cancelled => {
                hold_until_settled(&mut guard, exec.on_session_settled);
                DropResult::new(false, false, true, false)
            }
            DropOutcome::Indeterminate => {
                // Hold the slot until the OS drag session ends.
                hold_until_settled(&mut guard, exec.on_session_settled);
                DropResult::new(false, false, false, true)
            }
            DropOutcome::Rejected => {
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
        norm_x: f64,
        norm_y: f64,
        display_id: u32,
        cancel: &CancelToken,
    ) -> bool {
        self.perform_drop_with_fallback(files, norm_x, norm_y, display_id, cancel, || false)
            .dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn bounds(w: f64, h: f64) -> CGRect {
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h))
    }

    fn pt(x: f64, y: f64) -> CGPoint {
        CGPoint::new(x, y)
    }

    fn assert_pt(a: CGPoint, b: CGPoint) {
        assert!(points_equal(a, b), "{a:?} != {b:?}");
    }

    // Port of testComputeDragGeometryClampsEdgesAndCorners.
    #[test]
    fn compute_drag_geometry_clamps_edges_and_corners() {
        let b = bounds(1440.0, 900.0);
        let tl = compute_drag_geometry_default(-0.25, -0.5, b, 900.0);
        assert_pt(tl.target_cg, pt(1.0, 1.0));
        assert!(tl.start_cg.x > tl.target_cg.x);
        assert!(tl.start_cg.y > tl.target_cg.y);
        assert!(rect_contains(&b, tl.start_cg));
        assert_pt(*tl.drag_steps_cg.last().unwrap(), tl.target_cg);

        let br = compute_drag_geometry_default(1.5, 1.5, b, 900.0);
        assert_pt(br.target_cg, pt(1439.0, 899.0));
        assert!(br.start_cg.x < br.target_cg.x);
        assert!(br.start_cg.y < br.target_cg.y);
        assert!(rect_contains(&b, br.start_cg));
        assert_pt(*br.drag_steps_cg.last().unwrap(), br.target_cg);

        let c = compute_drag_geometry(0.5, 0.5, b, 900.0, 6, 24.0, 12.0);
        assert_pt(c.target_cg, pt(720.0, 450.0));
        assert_pt(c.start_cg, pt(696.0, 426.0));
        assert_eq!(c.drag_steps_cg.len(), 6);
        assert_pt(*c.drag_steps_cg.last().unwrap(), c.target_cg);
        assert_eq!(
            c.panel_frame_ns,
            CGRect::new(pt(690.0, 468.0), CGSize::new(12.0, 12.0))
        );
    }

    // Port of testComputeDragGeometrySupportsNegativeMultiDisplayOrigins.
    #[test]
    fn compute_drag_geometry_supports_negative_multi_display_origins() {
        let secondary = CGRect::new(pt(-1920.0, -180.0), CGSize::new(1920.0, 1080.0));
        let g = compute_drag_geometry_default(0.0, 0.0, secondary, 900.0);
        assert_pt(g.target_cg, pt(-1919.0, -179.0));
        assert!(g.start_cg.x > min_x(&secondary));
        assert!(g.start_cg.y > min_y(&secondary));
        assert!(rect_contains(&secondary, g.start_cg));
        assert_pt(*g.drag_steps_cg.last().unwrap(), g.target_cg);
        assert!(mid_x(&g.panel_frame_ns) < 0.0);
        assert!((mid_y(&g.panel_frame_ns) - (900.0 - g.start_cg.y)).abs() < 0.001);
    }

    #[test]
    fn compute_drag_geometry_degenerate_bounds() {
        let g = compute_drag_geometry_default(0.5, 0.5, bounds(0.0, 900.0), 900.0);
        assert_pt(g.target_cg, pt(0.0, 0.0));
        assert_eq!(g.drag_steps_cg.len(), 1);
        assert_eq!(g.panel_frame_ns.size.width, 12.0);
        let tiny = compute_drag_geometry(0.9, 0.1, bounds(2.0, 10.0), 10.0, 0, 24.0, 12.0);
        assert_pt(tiny.target_cg, pt(1.0, 1.0));
        assert_pt(tiny.start_cg, pt(1.0, 5.0));
        assert_eq!(tiny.drag_steps_cg.len(), 1);
    }

    fn drag_with(executor: Box<DragExecutor>, access: bool) -> Arc<NativeFileDrag> {
        Arc::new(NativeFileDrag::with_providers(
            Box::new(move || access),
            Box::new(|_| bounds(1440.0, 900.0)),
            Box::new(|| 900.0),
            1.5,
            Some(executor),
        ))
    }

    fn sample() -> Vec<PathBuf> {
        vec![PathBuf::from("/tmp/sample.txt")]
    }

    // Port of testPerformDropReturnsFalseWithoutPostEventAccessAndInvokesFallback.
    #[test]
    fn perform_drop_without_post_event_access_invokes_fallback() {
        let executor_called = Arc::new(AtomicBool::new(false));
        let e = executor_called.clone();
        let drag = drag_with(
            Box::new(move |_, _, _, _| {
                e.store(true, Ordering::SeqCst);
                ExecutionResult::new(DropOutcome::Dropped)
            }),
            false,
        );
        let mut fallback_called = false;
        let res =
            drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &CancelToken::new(), || {
                fallback_called = true;
                true
            });
        assert!(!res.dropped);
        assert!(res.pasted);
        assert!(!res.cancelled);
        assert!(!executor_called.load(Ordering::SeqCst));
        assert!(fallback_called);
    }

    // Port of testPerformDropOutcomesAndFallbackSemantics.
    #[test]
    fn perform_drop_outcomes_and_fallback_semantics() {
        let tok = CancelToken::new();
        for (outcome, dropped, pasted, cancelled, fallback_expected) in [
            (DropOutcome::Dropped, true, true, false, false),
            (DropOutcome::Rejected, false, true, false, true),
            (DropOutcome::Cancelled, false, false, true, false),
        ] {
            let drag = drag_with(
                Box::new(move |_, _, _, _| ExecutionResult::new(outcome)),
                true,
            );
            let mut fb = false;
            let res = drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &tok, || {
                fb = true;
                true
            });
            assert_eq!(res.dropped, dropped, "{outcome:?}");
            assert_eq!(res.pasted, pasted, "{outcome:?}");
            assert_eq!(res.cancelled, cancelled, "{outcome:?}");
            assert_eq!(fb, fallback_expected, "{outcome:?}");
        }

        // Indeterminate: no fallback, pending, and the slot is held until the session settles.
        let late: Arc<Mutex<Option<SettledCallback>>> = Arc::new(Mutex::new(None));
        let second_started = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let (l, s, c) = (late.clone(), second_started.clone(), calls.clone());
        let drag = drag_with(
            Box::new(move |_, _, _, _| {
                if c.fetch_add(1, Ordering::SeqCst) == 0 {
                    let l = l.clone();
                    return ExecutionResult::with_settle(
                        DropOutcome::Indeterminate,
                        Box::new(move |cb| *l.lock().unwrap() = Some(cb)),
                    );
                }
                s.store(true, Ordering::SeqCst);
                ExecutionResult::new(DropOutcome::Dropped)
            }),
            true,
        );
        let mut fb = false;
        let res = drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &tok, || {
            fb = true;
            true
        });
        assert!(!res.dropped && !res.pasted && res.pending);
        assert!(!fb);
        assert!(late.lock().unwrap().is_some());

        let d = drag.clone();
        let second =
            std::thread::spawn(move || d.perform_drop(&sample(), 0.5, 0.5, 1, &CancelToken::new()));
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !second_started.load(Ordering::SeqCst),
            "Queued drag must wait until indeterminate live OS drag session settles"
        );
        let cb = late.lock().unwrap().take().unwrap();
        cb();
        assert!(second.join().unwrap());
        assert!(second_started.load(Ordering::SeqCst));
    }

    // Port of testPerformDropSerializesConcurrentCallsAndFallbackUnderSameSlot.
    #[test]
    fn perform_drop_serializes_concurrent_calls_and_fallback_under_same_slot() {
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let release_rx = Mutex::new(release_rx);
        let ev = events.clone();
        let drag = drag_with(
            Box::new(move |files, _, _, _| {
                let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
                ev.lock().unwrap().push(format!("exec:{name}"));
                if name == "first.txt" {
                    entered_tx.lock().unwrap().send(()).unwrap();
                    release_rx.lock().unwrap().recv().unwrap();
                    return ExecutionResult::new(DropOutcome::Rejected);
                }
                ExecutionResult::new(DropOutcome::Dropped)
            }),
            true,
        );

        let (d, ev) = (drag.clone(), events.clone());
        let t1 = std::thread::spawn(move || {
            d.perform_drop_with_fallback(
                &[PathBuf::from("/tmp/first.txt")],
                0.2,
                0.2,
                1,
                &CancelToken::new(),
                || {
                    ev.lock().unwrap().push("fallback-start:first.txt".into());
                    std::thread::sleep(Duration::from_millis(15));
                    ev.lock().unwrap().push("fallback-end:first.txt".into());
                    true
                },
            )
        });
        entered_rx.recv().unwrap();

        let d = drag.clone();
        let t2 = std::thread::spawn(move || {
            d.perform_drop(
                &[PathBuf::from("/tmp/second.txt")],
                0.5,
                0.5,
                1,
                &CancelToken::new(),
            )
        });
        std::thread::sleep(Duration::from_millis(30));
        let d = drag.clone();
        let t3 = std::thread::spawn(move || {
            d.perform_drop(
                &[PathBuf::from("/tmp/third.txt")],
                0.8,
                0.8,
                1,
                &CancelToken::new(),
            )
        });
        std::thread::sleep(Duration::from_millis(30));

        release_tx.send(()).unwrap();
        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();
        let r3 = t3.join().unwrap();
        assert!(!r1.dropped);
        assert!(r1.pasted);
        assert!(r2);
        assert!(r3);
        assert_eq!(
            *events.lock().unwrap(),
            [
                "exec:first.txt",
                "fallback-start:first.txt",
                "fallback-end:first.txt",
                "exec:second.txt",
                "exec:third.txt"
            ]
        );
    }

    // Port of testPerformDropCancellationWhileQueuedNeverStartsDragOrFallback.
    #[test]
    fn perform_drop_cancellation_while_queued_never_starts_drag_or_fallback() {
        let executed = Arc::new(Mutex::new(Vec::<String>::new()));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let release_rx = Mutex::new(release_rx);
        let ex = executed.clone();
        let drag = drag_with(
            Box::new(move |files, _, _, _| {
                let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
                ex.lock().unwrap().push(name.clone());
                if name == "active.txt" {
                    entered_tx.lock().unwrap().send(()).unwrap();
                    release_rx.lock().unwrap().recv().unwrap();
                }
                ExecutionResult::new(DropOutcome::Dropped)
            }),
            true,
        );

        let d = drag.clone();
        let t1 = std::thread::spawn(move || {
            d.perform_drop(
                &[PathBuf::from("/tmp/active.txt")],
                0.3,
                0.3,
                1,
                &CancelToken::new(),
            )
        });
        entered_rx.recv().unwrap();

        let tok = CancelToken::new();
        let fallback_called = Arc::new(AtomicBool::new(false));
        let (d, t, fc) = (drag.clone(), tok.clone(), fallback_called.clone());
        let t2 = std::thread::spawn(move || {
            d.perform_drop_with_fallback(
                &[PathBuf::from("/tmp/cancelled.txt")],
                0.5,
                0.5,
                1,
                &t,
                || {
                    fc.store(true, Ordering::SeqCst);
                    true
                },
            )
        });
        std::thread::sleep(Duration::from_millis(30));
        tok.cancel();
        let r2 = t2.join().unwrap();
        assert!(!r2.dropped);
        assert!(!r2.pasted);
        assert!(r2.cancelled);
        assert!(!fallback_called.load(Ordering::SeqCst));
        assert_eq!(*executed.lock().unwrap(), ["active.txt"]);

        release_tx.send(()).unwrap();
        assert!(t1.join().unwrap());
        assert!(drag.perform_drop(
            &[PathBuf::from("/tmp/after.txt")],
            0.7,
            0.7,
            1,
            &CancelToken::new()
        ));
        assert_eq!(*executed.lock().unwrap(), ["active.txt", "after.txt"]);
    }

    struct RecordingSink {
        posted: Vec<(MouseEventKind, CGPoint)>,
        timeline: Vec<&'static str>,
        start: bool,
        end: Option<usize>,
        cancel_on_drag: Option<CancelToken>,
        fail_up_unless: Option<CGPoint>,
    }

    impl RecordingSink {
        fn new(start: bool, end: Option<usize>) -> Self {
            Self {
                posted: Vec::new(),
                timeline: Vec::new(),
                start,
                end,
                cancel_on_drag: None,
                fail_up_unless: None,
            }
        }
        fn kinds(&self) -> Vec<MouseEventKind> {
            self.posted.iter().map(|p| p.0).collect()
        }
    }

    impl DragEventSink for RecordingSink {
        fn post_mouse_event(
            &mut self,
            kind: MouseEventKind,
            point: CGPoint,
            _previous: Option<CGPoint>,
        ) -> bool {
            self.posted.push((kind, point));
            match kind {
                MouseEventKind::LeftMouseDown => self.timeline.push("mouseDown"),
                MouseEventKind::LeftMouseUp => self.timeline.push("mouseUp"),
                MouseEventKind::LeftMouseDragged => {
                    if let Some(t) = self.cancel_on_drag.take() {
                        t.cancel();
                    }
                }
                MouseEventKind::MouseMoved => {}
            }
            if kind == MouseEventKind::LeftMouseUp {
                if let Some(ok_at) = self.fail_up_unless {
                    return points_equal(point, ok_at);
                }
            }
            true
        }
        fn post_cancel_key(&mut self) {
            self.timeline.push("escape");
        }
        fn wait_for_session_start(&mut self) -> bool {
            self.start
        }
        fn wait_for_session_end(&mut self) -> Option<usize> {
            self.end
        }
    }

    const COPY: usize = 1;

    fn geom(steps: i64) -> DragGeometry {
        compute_drag_geometry(0.5, 0.5, bounds(1000.0, 800.0), 800.0, steps, 24.0, 12.0)
    }

    // Port of testRunEventSequenceAlwaysPostsMouseUpWhenSessionFailsToStart.
    #[test]
    fn run_event_sequence_always_posts_mouse_up_when_session_fails_to_start() {
        let mut sink = RecordingSink::new(false, Some(COPY));
        let outcome =
            run_event_sequence(&geom(3), &mut sink, EventTimings::ZERO, &CancelToken::new());
        assert_eq!(outcome, DropOutcome::Rejected);
        assert_eq!(
            sink.kinds(),
            [
                MouseEventKind::MouseMoved,
                MouseEventKind::LeftMouseDown,
                MouseEventKind::LeftMouseUp
            ]
        );
    }

    // Port of testRunEventSequenceCancellationAfterMouseDownPostsMouseUpAndAborts.
    #[test]
    fn run_event_sequence_cancellation_after_mouse_down_posts_mouse_up_and_aborts() {
        let g = geom(4);
        let tok = CancelToken::new();
        let mut sink = RecordingSink::new(true, Some(COPY));
        sink.cancel_on_drag = Some(tok.clone());
        let timings = EventTimings {
            step_delay_ms: 60,
            settle_before_down_ms: 0,
            hover_before_up_ms: 60,
        };
        let outcome = run_event_sequence(&g, &mut sink, timings, &tok);
        assert_eq!(outcome, DropOutcome::Cancelled);
        assert!(sink.kinds().contains(&MouseEventKind::LeftMouseDown));
        let ups: Vec<CGPoint> = sink
            .posted
            .iter()
            .filter(|p| p.0 == MouseEventKind::LeftMouseUp)
            .map(|p| p.1)
            .collect();
        assert_eq!(ups.len(), 1, "Must post exactly one leftMouseUp");
        assert_pt(ups[0], g.start_cg);
        assert_eq!(sink.timeline, ["mouseDown", "escape", "mouseUp"]);
    }

    // Port of testRunEventSequenceTimeoutAfterMouseUpReturnsIndeterminate.
    #[test]
    fn run_event_sequence_timeout_after_mouse_up_returns_indeterminate() {
        let mut sink = RecordingSink::new(true, None);
        let outcome =
            run_event_sequence(&geom(2), &mut sink, EventTimings::ZERO, &CancelToken::new());
        assert_eq!(outcome, DropOutcome::Indeterminate);
    }

    // Port of testRunEventSequenceFailedMouseUpAtTargetRetriesReleaseAtStartCG.
    #[test]
    fn run_event_sequence_failed_mouse_up_at_target_retries_release_at_start() {
        let g = geom(2);
        let mut sink = RecordingSink::new(true, Some(COPY));
        sink.fail_up_unless = Some(g.start_cg);
        let outcome = run_event_sequence(&g, &mut sink, EventTimings::ZERO, &CancelToken::new());
        assert_eq!(outcome, DropOutcome::Indeterminate);
        let ups: Vec<CGPoint> = sink
            .posted
            .iter()
            .filter(|p| p.0 == MouseEventKind::LeftMouseUp)
            .map(|p| p.1)
            .collect();
        assert_eq!(ups.len(), 2);
        assert_pt(ups[0], g.target_cg);
        assert_pt(ups[1], g.start_cg);
    }

    #[test]
    fn run_event_sequence_outcomes_from_session_end() {
        let mut sink = RecordingSink::new(true, Some(0));
        assert_eq!(
            run_event_sequence(&geom(2), &mut sink, EventTimings::ZERO, &CancelToken::new()),
            DropOutcome::Rejected
        );
        let mut sink = RecordingSink::new(true, Some(COPY));
        assert_eq!(
            run_event_sequence(&geom(2), &mut sink, EventTimings::ZERO, &CancelToken::new()),
            DropOutcome::Dropped
        );
        assert_eq!(
            sink.kinds(),
            [
                MouseEventKind::MouseMoved,
                MouseEventKind::LeftMouseDown,
                MouseEventKind::LeftMouseDragged,
                MouseEventKind::LeftMouseDragged,
                MouseEventKind::LeftMouseUp
            ]
        );
        let tok = CancelToken::new();
        tok.cancel();
        let mut sink = RecordingSink::new(true, Some(COPY));
        assert_eq!(
            run_event_sequence(&geom(2), &mut sink, EventTimings::ZERO, &tok),
            DropOutcome::Cancelled
        );
        assert!(sink.posted.is_empty());
    }

    // Port of testCancelledStartedSessionHoldsSlotUntilEndedCallbackFires.
    #[test]
    fn cancelled_started_session_holds_slot_until_ended_callback_fires() {
        let late: Arc<Mutex<Option<SettledCallback>>> = Arc::new(Mutex::new(None));
        let second_started = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let (l, s, c) = (late.clone(), second_started.clone(), calls.clone());
        let drag = drag_with(
            Box::new(move |_, _, _, _| {
                if c.fetch_add(1, Ordering::SeqCst) == 0 {
                    entered_tx.lock().unwrap().send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(40));
                    let l = l.clone();
                    return ExecutionResult::with_settle(
                        DropOutcome::Cancelled,
                        Box::new(move |cb| *l.lock().unwrap() = Some(cb)),
                    );
                }
                s.store(true, Ordering::SeqCst);
                ExecutionResult::new(DropOutcome::Dropped)
            }),
            true,
        );
        let tok = CancelToken::new();
        let fallback_called = Arc::new(AtomicBool::new(false));
        let (d, t, fc) = (drag.clone(), tok.clone(), fallback_called.clone());
        let t1 = std::thread::spawn(move || {
            d.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &t, || {
                fc.store(true, Ordering::SeqCst);
                true
            })
        });
        entered_rx.recv().unwrap();
        tok.cancel();
        let r1 = t1.join().unwrap();
        assert!(r1.cancelled && !r1.dropped && !r1.pasted);
        assert!(!fallback_called.load(Ordering::SeqCst));
        assert!(late.lock().unwrap().is_some());

        let d = drag.clone();
        let t2 =
            std::thread::spawn(move || d.perform_drop(&sample(), 0.5, 0.5, 1, &CancelToken::new()));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!second_started.load(Ordering::SeqCst));
        let cb = late.lock().unwrap().take().unwrap();
        cb();
        assert!(t2.join().unwrap());
        assert!(second_started.load(Ordering::SeqCst));
    }

    // Port of testLateStartedSessionAfterStartTimeoutPromotesToIndeterminateAndHoldsSlot.
    #[test]
    fn late_started_session_after_start_timeout_promotes_to_indeterminate() {
        assert_eq!(
            resolve_live_outcome(DropOutcome::Rejected, true, false),
            DropOutcome::Indeterminate
        );
        assert_eq!(
            resolve_live_outcome(DropOutcome::Cancelled, true, false),
            DropOutcome::Cancelled
        );
        assert_eq!(
            resolve_live_outcome(DropOutcome::Rejected, false, false),
            DropOutcome::Rejected
        );

        let late: Arc<Mutex<Option<SettledCallback>>> = Arc::new(Mutex::new(None));
        let second_started = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let (l, s, c) = (late.clone(), second_started.clone(), calls.clone());
        let drag = drag_with(
            Box::new(move |_, g, _, cancel| {
                if c.fetch_add(1, Ordering::SeqCst) == 0 {
                    let mut sink = RecordingSink::new(false, None);
                    let seq = run_event_sequence(g, &mut sink, EventTimings::ZERO, cancel);
                    assert_eq!(seq, DropOutcome::Rejected);
                    let effective = resolve_live_outcome(seq, true, false);
                    let l = l.clone();
                    return ExecutionResult::with_settle(
                        effective,
                        Box::new(move |cb| *l.lock().unwrap() = Some(cb)),
                    );
                }
                s.store(true, Ordering::SeqCst);
                ExecutionResult::new(DropOutcome::Dropped)
            }),
            true,
        );
        let mut fallback_called = false;
        let r1 = drag.perform_drop_with_fallback(
            &[PathBuf::from("/tmp/late-start.txt")],
            0.5,
            0.5,
            1,
            &CancelToken::new(),
            || {
                fallback_called = true;
                true
            },
        );
        assert!(!r1.dropped && !r1.pasted && !r1.cancelled && r1.pending);
        assert!(!fallback_called);
        assert!(late.lock().unwrap().is_some());

        let d = drag.clone();
        let t2 =
            std::thread::spawn(move || d.perform_drop(&sample(), 0.5, 0.5, 1, &CancelToken::new()));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!second_started.load(Ordering::SeqCst));
        let cb = late.lock().unwrap().take().unwrap();
        cb();
        assert!(t2.join().unwrap());
        assert!(second_started.load(Ordering::SeqCst));
    }

    #[test]
    fn invalid_input_and_zero_bounds() {
        let drag = drag_with(
            Box::new(|_, _, _, _| ExecutionResult::new(DropOutcome::Dropped)),
            true,
        );
        let tok = CancelToken::new();
        assert_eq!(
            drag.perform_drop_with_fallback(&[], 0.5, 0.5, 1, &tok, || true),
            DropResult::default()
        );
        assert_eq!(
            drag.perform_drop_with_fallback(&sample(), f64::NAN, 0.5, 1, &tok, || true),
            DropResult::default()
        );
        let zero = NativeFileDrag::with_providers(
            Box::new(|| true),
            Box::new(|_| bounds(0.0, 0.0)),
            Box::new(|| 900.0),
            1.5,
            Some(Box::new(|_, _, _, _| {
                ExecutionResult::new(DropOutcome::Dropped)
            })),
        );
        let r = zero.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &tok, || true);
        assert_eq!(r, DropResult::new(false, true, false, false));
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let r = drag.perform_drop_with_fallback(&sample(), 0.5, 0.5, 1, &cancelled, || true);
        assert_eq!(r, DropResult::new(false, false, true, false));
    }
}
