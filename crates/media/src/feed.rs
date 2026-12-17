//! Frame hand-off shared by every capture backend: key frame requests, re-pushes of the last
//! picture after encoder drops, settle ("polish") re-pushes after motion stops, and the first
//! picture repeated while the viewer has not painted yet. Everything here runs on the capture
//! queue.

use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::clock::monotonic_host_ns;
use crate::pixel::PixelBuffer;
use crate::policy;
use crate::queue::{QueueTimer, SerialQueue};
use crate::transport::MediaTransportSession;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Smallest gap between two re-pushes of the first picture while the viewer has not painted.
pub(crate) const OPENING_REPUSH_NS: i64 = 250_000_000;

/// State owned by the capture queue.
pub(crate) struct QueueState {
    pub(crate) first_paint_pending: bool,
    pub(crate) intra_requested: bool,
    pub(crate) opening_image: Option<PixelBuffer>,
    pub(crate) latest_image: Option<PixelBuffer>,
    pub(crate) submitted_ns: i64,
    content_seen_ns: i64,
    content_host_stamp: i64,
    was_moving: bool,
    queue_rate: i64,
    motion_cadence_ms: i64,
    polish_left: usize,
    polish_timer: Option<QueueTimer>,
    resend_budget: i64,
    resend_timer: Option<QueueTimer>,
    winding_down: bool,
    pub(crate) live_feed_id: Option<usize>,
}

impl QueueState {
    fn disarm_polish_timer(&mut self) {
        self.polish_timer = None;
        self.polish_left = 0;
    }

    /// Forgets buffered pictures and pending re-pushes.
    pub(crate) fn forget_pictures(&mut self) {
        self.disarm_polish_timer();
        self.resend_timer = None;
        self.opening_image = None;
        self.latest_image = None;
    }

    fn current_cadence_ms(&self) -> i64 {
        policy::active_frame_interval_ms(self.queue_rate, self.motion_cadence_ms)
    }

    fn wind_down_pause_ms(&self) -> i64 {
        policy::post_stop_quiet_delay_ms(self.current_cadence_ms(), self.was_moving)
    }
}

/// The frame pipeline between a capture backend and the transport.
pub(crate) struct FrameQueue {
    weak_self: Weak<FrameQueue>,
    transport: Arc<dyn MediaTransportSession>,
    queue: SerialQueue,
    q: Mutex<QueueState>,
}

impl FrameQueue {
    pub(crate) fn new(transport: Arc<dyn MediaTransportSession>) -> Arc<FrameQueue> {
        Arc::new_cyclic(|weak| FrameQueue {
            weak_self: weak.clone(),
            transport,
            queue: SerialQueue::interactive("media.capture"),
            q: Mutex::new(QueueState {
                first_paint_pending: true,
                intra_requested: false,
                opening_image: None,
                latest_image: None,
                submitted_ns: 0,
                content_seen_ns: 0,
                content_host_stamp: 0,
                was_moving: false,
                queue_rate: 60,
                motion_cadence_ms: 0,
                polish_left: 0,
                polish_timer: None,
                resend_budget: 0,
                resend_timer: None,
                winding_down: false,
                live_feed_id: None,
            }),
        })
    }

    /// The capture queue.
    pub(crate) fn queue(&self) -> &SerialQueue {
        &self.queue
    }

    /// Queue state; only to be locked on the capture queue.
    pub(crate) fn state(&self) -> MutexGuard<'_, QueueState> {
        lock(&self.q)
    }

    fn with_state(
        &self,
        sync: bool,
        body: impl FnOnce(&FrameQueue, &mut QueueState) + Send + 'static,
    ) {
        let Some(this) = self.weak_self.upgrade() else {
            return;
        };
        let run = move || {
            let mut q = lock(&this.q);
            body(&this, &mut q);
        };
        if sync {
            self.queue.exec_sync(run);
        } else {
            self.queue.exec_async(run);
        }
    }

    /// Sets the capture frame rate used for settle timing.
    pub(crate) fn set_rate(&self, fps: i64) {
        self.with_state(true, move |_, q| {
            q.queue_rate = fps.max(1);
            q.motion_cadence_ms = 0;
        });
    }

    /// Marks the stream whose frames are accepted (`None`: ignore every stream).
    pub(crate) fn set_live_id(&self, id: Option<usize>) {
        self.with_state(true, move |_, q| q.live_feed_id = id);
    }

    /// Clears the live stream if it is still `id`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn clear_live_id_if(&self, id: usize) {
        self.with_state(true, move |_, q| {
            if q.live_feed_id == Some(id) {
                q.live_feed_id = None;
            }
        });
    }

    /// The viewer reported a picture: stop keeping the first frame for idle re-pushes.
    pub(crate) fn viewer_painted(&self) {
        self.with_state(false, |_, q| {
            q.first_paint_pending = false;
            q.opening_image = None;
        });
    }

    /// Drops buffered frames and pending re-pushes.
    pub(crate) fn stop(&self) {
        self.with_state(false, |_, q| {
            q.forget_pictures();
            q.winding_down = false;
            q.was_moving = false;
            q.content_host_stamp = 0;
        });
    }

    /// Resets frame state before a new stream starts; the next frame is a key frame.
    pub(crate) fn clear_frame_state(&self) {
        self.with_state(true, |_, q| {
            q.forget_pictures();
            q.winding_down = false;
            q.was_moving = false;
            q.content_host_stamp = 0;
            q.intra_requested = true;
        });
    }

    /// Display switch: new rate, no buffered pictures, next frame a key frame.
    pub(crate) fn reset_for_switch(&self, fps: i64) {
        self.with_state(true, move |_, q| {
            q.queue_rate = fps.max(1);
            q.motion_cadence_ms = 0;
            q.forget_pictures();
            q.intra_requested = true;
        });
    }

    /// Re-pushes the last frame as a forced key frame.
    pub(crate) fn request_keyframe(&self) {
        self.with_state(false, |this, q| {
            let Some(image) = q.latest_image.clone() else {
                // Nothing captured yet: the first frame becomes a key frame.
                q.intra_requested = true;
                return;
            };
            q.resend_budget = q.resend_budget.max(policy::RESEND_LIMIT);
            this.transport.set_post_stop_settle(false);
            this.submit_frame(q, &image, monotonic_host_ns(), true);
        });
    }

    /// The encoder dropped a frame: re-push the last frame after a short delay.
    pub(crate) fn count_skip(&self) {
        self.with_state(false, |this, q| this.note_frame_dropped(q));
    }

    /// Pushes an externally produced frame through the pipeline.
    pub(crate) fn accept_frame(
        &self,
        image: PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        self.with_state(false, move |this, q| {
            this.ingest_frame(q, image, timestamp_ns, force_key_frame);
        });
    }

    /// The active stream `id` failed: forget it and its pictures. True when it was live.
    pub(crate) fn feed_failed(&self, q: &mut QueueState, id: usize) -> bool {
        if q.live_feed_id != Some(id) {
            return false;
        }
        q.live_feed_id = None;
        q.forget_pictures();
        true
    }

    /// Re-sends the first picture while the viewer has not painted, at most every
    /// [`OPENING_REPUSH_NS`]. Called when the screen is idle.
    pub(crate) fn repush_opening(&self, q: &mut QueueState, now_ns: i64) -> bool {
        let first = match &q.opening_image {
            Some(first) if now_ns - q.submitted_ns >= OPENING_REPUSH_NS => first.clone(),
            _ => return false,
        };
        let keyframe = q.intra_requested;
        q.intra_requested = false;
        self.submit_frame(q, &first, now_ns, keyframe);
        true
    }

    pub(crate) fn submit_frame(
        &self,
        q: &mut QueueState,
        image: &PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        let mark_ns = policy::submission_timestamp_ns(q.submitted_ns, timestamp_ns);
        q.submitted_ns = mark_ns;
        self.transport
            .push_video_frame(image, mark_ns, force_key_frame);
    }

    fn note_frame_dropped(&self, q: &mut QueueState) {
        if q.latest_image.is_none() || q.resend_budget <= 0 {
            return;
        }
        let first_pause_ms = q.wind_down_pause_ms();
        let pause_ms = if q.winding_down {
            policy::WIND_DOWN_RESEND_PAUSE_MS
        } else {
            first_pause_ms
        };
        q.resend_budget -= 1;
        q.polish_timer = None;
        q.resend_timer = None;
        let weak = self.weak_self.clone();
        let timer = self.queue.after(pause_ms, 2, move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let mut q = lock(&this.q);
            let fired = q.resend_timer.take();
            let Some(image) = q.latest_image.clone() else {
                drop(q);
                drop(fired);
                return;
            };
            let instant_ns = monotonic_host_ns();
            let calm_ms = q.wind_down_pause_ms();
            let is_calm = q.winding_down
                || !q.was_moving
                || (instant_ns - q.content_host_stamp) >= calm_ms * 1_000_000;
            if is_calm {
                q.winding_down = true;
                this.transport.set_post_stop_settle(true);
            }
            this.submit_frame(&mut q, &image, instant_ns, false);
            this.arm_polish_timer(&mut q);
            drop(q);
            drop(fired);
        });
        q.resend_timer = Some(timer);
    }

    fn arm_polish_timer(&self, q: &mut QueueState) {
        q.polish_timer = None;
        if q.polish_left == 0 || q.latest_image.is_none() {
            q.polish_left = 0;
            return;
        }
        let step = policy::POLISH_STEPS_MS.len() - q.polish_left;
        let pause_ms = policy::settle_delay_ms(step, q.wind_down_pause_ms());
        let weak = self.weak_self.clone();
        let timer = self.queue.after(pause_ms, 5, move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let mut q = lock(&this.q);
            let fired = q.polish_timer.take();
            let image = match q.latest_image.clone() {
                Some(image) if q.polish_left > 0 => image,
                _ => {
                    q.polish_left = 0;
                    drop(q);
                    drop(fired);
                    return;
                }
            };
            q.polish_left -= 1;
            q.winding_down = true;
            this.transport.set_post_stop_settle(true);
            this.submit_frame(&mut q, &image, monotonic_host_ns(), false);
            if q.polish_left > 0 {
                this.arm_polish_timer(&mut q);
            }
            drop(q);
            drop(fired);
        });
        q.polish_timer = Some(timer);
    }

    /// Submits a new captured picture and updates the motion and settle state.
    pub(crate) fn ingest_frame(
        &self,
        q: &mut QueueState,
        image: PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        let step_ns = if q.content_seen_ns > 0 {
            timestamp_ns - q.content_seen_ns
        } else {
            0
        };
        let is_moving = q.content_seen_ns > 0 && step_ns <= 300_000_000;
        if step_ns > 0 && step_ns <= 60_000_000 {
            q.motion_cadence_ms = (step_ns + 999_999) / 1_000_000;
        }
        q.content_seen_ns = timestamp_ns;
        q.content_host_stamp = monotonic_host_ns();
        q.was_moving = is_moving;
        q.latest_image = Some(image.clone());
        q.resend_timer = None;
        q.winding_down = false;
        self.transport.set_post_stop_settle(false);
        q.resend_budget = policy::RESEND_LIMIT;
        if is_moving {
            q.polish_left = policy::POLISH_STEPS_MS.len();
            self.arm_polish_timer(q);
        } else {
            q.disarm_polish_timer();
        }
        let keyframe = force_key_frame || q.intra_requested;
        q.intra_requested = false;
        self.submit_frame(q, &image, timestamp_ns, keyframe);
    }
}

impl Drop for FrameQueue {
    fn drop(&mut self) {
        let mut q = lock(&self.q);
        q.polish_timer = None;
        q.resend_timer = None;
    }
}
